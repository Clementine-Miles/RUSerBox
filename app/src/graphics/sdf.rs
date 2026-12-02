//! One bounded glyph field shared by the compute and direct rendering passes.
use std::sync::Arc;

use ash::vk;
use gpu_allocator::{
    MemoryLocation,
    vulkan::{Allocation, AllocationCreateDesc, AllocationScheme},
};

use super::{
    context::{Context, Result},
    surface::color_range,
};

use super::pipeline;

const FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
pub(super) const MAX_EDGES: usize = 2048;
const MAX_SIDE: u32 = 128;
const DISTANCE_RANGE: f32 = 4.0;

pub(super) struct GlyphField {
    ctx: Arc<Context>,
    range: vk::Extent2D,
    edges: vk::Buffer,
    edges_memory: Option<Allocation>,
    image: vk::Image,
    image_memory: Option<Allocation>,
    view: vk::ImageView,
    sampler: vk::Sampler,
    descriptor_layout: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
    set: vk::DescriptorSet,
    layout: vk::PipelineLayout,
    compute: vk::Pipeline,
    paint: vk::Pipeline,
    paint_format: vk::Format,
    edge_count: u32,
    initialized: bool,
}

impl GlyphField {
    pub(super) fn new(
        ctx: Arc<Context>,
        range: vk::Extent2D,
        contour: &[[f32; 4]],
    ) -> Result<Self> {
        if range.width == 0
            || range.height == 0
            || range.width > MAX_SIDE
            || range.height > MAX_SIDE
            || contour.is_empty()
            || contour.len() > MAX_EDGES
            || contour
                .iter()
                .flatten()
                .any(|value| !value.is_finite() || value.abs() > 4096.0)
        {
            return Err("glyph contour exceeds the SDF field limits".into());
        }
        let mut glyph = Self {
            ctx,
            range,
            edges: vk::Buffer::null(),
            edges_memory: None,
            image: vk::Image::null(),
            image_memory: None,
            view: vk::ImageView::null(),
            sampler: vk::Sampler::null(),
            descriptor_layout: vk::DescriptorSetLayout::null(),
            pool: vk::DescriptorPool::null(),
            set: vk::DescriptorSet::null(),
            layout: vk::PipelineLayout::null(),
            compute: vk::Pipeline::null(),
            paint: vk::Pipeline::null(),
            paint_format: vk::Format::UNDEFINED,
            edge_count: contour.len() as u32,
            initialized: false,
        };
        let bytes: Vec<u8> = contour
            .iter()
            .flatten()
            .flat_map(|coord| coord.to_ne_bytes())
            .collect();
        glyph.allocate_image()?;
        glyph.allocate_edges(&bytes)?;
        glyph.create_descriptor_set(bytes.len() as u64)?;
        glyph.compute = pipeline::compute(
            &glyph.ctx.device,
            glyph.layout,
            include_bytes!(concat!(env!("OUT_DIR"), "/sdf.comp.spv")),
        )?;
        Ok(glyph)
    }

