use ash::{Device, vk};
use std::sync::Arc;

use super::{
    context::{Context, Result},
    surface::{Surface, Swapchain, color_range},
};

struct Frame {
    ctx: Arc<Context>,
    pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    acquired: vk::Semaphore,
    fence: vk::Fence,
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
            acquired: vk::Semaphore::null(),
            fence: vk::Fence::null(),
            present_fence: vk::Fence::null(),
            present_pending: false,
        };
        let dev = &frame.ctx.device;
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        frame.cmd = unsafe { dev.allocate_command_buffers(&info)? }[0];
        frame.acquired =
            unsafe { dev.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)? };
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
            self.ctx.device.destroy_semaphore(self.acquired, None);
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
    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
    glyph: Option<super::sdf::GlyphField>,
    pub ctx: Arc<Context>,
    surface: Surface,
    frame: usize,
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
            #[cfg(any(
                target_os = "android",
                all(test, target_os = "linux", feature = "sdf-validation")
            ))]
            glyph: None,
            ctx,
            surface,
            frame: 0,
        };
        #[cfg(target_os = "android")]
        let renderer = {
            let mut renderer = renderer;
            let title = super::preview::title(renderer.ctx.clone())?;
            renderer.set_glyph(title)?;
            renderer
        };
        Ok(renderer)
    }

    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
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
        self.release_swapchain()?;
        let chain = Swapchain::new(self.ctx.clone(), &self.surface, window)?;
        #[cfg(any(
            target_os = "android",
            all(test, target_os = "linux", feature = "sdf-validation")
        ))]
        if let (Some(glyph), Some(chain)) = (&mut self.glyph, &chain) {
            glyph.set_format(chain.format)?;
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
            self.chain = None;
        }
        Ok(())
    }

    fn drain(&mut self) -> std::result::Result<(), vk::Result> {
        let dev = &self.ctx.device;
        unsafe { dev.device_wait_idle()? };
        for frame in &mut self.frames {
            if frame.present_pending {
                unsafe { dev.wait_for_fences(&[frame.present_fence], true, u64::MAX)? };
                frame.present_pending = false;
            }
        }
        Ok(())
    }

    pub fn draw(&mut self, background: [u8; 3]) -> std::result::Result<Outcome, vk::Result> {
        let Some(chain) = &self.chain else {
            return Ok(Outcome::ZeroExtent);
        };
        let slot = self.frame;
        let next_slot = (slot + 1) % self.frames.len();
        let frame = &mut self.frames[slot];
        let dev = &self.ctx.device;
        if !unsafe { dev.get_fence_status(frame.fence)? }
            || (frame.present_pending && !unsafe { dev.get_fence_status(frame.present_fence)? })
        {
            return Ok(Outcome::Busy);
        }
        let (index, suboptimal) = match unsafe {
            chain
                .api
                .acquire_next_image(chain.handle, 0, frame.acquired, vk::Fence::null())
        } {
            Ok(result) => result,
            Err(vk::Result::NOT_READY | vk::Result::TIMEOUT) => return Ok(Outcome::Busy),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => return Ok(Outcome::Reconfigure),
            Err(err) => return Err(err),
        };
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
                background,
                #[cfg(any(
                    target_os = "android",
                    all(test, target_os = "linux", feature = "sdf-validation")
                ))]
                self.glyph.as_ref(),
            );
            dev.end_command_buffer(frame.cmd)?;
            // Delay reset until acquire and recording have succeeded. A failed
            // submit poisons this renderer and its caller retires it.
            dev.reset_fences(&[frame.fence])?;
            let acquire = [frame.acquired];
            let stages = [vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT];
            let cmds = [frame.cmd];
            let signal = [chain.present_ready[i]];
            let submit = vk::SubmitInfo::default()
                .wait_semaphores(&acquire)
                .wait_dst_stage_mask(&stages)
                .command_buffers(&cmds)
                .signal_semaphores(&signal);
            dev.queue_submit(self.ctx.graphics, &[submit], frame.fence)?;
            #[cfg(any(
                target_os = "android",
                all(test, target_os = "linux", feature = "sdf-validation")
            ))]
            if let Some(glyph) = &mut self.glyph {
                glyph.submitted();
            }
            self.frame = next_slot;
            let fences = [frame.present_fence];
            dev.reset_fences(&fences)?;
            frame.present_pending = false;
            let mut release = vk::SwapchainPresentFenceInfoEXT::default().fences(&fences);
            let chains = [chain.handle];
            let indices = [index];
            let present = vk::PresentInfoKHR::default()
                .wait_semaphores(&signal)
                .swapchains(&chains)
                .image_indices(&indices)
                .push_next(&mut release);
            let result = chain.api.queue_present(self.ctx.present, &present);
            // WSI still enqueues these rejected presentation requests and their waits.
            frame.present_pending = matches!(
                result,
                Ok(_) | Err(vk::Result::ERROR_OUT_OF_DATE_KHR | vk::Result::ERROR_SURFACE_LOST_KHR)
            );
            match result {
                Ok(false) if !suboptimal => Ok(Outcome::Presented),
                Ok(_) | Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Ok(Outcome::Reconfigure),
                Err(err) => Err(err),
            }
        }
    }
}

fn record(
    dev: &Device,
    cmd: vk::CommandBuffer,
    chain: &Swapchain,
    index: usize,
    background: [u8; 3],
    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
    glyph: Option<&super::sdf::GlyphField>,
) {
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
        let [r, g, b] = attachment_rgb(chain.format, background);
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
        #[cfg(any(
            target_os = "android",
            all(test, target_os = "linux", feature = "sdf-validation")
        ))]
        if let Some(glyph) = glyph {
            glyph.generate(cmd);
        }
        dev.cmd_begin_rendering(cmd, &info);
        #[cfg(any(
            target_os = "android",
            all(test, target_os = "linux", feature = "sdf-validation")
        ))]
        if let Some(glyph) = glyph {
            let foreground = if background == crate::theme::LIGHT_SURFACE {
                crate::theme::DARK_SURFACE
            } else {
                crate::theme::LIGHT_SURFACE
            };
            glyph.draw(cmd, chain.size, attachment_rgb(chain.format, foreground));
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
}

fn attachment_rgb(format: vk::Format, rgb: [u8; 3]) -> [f32; 3] {
    // sRGB attachments encode linear input. UNORM attachments take display values.
    let linearize = matches!(
        format,
        vk::Format::R8G8B8A8_SRGB | vk::Format::B8G8R8A8_SRGB
    );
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
