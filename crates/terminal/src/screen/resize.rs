use super::*;

#[derive(Clone, Copy, Default)]
struct Position {
    cursor: Cursor,
    wrap_pending: bool,
}

impl Position {
    fn clipped(mut self, dimensions: Dimensions) -> Self {
        if self.wrap_pending && self.cursor.column + 1 < dimensions.columns {
            self.cursor.column += 1;
            self.wrap_pending = false;
        }
        if self.cursor.row >= dimensions.rows {
            self.wrap_pending = false;
        }
        self.cursor.row = self.cursor.row.min(dimensions.rows - 1);
        self.cursor.column = self.cursor.column.min(dimensions.columns - 1);
        self
    }

    fn relative_to(mut self, start: usize) -> Self {
        if self.cursor.row < start {
            self.wrap_pending = false;
        }
        self.cursor.row = self.cursor.row.saturating_sub(start);
        self
    }
}

impl Screen {
    pub(crate) fn resize(
        &mut self,
        dimensions: Dimensions,
        saved: Cursor,
        saved_wrap: bool,
    ) -> (Cursor, bool) {
        let saved = Position {
            cursor: saved,
            wrap_pending: saved_wrap,
        };
        let live = Position {
            cursor: self.cursor,
            wrap_pending: self.wrap_pending,
        };
        let (screen, saved) = if let Some(history) = &self.history {
            self.reflow(dimensions, live, saved, history)
        } else {
            self.crop(dimensions, live, saved)
        };
        *self = screen;
        (saved.cursor, saved.wrap_pending)
    }

    /// The alternate screen keeps absolute row/column layout for TUIs.
    fn crop(&self, dimensions: Dimensions, live: Position, saved: Position) -> (Self, Position) {
        let mut screen = Screen::new(dimensions, false);
        let copied_columns = self.dimensions.columns.min(dimensions.columns);
        let copied_rows = self.dimensions.rows.min(dimensions.rows);
        for row in 0..copied_rows {
            let source = self.row(row).expect("in bounds");
            let target = &mut screen.row_mut(row)[..copied_columns];
            target.clone_from_slice(&source[..copied_columns]);
            if let Some(cell) = target.last_mut().filter(|cell| cell.width == 2) {
                *cell = Cell::blank(cell.rendition.background);
            }
        }
        let live = live.clipped(dimensions);
        screen.cursor = live.cursor;
        screen.wrap_pending = live.wrap_pending;
        screen.previous_cell = self.previous_cell.filter(|&position| {
            position.row < copied_rows
                && position.column < copied_columns
                && !screen.row(position.row).expect("in bounds")[position.column]
                    .text
                    .is_empty()
        });
        (screen, saved.clipped(dimensions))
    }

