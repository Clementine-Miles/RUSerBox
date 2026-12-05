use std::sync::Arc;

use ash::vk;
use gpu_allocator::{
    MemoryLocation,
    vulkan::{Allocation, AllocationCreateDesc, AllocationScheme},
};

use super::{
    FIELD_RANGE, MAX_EDGES, MAX_QUADS, MAX_UPDATES, PAGE, PAGES, TerminalViewport, scene::Scene,
};
use crate::graphics::{
    context::{Context, Result},
    frame::attachment_rgb,
    pipeline,
    surface::color_range,
};

const ATLAS_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
// Bound device-reported backing memory, including padding and metadata.
const ATLAS_ALLOCATION_LIMIT: u64 = 24 * 1024 * 1024;
const JOB_BYTES: usize = 8 * 4;
const EDGE_BYTES: usize = 12 * 4;
const RENDER_CONSTANT_STAGES: vk::ShaderStageFlags = vk::ShaderStageFlags::from_raw(
    vk::ShaderStageFlags::VERTEX.as_raw() | vk::ShaderStageFlags::FRAGMENT.as_raw(),
);
const QUAD_BYTES: usize = 12 * 4;

struct Upload {
    ctx: Arc<Context>,
    buffer: vk::Buffer,
    memory: Option<Allocation>,
}

impl Upload {
    fn new(ctx: Arc<Context>, size: usize, name: &str) -> Result<Self> {
        let buffer = unsafe {
            ctx.device.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size as u64)
                    .usage(vk::BufferUsageFlags::STORAGE_BUFFER),
                None,
            )?
        };
        let mut upload = Self {
            ctx,
            buffer,
            memory: None,
        };
        let dev = &upload.ctx.device;
        unsafe {
            let memory = upload
                .memory
                .insert(upload.ctx.allocate(&AllocationCreateDesc {
                    name,
                    location: MemoryLocation::CpuToGpu,
                    requirements: dev.get_buffer_memory_requirements(buffer),
                    linear: true,
                    allocation_scheme: AllocationScheme::DedicatedBuffer(buffer),
                })?);
            dev.bind_buffer_memory(buffer, memory.memory(), memory.offset())?;
        }
        Ok(upload)
    }

    fn write(&mut self, mut records: impl Iterator<Item = u32>, len: usize) -> Result<()> {
        let memory = self.memory.as_mut().unwrap();
        let mapped = memory
            .mapped_slice_mut()
            .ok_or("terminal upload is not mapped")?;
        let (words, tail) = mapped
            .get_mut(..len)
            .ok_or("terminal upload exceeds allocated memory")?
            .as_chunks_mut::<4>();
        let mut written = 0;
        for (dst, bits) in words.iter_mut().zip(records.by_ref()) {
            *dst = bits.to_ne_bytes();
            written += 1;
        }
        if !tail.is_empty() || written != words.len() || records.next().is_some() {
            return Err("terminal upload record length mismatch".into());
        }
        if !memory
            .memory_properties()
            .contains(vk::MemoryPropertyFlags::HOST_COHERENT)
        {
            // Each upload owns a dedicated mapping. Offset zero and WHOLE_SIZE
            // obey the non-coherent atom alignment including the last record.
            unsafe {
                self.ctx
                    .device
                    .flush_mapped_memory_ranges(&[vk::MappedMemoryRange::default()
                        .memory(memory.memory())
                        .offset(0)
                        .size(vk::WHOLE_SIZE)])?;
            }
        }
        Ok(())
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        unsafe { self.ctx.device.destroy_buffer(self.buffer, None) }
        if let Some(memory) = self.memory.take() {
            self.ctx.free(memory);
        }
    }
}

struct Uploads {
    edges: Upload,
    quads: Upload,
    set: vk::DescriptorSet,
}

