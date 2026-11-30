//! The Linux validation fixture owns one 32×32 field and submits one bounded dispatch.
use std::io::Cursor;

use ash::vk;
use gpu_allocator::{
    MemoryLocation,
    vulkan::{Allocation, AllocationCreateDesc, AllocationScheme},
};

use super::{context::Context, surface::color_range};

const WIDTH: u32 = 32;
const HEIGHT: u32 = 32;
const FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
const RANGE: f32 = 4.0;
const PIXEL_BYTES: u32 = 4;

#[derive(Default)]
struct Buffer {
    handle: vk::Buffer,
    allocation: Option<Allocation>,
}

impl Buffer {
    fn create(
        &mut self,
        ctx: &Context,
        name: &str,
        size: u64,
        usage: vk::BufferUsageFlags,
        location: MemoryLocation,
    ) {
        let info = vk::BufferCreateInfo::default().size(size).usage(usage);
        self.handle = unsafe { ctx.device.create_buffer(&info, None) }.unwrap();
        let requirements = unsafe { ctx.device.get_buffer_memory_requirements(self.handle) };
        let allocation = self
            .allocation
            .insert(allocate(ctx, name, requirements, location, true));
        unsafe {
            ctx.device
                .bind_buffer_memory(self.handle, allocation.memory(), allocation.offset())
                .unwrap();
        }
    }
}

fn allocate(
    ctx: &Context,
    name: &str,
    requirements: vk::MemoryRequirements,
    location: MemoryLocation,
    linear: bool,
) -> Allocation {
    ctx.allocator
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .allocate(&AllocationCreateDesc {
            name,
            requirements,
            location,
            linear,
            allocation_scheme: AllocationScheme::GpuAllocatorManaged,
        })
        .unwrap()
}

#[derive(Default)]
struct Resources {
    edges: Buffer,
    pixels: Buffer,
    image: vk::Image,
    image_allocation: Option<Allocation>,
    view: vk::ImageView,
    descriptor_layout: vk::DescriptorSetLayout,
    descriptor_pool: vk::DescriptorPool,
    layout: vk::PipelineLayout,
    shader: vk::ShaderModule,
    pipeline: vk::Pipeline,
    command_pool: vk::CommandPool,
    done: vk::Fence,
}

struct Probe<'a> {
    ctx: &'a Context,
    resources: Resources,
    submitted: bool,
}

