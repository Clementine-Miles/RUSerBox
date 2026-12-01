//! Shader and pipeline creation for the bounded glyph field.
use std::io::Cursor;

use ash::vk;

use crate::graphics::context::Result;

pub(super) fn compute(dev: &ash::Device, layout: vk::PipelineLayout) -> Result<vk::Pipeline> {
    let module = Shader::new(
        dev,
        include_bytes!(concat!(env!("OUT_DIR"), "/sdf.comp.spv")),
    )?;
    let info = vk::ComputePipelineCreateInfo::default()
        .stage(module.stage(vk::ShaderStageFlags::COMPUTE))
        .layout(layout);
    one_pipeline(dev, unsafe {
        dev.create_compute_pipelines(vk::PipelineCache::null(), &[info], None)
    })
}

pub(super) fn paint(
    dev: &ash::Device,
    layout: vk::PipelineLayout,
    format: vk::Format,
) -> Result<vk::Pipeline> {
    let vertex = Shader::new(
        dev,
        include_bytes!(concat!(env!("OUT_DIR"), "/sdf_quad.vert.spv")),
    )?;
    let fragment = Shader::new(
        dev,
        include_bytes!(concat!(env!("OUT_DIR"), "/sdf_quad.frag.spv")),
    )?;
    let stages = [
        vertex.stage(vk::ShaderStageFlags::VERTEX),
        fragment.stage(vk::ShaderStageFlags::FRAGMENT),
    ];
    let input = vk::PipelineVertexInputStateCreateInfo::default();
    let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    let raster = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .line_width(1.0);
    let multisampling = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let attachments = [vk::PipelineColorBlendAttachmentState::default()
        .blend_enable(true)
        .src_color_blend_factor(vk::BlendFactor::SRC_ALPHA)
        .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .src_alpha_blend_factor(vk::BlendFactor::ONE)
        .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .color_write_mask(vk::ColorComponentFlags::RGBA)];
    let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&attachments);
    let states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&states);
    let formats = [format];
    let mut rendering =
        vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
    let info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&input)
        .input_assembly_state(&assembly)
        .viewport_state(&viewport)
        .rasterization_state(&raster)
        .multisample_state(&multisampling)
        .color_blend_state(&blend)
        .dynamic_state(&dynamic)
        .layout(layout)
        .push_next(&mut rendering);
    one_pipeline(dev, unsafe {
        dev.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
    })
}

struct Shader<'a>(&'a ash::Device, vk::ShaderModule);

impl<'a> Shader<'a> {
    fn new(device: &'a ash::Device, bytes: &[u8]) -> Result<Self> {
        let code = ash::util::read_spv(&mut Cursor::new(bytes))?;
        let module = unsafe {
            device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)?
        };
        Ok(Self(device, module))
    }

    fn stage(&self, stage: vk::ShaderStageFlags) -> vk::PipelineShaderStageCreateInfo<'static> {
        vk::PipelineShaderStageCreateInfo::default()
            .stage(stage)
            .module(self.1)
            .name(c"main")
    }
}

impl Drop for Shader<'_> {
    fn drop(&mut self) {
        unsafe { self.0.destroy_shader_module(self.1, None) };
    }
}

fn one_pipeline(
    device: &ash::Device,
    result: std::result::Result<Vec<vk::Pipeline>, (Vec<vk::Pipeline>, vk::Result)>,
) -> Result<vk::Pipeline> {
    match result {
        Ok(pipelines) => Ok(pipelines[0]),
        Err((partial, error)) => {
            for pipeline in partial {
                unsafe { device.destroy_pipeline(pipeline, None) };
            }
            Err(error.into())
        }
    }
}
