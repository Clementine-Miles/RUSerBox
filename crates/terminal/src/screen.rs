use std::{collections::VecDeque, ops::Range};

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::{Color, Rendition};

mod resize;
pub(super) mod text;

const MAX_DIMENSION: usize = 512;
const MAX_VISIBLE_CELLS: usize = 128 * 1024;
const MAX_CLUSTER_BYTES: usize = 64;
const MAX_HISTORY_ROWS: usize = 4_096;
const MAX_HISTORY_CELLS: usize = 128 * 1024;

/// The visible size in logical terminal cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dimensions {
    rows: usize,
    columns: usize,
}

impl Dimensions {
    /// The initial resource policy permits at most 512 rows or columns and
    /// at most 131,072 visible cells per screen.
    pub fn new(rows: usize, columns: usize) -> Option<Self> {
        if !(1..=MAX_DIMENSION).contains(&rows)
            || !(1..=MAX_DIMENSION).contains(&columns)
            || rows * columns > MAX_VISIBLE_CELLS
        {
            return None;
        }
        Some(Self { rows, columns })
    }

    pub fn rows(self) -> usize {
        self.rows
    }

    pub fn columns(self) -> usize {
        self.columns
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub row: usize,
    pub column: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    text: String,
    // A wide cell is followed by a continuation with a width of zero.
    width: u8,
    rendition: Rendition,
}

impl Cell {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn width(&self) -> u8 {
        self.width
    }

    pub fn rendition(&self) -> Rendition {
        self.rendition
    }

    fn blank(background: Color) -> Self {
        Self {
            text: String::new(),
            width: 1,
            rendition: Rendition {
                background,
                ..Rendition::default()
            },
        }
    }

    fn continuation(rendition: Rendition) -> Self {
        Self {
            text: String::new(),
            width: 0,
            rendition,
        }
    }

    fn is_default_blank(&self) -> bool {
        self.width == 1 && self.text.is_empty() && self.rendition == Rendition::default()
    }
}

struct HistoryRow {
    cells: Vec<Cell>,
    // A soft wrap carries the end of the logical text, excluding wide-cell padding.
    wrapped_at: Option<usize>,
}

/// A bounded visible grid and its cursor.
pub struct Screen {
    dimensions: Dimensions,
    cells: Vec<Cell>,
    wraps: Vec<Option<usize>>,
    cursor: Cursor,
    wrap_pending: bool,
    previous_cell: Option<Cursor>,
    damage: Vec<bool>,
    history: Option<VecDeque<HistoryRow>>,
}

impl Screen {
    pub(crate) fn new(dimensions: Dimensions, keep_history: bool) -> Self {
        Self {
            dimensions,
            cells: vec![Cell::blank(Color::Default); dimensions.rows * dimensions.columns],
            wraps: vec![None; dimensions.rows],
            cursor: Cursor::default(),
            wrap_pending: false,
            previous_cell: None,
            damage: vec![true; dimensions.rows],
            history: keep_history.then(VecDeque::new),
        }
    }

    pub fn dimensions(&self) -> Dimensions {
        self.dimensions
    }

    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    pub fn row(&self, row: usize) -> Option<&[Cell]> {
        if row >= self.dimensions.rows {
            return None;
        }
        let start = row * self.dimensions.columns;
        Some(&self.cells[start..start + self.dimensions.columns])
    }

    pub fn scrollback_rows(&self) -> usize {
        self.history.as_ref().map_or(0, VecDeque::len)
    }

    /// Rows are indexed from the oldest retained line. Indexes can change when new output scrolls.
    pub fn scrollback_row(&self, row: usize) -> Option<&[Cell]> {
        Some(&self.history.as_ref()?.get(row)?.cells)
    }

    pub(crate) fn clear_scrollback(&mut self) {
        if let Some(history) = &mut self.history
            && !history.is_empty()
        {
            history.clear();
            self.invalidate();
        }
    }

