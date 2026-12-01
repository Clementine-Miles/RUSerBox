//! egui composition and texture ownership on the shared Vulkan context.
use std::{collections::BTreeMap, sync::Arc};

use ash::vk;
use egui::epaint::{ImageDelta, Primitive, textures::TexturesDelta};
use egui::{ClippedPrimitive, ColorImage, Context as Egui, FullOutput, ImageData, TextureId};
use egui_ash_renderer::{DynamicRendering, Options, RenderMode, Renderer, allocator::GpuAllocator};

use super::context::{Context, Result};

const MAX_TEXTURES: usize = 16;
pub(crate) const MAX_TEXTURE_SIDE: usize = 2048;
const MAX_TEXTURE_PIXELS: usize = MAX_TEXTURE_SIDE * MAX_TEXTURE_SIDE;

#[derive(Clone, Default)]
pub(crate) struct TextureSet(BTreeMap<TextureId, ImageDelta>);

#[derive(Default)]
pub(crate) struct GuiTextures {
    active: TextureSet,
    retire: Vec<TextureId>,
}

pub(crate) struct GuiFrame {
    pub textures: TextureSet,
    scale: f32,
    meshes: Vec<ClippedPrimitive>,
}

impl GuiTextures {
    pub fn frame(&mut self, ctx: &Egui, output: FullOutput) -> Result<GuiFrame> {
        self.update(output.textures_delta)?;
        let meshes = ctx.tessellate(output.shapes, output.pixels_per_point);
        if meshes.iter().any(|item| {
            !matches!(&item.primitive, Primitive::Mesh(mesh) if self.active.0.contains_key(&mesh.texture_id))
        }) {
            return Err("egui frame refers to an unavailable texture or painter callback".into());
        }
        Ok(GuiFrame {
            textures: self.active.clone(),
            scale: output.pixels_per_point,
            meshes,
        })
    }

    fn update(&mut self, mut delta: TexturesDelta) -> Result<()> {
        for id in self.retire.drain(..) {
            self.active.0.remove(&id);
        }
        let updates = std::mem::take(&mut delta.set);
        self.retire = std::mem::take(&mut delta.free).into_iter().collect();
        for (id, image) in updates
            .into_iter()
            .flat_map(|(id, patches)| patches.into_iter().map(move |patch| (id, patch)))
        {
            let [width, height] = image.image.size();
            if width == 0 || height == 0 || width > MAX_TEXTURE_SIDE || height > MAX_TEXTURE_SIDE {
                return Err("egui texture dimensions exceed the configured budget".into());
            }
            let ImageData::Color(patch) = &image.image;
            if patch.pixels.len() != width * height {
                return Err("egui texture pixel count does not match its dimensions".into());
            }
            if let Some([x, y]) = image.pos {
                let current = self
                    .active
                    .0
                    .get_mut(&id)
                    .ok_or("egui patch has no full texture")?;
                patch_texture(current, patch, x, y)?;
                current.options = image.options;
            } else {
                let used = self
                    .active
                    .0
                    .iter()
                    .filter(|(old, _)| **old != id)
                    .map(|(_, img)| img.image.size()[0] * img.image.size()[1])
                    .sum::<usize>();
                if used + width * height > MAX_TEXTURE_PIXELS
                    || (!self.active.0.contains_key(&id) && self.active.0.len() == MAX_TEXTURES)
                {
                    return Err("egui texture memory budget exceeded".into());
                }
                self.active.0.insert(id, image);
            }
        }
        Ok(())
    }
}

fn patch_texture(texture: &mut ImageDelta, patch: &ColorImage, x: usize, y: usize) -> Result<()> {
    let ImageData::Color(image) = &mut texture.image;
    let [width, height] = image.size;
    let [w, h] = patch.size;
    if x > width || y > height || w > width - x || h > height - y {
        return Err("egui texture patch is outside its allocation".into());
    }
    let image = Arc::make_mut(image);
    for (row, pixels) in patch.pixels.chunks_exact(w).enumerate() {
        let start = (y + row) * width + x;
        image.pixels[start..start + w].copy_from_slice(pixels);
    }
    Ok(())
}

pub(super) struct GuiRenderer {
    renderer: Renderer<GpuAllocator>,
    textures: TextureSet,
    // Upstream advances its mesh buffer only when cmd_draw receives meshes.
    fences: [vk::Fence; 2],
    next_mesh: usize,
    pub format: vk::Format,
}

