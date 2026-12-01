//! Analytical comparison for the same allocator-backed field used by Android.
use std::sync::Arc;

use ash::vk;
use gpu_allocator::{
    MemoryLocation,
    vulkan::{Allocation, AllocationCreateDesc, AllocationScheme},
};

use super::{context::Context, sdf::GlyphField};

pub(super) const EXTENT: vk::Extent2D = vk::Extent2D {
    width: 32,
    height: 32,
};
pub(super) const EDGES: [[f32; 4]; 9] = [
    [4.0, 4.0, 28.0, 4.0],
    [28.0, 4.0, 28.0, 28.0],
    [28.0, 28.0, 4.0, 28.0],
    [4.0, 28.0, 4.0, 4.0],
    [12.0, 12.0, 12.0, 20.0],
    [12.0, 20.0, 20.0, 20.0],
    [20.0, 20.0, 20.0, 12.0],
    [20.0, 12.0, 12.0, 12.0],
    [8.0, 8.0, 8.0, 8.0],
];

struct Readback<'a> {
    ctx: &'a Context,
    buffer: vk::Buffer,
    memory: Option<Allocation>,
    pool: vk::CommandPool,
    done: vk::Fence,
    pending: bool,
}

impl Readback<'_> {
    fn copy(&mut self, glyph: &GlyphField) {
        let dev = &self.ctx.device;
        let size = u64::from(EXTENT.width * EXTENT.height * 4);
        let info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(vk::BufferUsageFlags::TRANSFER_DST);
        unsafe {
            self.buffer = dev.create_buffer(&info, None).unwrap();
            let memory = self.memory.insert(
                self.ctx
                    .allocate(&AllocationCreateDesc {
                        name: "glyph readback",
                        requirements: dev.get_buffer_memory_requirements(self.buffer),
                        location: MemoryLocation::GpuToCpu,
                        linear: true,
                        allocation_scheme: AllocationScheme::GpuAllocatorManaged,
                    })
                    .unwrap(),
            );
            dev.bind_buffer_memory(self.buffer, memory.memory(), memory.offset())
                .unwrap();
            self.pool = dev
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default().queue_family_index(self.ctx.families[0]),
                    None,
                )
                .unwrap();
            let buffers = vk::CommandBufferAllocateInfo::default()
                .command_pool(self.pool)
                .command_buffer_count(1);
            let command = dev.allocate_command_buffers(&buffers).unwrap()[0];
            let begin = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            dev.begin_command_buffer(command, &begin).unwrap();
            glyph.readback(command, self.buffer);
            dev.end_command_buffer(command).unwrap();
            self.done = dev
                .create_fence(&vk::FenceCreateInfo::default(), None)
                .unwrap();
            let commands = [command];
            let submit = vk::SubmitInfo::default().command_buffers(&commands);
            dev.queue_submit(self.ctx.graphics, &[submit], self.done)
                .unwrap();
            self.pending = true;
            dev.wait_for_fences(&[self.done], true, 5_000_000_000)
                .unwrap();
            self.pending = false;
        }
    }
}

impl Drop for Readback<'_> {
    fn drop(&mut self) {
        let dev = &self.ctx.device;
        unsafe {
            if self.pending {
                let _ = dev.device_wait_idle();
            }
            dev.destroy_fence(self.done, None);
            dev.destroy_command_pool(self.pool, None);
            dev.destroy_buffer(self.buffer, None);
        }
        if let Some(memory) = self.memory.take() {
            self.ctx.free(memory);
        }
    }
}

pub(super) fn check(ctx: &Arc<Context>) {
    let glyph = GlyphField::new(ctx.clone(), EXTENT, &EDGES).unwrap();
    // The contour is an outer rectangle with a reverse-wound hole and a zero-length edge.
    let mut readback = Readback {
        ctx,
        buffer: vk::Buffer::null(),
        memory: None,
        pool: vk::CommandPool::null(),
        done: vk::Fence::null(),
        pending: false,
    };
    readback.copy(&glyph);
    let pixels = readback.memory.as_ref().unwrap().mapped_slice().unwrap();
    for (x, y, distance) in [
        (0, 0, -4.0),
        (3, 3, -0.5 * 2.0_f32.sqrt()),
        (3, 8, -0.5),
        (4, 8, 0.5),
        (8, 8, 4.0),
        (11, 14, 0.5),
        (12, 14, -0.5),
        (15, 15, -3.5),
        (23, 26, 1.5),
        (31, 8, -3.5),
    ] {
        let expected = ((0.5 + distance / 8.0) * 255.0).round() as u8;
        let offset = ((y * EXTENT.width + x) * 4) as usize;
        let pixel = &pixels[offset..offset + 4];
        assert!(
            pixel[..3].iter().all(|v| v.abs_diff(expected) <= 1),
            "({x}, {y}) got {pixel:?}, expected {expected}"
        );
        assert_eq!(pixel[3], 255);
    }
    eprintln!("SDF Vulkan readback matched 10 analytical distances on a 32×32 RGBA8 storage image");
}
