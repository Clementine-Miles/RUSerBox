use std::collections::{HashMap, HashSet};

use ruserbox_terminal::{Color, CursorShape, Underline};

use super::text::{Fonts, Glyph, Segment};
use super::{
    MAX_QUADS, MAX_UPDATES, OUTLINE_PPEM, PAGE, TerminalView,
    atlas::{Entry, SLOTS, Slots},
};
use crate::{graphics::context::Result, theme::Rgb};

#[derive(Default)]
pub(super) struct Scene {
    pub quads: Vec<Quad>,
    pub edges: Vec<Segment>,
    pub updates: Vec<Update>,
    pub remaining: bool,
}

pub(super) struct Quad {
    pub bounds: [f32; 4],
    pub field: [f32; 4],
    pub color: Rgb,
    pub page: u32,
}

pub(super) struct Update {
    pub tile: [u32; 2],
    pub page: u32,
    pub extent: [u32; 2],
    pub first: u32,
    pub len: u32,
}

pub(super) struct Cache {
    fonts: Fonts,
    slots: Slots,
    empty: HashSet<Glyph>,
}

impl Cache {
    pub fn new() -> Result<Self> {
        Ok(Self {
            fonts: Fonts::new()?,
            slots: Slots::new(),
            empty: HashSet::new(),
        })
    }

    pub fn commit(&mut self) {
        self.slots.commit();
    }

    fn slot_for(&mut self, glyph: Glyph, scene: &mut Scene) -> Option<Entry> {
        if let Some(entry) = self.slots.get(glyph) {
            return Some(entry);
        }
        if self.empty.contains(&glyph) {
            return None;
        }
        let index = self.slots.replacement()?;
        if scene.updates.len() >= MAX_UPDATES {
            scene.remaining = true;
            return None;
        }
        let Some(field) = self.fonts.outline(glyph) else {
            if self.empty.len() >= SLOTS * 4 {
                self.empty.clear();
            }
            self.empty.insert(glyph);
            return None;
        };
        let entry = self.slots.stage(index, glyph, field.offset, field.extent);
        scene.updates.push(Update {
            tile: entry.origin(),
            page: entry.page(),
            extent: entry.extent,
            first: scene.edges.len() as u32,
            len: field.segments.len() as u32,
        });
        scene.edges.extend(field.segments);
        Some(entry)
    }