    /// Repack soft-wrapped text and follow cursor positions through the transformation.
    /// The bounded deque holds only the latest history plus the new visible grid.
    fn reflow(
        &self,
        dimensions: Dimensions,
        live: Position,
        saved: Position,
        history: &VecDeque<HistoryRow>,
    ) -> (Self, Position) {
        let last_content = (0..self.dimensions.rows)
            .rev()
            .find(|&row| {
                self.row(row)
                    .expect("in bounds")
                    .iter()
                    .any(|cell| !cell.is_default_blank())
            })
            .unwrap_or(0);
        let last_row = last_content.max(live.cursor.row).max(saved.cursor.row);
        let previous_cell = self.previous_cell.map(|cursor| Position {
            cursor,
            wrap_pending: false,
        });
        let tracked = [Some(live), Some(saved), previous_cell];
        let mut mapped = [None; 3];
        let columns = dimensions.columns;
        let mut output = Reflow::new(dimensions);
        let old_rows = history
            .iter()
            .map(|row| (row.cells.as_slice(), row.wrapped_at))
            .chain((0..=last_row).map(|row| (self.row(row).expect("in bounds"), self.wraps[row])));
        for (index, (cells, wrap)) in old_rows.enumerate() {
            let mut end = wrap.unwrap_or_else(|| {
                cells
                    .iter()
                    .rposition(|cell| !cell.is_default_blank())
                    .map_or(0, |column| column + 1)
            });
            let anchors = tracked.map(|position| {
                position.filter(|position| index == history.len() + position.cursor.row)
            });
            for anchor in anchors.iter().flatten() {
                end = end.max(anchor.cursor.column + 1);
            }

            let mut column = 0;
            while column < end {
                let cell = &cells[column];
                let old_width = usize::from(cell.width);
                let width = if old_width == 1 && !cell.text.is_ascii() {
                    // A previously narrow screen may have limited a wide cluster
                    // to one cell. Restore its natural width where it fits.
                    cell.text.width().clamp(1, 2).min(columns)
                } else {
                    old_width.min(columns)
                };
                if output.line.len() + width > columns {
                    output.finish_row(Some(output.line.len()));
                }
                for (slot, anchor) in mapped.iter_mut().zip(anchors) {
                    if let Some(anchor) = anchor
                        && (column..column + old_width).contains(&anchor.cursor.column)
                    {
                        let mut dest =
                            output.line.len() + (anchor.cursor.column - column).min(width - 1);
                        if anchor.wrap_pending {
                            dest = output.line.len() + width;
                        }
                        *slot = Some(Position {
                            cursor: Cursor {
                                row: output.count,
                                column: dest.min(columns - 1),
                            },
                            wrap_pending: dest == columns,
                        });
                    }
                }
                let mut cell = cell.clone();
                cell.width = width as u8;
                let rendition = cell.rendition;
                output.line.push(cell);
                if width == 2 {
                    output.line.push(Cell::continuation(rendition));
                }
                column += old_width;
            }
            if wrap.is_none() {
                output.finish_row(None);
            }
        }
        if !output.line.is_empty() {
            output.finish_row(None);
        }

        let visible_start = output.count.saturating_sub(dimensions.rows);
        let retained_history = output.rows.len() - output.count.min(dimensions.rows);
        let visible = output.rows.split_off(retained_history);
        let mut screen = Screen::new(dimensions, true);
        for (row, entry) in visible.into_iter().enumerate() {
            screen.wraps[row] = entry.wrapped_at;
            for (dest, cell) in screen.row_mut(row)[..columns].iter_mut().zip(entry.cells) {
                *dest = cell;
            }
        }
        screen.history = Some(output.rows);
        let [live, saved, previous] = mapped;
        let live = live.expect("tracked cursor").relative_to(visible_start);
        screen.cursor = live.cursor;
        screen.wrap_pending = live.wrap_pending;
        screen.previous_cell = previous
            .filter(|point| point.cursor.row >= visible_start)
            .map(|point| point.relative_to(visible_start).cursor);
        (
            screen,
            saved
                .expect("tracked saved cursor")
                .relative_to(visible_start),
        )
    }
}

struct Reflow {
    rows: VecDeque<HistoryRow>,
    line: Vec<Cell>,
    columns: usize,
    limit: usize,
    count: usize,
}

impl Reflow {
    fn new(dimensions: Dimensions) -> Self {
        Self {
            rows: VecDeque::new(),
            line: Vec::with_capacity(dimensions.columns),
            columns: dimensions.columns,
            limit: dimensions.rows + history_capacity(dimensions.columns),
            count: 0,
        }
    }

    fn finish_row(&mut self, wrapped_at: Option<usize>) {
        self.line
            .resize_with(self.columns, || Cell::blank(Color::Default));
        let row = HistoryRow {
            cells: std::mem::replace(&mut self.line, Vec::with_capacity(self.columns)),
            wrapped_at,
        };
        if self.rows.len() == self.limit {
            self.rows.pop_front();
        }
        self.rows.push_back(row);
        self.count += 1;
    }
}
