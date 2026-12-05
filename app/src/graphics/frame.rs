use ash::{Device, vk};
use std::sync::Arc;

use super::{
    context::{Context, Result},
    surface::{Surface, Swapchain, color_range},
};

#[cfg(any(
    target_os = "android",
    all(test, target_os = "linux", feature = "sdf-validation")
))]
use super::gui::{GuiFrame, GuiRenderer, TextureSet};
#[cfg(any(
    target_os = "android",
    all(test, target_os = "linux", feature = "sdf-validation")
))]
use super::terminal::{TerminalRenderer, TerminalView};

#[cfg(any(
    target_os = "android",
    all(test, target_os = "linux", feature = "sdf-validation")
))]
struct Layers<'a> {
    #[cfg(all(test, target_os = "linux", feature = "sdf-validation"))]
    title: Option<&'a super::sdf::GlyphField>,
    terminal: Option<(&'a mut TerminalRenderer, usize)>,
    gui: Option<(&'a mut GuiRenderer, &'a GuiFrame, vk::Fence)>,
}

#[derive(Clone, Copy)]
struct Acquired {
    index: u32,
    suboptimal: bool,
}

struct Frame {
    ctx: Arc<Context>,
    pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    acquire_fence: vk::Fence,
    acquired: Option<Acquired>,
    fence: vk::Fence,
    submit_pending: bool,
    present_fence: vk::Fence,
    present_pending: bool,
}

impl Frame {
    fn new(ctx: Arc<Context>) -> Result<Self> {
        let pool = unsafe {
            ctx.device.create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(ctx.families[0]),
                None,
            )?
        };
        let mut frame = Self {
            ctx,
            pool,
            cmd: vk::CommandBuffer::null(),
            acquire_fence: vk::Fence::null(),
            acquired: None,
            fence: vk::Fence::null(),
            submit_pending: false,
            present_fence: vk::Fence::null(),
            present_pending: false,
        };
        let dev = &frame.ctx.device;
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        frame.cmd = unsafe { dev.allocate_command_buffers(&info)? }[0];
        frame.acquire_fence = unsafe { dev.create_fence(&vk::FenceCreateInfo::default(), None)? };
        frame.fence = unsafe {
            dev.create_fence(
                &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                None,
            )?
        };
        frame.present_fence = unsafe { dev.create_fence(&vk::FenceCreateInfo::default(), None)? };
        Ok(frame)
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        unsafe {
            self.ctx.device.destroy_fence(self.present_fence, None);
            self.ctx.device.destroy_fence(self.fence, None);
            self.ctx.device.destroy_fence(self.acquire_fence, None);
            self.ctx.device.destroy_command_pool(self.pool, None);
        }
    }
}

pub enum Outcome {
    Presented,
    Busy,
    Reconfigure,
    ZeroExtent,
}

// Fields are destroyed in declaration order after the queues have drained.
pub struct Renderer {
    chain: Option<Swapchain>,
    frames: [Frame; 2],
    #[cfg(all(test, target_os = "linux", feature = "sdf-validation"))]
    glyph: Option<super::sdf::GlyphField>,
    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
    gui: Option<GuiRenderer>,
    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
    terminal: Option<TerminalRenderer>,
    pub ctx: Arc<Context>,
    surface: Surface,
    frame: usize,
    poisoned: bool,
    /// Presents enqueued since the swapchain was last retired.
    presents_enqueued: bool,
}