    pub fn layout(&mut self, view: &TerminalView) -> Scene {
        self.slots.begin();
        let mut scene = Scene::default();
        let viewport = view.viewport;
        let Some(visible) = viewport.dimensions() else {
            return scene;
        };
        let [left, top] = viewport.origin.map(|p| p as f32);
        let [cw, ch] = viewport.cell.map(|p| p as f32);
        let base_scale = viewport.ppem as f32 / OUTLINE_PPEM;
        let canvas = view.palette.surfaces.canvas;
        let grid = &view.grid;
        let stride = grid.dimensions.columns();
        let columns = visible.columns().min(stride);
        let rows = visible.rows().min(grid.dimensions.rows());
        // Pin all visible resident glyphs before allocating any missing glyphs.
        let mut runs = HashMap::new();
        for row in grid.cells.chunks(stride).take(rows) {
            for cell in row.iter().take(columns) {
                if cell.width() != 0 && !cell.rendition().hidden && !cell.text().trim().is_empty() {
                    runs.entry(cell.text()).or_insert_with(|| {
                        let run = self.fonts.shape(viewport.font, cell.text());
                        for glyph in &*run {
                            self.slots.get(glyph.glyph);
                        }
                        run
                    });
                }
            }
        }
        let cursor = grid.cursor;
        for row in 0..rows {
            let y = top + row as f32 * ch;
            let baseline = y + (ch * 0.80).round();
            for col in 0..columns {
                let position = row * stride + col;
                let Some(cell) = grid.cells.get(position) else {
                    continue;
                };
                if cell.width() == 0 {
                    continue;
                }
                let width_cells = usize::from(cell.width()).min(columns - col);
                let x = left + col as f32 * cw;
                let cell_bounds = [x, y, cw * width_cells as f32, ch];
                let attr = cell.rendition();
                let (mut fg, mut bg) = view
                    .palette
                    .terminal_colors(attr.foreground, attr.background);
                if attr.inverse {
                    std::mem::swap(&mut fg, &mut bg);
                }
                let row_index = grid.first_row + row;
                if view
                    .selection
                    .is_some_and(|range| range.intersects_cell(row_index, col, width_cells))
                {
                    bg = view.palette.surfaces.selection;
                } else if view
                    .search
                    .is_some_and(|range| range.intersects_cell(row_index, col, width_cells))
                {
                    bg = view.palette.surfaces.accent;
                    fg = view.palette.surfaces.on_accent;
                }
                if attr.faint {
                    fg = std::array::from_fn(|i| ((u16::from(fg[i]) + u16::from(bg[i])) / 2) as u8);
                }
                let at_cursor = grid.modes.cursor_visible
                    && row == cursor.row
                    && (col..col + width_cells).contains(&cursor.column);
                let cursor_overlay = if at_cursor {
                    let color = if fg == bg {
                        fg.map(|channel| !channel)
                    } else {
                        fg
                    };
                    match grid.modes.cursor_style.shape {
                        CursorShape::Block => {
                            fg = bg;
                            bg = color;
                            None
                        }
                        CursorShape::Bar => {
                            let caret_x = left + cursor.column as f32 * cw;
                            Some(([caret_x, y, 2.0, ch], color))
                        }
                        CursorShape::Underline => {
                            Some(([x, y + ch - 2.0, cell_bounds[2], 2.0], color))
                        }
                    }
                } else {
                    None
                };
                if bg != canvas {
                    scene.quad(cell_bounds, [0.0; 4], bg, 0);
                }
                if !attr.hidden
                    && let Some(run) = runs.get(cell.text())
                {
                    let run_width: f32 = run.iter().map(|glyph| glyph.advance).sum();
                    let scale = base_scale.min(cell_bounds[2] / run_width.abs().max(1.0));
                    let mut pen = x + (cell_bounds[2] - run_width * scale) * 0.5;
                    for glyph in &**run {
                        if let Some(entry) = self.slot_for(glyph.glyph, &mut scene) {
                            let [w, h] = entry.extent.map(|p| p as f32);
                            let shape = [
                                pen + (entry.offset[0] + glyph.offset[0] + 0.5) * scale,
                                baseline + (entry.offset[1] + glyph.offset[1] + 0.5) * scale,
                                (w - 1.0) * scale,
                                (h - 1.0) * scale,
                            ];
                            let [u, v] = entry.origin().map(|n| n as f32 + 0.5);
                            scene.glyph(
                                shape,
                                [u, v, w - 1.0, h - 1.0],
                                cell_bounds,
                                fg,
                                entry.page(),
                            );
                        }
                        pen += glyph.advance * scale;
                    }
                }
                if !attr.hidden && attr.underline != Underline::None {
                    let underline = if attr.underline_color == Color::Default {
                        fg
                    } else {
                        view.palette
                            .terminal_colors(attr.underline_color, Color::Default)
                            .0
                    };
                    scene.quad(
                        [x, y + ch - 2.0, cell_bounds[2], 1.0],
                        [0.0; 4],
                        underline,
                        0,
                    );
                    if attr.underline == Underline::Double {
                        scene.quad(
                            [x, y + ch - 4.0, cell_bounds[2], 1.0],
                            [0.0; 4],
                            underline,
                            0,
                        );
                    }
                }
                if !attr.hidden && attr.strikethrough {
                    scene.quad(
                        [x, y + (ch * 0.48).round(), cell_bounds[2], 1.0],
                        [0.0; 4],
                        fg,
                        0,
                    );
                }
                if let Some((bounds, color)) = cursor_overlay {
                    scene.quad(bounds, [0.0; 4], color, 0);
                }
            }
        }
        scene
    }
}

impl Scene {
    fn quad(&mut self, bounds: [f32; 4], field: [f32; 4], color: Rgb, page: u32) {
        if self.quads.len() < MAX_QUADS {
            self.quads.push(Quad {
                bounds,
                field,
                color,
                page,
            });
        }
    }

