use std::collections::{HashMap, HashSet};

use ruserbox_terminal::{Color, CursorShape, GridPoint, Underline};

use super::text::{Fonts, Glyph, Segment};
use super::{
    MAX_QUADS, MAX_UPDATES, OUTLINE_PPEM, PAGE, SLOTS, TILE, TILES_PER_SIDE, TerminalView,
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
}

pub(super) struct Update {
    pub tile: [u32; 2],
    pub extent: [u32; 2],
    pub first: u32,
    pub len: u32,
}

pub(super) struct Cache {
    fonts: Fonts,
    slots: Slots,
    empty: HashSet<Glyph>,
}

#[derive(Clone, Copy)]
struct Entry {
    glyph: Glyph,
    offset: [f32; 2],
    extent: [u32; 2],
    touched: u64,
}

struct Slots {
    resident: [Option<Entry>; SLOTS],
    by_glyph: HashMap<Glyph, usize>,
    pending: Vec<(usize, Option<Entry>)>,
    epoch: u64,
}

impl Slots {
    fn new() -> Self {
        Self {
            resident: [None; SLOTS],
            by_glyph: HashMap::with_capacity(SLOTS),
            pending: Vec::with_capacity(MAX_UPDATES),
            epoch: 0,
        }
    }

    fn begin(&mut self) {
        // Abandoned command recording leaves the atlas image unchanged.
        // Unwind in reverse order because a glyph evicted by one update
        // can be assigned a different slot by a later one.
        while let Some((index, previous)) = self.pending.pop() {
            let staged = std::mem::replace(&mut self.resident[index], previous)
                .expect("pending glyph still occupies its slot");
            self.by_glyph.remove(&staged.glyph);
            if let Some(entry) = previous {
                self.by_glyph.insert(entry.glyph, index);
            }
        }
        self.epoch = self.epoch.checked_add(1).expect("atlas epoch exhausted");
    }

    fn commit(&mut self) {
        self.pending.clear();
    }

    fn get(&mut self, glyph: Glyph) -> Option<(usize, Entry)> {
        let &index = self.by_glyph.get(&glyph)?;
        let entry = self.resident[index]
            .as_mut()
            .expect("indexed atlas glyph exists");
        entry.touched = self.epoch;
        Some((index, *entry))
    }

    fn replacement(&self) -> Option<usize> {
        self.resident
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.is_none_or(|entry| entry.touched != self.epoch))
            .min_by_key(|(_, entry)| entry.map(|entry| entry.touched))
            .map(|(i, _)| i)
    }

    fn stage(&mut self, index: usize, glyph: Glyph, offset: [f32; 2], extent: [u32; 2]) -> Entry {
        let entry = Entry {
            glyph,
            offset,
            extent,
            touched: self.epoch,
        };
        let previous = self.resident[index].replace(entry);
        if let Some(previous) = previous {
            self.by_glyph.remove(&previous.glyph);
        }
        self.by_glyph.insert(glyph, index);
        self.pending.push((index, previous));
        entry
    }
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

    fn slot_for(&mut self, glyph: Glyph, scene: &mut Scene) -> Option<(usize, Entry)> {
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
        let tile = tile_origin(index);
        scene.updates.push(Update {
            tile,
            extent: entry.extent,
            first: scene.edges.len() as u32,
            len: field.segments.len() as u32,
        });
        scene.edges.extend(field.segments);
        Some((index, entry))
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
                        let run = self.fonts.shape(cell.text());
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
                let selected = view.selection.is_some_and(|range| {
                    let pos = (grid.scrollback_rows + row, col);
                    let point = |p: GridPoint| (p.row, p.column);
                    point(range.start) <= pos && pos < point(range.end)
                });
                if selected {
                    bg = view.palette.surfaces.selection;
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
                    scene.quad(cell_bounds, [0.0; 4], bg);
                }
                if !attr.hidden
                    && let Some(run) = runs.get(cell.text())
                {
                    let run_width: f32 = run.iter().map(|glyph| glyph.advance).sum();
                    let scale = base_scale.min(cell_bounds[2] / run_width.abs().max(1.0));
                    let mut pen = x + (cell_bounds[2] - run_width * scale) * 0.5;
                    for glyph in &**run {
                        if let Some((index, entry)) = self.slot_for(glyph.glyph, &mut scene) {
                            let [w, h] = entry.extent.map(|p| p as f32);
                            let shape = [
                                pen + (entry.offset[0] + glyph.offset[0] + 0.5) * scale,
                                baseline + (entry.offset[1] + glyph.offset[1] + 0.5) * scale,
                                (w - 1.0) * scale,
                                (h - 1.0) * scale,
                            ];
                            let [u, v] = tile_origin(index).map(|n| n as f32 + 0.5);
                            scene.glyph(shape, [u, v, w - 1.0, h - 1.0], cell_bounds, fg);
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
                    scene.quad([x, y + ch - 2.0, cell_bounds[2], 1.0], [0.0; 4], underline);
                    if attr.underline == Underline::Double {
                        scene.quad([x, y + ch - 4.0, cell_bounds[2], 1.0], [0.0; 4], underline);
                    }
                }
                if !attr.hidden && attr.strikethrough {
                    scene.quad(
                        [x, y + (ch * 0.48).round(), cell_bounds[2], 1.0],
                        [0.0; 4],
                        fg,
                    );
                }
                if let Some((bounds, color)) = cursor_overlay {
                    scene.quad(bounds, [0.0; 4], color);
                }
            }
        }
        scene
    }
}