impl Renderer {
    pub fn new(
        surface: Surface,
        window: vk::Extent2D,
        reusable: Option<Arc<Context>>,
    ) -> Result<Self> {
        let ctx = if let Some(ctx) = reusable {
            if ctx.supports_surface(&surface)? {
                ctx
            } else {
                drop(ctx);
                Context::new(&surface)?
            }
        } else {
            Context::new(&surface)?
        };
        let frames = [Frame::new(ctx.clone())?, Frame::new(ctx.clone())?];
        let chain = Swapchain::new(ctx.clone(), &surface, window)?;
        let renderer = Self {
            chain,
            frames,
            #[cfg(all(test, target_os = "linux", feature = "sdf-validation"))]
            glyph: None,
            #[cfg(any(
                target_os = "android",
                all(test, target_os = "linux", feature = "sdf-validation")
            ))]
            gui: None,
            #[cfg(any(
                target_os = "android",
                all(test, target_os = "linux", feature = "sdf-validation")
            ))]
            terminal: None,
            ctx,
            surface,
            frame: 0,
            poisoned: false,
            presents_enqueued: false,
        };
        Ok(renderer)
    }

    #[cfg(all(test, target_os = "linux", feature = "sdf-validation"))]
    pub(super) fn set_glyph(&mut self, mut glyph: super::sdf::GlyphField) -> Result<()> {
        if self.glyph.is_some() {
            self.drain()?;
        }
        if let Some(chain) = &self.chain {
            glyph.set_format(chain.format)?;
        }
        self.glyph = Some(glyph);
        Ok(())
    }

    /// Run off the native event loop with exclusive ownership of both queues.
    pub fn resize(&mut self, window: vk::Extent2D) -> Result<()> {
        if self.poisoned {
            return Err("a failed frame requires renderer replacement".into());
        }
        self.release_swapchain()?;
        let chain = Swapchain::new(self.ctx.clone(), &self.surface, window)?;
        #[cfg(all(test, target_os = "linux", feature = "sdf-validation"))]
        if let (Some(glyph), Some(chain)) = (&mut self.glyph, &chain) {
            glyph.set_format(chain.format)?;
        }
        #[cfg(any(
            target_os = "android",
            all(test, target_os = "linux", feature = "sdf-validation")
        ))]
        if let (Some(terminal), Some(chain)) = (&mut self.terminal, &chain) {
            terminal.set_format(chain.format)?;
        }
        self.chain = chain;
        Ok(())
    }

    /// Retire the window resources before making the device available to a new surface.
    pub fn detach(mut self) -> Result<Arc<Context>> {
        self.release_swapchain()?;
        Ok(self.ctx.clone())
    }

    fn release_swapchain(&mut self) -> std::result::Result<(), vk::Result> {
        if self.chain.is_some() {
            self.drain()?;
            if self.presents_enqueued {
                // Without swapchain_maintenance1 no fence reports that a
                // presentation consumed its wait semaphore; waiting for the
                // present queue at retirement (never per frame) is the
                // remaining portable guarantee before destroying them. With
                // present fences the wait is redundant but cheap, and it also
                // covers validation layers (1.3.275) that intermittently kept
                // a fenced present's semaphore marked in use.
                unsafe { self.ctx.device.queue_wait_idle(self.ctx.present)? };
                self.presents_enqueued = false;
            }
            self.chain = None;
        }
        Ok(())
    }

    fn drain(&mut self) -> std::result::Result<(), vk::Result> {
        let dev = &self.ctx.device;
        for frame in &mut self.frames {
            for (pending, fence) in [
                (frame.acquired.is_some(), frame.acquire_fence),
                (frame.submit_pending, frame.fence),
                (frame.present_pending, frame.present_fence),
            ] {
                if pending {
                    unsafe { dev.wait_for_fences(&[fence], true, u64::MAX)? };
                }
            }
            frame.acquired = None;
            frame.submit_pending = false;
            frame.present_pending = false;
        }
        Ok(())
    }

    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
    pub fn gui_ready(&self, textures: &TextureSet) -> bool {
        let Some(chain) = &self.chain else {
            return true;
        };
        self.gui
            .as_ref()
            .is_some_and(|gui| gui.format == chain.format && gui.has_textures(textures))
    }

    /// Takes exclusive ownership of the graphics queue off the looper.
    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
    pub fn upload_gui(&mut self, textures: &TextureSet) -> Result<()> {
        let Some(chain) = &self.chain else {
            return Ok(());
        };
        // The texture and pipeline are used by graphics, independent of presentation.
        for frame in &self.frames {
            if frame.submit_pending {
                unsafe {
                    self.ctx
                        .device
                        .wait_for_fences(&[frame.fence], true, u64::MAX)?
                };
            }
        }
        if self
            .gui
            .as_ref()
            .is_none_or(|gui| gui.format != chain.format)
        {
            self.gui = Some(GuiRenderer::new(&self.ctx, chain.format)?);
        }
        self.gui
            .as_mut()
            .unwrap()
            .upload(&self.ctx, self.frames[0].pool, textures)
    }

    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
    pub fn terminal_ready(&self, view: &TerminalView) -> bool {
        self.chain.is_none()
            || self
                .terminal
                .as_ref()
                .is_some_and(|terminal| terminal.ready(view))
    }

    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
    pub fn prepare_terminal(&mut self, view: TerminalView) -> Result<()> {
        let Some(chain) = &self.chain else {
            return Ok(());
        };
        if self.terminal.is_none() {
            self.terminal = Some(TerminalRenderer::new(self.ctx.clone())?);
        }
        let terminal = self.terminal.as_mut().unwrap();
        terminal.set_format(chain.format)?;
        terminal.prepare(view);
        Ok(())
    }

    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
    pub fn terminal_needs_redraw(&self) -> bool {
        self.terminal
            .as_ref()
            .is_some_and(TerminalRenderer::needs_redraw)
    }

    #[cfg(test)]
    pub fn draw(&mut self, colors: crate::theme::Surfaces) -> Result<Outcome> {
        self.draw_inner(
            colors,
            #[cfg(any(
                target_os = "android",
                all(target_os = "linux", feature = "sdf-validation")
            ))]
            (None, false),
        )
    }

    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
    pub fn draw_gui(
        &mut self,
        colors: crate::theme::Surfaces,
        gui: &GuiFrame,
        terminal: bool,
    ) -> Result<Outcome> {
        self.draw_inner(colors, (Some(gui), terminal))
    }

    fn draw_inner(
        &mut self,
        colors: crate::theme::Surfaces,
        #[cfg(any(
            target_os = "android",
            all(test, target_os = "linux", feature = "sdf-validation")
        ))]
        (gui_frame, draw_terminal): (Option<&GuiFrame>, bool),
    ) -> Result<Outcome> {
        if self.poisoned {
            return Err("a failed frame requires renderer replacement".into());
        }
        let Some(chain) = &self.chain else {
            return Ok(Outcome::ZeroExtent);
        };
        let slot = self.frame;
        let next_slot = (slot + 1) % self.frames.len();
        let frame = &mut self.frames[slot];
        let dev = &self.ctx.device;
        if (frame.submit_pending && !unsafe { dev.get_fence_status(frame.fence)? })
            || (frame.present_pending && !unsafe { dev.get_fence_status(frame.present_fence)? })
        {
            return Ok(Outcome::Busy);
        }
        frame.submit_pending = false;
        frame.present_pending = false;
        #[cfg(any(
            target_os = "android",
            all(test, target_os = "linux", feature = "sdf-validation")
        ))]
        let overlay = if let Some(data) = gui_frame {
            let gui = self.gui.as_mut().ok_or("egui renderer is unavailable")?;
            if !gui.ready(data, dev)? {
                return Ok(Outcome::Busy);
            }
            Some((gui, data, frame.fence))
        } else {
            None
        };
        let Acquired { index, suboptimal } = if let Some(acquired) = frame.acquired {
            acquired
        } else {
            // An acquisition fence owns the WSI operation even if recording
            // fails before anything reaches the graphics queue.
            unsafe { dev.reset_fences(&[frame.acquire_fence])? };
            let (index, suboptimal) = match unsafe {
                chain.api.acquire_next_image(
                    chain.handle,
                    0,
                    vk::Semaphore::null(),
                    frame.acquire_fence,
                )
            } {
                Ok(result) => result,
                Err(vk::Result::NOT_READY | vk::Result::TIMEOUT) => return Ok(Outcome::Busy),
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => return Ok(Outcome::Reconfigure),
                Err(err) => return Err(err.into()),
            };
            let acquired = Acquired { index, suboptimal };
            frame.acquired = Some(acquired);
            acquired
        };
        if !unsafe { dev.get_fence_status(frame.acquire_fence)? } {
            return Ok(Outcome::Busy);
        }
        self.poisoned = true;
        let i = index as usize;
        unsafe {
            dev.reset_command_pool(frame.pool, vk::CommandPoolResetFlags::empty())?;
            dev.begin_command_buffer(
                frame.cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            record(
                dev,
                frame.cmd,
                chain,
                i,
                colors,
                #[cfg(any(
                    target_os = "android",
                    all(test, target_os = "linux", feature = "sdf-validation")
                ))]
                Layers {
                    #[cfg(all(test, target_os = "linux", feature = "sdf-validation"))]
                    title: (!draw_terminal).then_some(self.glyph.as_ref()).flatten(),
                    terminal: self
                        .terminal
                        .as_mut()
                        .filter(|_| draw_terminal)
                        .map(|terminal| (terminal, slot)),
                    gui: overlay,
                },
            )?;
            dev.end_command_buffer(frame.cmd)?;
            // Delay reset until acquire and recording have succeeded. A failed
            // submit poisons this renderer and its caller retires it.
            dev.reset_fences(&[frame.fence])?;
            let cmds = [frame.cmd];
            let signal = [chain.present_ready[i]];
            let submit = vk::SubmitInfo::default()
                .command_buffers(&cmds)
                .signal_semaphores(&signal);
            dev.queue_submit(self.ctx.graphics, &[submit], frame.fence)?;
            frame.submit_pending = true;
            #[cfg(all(test, target_os = "linux", feature = "sdf-validation"))]
            if let Some(glyph) = &mut self.glyph
                && !draw_terminal
            {
                glyph.submitted();
            }
            #[cfg(any(
                target_os = "android",
                all(test, target_os = "linux", feature = "sdf-validation")
            ))]
            if draw_terminal && let Some(terminal) = &mut self.terminal {
                terminal.submitted();
            }
            self.frame = next_slot;
            let fences = [frame.present_fence];
            let mut release = vk::SwapchainPresentFenceInfoEXT::default().fences(&fences);
            let chains = [chain.handle];
            let indices = [index];
            let mut present = vk::PresentInfoKHR::default()
                .wait_semaphores(&signal)
                .swapchains(&chains)
                .image_indices(&indices);
            if self.ctx.present_fences {
                dev.reset_fences(&fences)?;
                present = present.push_next(&mut release);
            }
            let result = chain.api.queue_present(self.ctx.present, &present);
            // WSI still enqueues these rejected presentation requests and their waits.
            let enqueued = matches!(
                result,
                Ok(_) | Err(vk::Result::ERROR_OUT_OF_DATE_KHR | vk::Result::ERROR_SURFACE_LOST_KHR)
            );
            frame.present_pending = enqueued && self.ctx.present_fences;
            if enqueued {
                self.presents_enqueued = true;
                frame.acquired = None;
                self.poisoned = false;
            }
            let suboptimal = match result {
                Ok(true) => true,
                Ok(false) => suboptimal,
                Err(_) => false,
            };
            if result.is_ok() && suboptimal && chain.suboptimal_is_transform_only(&self.surface)? {
                return Ok(Outcome::Presented);
            }
            match result {
                Ok(_) if !suboptimal => Ok(Outcome::Presented),
                Ok(_) | Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Ok(Outcome::Reconfigure),
                Err(err) => Err(err.into()),
            }
        }
    }
}

