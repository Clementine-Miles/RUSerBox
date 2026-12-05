//! The visible terminal grid is drawn as clipped color and distance-field quads.
use std::sync::Arc;

use ash::vk;
use ruserbox_terminal::{Dimensions, TextRange};

use super::context::{Context, Result};
use crate::{
    services::terminal::{
        Snapshot,
        font::{FontProfile, TerminalFont},
    },
    theme::Palette,
};

mod atlas;
mod gpu;
#[cfg(all(test, target_os = "linux", feature = "sdf-validation"))]
pub(crate) mod oracle;
mod scene;
mod text;

const PAGE: u32 = 1024;
const PAGES: u32 = 4;
const TILE: u32 = 64;
const OUTLINE_PPEM: f32 = 32.0;
const FIELD_RANGE: f32 = 4.0;
const MAX_UPDATES: usize = 12;
const MAX_OUTLINE_EDGES: usize = 1024;
const MAX_EDGES: usize = MAX_UPDATES * MAX_OUTLINE_EDGES;
const MAX_QUADS: usize = 30_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TerminalViewport {
    pub origin: [u32; 2],
    pub extent: [u32; 2],
    pub ppem: u32,
    pub cell: [u32; 2],
    pub font: TerminalFont,
}

impl TerminalViewport {
    pub fn new(
        origin: [u32; 2],
        extent: [u32; 2],
        pixels_per_point: f32,
        profile: FontProfile,
    ) -> Self {
        let points = profile.size.clamp(
            *FontProfile::SIZE_RANGE.start(),
            *FontProfile::SIZE_RANGE.end(),
        );
        let ppem = (f32::from(points) * pixels_per_point.clamp(0.75, 5.0)).round() as u32;
        let ppem = ppem.max(1);
        Self {
            origin,
            extent,
            ppem,
            cell: [(ppem * 3 + 2) / 5, (ppem * 5).div_ceil(4)],
            font: profile.family,
        }
    }

    pub fn dimensions(self) -> Option<Dimensions> {
        // Each viewport is independently bounded, even when the Android window
        // is projected on an unusually large external display.
        let columns = (self.extent[0] / self.cell[0]).min(240) as usize;
        let rows = (self.extent[1] / self.cell[1]).min(60) as usize;
        Dimensions::new(rows, columns)
    }
}

#[derive(Clone)]
pub(crate) struct TerminalView {
    pub grid: Arc<Snapshot>,
    pub viewport: TerminalViewport,
    pub palette: Palette,
    pub selection: Option<TextRange>,
    pub search: Option<TextRange>,
}

impl TerminalView {
    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.grid, &other.grid)
            && self.viewport == other.viewport
            && self.palette == other.palette
            && self.selection == other.selection
            && self.search == other.search
    }
}

pub(super) struct TerminalRenderer {
    gpu: gpu::Atlas,
    scene: scene::Scene,
    cache: scene::Cache,
    view: Option<TerminalView>,
    update_submitted: bool,
}

impl TerminalRenderer {
    pub fn new(ctx: Arc<Context>) -> Result<Self> {
        Ok(Self {
            gpu: gpu::Atlas::new(ctx)?,
            scene: scene::Scene::default(),
            cache: scene::Cache::new()?,
            view: None,
            update_submitted: false,
        })
    }

    /// Shape and prepare CPU buffers on the graphics maintenance worker.
    pub fn prepare(&mut self, view: TerminalView) {
        self.scene = self.cache.layout(&view);
        self.view = Some(view);
        self.update_submitted = false;
    }

    pub fn ready(&self, view: &TerminalView) -> bool {
        self.view
            .as_ref()
            .is_some_and(|current| current.matches(view))
            && !(self.update_submitted && self.scene.remaining)
    }

    pub fn needs_redraw(&self) -> bool {
        self.scene.remaining && self.update_submitted
    }

    pub fn set_format(&mut self, format: vk::Format) -> Result<()> {
        self.gpu.set_format(format)
    }

    /// Called after the frame fence. Modifies only that slot's mapped uploads.
    pub fn record_compute(&mut self, cmd: vk::CommandBuffer, frame: usize) -> Result<()> {
        self.gpu
            .record_compute(cmd, frame, &self.scene, !self.update_submitted)
    }

    pub fn record_draw(&self, cmd: vk::CommandBuffer, frame: usize, extent: vk::Extent2D) {
        let view = self.view.as_ref().expect("terminal frame prepared");
        self.gpu
            .draw(cmd, frame, extent, view.viewport, self.scene.quads.len());
    }

    pub fn submitted(&mut self) {
        self.update_submitted = true;
        self.cache.commit();
        self.gpu.submitted();
    }
}