impl Scene {
    fn quad(&mut self, bounds: [f32; 4], field: [f32; 4], color: Rgb) {
        if self.quads.len() < MAX_QUADS {
            self.quads.push(Quad {
                bounds,
                field,
                color,
            });
        }
    }

    fn glyph(&mut self, shape: [f32; 4], uv: [f32; 4], clip: [f32; 4], color: Rgb) {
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
            self.quad([l, t, r - l, b - t], field, color);
        }
    }
}

fn tile_origin(slot: usize) -> [u32; 2] {
    let slot = slot as u32;
    [slot % TILES_PER_SIDE * TILE, slot / TILES_PER_SIDE * TILE]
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

    fn glyph(id: usize) -> Glyph {
        Glyph {
            face: 0,
            id: id as u32,
        }
    }

    fn full_atlas() -> Slots {
        let mut slots = Slots::new();
        for index in 0..SLOTS {
            slots.begin();
            slots.stage(index, glyph(index), [index as f32, 0.0], [32, 32]);
            slots.commit();
        }
        slots
    }

    #[test]
    fn abandoned_scene_restores_evicted_glyphs_and_their_index() {
        let mut slots = full_atlas();
        let new = glyph(SLOTS);
        slots.begin();

        let first = slots.replacement().unwrap();
        assert_eq!(first, 0);
        slots.stage(first, new, [12.0, 8.0], [24, 32]);
        assert!(slots.get(glyph(0)).is_none());

        // The abandoned scene can request its previously evicted glyph later.
        let second = slots.replacement().unwrap();
        assert_eq!(second, 1);
        slots.stage(second, glyph(0), [0.0, 0.0], [32, 32]);
        assert_eq!(slots.get(glyph(0)).unwrap().0, second);

        slots.begin();
        assert!(slots.get(new).is_none());
        assert_eq!(slots.get(glyph(0)).unwrap().0, first);
        let (index, entry) = slots.get(glyph(1)).unwrap();
        assert_eq!(index, second);
        assert_eq!(entry.offset, [1.0, 0.0]);
        assert_eq!(slots.by_glyph.len(), SLOTS);
    }

    #[test]
    fn submitted_scene_keeps_replacement_and_protects_current_glyphs() {
        let mut slots = full_atlas();
        slots.begin();
        assert_eq!(slots.get(glyph(0)).unwrap().0, 0);
        let index = slots.replacement().unwrap();
        assert_eq!(index, 1);
        let new = glyph(SLOTS);
        slots.stage(index, new, [4.0, 7.0], [32, 32]);
        assert_eq!(slots.replacement().unwrap(), 2);
        slots.commit();

        slots.begin();
        assert!(slots.get(glyph(1)).is_none());
        assert_eq!(slots.get(new).unwrap().0, index);
        assert_eq!(slots.get(glyph(0)).unwrap().0, 0);
        assert_eq!(slots.replacement().unwrap(), 2);
        assert_eq!(slots.by_glyph.len(), SLOTS);
    }

    #[test]
    fn cursor_shapes_preserve_cell_ink_and_use_snapshot_geometry() {
        let mut cache = Cache::new().unwrap();
        let mut terminal = Terminal::new(Dimensions::new(1, 2).unwrap());
        terminal.feed(b"\x1b[38;2;1;2;3;48;2;4;5;6mX\x1b[1;1H", |_| {});
        let viewport = TerminalViewport::new([4, 5], [20, 20], 1.0);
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
}
