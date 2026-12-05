//! Analytical check of the production distance-field compute shader.
//!
//! A rectangle with a reverse-wound square hole and a zero-length edge goes
//! through the same `msdf.comp`, upload and atlas image as terminal glyphs;
//! ten texels are compared with exact signed distances.
use std::sync::Arc;

use ash::vk;
use gpu_allocator::{
    MemoryLocation,
    vulkan::{AllocationCreateDesc, AllocationScheme},
};

use super::{
    FIELD_RANGE,
    gpu::Atlas,
    scene::{Scene, Update},
    text::Segment,
};
use crate::graphics::context::Context;

const EXTENT: [u32; 2] = [32, 32];
const EDGES: [[f32; 4]; 9] = [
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

pub(crate) fn check(ctx: &Arc<Context>) {
    let mut atlas = Atlas::new(ctx.clone()).unwrap();
    let scene = Scene {
        edges: EDGES
            .iter()
            .map(|&points| Segment {
                points,
                tangents: [0.0; 4],
                channels: 7,
            })
            .collect(),
        updates: vec![Update {
            tile: [0, 0],
            page: 0,
            extent: EXTENT,
            first: 0,
            len: EDGES.len() as u32,
        }],
        ..Scene::default()
    };
    let dev = &ctx.device;
    let size = u64::from(EXTENT[0] * EXTENT[1] * 4);
    let mismatches = unsafe {
        let buffer = dev
            .create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size)
                    .usage(vk::BufferUsageFlags::TRANSFER_DST),
                None,
            )
            .unwrap();
        let memory = ctx
            .allocate(&AllocationCreateDesc {
                name: "distance-field readback",
                requirements: dev.get_buffer_memory_requirements(buffer),
                location: MemoryLocation::GpuToCpu,
                linear: true,
                allocation_scheme: AllocationScheme::GpuAllocatorManaged,
            })
            .unwrap();
        dev.bind_buffer_memory(buffer, memory.memory(), memory.offset())
            .unwrap();
        let pool = dev
            .create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(ctx.families[0]),
                None,
            )
            .unwrap();
        let cmd = dev
            .allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .command_buffer_count(1),
            )
            .unwrap()[0];
        dev.begin_command_buffer(
            cmd,
            &vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
        )
        .unwrap();
        atlas.record_compute(cmd, 0, &scene, true).unwrap();
        atlas.record_readback(cmd, buffer, EXTENT);
        dev.end_command_buffer(cmd).unwrap();
        let done = dev
            .create_fence(&vk::FenceCreateInfo::default(), None)
            .unwrap();
        let cmds = [cmd];
        dev.queue_submit(
            ctx.graphics,
            &[vk::SubmitInfo::default().command_buffers(&cmds)],
            done,
        )
        .unwrap();
        dev.wait_for_fences(&[done], true, 5_000_000_000).unwrap();
        atlas.submitted();
        let pixels = memory.mapped_slice().unwrap();
        let mismatches: Vec<String> = [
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
        ]
        .into_iter()
        .filter_map(|(x, y, distance)| {
            let expected = ((0.5 + distance / (2.0 * FIELD_RANGE)) * 255.0).round() as u8;
            let offset = ((y * EXTENT[0] + x) * 4) as usize;
            let pixel = &pixels[offset..offset + 4];
            let ok = pixel[..3].iter().all(|v| v.abs_diff(expected) <= 1) && pixel[3] == 255;
            (!ok).then(|| format!("({x}, {y}) got {pixel:?}, expected {expected}"))
        })
        .collect();
        dev.destroy_fence(done, None);
        dev.destroy_command_pool(pool, None);
        dev.destroy_buffer(buffer, None);
        ctx.free(memory);
        mismatches
    };
    drop(atlas);
    // Assert only after every Vulkan object is gone.
    assert!(mismatches.is_empty(), "{mismatches:#?}");
    eprintln!("production msdf.comp matched 10 analytical distances in the terminal atlas");
}