impl Probe<'_> {
    fn prepare_image(&mut self, extent: vk::Extent3D) {
        let ctx = self.ctx;
        let dev = &ctx.device;
        let fields = &mut self.resources;
        let usage = vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC;
        let properties = unsafe {
            ctx.instance
                .instance
                .get_physical_device_image_format_properties(
                    ctx.physical,
                    FORMAT,
                    vk::ImageType::TYPE_2D,
                    vk::ImageTiling::OPTIMAL,
                    usage,
                    vk::ImageCreateFlags::empty(),
                )
        }
        .expect("RGBA8 storage image with transfer-source usage is required for this fixture");
        assert!(properties.max_extent.width >= extent.width);
        assert!(properties.max_extent.height >= extent.height);
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(FORMAT)
            .extent(extent)
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .usage(usage);
        fields.image = unsafe { dev.create_image(&info, None) }.unwrap();
        let requirements = unsafe { dev.get_image_memory_requirements(fields.image) };
        let allocation = fields.image_allocation.insert(allocate(
            ctx,
            "SDF field",
            requirements,
            MemoryLocation::GpuOnly,
            false,
        ));
        unsafe {
            dev.bind_image_memory(fields.image, allocation.memory(), allocation.offset())
                .unwrap();
            let info = vk::ImageViewCreateInfo::default()
                .image(fields.image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(FORMAT)
                .subresource_range(color_range());
            fields.view = dev.create_image_view(&info, None).unwrap();
        }
    }

    fn prepare_pipeline(&mut self, edge_size: u64) -> vk::DescriptorSet {
        let dev = &self.ctx.device;
        let fields = &mut self.resources;
        let compute = vk::ShaderStageFlags::COMPUTE;
        let types = [
            vk::DescriptorType::STORAGE_BUFFER,
            vk::DescriptorType::STORAGE_IMAGE,
        ];
        let bindings = std::array::from_fn::<_, 2, _>(|i| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(i as u32)
                .descriptor_type(types[i])
                .descriptor_count(1)
                .stage_flags(compute)
        });
        let sizes = types.map(|ty| vk::DescriptorPoolSize::default().ty(ty).descriptor_count(1));
        unsafe {
            fields.descriptor_layout = dev
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                    None,
                )
                .unwrap();
            fields.descriptor_pool = dev
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(1)
                        .pool_sizes(&sizes),
                    None,
                )
                .unwrap();
            let layouts = [fields.descriptor_layout];
            let set = dev
                .allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(fields.descriptor_pool)
                        .set_layouts(&layouts),
                )
                .unwrap()[0];
            let edge = [vk::DescriptorBufferInfo::default()
                .buffer(fields.edges.handle)
                .range(edge_size)];
            let image = [vk::DescriptorImageInfo::default()
                .image_view(fields.view)
                .image_layout(vk::ImageLayout::GENERAL)];
            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(0)
                    .descriptor_type(types[0])
                    .buffer_info(&edge),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(1)
                    .descriptor_type(types[1])
                    .image_info(&image),
            ];
            dev.update_descriptor_sets(&writes, &[]);
            let push = [vk::PushConstantRange::default()
                .stage_flags(compute)
                .size(8)];
            fields.layout = dev
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&layouts)
                        .push_constant_ranges(&push),
                    None,
                )
                .unwrap();
            let spv = include_bytes!(concat!(env!("OUT_DIR"), "/sdf.comp.spv"));
            let code = ash::util::read_spv(&mut Cursor::new(spv)).unwrap();
            fields.shader = dev
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)
                .unwrap();
            let stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(compute)
                .module(fields.shader)
                .name(c"main");
            let info = vk::ComputePipelineCreateInfo::default()
                .stage(stage)
                .layout(fields.layout);
            match dev.create_compute_pipelines(vk::PipelineCache::null(), &[info], None) {
                Ok(pipelines) => fields.pipeline = pipelines[0],
                Err((pipelines, error)) => {
                    for pipeline in pipelines {
                        dev.destroy_pipeline(pipeline, None);
                    }
                    panic!("failed to create SDF compute pipeline: {error}");
                }
            }
            set
        }
    }

    fn dispatch(&mut self, set: vk::DescriptorSet, extent: vk::Extent3D, edges: u32) {
        let dev = &self.ctx.device;
        let fields = &mut self.resources;
        unsafe {
            fields.command_pool = dev
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default().queue_family_index(self.ctx.families[0]),
                    None,
                )
                .unwrap();
            let cmd = dev
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(fields.command_pool)
                        .command_buffer_count(1),
                )
                .unwrap()[0];
            dev.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .unwrap();
            let image = vk::ImageMemoryBarrier::default()
                .image(fields.image)
                .subresource_range(color_range())
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[image
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .dst_access_mask(vk::AccessFlags::SHADER_WRITE)],
            );
            dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, fields.pipeline);
            dev.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                fields.layout,
                0,
                &[set],
                &[],
            );
            let mut push = [0; 8];
            push[..4].copy_from_slice(&edges.to_ne_bytes());
            push[4..].copy_from_slice(&RANGE.to_ne_bytes());
            dev.cmd_push_constants(cmd, fields.layout, vk::ShaderStageFlags::COMPUTE, 0, &push);
            dev.cmd_dispatch(cmd, extent.width.div_ceil(8), extent.height.div_ceil(8), 1);
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[image
                    .old_layout(vk::ImageLayout::GENERAL)
                    .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_READ)],
            );
            let copy = vk::BufferImageCopy::default()
                .image_extent(extent)
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                );
            dev.cmd_copy_image_to_buffer(
                cmd,
                fields.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                fields.pixels.handle,
                &[copy],
            );
            let host = vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::HOST_READ);
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &[host],
                &[],
                &[],
            );
            dev.end_command_buffer(cmd).unwrap();
            fields.done = dev
                .create_fence(&vk::FenceCreateInfo::default(), None)
                .unwrap();
            let commands = [cmd];
            let submit = vk::SubmitInfo::default().command_buffers(&commands);
            // Vulkan submission makes the earlier coherent host edge writes visible.
            dev.queue_submit(self.ctx.graphics, &[submit], fields.done)
                .unwrap();
            self.submitted = true;
            dev.wait_for_fences(&[fields.done], true, 5_000_000_000)
                .unwrap();
            self.submitted = false;
        }
    }
}