impl GuiRenderer {
    pub fn new(ctx: &Context, format: vk::Format) -> Result<Self> {
        let renderer = Renderer::with_gpu_allocator(
            ctx.shared_allocator(),
            ctx.device.clone(),
            RenderMode::DynamicRendering(DynamicRendering {
                color_attachment_format: format,
                depth_attachment_format: None,
                stencil_attachment_format: None,
            }),
            Options {
                in_flight_frames: 2,
                srgb_framebuffer: super::frame::is_srgb(format),
                ..Options::default()
            },
        )?;
        Ok(Self {
            renderer,
            textures: TextureSet::default(),
            fences: [vk::Fence::null(); 2],
            next_mesh: 0,
            format,
        })
    }

    pub fn has_textures(&self, textures: &TextureSet) -> bool {
        self.textures.0.len() == textures.0.len()
            && textures.0.iter().all(|(id, expected)| {
                self.textures
                    .0
                    .get(id)
                    .is_some_and(|actual| same_image(actual, expected))
            })
    }

    /// Run on the maintenance worker after the frame fences. 0.13.0 treats
    /// partial texture updates as undefined-layout uploads and waits on its
    /// upload queue. Pass only complete images and never call this per frame.
    pub fn upload(
        &mut self,
        ctx: &Context,
        pool: vk::CommandPool,
        textures: &TextureSet,
    ) -> Result<()> {
        for id in self.textures.0.keys() {
            if !textures.0.contains_key(id) {
                self.renderer.free_texture(*id)?;
            }
        }
        for (id, info) in &textures.0 {
            if !self
                .textures
                .0
                .get(id)
                .is_some_and(|current| same_image(current, info))
            {
                self.renderer.set_texture(ctx.graphics, pool, *id, info)?;
            }
        }
        self.textures = textures.clone();
        Ok(())
    }

    pub fn ready(&self, frame: &GuiFrame, device: &ash::Device) -> Result<bool> {
        let fence = self.fences[self.next_mesh];
        Ok(frame.meshes.is_empty()
            || fence == vk::Fence::null()
            || unsafe { device.get_fence_status(fence)? })
    }

    pub fn record(
        &mut self,
        cmd: vk::CommandBuffer,
        size: vk::Extent2D,
        fence: vk::Fence,
        frame: &GuiFrame,
    ) -> Result<()> {
        if !frame.meshes.is_empty() {
            self.renderer
                .cmd_draw(cmd, size, frame.scale, &frame.meshes)?;
            self.fences[self.next_mesh] = fence;
            self.next_mesh = (self.next_mesh + 1) % self.fences.len();
        }
        Ok(())
    }
}

fn same_image(a: &ImageDelta, b: &ImageDelta) -> bool {
    let (ImageData::Color(a_pixels), ImageData::Color(b_pixels)) = (&a.image, &b.image);
    Arc::ptr_eq(a_pixels, b_pixels) && a.options == b.options
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Color32, TextureOptions};

    #[test]
    fn normalization_preserves_pixels_outside_a_patch_and_previous_frames() {
        let mut textures = GuiTextures::default();
        let id = TextureId::Managed(0);
        let full = ImageDelta::full(
            ColorImage::filled([3, 2], Color32::RED),
            TextureOptions::LINEAR,
        );
        let mut delta = TexturesDelta::default();
        delta.push(id, full);
        textures.update(delta).unwrap();
        let previous = textures.active.clone();
        let patch = ImageDelta::partial(
            [1, 0],
            ColorImage::filled([1, 2], Color32::BLUE),
            TextureOptions::LINEAR,
        );
        let mut delta = TexturesDelta::default();
        delta.push(id, patch);
        delta.free(id);
        textures.update(delta).unwrap();
        let current = &textures.active.0[&id];
        let ImageData::Color(image) = &current.image;
        assert_eq!(current.pos, None);
        assert_eq!(
            image.pixels,
            [Color32::RED, Color32::BLUE, Color32::RED].repeat(2)
        );
        let ImageData::Color(image) = &previous.0[&id].image;
        assert_eq!(image.pixels, [Color32::RED; 6]);
        textures.update(TexturesDelta::default()).unwrap();
        assert!(textures.active.0.is_empty());
    }
}