fn record(
    dev: &Device,
    cmd: vk::CommandBuffer,
    chain: &Swapchain,
    index: usize,
    colors: crate::theme::Surfaces,
    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
    mut layers: Layers<'_>,
) -> Result<()> {
    let barrier = vk::ImageMemoryBarrier::default()
        .image(chain.images[index])
        .subresource_range(color_range())
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
    let output = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
    unsafe {
        // The whole image is redrawn. Acquisition still orders this layout transition.
        let begin = barrier
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE);
        dev.cmd_pipeline_barrier(
            cmd,
            output,
            output,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[begin],
        );
        let [r, g, b] = attachment_rgb(chain.format, colors.canvas);
        let clear = vk::ClearValue {
            color: vk::ClearColorValue {
                float32: [r, g, b, 1.0],
            },
        };
        let attachments = [vk::RenderingAttachmentInfo::default()
            .image_view(chain.views[index])
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(vk::AttachmentLoadOp::CLEAR)
            .store_op(vk::AttachmentStoreOp::STORE)
            .clear_value(clear)];
        let info = vk::RenderingInfo::default()
            .render_area(vk::Rect2D::default().extent(chain.size))
            .layer_count(1)
            .color_attachments(&attachments);
        #[cfg(all(test, target_os = "linux", feature = "sdf-validation"))]
        if let Some(glyph) = layers.title {
            glyph.generate(cmd);
        }
        #[cfg(any(
            target_os = "android",
            all(test, target_os = "linux", feature = "sdf-validation")
        ))]
        if let Some((terminal, slot)) = &mut layers.terminal {
            terminal.record_compute(cmd, *slot)?;
        }
        dev.cmd_begin_rendering(cmd, &info);
        #[cfg(all(test, target_os = "linux", feature = "sdf-validation"))]
        if let Some(glyph) = layers.title {
            glyph.draw(
                cmd,
                chain.size,
                attachment_rgb(chain.format, colors.foreground),
            );
        }
        #[cfg(any(
            target_os = "android",
            all(test, target_os = "linux", feature = "sdf-validation")
        ))]
        if let Some((terminal, slot)) = layers.terminal {
            terminal.record_draw(cmd, slot, chain.size);
        }
        #[cfg(any(
            target_os = "android",
            all(test, target_os = "linux", feature = "sdf-validation")
        ))]
        if let Some((gui, data, fence)) = layers.gui {
            gui.record(cmd, chain.size, fence, data)?;
        }
        dev.cmd_end_rendering(cmd);
        let end = barrier
            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
            .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE);
        dev.cmd_pipeline_barrier(
            cmd,
            output,
            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[end],
        );
    }
    Ok(())
}

pub(super) fn is_srgb(format: vk::Format) -> bool {
    matches!(
        format,
        vk::Format::R8G8B8A8_SRGB | vk::Format::B8G8R8A8_SRGB
    )
}

pub(super) fn attachment_rgb(format: vk::Format, rgb: [u8; 3]) -> [f32; 3] {
    // sRGB attachments encode linear input. UNORM attachments take display values.
    let linearize = is_srgb(format);
    rgb.map(|channel| {
        let c = f32::from(channel) / 255.0;
        if !linearize {
            c
        } else if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    })
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // Also covers failed submit/present paths. The Android caller retires
        // the entire renderer on its maintenance worker. Device loss is terminal.
        let _ = self.release_swapchain();
    }
}