pub(super) struct Atlas {
    ctx: Arc<Context>,
    image: vk::Image,
    allocation: Option<Allocation>,
    view: vk::ImageView,
    sampler: vk::Sampler,
    set_layout: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
    compute_layout: vk::PipelineLayout,
    render_layout: vk::PipelineLayout,
    compute: vk::Pipeline,
    paint: vk::Pipeline,
    paint_format: vk::Format,
    frames: Vec<Uploads>,
    initialized: bool,
}

impl Atlas {
    pub fn new(ctx: Arc<Context>) -> Result<Self> {
        let mut atlas = Self {
            ctx,
            image: vk::Image::null(),
            allocation: None,
            view: vk::ImageView::null(),
            sampler: vk::Sampler::null(),
            set_layout: vk::DescriptorSetLayout::null(),
            pool: vk::DescriptorPool::null(),
            compute_layout: vk::PipelineLayout::null(),
            render_layout: vk::PipelineLayout::null(),
            compute: vk::Pipeline::null(),
            paint: vk::Pipeline::null(),
            paint_format: vk::Format::UNDEFINED,
            frames: Vec::with_capacity(2),
            initialized: false,
        };
        atlas.image()?;
        atlas.descriptors()?;
        atlas.compute = pipeline::compute(
            &atlas.ctx.device,
            atlas.compute_layout,
            include_bytes!(concat!(env!("OUT_DIR"), "/msdf.comp.spv")),
        )?;
        Ok(atlas)
    }

    fn image(&mut self) -> Result<()> {
        let instance = &self.ctx.instance.instance;
        let dev = &self.ctx.device;
        let props = unsafe {
            instance.get_physical_device_format_properties(self.ctx.physical, ATLAS_FORMAT)
        };
        if !props.optimal_tiling_features.contains(
            vk::FormatFeatureFlags::STORAGE_IMAGE
                | vk::FormatFeatureFlags::SAMPLED_IMAGE
                | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR,
        ) {
            return Err("device lacks linearly filtered RGBA8 terminal storage images".into());
        }
        let usage = vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED;
        // The analytical oracle copies generated tiles back to the host.
        #[cfg(test)]
        let usage = usage | vk::ImageUsageFlags::TRANSFER_SRC;
        let limit = unsafe {
            instance.get_physical_device_image_format_properties(
                self.ctx.physical,
                ATLAS_FORMAT,
                vk::ImageType::TYPE_2D,
                vk::ImageTiling::OPTIMAL,
                usage,
                vk::ImageCreateFlags::empty(),
            )?
        };
        if limit.max_extent.width < PAGE
            || limit.max_extent.height < PAGE
            || limit.max_array_layers < PAGES
        {
            return Err("device image limits are below the terminal atlas budget".into());
        }
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(ATLAS_FORMAT)
            .extent(vk::Extent3D {
                width: PAGE,
                height: PAGE,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(PAGES)
            .samples(vk::SampleCountFlags::TYPE_1)
            .usage(usage);
        unsafe {
            self.image = dev.create_image(&info, None)?;
            let requirements = dev.get_image_memory_requirements(self.image);
            if requirements.size > ATLAS_ALLOCATION_LIMIT {
                return Err("device terminal atlas allocation exceeds its memory budget".into());
            }
            let allocation = self
                .allocation
                .insert(self.ctx.allocate(&AllocationCreateDesc {
                    name: "terminal MSDF pages",
                    location: MemoryLocation::GpuOnly,
                    requirements,
                    linear: false,
                    allocation_scheme: AllocationScheme::DedicatedImage(self.image),
                })?);
            dev.bind_image_memory(self.image, allocation.memory(), allocation.offset())?;
            self.view = dev.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(self.image)
                    .view_type(vk::ImageViewType::TYPE_2D_ARRAY)
                    .format(ATLAS_FORMAT)
                    .subresource_range(color_range().layer_count(PAGES)),
                None,
            )?;
            self.sampler = dev.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )?;
        }
        Ok(())
    }

