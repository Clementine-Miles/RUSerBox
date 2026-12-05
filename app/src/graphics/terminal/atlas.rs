//! Residency of fixed tiles in the renderer-owned atlas image.

use std::collections::HashMap;

use super::{MAX_UPDATES, PAGE, PAGES, TILE, text::Glyph};

const TILES_PER_SIDE: u32 = PAGE / TILE;
const SLOTS_PER_PAGE: usize = (TILES_PER_SIDE * TILES_PER_SIDE) as usize;
pub(super) const SLOTS: usize = SLOTS_PER_PAGE * PAGES as usize;

#[derive(Clone, Copy)]
struct Location {
    index: usize,
    page_generation: u64,
    slot_generation: u64,
}

impl Location {
    fn page(self) -> usize {
        self.index / SLOTS_PER_PAGE
    }
}

#[derive(Clone, Copy)]
pub(super) struct Entry {
    glyph: Glyph,
    location: Location,
    pub offset: [f32; 2],
    pub extent: [u32; 2],
    touched: u64,
}

impl Entry {
    pub fn page(self) -> u32 {
        self.location.page() as u32
    }

    pub fn origin(self) -> [u32; 2] {
        let tile = (self.location.index % SLOTS_PER_PAGE) as u32;
        [tile % TILES_PER_SIDE * TILE, tile / TILES_PER_SIDE * TILE]
    }
}

pub(super) struct Slots {
    pages: [Option<u64>; PAGES as usize],
    resident: Box<[Option<Entry>]>,
    by_glyph: HashMap<Glyph, Location>,
    pending: Vec<(usize, Option<Entry>)>,
    epoch: u64,
}

impl Slots {
    pub fn new() -> Self {
        Self {
            pages: [None; PAGES as usize],
            resident: vec![None; SLOTS].into_boxed_slice(),
            by_glyph: HashMap::with_capacity(SLOTS),
            pending: Vec::with_capacity(MAX_UPDATES),
            epoch: 0,
        }
    }

    pub fn begin(&mut self) {
        if !self.pending.is_empty() {
            // Abandoned recording leaves the GPU image unchanged. Unwind in
            // reverse because an evicted glyph can be staged in another tile.
            while let Some((index, previous)) = self.pending.pop() {
                let staged = std::mem::replace(&mut self.resident[index], previous)
                    .expect("pending glyph still occupies its slot");
                self.by_glyph.remove(&staged.glyph);
                if let Some(entry) = previous {
                    self.by_glyph.insert(entry.glyph, entry.location);
                }
            }
            for page in &mut self.pages {
                if *page == Some(self.epoch) {
                    *page = None;
                }
            }
        }
        self.epoch = self.epoch.checked_add(1).expect("atlas epoch exhausted");
    }

    pub fn commit(&mut self) {
        self.pending.clear();
    }

    #[cfg(test)]
    pub fn resident_count(&self) -> usize {
        self.resident.iter().filter(|entry| entry.is_some()).count()
    }

    pub fn get(&mut self, glyph: Glyph) -> Option<Entry> {
        let &location = self.by_glyph.get(&glyph)?;
        let entry = self.resident[location.index].as_mut()?;
        if self.pages[location.page()] != Some(location.page_generation)
            || entry.location.slot_generation != location.slot_generation
        {
            return None;
        }
        entry.touched = self.epoch;
        Some(*entry)
    }

    pub fn replacement(&self) -> Option<usize> {
        // Prefer empty slots in ascending page/tile order. Once full, evict
        // the least recently used tile outside the current visible scene.
        self.resident
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.is_none_or(|entry| entry.touched != self.epoch))
            .min_by_key(|(_, entry)| entry.map(|entry| entry.touched))
            .map(|(index, _)| index)
    }

    pub fn stage(
        &mut self,
        index: usize,
        glyph: Glyph,
        offset: [f32; 2],
        extent: [u32; 2],
    ) -> Entry {
        let page = index / SLOTS_PER_PAGE;
        let entry = Entry {
            glyph,
            location: Location {
                index,
                page_generation: *self.pages[page].get_or_insert(self.epoch),
                slot_generation: self.epoch,
            },
            offset,
            extent,
            touched: self.epoch,
        };
        let previous = self.resident[index].replace(entry);
        if let Some(previous) = previous {
            self.by_glyph.remove(&previous.glyph);
        }
        self.by_glyph.insert(glyph, entry.location);
        self.pending.push((index, previous));
        entry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(slots.get(glyph(0)).unwrap().location.index, second);

        slots.begin();
        assert!(slots.get(new).is_none());
        assert_eq!(slots.get(glyph(0)).unwrap().location.index, first);
        let entry = slots.get(glyph(1)).unwrap();
        assert_eq!(entry.location.index, second);
        assert_eq!(entry.offset, [1.0, 0.0]);
        assert_eq!(slots.by_glyph.len(), SLOTS);
    }

    #[test]
    fn submitted_scene_keeps_replacement_and_protects_current_glyphs() {
        let mut slots = full_atlas();
        slots.begin();
        assert_eq!(slots.get(glyph(0)).unwrap().location.index, 0);
        let index = slots.replacement().unwrap();
        assert_eq!(index, 1);
        let new = glyph(SLOTS);
        slots.stage(index, new, [4.0, 7.0], [32, 32]);
        assert_eq!(slots.replacement().unwrap(), 2);
        slots.commit();

        slots.begin();
        assert!(slots.get(glyph(1)).is_none());
        assert_eq!(slots.get(new).unwrap().location.index, index);
        assert_eq!(slots.get(glyph(0)).unwrap().location.index, 0);
        assert_eq!(slots.replacement().unwrap(), 2);
        assert_eq!(slots.by_glyph.len(), SLOTS);
    }

    #[test]
    fn new_page_uses_local_tile_coordinates_and_rolls_back_before_submit() {
        let mut slots = Slots::new();
        for index in 0..SLOTS_PER_PAGE {
            slots.begin();
            slots.stage(index, glyph(index), [0.0, 0.0], [32, 32]);
            slots.commit();
        }
        slots.begin();
        let next = slots.replacement().unwrap();
        let fill = slots.stage(next, glyph(next), [0.0, 0.0], [32, 32]);
        assert_eq!(fill.page(), 1);
        assert_eq!(fill.origin(), [0, 0]);
        slots.begin();
        assert!(slots.pages[1].is_none());
        assert!(slots.get(glyph(next)).is_none());
        let replaced = slots.stage(next, glyph(next), [0.0, 0.0], [32, 32]);
        assert_ne!(
            replaced.location.page_generation,
            fill.location.page_generation
        );
        slots.commit();
        slots.begin();
        assert_eq!(slots.get(glyph(next)).unwrap().page(), 1);
    }
}