    fn glyph(&mut self, shape: [f32; 4], uv: [f32; 4], clip: [f32; 4], color: Rgb, page: u32) {
        let [x, y, w, h] = shape;
        let [cx, cy, cw, ch] = clip;
        let l = x.max(cx);
        let t = y.max(cy);
        let r = (x + w).min(cx + cw);
        let b = (y + h).min(cy + ch);
        if r > l && b > t {
            let [u, v, uw, vh] = uv;
            let field = [
                u + (l - x) * uw / w,
                v + (t - y) * vh / h,
                (r - l) * uw / w,
                (b - t) * vh / h,
            ]
            .map(|p| p / PAGE as f32);
            self.quad([l, t, r - l, b - t], field, color, page);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        graphics::terminal::TerminalViewport,
        services::terminal::snapshot,
        theme::{Brightness, Theme},
    };
    use ruserbox_terminal::{Dimensions, Terminal};
    use std::sync::Arc;

    #[test]
    fn cursor_shapes_preserve_cell_ink_and_use_snapshot_geometry() {
        let mut cache = Cache::new().unwrap();
        let mut terminal = Terminal::new(Dimensions::new(1, 2).unwrap());
        terminal.feed(b"\x1b[38;2;1;2;3;48;2;4;5;6mX\x1b[1;1H", |_| {});
        let viewport = TerminalViewport::new([4, 5], [20, 20], 1.0, Default::default());
        let [cw, ch] = viewport.cell.map(|pixels| pixels as f32);
        let palette = Theme::default().resolve(Brightness::Dark);
        let foreground = [1, 2, 3];
        let background = [4, 5, 6];

        for (revision, params, caret) in [
            (0, b"\x1b[2 q".as_slice(), None),
            (1, b"\x1b[4 q", Some([4.0, 5.0 + ch - 2.0, cw, 2.0])),
            (2, b"\x1b[6 q", Some([4.0, 5.0, 2.0, ch])),
            (3, b"\x1b[?25l", None),
        ] {
            terminal.feed(params, |_| {});
            let scene = cache.layout(&TerminalView {
                grid: Arc::new(snapshot(&terminal, revision)),
                viewport,
                palette,
                selection: None,
                search: None,
            });
            let glyph = scene
                .quads
                .iter()
                .find(|quad| quad.field != [0.0; 4])
                .unwrap();
            assert_eq!(scene.quads[0].bounds, [4.0, 5.0, cw, ch]);
            let block = revision == 0;
            assert_eq!(
                scene.quads[0].color,
                if block { foreground } else { background }
            );
            assert_eq!(glyph.color, if block { background } else { foreground });
            assert_eq!(scene.quads.len(), if caret.is_some() { 3 } else { 2 });
            if let Some(bounds) = caret {
                let last = scene.quads.last().unwrap();
                assert_eq!(last.bounds, bounds);
                assert_eq!(last.color, foreground);
            }
        }
    }

    /// Prints CPU costs of a full screen: shaping, outline preparation and
    /// atlas residency. Run with `--release --ignored --nocapture`.
    #[test]
    #[ignore = "measurement; prints numbers instead of asserting thresholds"]
    fn measure_full_screen_layout() {
        use std::time::Instant;
        let dimensions = Dimensions::new(24, 80).unwrap();
        let mut terminal = Terminal::new(dimensions);
        let line: String = (0x21u8..0x7f)
            .map(char::from)
            .chain("─│┌┐└┘├┤".chars())
            .collect();
        for row in 0..24 {
            let start = (row * 7) % line.chars().count();
            let text: String = line.chars().cycle().skip(start).take(80).collect();
            terminal.feed(
                format!("\x1b[{};1H\x1b[3{}m{text}", row + 1, row % 8).as_bytes(),
                |_| {},
            );
        }
        let viewport = TerminalViewport::new([0, 0], [80 * 13, 24 * 28], 1.4, Default::default());
        let view = TerminalView {
            grid: Arc::new(snapshot(&terminal, 0)),
            viewport,
            palette: Theme::default().resolve(Brightness::Dark),
            selection: None,
            search: None,
        };
        let started = Instant::now();
        let mut cache = Cache::new().unwrap();
        let created = started.elapsed();
        let mut frames = 0;
        let mut generated = 0;
        let mut edges = 0;
        let mut cold = std::time::Duration::ZERO;
        loop {
            let t = Instant::now();
            let scene = cache.layout(&view);
            cold += t.elapsed();
            frames += 1;
            generated += scene.updates.len();
            edges += scene.edges.len();
            cache.commit();
            if !scene.remaining {
                break;
            }
        }
        let runs = 50;
        let t = Instant::now();
        let mut quads = 0;
        for _ in 0..runs {
            let scene = cache.layout(&view);
            assert!(scene.updates.is_empty());
            quads = scene.quads.len();
            cache.commit();
        }
        let warm = t.elapsed() / runs;
        let resident = cache.slots.resident_count();
        eprintln!(
            "80x24 screen: cache creation {created:?}; {generated} glyphs generated over {frames} layouts \
             ({edges} line edges, {cold:?} total CPU, {:?}/glyph); warm layout {warm:?} \
             ({quads} quads, 100% atlas hits); atlas {resident}/{SLOTS} tiles",
            cold / generated.max(1) as u32
        );
    }
}