    fn allocate_image(&mut self) -> Result<()> {
        let instance = &self.ctx.instance.instance;
        let dev = &self.ctx.device;
        let features =
            unsafe { instance.get_physical_device_format_properties(self.ctx.physical, FORMAT) };
        if !features.optimal_tiling_features.contains(
            vk::FormatFeatureFlags::STORAGE_IMAGE
                | vk::FormatFeatureFlags::SAMPLED_IMAGE
                | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR,
        ) {
            return Err(
                "selected Vulkan device lacks sampled RGBA8 storage with linear filtering".into(),
            );
        }
        let usage = vk::ImageUsageFlags::STORAGE
            | vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::TRANSFER_SRC;
        let limits = unsafe {
            instance.get_physical_device_image_format_properties(
                self.ctx.physical,
                FORMAT,
                vk::ImageType::TYPE_2D,
                vk::ImageTiling::OPTIMAL,
                usage,
                vk::ImageCreateFlags::empty(),
            )?
        };
        if self.range.width > limits.max_extent.width
            || self.range.height > limits.max_extent.height
        {
            return Err("glyph field is larger than the selected Vulkan format supports".into());
        }
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(FORMAT)
            .extent(vk::Extent3D {
                width: self.range.width,
                height: self.range.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .usage(usage);
        unsafe {
            self.image = dev.create_image(&info, None)?;
            let allocation =
                self.image_memory
                    .insert(self.ctx.allocate(&AllocationCreateDesc {
                        name: "glyph distance field",
                        requirements: dev.get_image_memory_requirements(self.image),
                        location: MemoryLocation::GpuOnly,
                        linear: false,
                        allocation_scheme: AllocationScheme::DedicatedImage(self.image),
                    })?);
            dev.bind_image_memory(self.image, allocation.memory(), allocation.offset())?;
            self.view = dev.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(self.image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(FORMAT)
                    .subresource_range(color_range()),
                None,
            )?;
            let clamp = vk::SamplerAddressMode::CLAMP_TO_EDGE;
            self.sampler = dev.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .address_mode_u(clamp)
                    .address_mode_v(clamp)
                    .address_mode_w(clamp),
                None,
            )?;
        }
        Ok(())
    }

    fn allocate_edges(&mut self, bytes: &[u8]) -> Result<()> {
        let dev = &self.ctx.device;
        let info = vk::BufferCreateInfo::default()
            .size(bytes.len() as u64)
            .usage(vk::BufferUsageFlags::STORAGE_BUFFER);
        unsafe {
            self.edges = dev.create_buffer(&info, None)?;
            let allocation =
                self.edges_memory
                    .insert(self.ctx.allocate(&AllocationCreateDesc {
                        name: "glyph contour",
                        requirements: dev.get_buffer_memory_requirements(self.edges),
                        linear: true,
                        location: MemoryLocation::CpuToGpu,
                        allocation_scheme: AllocationScheme::DedicatedBuffer(self.edges),
                    })?);
            let mapped = allocation
                .mapped_slice_mut()
                .ok_or("glyph contour allocation is not mapped")?;
            mapped[..bytes.len()].copy_from_slice(bytes);
            dev.bind_buffer_memory(self.edges, allocation.memory(), allocation.offset())?;
        }
        Ok(())
    }

    fn create_descriptor_set(&mut self, edge_bytes: u64) -> Result<()> {
        let dev = &self.ctx.device;
        let stages = [
            vk::ShaderStageFlags::COMPUTE,
            vk::ShaderStageFlags::COMPUTE,
            vk::ShaderStageFlags::FRAGMENT,
        ];
        let types = [
            vk::DescriptorType::STORAGE_BUFFER,
            vk::DescriptorType::STORAGE_IMAGE,
            vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
        ];
        let bindings = std::array::from_fn::<_, 3, _>(|i| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(i as u32)
                .descriptor_type(types[i])
                .descriptor_count(1)
                .stage_flags(stages[i])
        });
        let sizes = types.map(|ty| vk::DescriptorPoolSize::default().ty(ty).descriptor_count(1));
        unsafe {
            self.descriptor_layout = dev.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            self.pool = dev.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .pool_sizes(&sizes),
                None,
            )?;
            let layouts = [self.descriptor_layout];
            self.set = dev.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(self.pool)
                    .set_layouts(&layouts),
            )?[0];
            let edges = [vk::DescriptorBufferInfo::default()
                .buffer(self.edges)
                .range(edge_bytes)];
            let storage = [vk::DescriptorImageInfo::default()
                .image_view(self.view)
                .image_layout(vk::ImageLayout::GENERAL)];
            let sampled = [vk::DescriptorImageInfo::default()
                .sampler(self.sampler)
                .image_view(self.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(self.set)
                    .dst_binding(0)
                    .descriptor_type(types[0])
                    .buffer_info(&edges),
                vk::WriteDescriptorSet::default()
                    .dst_set(self.set)
                    .dst_binding(1)
                    .descriptor_type(types[1])
                    .image_info(&storage),
                vk::WriteDescriptorSet::default()
                    .dst_set(self.set)
                    .dst_binding(2)
                    .descriptor_type(types[2])
                    .image_info(&sampled),
            ];
            dev.update_descriptor_sets(&writes, &[]);
            let push = [
                vk::PushConstantRange::default()
                    .stage_flags(vk::ShaderStageFlags::COMPUTE)
                    .size(8),
                vk::PushConstantRange::default()
                    .stage_flags(vk::ShaderStageFlags::FRAGMENT)
                    .offset(8)
                    .size(12),
            ];
            self.layout = dev.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&layouts)
                    .push_constant_ranges(&push),
                None,
            )?;
        }
        Ok(())
    }

    /// Called only after the renderer has retired its previous swapchain graphics.
    pub(super) fn set_format(&mut self, format: vk::Format) -> Result<()> {
        if self.paint_format == format {
            return Ok(());
        }
        let properties = unsafe {
            self.ctx
                .instance
                .instance
                .get_physical_device_format_properties(self.ctx.physical, format)
        };
        if !properties
            .optimal_tiling_features
            .contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND)
        {
            return Err("swapchain attachment format does not support glyph blending".into());
        }
        let dev = &self.ctx.device;
        let pipeline = pipeline::paint(
            dev,
            self.layout,
            format,
            include_bytes!(concat!(env!("OUT_DIR"), "/sdf_quad.vert.spv")),
            include_bytes!(concat!(env!("OUT_DIR"), "/sdf_quad.frag.spv")),
        )?;
        unsafe { dev.destroy_pipeline(self.paint, None) };
        self.paint = pipeline;
        self.paint_format = format;
        Ok(())
    }

    /// The owning frame records this before beginning Dynamic Rendering.
    pub(super) fn generate(&self, cmd: vk::CommandBuffer) {
        if self.initialized {
            return;
        }
        self.dispatch(
            cmd,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::AccessFlags::SHADER_READ,
        );
    }

    fn dispatch(
        &self,
        cmd: vk::CommandBuffer,
        layout: vk::ImageLayout,
        consumer: vk::PipelineStageFlags,
        access: vk::AccessFlags,
    ) {
        let dev = &self.ctx.device;
        let image = vk::ImageMemoryBarrier::default()
            .image(self.image)
            .subresource_range(color_range())
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
        unsafe {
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
            dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.compute);
            dev.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.layout,
                0,
                &[self.set],
                &[],
            );
            let mut push = [0; 8];
            push[..4].copy_from_slice(&self.edge_count.to_ne_bytes());
            push[4..].copy_from_slice(&DISTANCE_RANGE.to_ne_bytes());
            dev.cmd_push_constants(cmd, self.layout, vk::ShaderStageFlags::COMPUTE, 0, &push);
            // Queue submission publishes earlier writes to the coherent outline buffer.
            dev.cmd_dispatch(
                cmd,
                self.range.width.div_ceil(8),
                self.range.height.div_ceil(8),
                1,
            );
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                consumer,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[image
                    .old_layout(vk::ImageLayout::GENERAL)
                    .new_layout(layout)
                    .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                    .dst_access_mask(access)],
            );
        }
    }

    #[cfg(all(test, target_os = "linux", feature = "sdf-validation"))]
    pub(super) fn readback(&self, cmd: vk::CommandBuffer, pixels: vk::Buffer) {
        assert!(!self.initialized);
        self.dispatch(
            cmd,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::PipelineStageFlags::TRANSFER,
            vk::AccessFlags::TRANSFER_READ,
        );
        let region = vk::BufferImageCopy::default()
            .image_extent(vk::Extent3D {
                width: self.range.width,
                height: self.range.height,
                depth: 1,
            })
            .image_subresource(
                vk::ImageSubresourceLayers::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .layer_count(1),
            );
        let host = vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::HOST_READ);
        let dev = &self.ctx.device;
        unsafe {
            dev.cmd_copy_image_to_buffer(
                cmd,
                self.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                pixels,
                &[region],
            );
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &[host],
                &[],
                &[],
            );
        }
    }

    /// Called after successful submission. Subsequent frames use the same queue.
    pub(super) fn submitted(&mut self) {
        self.initialized = true;
    }

    pub(super) fn draw(&self, cmd: vk::CommandBuffer, limit: vk::Extent2D, rgb: [f32; 3]) {
        let dev = &self.ctx.device;
        let viewport = [vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: self.range.width as f32,
            height: self.range.height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        }];
        let scissor = [vk::Rect2D::default().extent(vk::Extent2D {
            width: self.range.width.min(limit.width),
            height: self.range.height.min(limit.height),
        })];
        let mut push = [0; 12];
        for (bytes, value) in push.as_chunks_mut::<4>().0.iter_mut().zip(rgb) {
            bytes.copy_from_slice(&value.to_ne_bytes());
        }
        unsafe {
            dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.paint);
            dev.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::GRAPHICS,
                self.layout,
                0,
                &[self.set],
                &[],
            );
            dev.cmd_set_viewport(cmd, 0, &viewport);
            dev.cmd_set_scissor(cmd, 0, &scissor);
            dev.cmd_push_constants(cmd, self.layout, vk::ShaderStageFlags::FRAGMENT, 8, &push);
            dev.cmd_draw(cmd, 3, 1, 0, 0);
        }
    }
}

impl Drop for GlyphField {
    fn drop(&mut self) {
        let dev = &self.ctx.device;
        unsafe {
            dev.destroy_pipeline(self.paint, None);
            dev.destroy_pipeline(self.compute, None);
            dev.destroy_pipeline_layout(self.layout, None);
            dev.destroy_descriptor_pool(self.pool, None);
            dev.destroy_descriptor_set_layout(self.descriptor_layout, None);
            dev.destroy_sampler(self.sampler, None);
            dev.destroy_image_view(self.view, None);
            dev.destroy_image(self.image, None);
            dev.destroy_buffer(self.edges, None);
        }
        for memory in [self.image_memory.take(), self.edges_memory.take()]
            .into_iter()
            .flatten()
        {
            self.ctx.free(memory);
        }
    }
}