impl Drop for Probe<'_> {
    fn drop(&mut self) {
        let fields = &mut self.resources;
        let dev = &self.ctx.device;
        unsafe {
            if self.submitted {
                let _ = dev.device_wait_idle();
            }
            dev.destroy_fence(fields.done, None);
            dev.destroy_command_pool(fields.command_pool, None);
            dev.destroy_pipeline(fields.pipeline, None);
            dev.destroy_shader_module(fields.shader, None);
            dev.destroy_pipeline_layout(fields.layout, None);
            dev.destroy_descriptor_pool(fields.descriptor_pool, None);
            dev.destroy_descriptor_set_layout(fields.descriptor_layout, None);
            dev.destroy_image_view(fields.view, None);
            dev.destroy_image(fields.image, None);
            dev.destroy_buffer(fields.edges.handle, None);
            dev.destroy_buffer(fields.pixels.handle, None);
        }
        let mut allocator = self.ctx.allocator.lock().unwrap();
        let allocator = allocator.as_mut().unwrap();
        for allocation in [
            fields.image_allocation.take(),
            fields.edges.allocation.take(),
            fields.pixels.allocation.take(),
        ]
        .into_iter()
        .flatten()
        {
            allocator.free(allocation).unwrap();
        }
    }
}

pub(super) fn check(ctx: &Context) {
    // Clockwise outer boundary, counter-clockwise hole, and a degenerate edge.
    let edges: [[f32; 4]; 9] = [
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
    let input: Vec<_> = edges
        .iter()
        .flatten()
        .flat_map(|value| value.to_ne_bytes())
        .collect();
    let mut probe = Probe {
        ctx,
        resources: Resources::default(),
        submitted: false,
    };
    let extent = vk::Extent3D {
        width: WIDTH,
        height: HEIGHT,
        depth: 1,
    };
    probe.prepare_image(extent);
    let fields = &mut probe.resources;
    fields.edges.create(
        ctx,
        "contour edges",
        input.len() as u64,
        vk::BufferUsageFlags::STORAGE_BUFFER,
        MemoryLocation::CpuToGpu,
    );
    let allocation = fields.edges.allocation.as_mut().unwrap();
    allocation.mapped_slice_mut().unwrap()[..input.len()].copy_from_slice(&input);
    fields.pixels.create(
        ctx,
        "readback",
        u64::from(WIDTH * HEIGHT * PIXEL_BYTES),
        vk::BufferUsageFlags::TRANSFER_DST,
        MemoryLocation::GpuToCpu,
    );
    let set = probe.prepare_pipeline(input.len() as u64);
    probe.dispatch(set, extent, edges.len() as u32);

    let allocation = probe.resources.pixels.allocation.as_ref().unwrap();
    let pixels = allocation.mapped_slice().unwrap();
    // Signed distances at pixel centers, including a diagonal corner and clamping.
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
        let expected = ((0.5 + distance / (2.0 * RANGE)) * 255.0).round() as u8;
        let offset = ((y * WIDTH + x) * PIXEL_BYTES) as usize;
        let pixel = &pixels[offset..offset + PIXEL_BYTES as usize];
        assert!(
            pixel[0..3].iter().all(|v| v.abs_diff(expected) <= 1),
            "({x}, {y}) got {pixel:?}, expected {expected}"
        );
        assert_eq!(pixel[3], 255);
    }
    eprintln!("SDF Vulkan readback matched 10 analytical distances on a 32×32 RGBA8 storage image");
}