    pub(crate) fn invalidate(&mut self) {
        self.damage.fill(true);
    }

    pub(crate) fn take_damage(&mut self) -> Vec<usize> {
        self.damage
            .iter_mut()
            .enumerate()
            .filter_map(|(row, damage)| std::mem::take(damage).then_some(row))
            .collect()
    }

    pub(crate) fn set_cursor(&mut self, row: usize, column: usize) {
        let next = Cursor {
            row: row.min(self.dimensions.rows - 1),
            column: column.min(self.dimensions.columns - 1),
        };
        if self.cursor != next {
            self.damage[self.cursor.row] = true;
            self.damage[next.row] = true;
        }
        self.cursor = next;
        self.wrap_pending = false;
        self.previous_cell = None;
    }

    pub(crate) fn damage_cursor(&mut self) {
        self.damage[self.cursor.row] = true;
    }

    pub(crate) fn wrap_pending(&self) -> bool {
        self.wrap_pending
    }

    pub(crate) fn restore_wrap(&mut self, wrap_pending: bool) {
        self.wrap_pending = wrap_pending;
    }

    pub(crate) fn break_cluster(&mut self) {
        self.previous_cell = None;
    }

    pub(crate) fn backspace(&mut self) {
        let Cursor { row, column } = self.cursor;
        self.set_cursor(row, column.saturating_sub(usize::from(!self.wrap_pending)));
    }

    pub(crate) fn line_feed(&mut self, region: Range<usize>, background: Color) {
        let Cursor { row, column } = self.cursor;
        if row + 1 == region.end {
            self.scroll(region, background, true);
            self.set_cursor(row, column);
        } else {
            self.set_cursor(row + 1, column);
        }
    }

    pub(crate) fn reverse_index(&mut self, region: Range<usize>, background: Color) {
        let Cursor { row, column } = self.cursor;
        if row == region.start {
            self.scroll(region, background, false);
            self.set_cursor(row, column);
        } else {
            self.set_cursor(row.saturating_sub(1), column);
        }
    }

    fn scroll(&mut self, region: Range<usize>, background: Color, up: bool) {
        let columns = self.dimensions.columns;
        if let Some(previous) = region.start.checked_sub(1) {
            // After a partial scroll this row has a different successor.
            self.wraps[previous] = None;
        }
        let wraps = &mut self.wraps[region.clone()];
        let cells = &mut self.cells[region.start * columns..region.end * columns];
        let (clear, wrapped_at) = if up {
            cells.rotate_left(columns);
            wraps.rotate_left(1);
            (
                cells.len() - columns..cells.len(),
                wraps.last_mut().and_then(Option::take),
            )
        } else {
            cells.rotate_right(columns);
            wraps.rotate_right(1);
            wraps[0] = None;
            // The last retained row no longer precedes the one it wrapped to.
            *wraps.last_mut().expect("scroll region is nonempty") = None;
            (0..columns, None)
        };
        if let Some(history) = self.history.as_mut().filter(|_| up) {
            let capacity = history_capacity(columns);
            if history.len() == capacity {
                history.pop_front();
            }
            if region.start != 0
                && let Some(previous) = history.back_mut()
            {
                previous.wrapped_at = None;
            }
            let outgoing = cells[clear]
                .iter_mut()
                .map(|cell| std::mem::replace(cell, Cell::blank(background)))
                .collect();
            history.push_back(HistoryRow {
                cells: outgoing,
                wrapped_at: wrapped_at.filter(|_| region.start == 0),
            });
        } else {
            cells[clear].fill_with(|| Cell::blank(background));
        }
        self.damage[region].fill(true);
    }

    pub(crate) fn cursor_index(&self) -> usize {
        self.index(self.cursor)
    }

    fn index(&self, cursor: Cursor) -> usize {
        cursor.row * self.dimensions.columns + cursor.column
    }

