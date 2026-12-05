use super::*;

impl Screen {
    pub(crate) fn edit_chars(&mut self, count: usize, background: Color, insert: bool) {
        self.shift_columns(self.cursor.column, count, background, insert);
        self.wrap_pending = false;
        self.break_cluster();
    }

    pub(super) fn shift_columns(
        &mut self,
        column: usize,
        count: usize,
        background: Color,
        insert: bool,
    ) {
        let columns = self.dimensions.columns;
        let count = count.min(columns - column);
        if count == 0 {
            return;
        }
        let row = self.cursor.row;
        let cells = &mut self.cells[self.rows[row] * columns..][..columns];
        let split = if insert {
            columns - count
        } else {
            column + count
        };
        clear_split(cells, column, background);
        clear_split(cells, split, background);
        let tail = &mut cells[column..];
        if insert {
            tail.rotate_right(count);
            tail[..count].fill_with(|| Cell::blank(background));
        } else {
            tail.rotate_left(count);
            tail[columns - column - count..].fill_with(|| Cell::blank(background));
        }
        if let Some(wrapped_at) = &mut self.wraps[row]
            && column < *wrapped_at
        {
            *wrapped_at = if insert {
                (*wrapped_at + count).min(columns)
            } else {
                wrapped_at.saturating_sub(count).max(column)
            };
        }
        self.damage[row] = true;
    }

    pub(crate) fn scroll(
        &mut self,
        region: Range<usize>,
        count: usize,
        background: Color,
        up: bool,
    ) {
        if up {
            self.wraps[region.end - 1] = None;
        }
        self.shift_rows(region, count, background, up);
        self.wrap_pending = false;
        self.break_cluster();
    }

    pub(super) fn shift_rows(
        &mut self,
        region: Range<usize>,
        count: usize,
        background: Color,
        up: bool,
    ) {
        let columns = self.dimensions.columns;
        let count = count.min(region.len());
        if let Some(previous) = region.start.checked_sub(1) {
            self.wraps[previous] = None;
        }
        let history = self.history.as_mut();
        let wraps = &mut self.wraps[region.clone()];
        let rows = &mut self.rows[region.clone()];
        let cells = &mut self.cells;
        if up {
            rows.rotate_left(count);
            wraps.rotate_left(count);
            let clear_from = wraps.len() - count;
            let removed = &rows[clear_from..];
            let removed_wraps = &mut wraps[clear_from..];
            if let Some(history) = history {
                if region.start != 0
                    && let Some(previous) = history.back_mut()
                {
                    previous.wrapped_at = None;
                }
                let capacity = history_capacity(columns);
                for (&row, wrap) in removed.iter().zip(removed_wraps) {
                    if history.len() == capacity {
                        history.pop_front();
                    }
                    history.push_back(HistoryRow {
                        cells: cells[row * columns..][..columns]
                            .iter_mut()
                            .map(|cell| std::mem::replace(cell, Cell::blank(background)))
                            .collect(),
                        wrapped_at: wrap.take().filter(|_| region.start == 0),
                    });
                }
            } else {
                for &row in removed {
                    cells[row * columns..][..columns].fill_with(|| Cell::blank(background));
                }
                removed_wraps.fill(None);
            }
        } else {
            if region.start == 0
                && let Some(previous) = history.and_then(VecDeque::back_mut)
            {
                previous.wrapped_at = None;
            }
            rows.rotate_right(count);
            wraps.rotate_right(count);
            for &row in &rows[..count] {
                cells[row * columns..][..columns].fill_with(|| Cell::blank(background));
            }
            wraps[..count].fill(None);
            // The last retained row has lost its original successor.
            wraps[region.len() - 1] = None;
        }
        self.damage[region].fill(true);
    }
}

fn clear_split(cells: &mut [Cell], column: usize, background: Color) {
    if cells.get(column).is_some_and(|cell| cell.width == 0) {
        cells[column - 1..=column].fill_with(|| Cell::blank(background));
    }
}
