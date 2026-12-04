use super::{Cell, Screen};

pub const MAX_SEARCH_BYTES: usize = 1024;
const MAX_MATCHES: usize = 256;

/// Physical row from the oldest scrollback row, followed by the visible grid.
/// A column equal to the grid width is the end of that row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct GridPoint {
    pub row: usize,
    pub column: usize,
}

/// A half-open range in a single grid revision. Selection accepts either drag direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextRange {
    pub start: GridPoint,
    pub end: GridPoint,
}

impl TextRange {
    /// Locate a cell touched by the range, including either column of a wide cell.
    pub fn intersects_cell(self, row: usize, column: usize, width: usize) -> bool {
        let start = self.start.min(self.end);
        let end = self.start.max(self.end);
        start < end
            && start
                < (GridPoint {
                    row,
                    column: column + width,
                })
            && (GridPoint { row, column }) < end
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct SearchResults {
    pub matches: Vec<TextRange>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchTooLong;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionError {
    InvalidRange,
    TooLong,
}

impl Screen {
    /// Extract whole cells, skipping soft-wrap padding and joining soft wraps.
    pub fn selected_text(&self, range: TextRange) -> Option<String> {
        self.selected_text_bounded(range, usize::MAX).ok()
    }

    /// Extract the complete selection only while it fits the output budget.
    pub fn selected_text_bounded(
        &self,
        range: TextRange,
        max_bytes: usize,
    ) -> Result<String, SelectionError> {
        let start = range.start.min(range.end);
        let end = range.start.max(range.end);
        let columns = self.dimensions.columns;
        if start.column > columns
            || end.column > columns
            || end.row >= self.scrollback_rows() + self.dimensions.rows
        {
            return Err(SelectionError::InvalidRange);
        }
        if start == end {
            return Ok(String::new());
        }
        let mut text = String::new();
        for row in start.row..=end.row {
            let (cells, wrapped_at) = self.text_row(row);
            let width = text_columns(cells, wrapped_at);
            let first = if row == start.row { start.column } else { 0 };
            let last = if row == end.row {
                end.column.min(width)
            } else {
                width
            };
            if first < last {
                let first = first - usize::from(cells[first].width() == 0);
                for cell in cells[first..last].iter().filter(|cell| cell.width() != 0) {
                    let next = cell_text(cell);
                    if next.len() > max_bytes - text.len() {
                        return Err(SelectionError::TooLong);
                    }
                    text.push_str(next);
                }
            }
            if row != end.row && wrapped_at.is_none() {
                if text.len() == max_bytes {
                    return Err(SelectionError::TooLong);
                }
                text.push('\n');
            }
        }
        Ok(text)
    }

    /// Find exact UTF-8 substrings in logical lines. Matches return whole-cell
    /// ranges, including for a query that matches part of a grapheme.
    pub fn find_text(&self, query: &str) -> Result<SearchResults, SearchTooLong> {
        if query.len() > MAX_SEARCH_BYTES {
            return Err(SearchTooLong);
        }
        let mut result = SearchResults {
            matches: Vec::new(),
            truncated: false,
        };
        if query.is_empty() {
            return Ok(result);
        }

        let rows = self.scrollback_rows() + self.dimensions.rows;
        let mut line = String::new();
        let mut positions = Vec::<Span>::new();
        for row in 0..rows {
            let (cells, wrapped_at) = self.text_row(row);
            for (column, cell) in cells[..text_columns(cells, wrapped_at)].iter().enumerate() {
                if cell.width() == 0 {
                    continue;
                }
                positions.push(Span {
                    byte: line.len(),
                    start: GridPoint { row, column },
                    end: GridPoint {
                        row,
                        column: column + usize::from(cell.width()),
                    },
                });
                line.push_str(cell_text(cell));
            }
            if wrapped_at.is_some() && row + 1 < rows {
                continue;
            }
            for (byte, _) in line.match_indices(query) {
                let first = positions.partition_point(|span| span.byte <= byte) - 1;
                let last = positions.partition_point(|span| span.byte < byte + query.len()) - 1;
                let matched = TextRange {
                    start: positions[first].start,
                    end: positions[last].end,
                };
                if result.matches.last() != Some(&matched) {
                    if result.matches.len() == MAX_MATCHES {
                        result.truncated = true;
                        return Ok(result);
                    }
                    result.matches.push(matched);
                }
            }
            line.clear();
            positions.clear();
        }
        Ok(result)
    }

    fn text_row(&self, row: usize) -> (&[Cell], Option<usize>) {
        let history = self.scrollback_rows();
        if row < history {
            let line = &self.history.as_ref().expect("normal screen history")[row];
            (&line.cells, line.wrapped_at)
        } else {
            let row = row - history;
            (self.row(row).expect("visible row"), self.wraps[row])
        }
    }
}

struct Span {
    byte: usize,
    start: GridPoint,
    end: GridPoint,
}

fn cell_text(cell: &Cell) -> &str {
    if cell.text().is_empty() {
        " "
    } else {
        cell.text()
    }
}

fn text_columns(cells: &[Cell], wrap: Option<usize>) -> usize {
    wrap.unwrap_or_else(|| {
        cells
            .iter()
            .rposition(|cell| !cell.is_default_blank())
            .map_or(0, |i| i + 1)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Dimensions, Terminal};

    fn point(row: usize, column: usize) -> GridPoint {
        GridPoint { row, column }
    }

    #[test]
    fn extracts_whole_cells_and_distinguishes_soft_wraps_from_hard_breaks() {
        let mut terminal = Terminal::new(Dimensions::new(4, 4).unwrap());
        terminal.feed("abc中x\r\nY".as_bytes(), |_| {});
        let screen = terminal.screen();
        assert_eq!(
            screen
                .selected_text(TextRange {
                    start: point(2, 1),
                    end: point(0, 2)
                })
                .as_deref(),
            Some("c中x\nY"),
        );
        assert_eq!(
            screen
                .selected_text(TextRange {
                    start: point(1, 1),
                    end: point(1, 2)
                })
                .as_deref(),
            Some("中"),
        );
        assert!(
            screen
                .selected_text(TextRange {
                    start: point(0, 0),
                    end: point(4, 0)
                })
                .is_none()
        );
        assert_eq!(
            screen.find_text("c中x").unwrap().matches,
            [TextRange {
                start: point(0, 2),
                end: point(1, 3)
            }],
        );
        assert!(screen.find_text("xY").unwrap().matches.is_empty());
    }

    #[test]
    fn matches_a_grapheme_in_scrollback_and_retains_printed_spaces() {
        let mut terminal = Terminal::new(Dimensions::new(1, 5).unwrap());
        terminal.feed("e\u{301}  \r\nnext".as_bytes(), |_| {});
        let screen = terminal.screen();
        assert_eq!(screen.scrollback_rows(), 1);
        let search = screen.find_text("\u{301}").unwrap();
        assert_eq!(
            search.matches,
            [TextRange {
                start: point(0, 0),
                end: point(0, 1)
            }]
        );
        assert_eq!(
            screen.selected_text(search.matches[0]).as_deref(),
            Some("e\u{301}")
        );
        assert_eq!(
            screen
                .selected_text(TextRange {
                    start: point(0, 0),
                    end: point(0, 5)
                })
                .as_deref(),
            Some("e\u{301}  "),
        );
    }

    #[test]
    fn bounds_query_length_and_results() {
        let mut terminal = Terminal::new(Dimensions::new(2, 256).unwrap());
        terminal.feed(&[b'x'; 512], |_| {});
        let found = terminal.screen().find_text("x").unwrap();
        assert_eq!(found.matches.len(), MAX_MATCHES);
        assert!(found.truncated);
        assert_eq!(
            terminal
                .screen()
                .find_text(&"x".repeat(MAX_SEARCH_BYTES + 1)),
            Err(SearchTooLong)
        );
    }
}