    pub(crate) fn erase(&mut self, range: Range<usize>, background: Color) {
        let columns = self.dimensions.columns;
        let first_full = range.start.div_ceil(columns);
        let past_last_full = range.end / columns;
        if first_full < past_last_full {
            self.wraps[first_full..past_last_full].fill(None);
        }
        self.clear_cells(range, background);
        self.wrap_pending = false;
        self.previous_cell = None;
    }

    fn clear_cells(&mut self, mut range: Range<usize>, background: Color) {
        if range.is_empty() {
            return;
        }
        if self.cells[range.start].width == 0 {
            range.start -= 1;
        }
        if self.cells[range.end - 1].width == 2 {
            range.end += 1;
        }
        self.damage
            [range.start / self.dimensions.columns..=(range.end - 1) / self.dimensions.columns]
            .fill(true);
        self.cells[range].fill_with(|| Cell::blank(background));
    }

    pub(crate) fn write(
        &mut self,
        ch: char,
        rendition: Rendition,
        region: Range<usize>,
        autowrap: bool,
    ) {
        if let Some(previous) = self.previous_cell
            && self.extend(previous, ch, region.clone(), autowrap)
        {
            return;
        }
        let mut bytes = [0; 4];
        let text = ch.encode_utf8(&mut bytes);
        if text.width() > 0 {
            self.place(text.to_owned(), rendition, region, autowrap);
        }
    }

    fn extend(&mut self, at: Cursor, ch: char, region: Range<usize>, autowrap: bool) -> bool {
        let index = self.index(at);
        let cell = &self.cells[index];
        if ch.is_ascii() && cell.text.is_ascii() {
            return false;
        }
        let split = cell.text.len();
        let end = split + ch.len_utf8();
        if end > MAX_CLUSTER_BYTES {
            return false;
        }

        let mut bytes = [0; MAX_CLUSTER_BYTES];
        bytes[..split].copy_from_slice(cell.text.as_bytes());
        ch.encode_utf8(&mut bytes[split..end]);
        let text = str::from_utf8(&bytes[..end]).expect("both pieces are UTF-8");
        if text.graphemes(true).nth(1).is_some() {
            return false;
        }

        let width = text.width().clamp(1, 2).min(self.dimensions.columns);
        if width == usize::from(cell.width) {
            self.cells[index].text.push(ch);
            self.damage[at.row] = true;
        } else {
            let rendition = cell.rendition;
            self.clear_cells(index..index + 1, rendition.background);
            self.set_cursor(at.row, at.column);
            self.place(text.to_owned(), rendition, region, autowrap);
        }
        true
    }

    fn place(&mut self, text: String, rendition: Rendition, region: Range<usize>, autowrap: bool) {
        let columns = self.dimensions.columns;
        let width = text.width().clamp(1, 2).min(columns);
        if autowrap && (self.wrap_pending || self.cursor.column + width > columns) {
            let boundary = if self.wrap_pending {
                columns
            } else {
                let index = self.cursor_index();
                let end = (self.cursor.row + 1) * columns;
                self.clear_cells(index..end, rendition.background);
                self.cursor.column
            };
            self.wraps[self.cursor.row] = Some(boundary);
            self.line_feed(region, rendition.background);
            self.set_cursor(self.cursor.row, 0);
        }
        let width = width.min(columns - self.cursor.column);
        let index = self.cursor_index();
        self.clear_cells(index..index + width, rendition.background);
        self.wraps[self.cursor.row] = None;
        self.cells[index] = Cell {
            text,
            width: width as u8,
            rendition,
        };
        if width == 2 {
            self.cells[index + 1] = Cell::continuation(rendition);
        }
        self.previous_cell = Some(self.cursor);
        let next = self.cursor.column + width;
        self.cursor.column = next.min(columns - 1);
        self.wrap_pending = next == columns;
    }
}

fn history_capacity(columns: usize) -> usize {
    MAX_HISTORY_ROWS.min(MAX_HISTORY_CELLS / columns)
}