    fn descriptors(&mut self) -> Result<()> {
        let dev = &self.ctx.device;
        let buffer = vk::DescriptorType::STORAGE_BUFFER;
        let storage = vk::DescriptorType::STORAGE_IMAGE;
        let sampled = vk::DescriptorType::COMBINED_IMAGE_SAMPLER;
        let compute = vk::ShaderStageFlags::COMPUTE;
        let vertex = vk::ShaderStageFlags::VERTEX;
        let fragment = vk::ShaderStageFlags::FRAGMENT;
        let bindings = [
            (buffer, compute),
            (storage, compute),
            (sampled, fragment),
            (buffer, vertex),
        ]
        .into_iter()
        .enumerate()
        .map(|(binding, (kind, stage))| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(binding as u32)
                .descriptor_type(kind)
                .descriptor_count(1)
                .stage_flags(stage)
        })
        .collect::<Vec<_>>();
        unsafe {
            self.set_layout = dev.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            let pool_sizes = [
                vk::DescriptorPoolSize {
                    ty: buffer,
                    descriptor_count: 4,
                },
                vk::DescriptorPoolSize {
                    ty: storage,
                    descriptor_count: 2,
                },
                vk::DescriptorPoolSize {
                    ty: sampled,
                    descriptor_count: 2,
                },
            ];
            self.pool = dev.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(2)
                    .pool_sizes(&pool_sizes),
                None,
            )?;
            let sets = dev.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(self.pool)
                    .set_layouts(&[self.set_layout; 2]),
            )?;
            for set in sets {
                let edges = Upload::new(
                    self.ctx.clone(),
                    MAX_UPDATES * JOB_BYTES + MAX_EDGES * EDGE_BYTES,
                    "terminal outline upload",
                )?;
                let quads = Upload::new(
                    self.ctx.clone(),
                    MAX_QUADS * QUAD_BYTES,
                    "terminal instance upload",
                )?;
                let buffers = |buffer| {
                    vk::DescriptorBufferInfo::default()
                        .buffer(buffer)
                        .range(vk::WHOLE_SIZE)
                };
                let edge_data = [buffers(edges.buffer)];
                let quad_data = [buffers(quads.buffer)];
                let storage_data = [vk::DescriptorImageInfo::default()
                    .image_view(self.view)
                    .image_layout(vk::ImageLayout::GENERAL)];
                let sampled_data = [vk::DescriptorImageInfo::default()
                    .image_view(self.view)
                    .sampler(self.sampler)
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                let write = |binding, kind| {
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(binding)
                        .descriptor_type(kind)
                };
                dev.update_descriptor_sets(
                    &[
                        write(0, buffer).buffer_info(&edge_data),
                        write(1, storage).image_info(&storage_data),
                        write(2, sampled).image_info(&sampled_data),
                        write(3, buffer).buffer_info(&quad_data),
                    ],
                    &[],
                );
                self.frames.push(Uploads { edges, quads, set });
            }
            let set_layouts = [self.set_layout];
            let layout = |stage, bytes| {
                dev.create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&set_layouts)
                        .push_constant_ranges(&[vk::PushConstantRange::default()
                            .stage_flags(stage)
                            .size(bytes)]),
                    None,
                )
            };
            self.compute_layout = layout(compute, 4)?;
            self.render_layout = layout(RENDER_CONSTANT_STAGES, 3 * 4)?;
        }
        Ok(())
    }

    pub fn set_format(&mut self, format: vk::Format) -> Result<()> {
        if self.paint_format == format {
            return Ok(());
        }
        let dev = &self.ctx.device;
        let pipeline = pipeline::paint(
            dev,
            self.render_layout,
            format,
            include_bytes!(concat!(env!("OUT_DIR"), "/terminal.vert.spv")),
            include_bytes!(concat!(env!("OUT_DIR"), "/terminal.frag.spv")),
        )?;
        unsafe { dev.destroy_pipeline(self.paint, None) };
        self.paint = pipeline;
        self.paint_format = format;
        Ok(())
    }

    pub fn record_compute(
        &mut self,
        cmd: vk::CommandBuffer,
        slot: usize,
        scene: &Scene,
        fresh: bool,
    ) -> Result<()> {
        let frame = &mut self.frames[slot];
        let dev = &self.ctx.device;
        if !scene.quads.is_empty() {
            frame.quads.write(
                scene.quads.iter().flat_map(|quad| {
                    let [r, g, b] = attachment_rgb(self.paint_format, quad.color);
                    let [x, y, w, h] = quad.bounds;
                    let [u, v, dw, dh] = quad.field;
                    let [x, y, w, h, u, v, dw, dh, r, g, b] =
                        [x, y, w, h, u, v, dw, dh, r, g, b].map(f32::to_bits);
                    [x, y, w, h, u, v, dw, dh, r, g, b, quad.page]
                }),
                scene.quads.len() * QUAD_BYTES,
            )?;
        }
        let generate = fresh && !scene.updates.is_empty();
        if generate {
            // The shader binds all per-frame jobs and edges through one storage buffer.
            let jobs = (0..MAX_UPDATES).flat_map(|i| {
                scene.updates.get(i).map_or([0; 8], |task| {
                    let [x, y] = task.tile;
                    let [w, h] = task.extent;
                    [x, y, w, h, task.first, task.len, task.page, 0]
                })
            });
            let edges = scene.edges.iter().flat_map(|edge| {
                let [x, y, z, w] = edge.points.map(f32::to_bits);
                let [ax, ay, bx, by] = edge.tangents.map(f32::to_bits);
                [x, y, z, w, ax, ay, bx, by, edge.channels, 0, 0, 0]
            });
            frame.edges.write(
                jobs.chain(edges),
                MAX_UPDATES * JOB_BYTES + scene.edges.len() * EDGE_BYTES,
            )?;
        }
        let barrier = vk::ImageMemoryBarrier::default()
            .image(self.image)
            .subresource_range(color_range().layer_count(PAGES))
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
        let fragment = vk::PipelineStageFlags::FRAGMENT_SHADER;
        let compute = vk::PipelineStageFlags::COMPUTE_SHADER;
        let top = vk::PipelineStageFlags::TOP_OF_PIPE;
        let read = vk::AccessFlags::SHADER_READ;
        let write = vk::AccessFlags::SHADER_WRITE;
        let sampled = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let undefined = vk::ImageLayout::UNDEFINED;
        let general = vk::ImageLayout::GENERAL;
        unsafe {
            if generate {
                // The combined queue orders old atlas writes and glyph reads
                // before a tile can be overwritten. The whole array transitions
                // together because both descriptors address every layer.
                let (stage, access, from) = if self.initialized {
                    (fragment | compute, read | write, sampled)
                } else {
                    (top, vk::AccessFlags::empty(), undefined)
                };
                let begin = barrier
                    .old_layout(from)
                    .new_layout(general)
                    .src_access_mask(access)
                    .dst_access_mask(write);
                dev.cmd_pipeline_barrier(
                    cmd,
                    stage,
                    compute,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[begin],
                );
                dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.compute);
                dev.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.compute_layout,
                    0,
                    &[frame.set],
                    &[],
                );
                let [w, h] = scene.updates.iter().fold([0u32; 2], |largest, job| {
                    [largest[0].max(job.extent[0]), largest[1].max(job.extent[1])]
                });
                dev.cmd_push_constants(
                    cmd,
                    self.compute_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    &FIELD_RANGE.to_ne_bytes(),
                );
                dev.cmd_dispatch(
                    cmd,
                    w.div_ceil(8),
                    h.div_ceil(8),
                    scene.updates.len() as u32,
                );
                let written = barrier
                    .old_layout(general)
                    .new_layout(sampled)
                    .src_access_mask(write)
                    .dst_access_mask(read);
                dev.cmd_pipeline_barrier(
                    cmd,
                    compute,
                    fragment,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[written],
                );
            } else if !self.initialized {
                let empty = barrier
                    .old_layout(undefined)
                    .new_layout(sampled)
                    .dst_access_mask(read);
                dev.cmd_pipeline_barrier(
                    cmd,
                    top,
                    fragment,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[empty],
                );
            }
        }
        // Coherent/explicitly flushed writes complete before vkQueueSubmit.
        Ok(())
    }

    pub fn submitted(&mut self) {
        self.initialized = true;
    }

    /// Records a copy of page 0's top-left `extent` texels into `buffer`
    /// after `record_compute`, returning the atlas to its sampled layout.
    #[cfg(test)]
    pub fn record_readback(&self, cmd: vk::CommandBuffer, buffer: vk::Buffer, extent: [u32; 2]) {
        let dev = &self.ctx.device;
        let barrier = vk::ImageMemoryBarrier::default()
            .image(self.image)
            .subresource_range(color_range().layer_count(PAGES))
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
        let sampled = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let source = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
        let region = vk::BufferImageCopy::default()
            .image_subresource(
                vk::ImageSubresourceLayers::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .layer_count(1),
            )
            .image_extent(vk::Extent3D {
                width: extent[0],
                height: extent[1],
                depth: 1,
            });
        unsafe {
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier
                    .old_layout(sampled)
                    .new_layout(source)
                    .src_access_mask(vk::AccessFlags::SHADER_READ)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_READ)],
            );
            dev.cmd_copy_image_to_buffer(cmd, self.image, source, buffer, &[region]);
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier
                    .old_layout(source)
                    .new_layout(sampled)
                    .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                    .dst_access_mask(vk::AccessFlags::SHADER_READ)],
            );
        }
    }

    pub fn draw(
        &self,
        cmd: vk::CommandBuffer,
        slot: usize,
        target: vk::Extent2D,
        viewport: TerminalViewport,
        quads: usize,
    ) {
        let [x, y] = viewport.origin;
        let [w, h] = viewport.extent;
        let clip = vk::Extent2D {
            width: w.min(target.width.saturating_sub(x)),
            height: h.min(target.height.saturating_sub(y)),
        };
        if quads == 0 || clip.width == 0 || clip.height == 0 {
            return;
        }
        let dev = &self.ctx.device;
        let scissor = vk::Rect2D::default()
            .offset(vk::Offset2D {
                x: x as i32,
                y: y as i32,
            })
            .extent(clip);
        let view = vk::Viewport::default()
            .width(target.width as f32)
            .height(target.height as f32)
            .max_depth(1.0);
        let params =
            bytes([target.width as f32, target.height as f32, FIELD_RANGE].map(f32::to_bits));
        unsafe {
            dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.paint);
            dev.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::GRAPHICS,
                self.render_layout,
                0,
                &[self.frames[slot].set],
                &[],
            );
            dev.cmd_set_viewport(cmd, 0, &[view]);
            dev.cmd_set_scissor(cmd, 0, &[scissor]);
            dev.cmd_push_constants(
                cmd,
                self.render_layout,
                RENDER_CONSTANT_STAGES,
                0,
                params.as_flattened(),
            );
            dev.cmd_draw(cmd, 6, quads as u32, 0, 0);
        }
    }
}

impl Drop for Atlas {
    fn drop(&mut self) {
        let dev = &self.ctx.device;
        // The renderer retires the submission fences before dropping the atlas.
        unsafe {
            dev.destroy_pipeline(self.paint, None);
            dev.destroy_pipeline(self.compute, None);
            dev.destroy_pipeline_layout(self.render_layout, None);
            dev.destroy_pipeline_layout(self.compute_layout, None);
            dev.destroy_descriptor_pool(self.pool, None);
            dev.destroy_descriptor_set_layout(self.set_layout, None);
            dev.destroy_sampler(self.sampler, None);
            dev.destroy_image_view(self.view, None);
            dev.destroy_image(self.image, None);
        }
        if let Some(allocation) = self.allocation.take() {
            self.ctx.free(allocation);
        }
    }
}

fn bytes<const N: usize>(words: [u32; N]) -> [[u8; 4]; N] {
    words.map(u32::to_ne_bytes)
}
