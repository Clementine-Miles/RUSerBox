use std::sync::Arc;

use android_activity::AndroidApp;
use egui::{Button, Event, Pos2, Rect, Sense, Slider, TextEdit, Ui, Vec2, pos2};
use ruserbox_terminal::{GridPoint, SearchResults, TextRange};
use tokio::{runtime::Handle, sync::oneshot};

use crate::{
    graphics::terminal::TerminalViewport,
    platform::ime::android::copy_clipboard,
    services::{
        terminal::{InteractionError, Review, Snapshot, TerminalControl},
        workspace::TabId,
    },
};

use super::Field;

#[derive(Default)]
pub(super) struct Inspector {
    owner: Option<TabId>,
    review: Option<Arc<Review>>,
    job: Option<oneshot::Receiver<Update>>,
    frame: Option<Arc<Snapshot>>,
    first_row: Option<usize>,
    pub query: String,
    pub selection: Option<TextRange>,
    drag_from: Option<GridPoint>,
    search: Option<Matches>,
    focus_search: bool,
    clipboard: Option<String>,
    error: Option<&'static str>,
}

struct Matches {
    query: String,
    found: SearchResults,
    current: usize,
}

enum Update {
    Open(Result<Arc<Review>, InteractionError>),
    Copy(Result<String, InteractionError>),
    Search(String, Result<SearchResults, InteractionError>),
}

impl Inspector {
    pub fn active(&self) -> bool {
        self.owner.is_some()
    }

    pub fn ready(&self) -> bool {
        self.review.is_some()
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub fn sync_owner(&mut self, focused: Option<TabId>) {
        if self.owner.is_some() && self.owner != focused {
            self.close();
        }
    }

    pub fn close(&mut self) {
        // Keep a running job's reply slot until completion to bound work even
        // when users dismiss and reopen the panel rapidly.
        *self = Self {
            job: self.job.take(),
            ..Self::default()
        };
    }

    pub fn open(
        &mut self,
        runtime: &Handle,
        app: &AndroidApp,
        tab: TabId,
        control: Arc<TerminalControl>,
        focus_search: bool,
    ) {
        if self.active() || self.busy() {
            return;
        }
        self.owner = Some(tab);
        self.focus_search = focus_search;
        let (reply, receiver) = oneshot::channel();
        self.job = Some(receiver);
        let waker = app.create_waker();
        runtime.spawn(async move {
            let result = control.review().await;
            if reply.send(Update::Open(result)).is_ok() {
                waker.wake();
            }
        });
    }

    pub fn poll(&mut self) -> bool {
        let Some(job) = &mut self.job else {
            return false;
        };
        let update = match job.try_recv() {
            Ok(update) => Some(update),
            Err(oneshot::error::TryRecvError::Empty) => return false,
            Err(oneshot::error::TryRecvError::Closed) => None,
        };
        self.job = None;
        if !self.active() {
            return true;
        }
        match update {
            Some(Update::Open(Ok(review))) => self.review = Some(review),
            Some(Update::Copy(Ok(text))) if text.is_empty() => {
                self.error = Some("Selection contains no text")
            }
            Some(Update::Copy(Ok(text))) => self.clipboard = Some(text),
            Some(Update::Search(query, Ok(found))) if query == self.query => {
                self.search = Some(Matches {
                    query,
                    found,
                    current: 0,
                });
                self.reveal_match();
            }
            Some(Update::Search(query, _)) if query != self.query => {}
            Some(
                Update::Open(Err(error)) | Update::Copy(Err(error)) | Update::Search(_, Err(error)),
            ) => {
                self.error = Some(match error {
                    InteractionError::Busy | InteractionError::StaleView => {
                        "Terminal is updating. Close history and try again."
                    }
                    InteractionError::TextTooLarge => {
                        "Selection or search text exceeds the size limit"
                    }
                    _ => "Terminal text is unavailable",
                });
            }
            None => self.error = Some("Terminal text operation did not finish"),
            Some(Update::Search(_, Ok(_))) => unreachable!("handled both query states"),
        }
        true
    }

    pub fn controls(&mut self, ui: &mut Ui, app: &AndroidApp, runtime: &Handle) {
        if let Some(text) = self.clipboard.take()
            && copy_clipboard(app, &text).is_err()
        {
            self.error = Some("Clipboard is unavailable");
        }
        let Some(review) = self.review.as_ref().cloned() else {
            if let Some(error) = self.error {
                ui.label(error);
            } else if self.busy() {
                ui.label("Reading terminal history…");
            }
            return;
        };
        if std::mem::take(&mut self.focus_search) {
            ui.memory_mut(|memory| memory.request_focus(Field::Search.id()));
        }
        ui.horizontal_wrapped(|ui| {
            let rows = self
                .frame
                .as_ref()
                .map_or(1, |frame| frame.dimensions.rows());
            let last = review.last_page(rows);
            let mut first = self.first_row.unwrap_or(last).min(last);
            if ui.add_enabled(first > 0, Button::new("Older")).clicked() {
                self.seek(first.saturating_sub(rows));
            }
            if ui.add_enabled(first < last, Button::new("Newer")).clicked() {
                self.seek((first + rows).min(last));
            }
            if last > 0
                && ui
                    .add(
                        Slider::new(&mut first, 0..=last)
                            .show_value(false)
                            .text("History position"),
                    )
                    .changed()
            {
                self.seek(first);
            }
            let field_focused = ui.memory(|m| m.has_focus(Field::Search.id()));
            let shortcut = !field_focused
                && ui.input(|input| {
                    input
                        .events
                        .iter()
                        .any(|event| matches!(event, Event::Copy))
                });
            if let Some(selection) = self.selection
                && !self.busy()
                && (ui.button("Copy selection").clicked() || shortcut)
            {
                let review = review.clone();
                self.run(runtime, app, move || {
                    Update::Copy(review.selected_text(selection))
                });
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.add(
                TextEdit::singleline(&mut self.query)
                    .id(Field::Search.id())
                    .char_limit(Field::Search.limit())
                    .desired_width(160.0)
                    .hint_text("Find in terminal"),
            );
            if ui
                .add_enabled(!self.busy() && !self.query.is_empty(), Button::new("Find"))
                .clicked()
            {
                let query = self.query.clone();
                self.run(runtime, app, move || {
                    let found = review.find_text(&query);
                    Update::Search(query, found)
                });
            }
            if let Some(matches) = self
                .search
                .as_mut()
                .filter(|matches| matches.query == self.query)
            {
                let count = matches.found.matches.len();
                if count == 0 {
                    ui.label("No matches");
                } else {
                    let previous = ui.button("Previous match").clicked();
                    let next = ui.button("Next match").clicked();
                    if previous || next {
                        matches.current = if previous {
                            (matches.current + count - 1) % count
                        } else {
                            (matches.current + 1) % count
                        };
                    }
                    ui.label(format!(
                        "{} / {}{}",
                        matches.current + 1,
                        count,
                        if matches.found.truncated { "+" } else { "" }
                    ));
                    if previous || next {
                        self.reveal_match();
                    }
                }
            }
        });
        if let Some(error) = self.error {
            ui.label(error);
        }
    }

    fn run(
        &mut self,
        runtime: &Handle,
        app: &AndroidApp,
        operation: impl FnOnce() -> Update + Send + 'static,
    ) {
        let (reply, receiver) = oneshot::channel();
        self.job = Some(receiver);
        self.error = None;
        let waker = app.create_waker();
        runtime.spawn_blocking(move || {
            if !reply.is_closed() && reply.send(operation()).is_ok() {
                waker.wake();
            }
        });
    }

    fn seek(&mut self, first: usize) {
        self.first_row = Some(first);
        self.drag_from = None;
    }

    fn reveal_match(&mut self) {
        if let Some(found) = self.highlight() {
            self.selection = None;
            let rows = self
                .frame
                .as_ref()
                .map_or(1, |frame| frame.dimensions.rows());
            self.seek(found.start.row.saturating_sub(rows / 3));
        }
    }

    pub fn highlight(&self) -> Option<TextRange> {
        let matches = self
            .search
            .as_ref()
            .filter(|matches| matches.query == self.query)?;
        matches.found.matches.get(matches.current).copied()
    }

    pub fn frame(&mut self, viewport: TerminalViewport) -> Option<Arc<Snapshot>> {
        let review = self.review.as_ref()?;
        let capacity = viewport.dimensions()?.rows();
        let first = self
            .first_row
            .unwrap_or_else(|| review.last_page(capacity))
            .min(review.last_page(capacity));
        if self.frame.as_ref().is_none_or(|frame| {
            frame.first_row != first || frame.dimensions.rows() != capacity.min(review.rows())
        }) {
            self.frame = Some(Arc::new(review.page(first, capacity)));
        }
        self.frame.clone()
    }

    pub fn interact(&mut self, ui: &Ui, viewport: TerminalViewport, frame: &Snapshot) {
        let area = GridArea::new(ui, viewport, frame);
        let rect = area.rect;
        let input = ui.interact(
            rect,
            ui.id().with("terminal-selection"),
            Sense::click_and_drag(),
        );
        if input.drag_started() {
            self.drag_from = ui
                .input(|i| i.pointer.press_origin())
                .map(|pos| area.cell(pos));
        }
        if input.clicked() {
            self.drag_from = input.interact_pointer_pos().map(|pos| area.cell(pos));
        }
        if let Some(start) = self.drag_from
            && let Some(pos) = input.interact_pointer_pos()
        {
            let end = area.cell(pos);
            let last = start.max(end);
            self.selection = Some(TextRange {
                start: start.min(end),
                // End is exclusive. The core includes the entire cluster when
                // one of the endpoints touches a wide-character continuation.
                end: GridPoint {
                    row: last.row,
                    column: last.column + 1,
                },
            });
        }
        if input.clicked() || input.drag_stopped() || !ui.input(|i| i.focused) {
            self.drag_from = None;
        }
        let rows = frame.dimensions.rows();
        let last = self
            .review
            .as_ref()
            .expect("review frame has an owner")
            .last_page(rows);
        let search_focused = ui.memory(|m| m.has_focus(Field::Search.id()));
        let scroll = ui.input(|i| {
            let mut by = 0isize;
            if input.hovered() {
                for event in &i.events {
                    if let Event::MouseWheel { delta, .. } = event {
                        by -= (delta.y * 3.0).round().clamp(-18.0, 18.0) as isize;
                    }
                }
            }
            if !search_focused {
                if i.key_pressed(egui::Key::PageUp) {
                    by -= rows as isize;
                }
                if i.key_pressed(egui::Key::PageDown) {
                    by += rows as isize;
                }
            }
            by
        });
        if scroll != 0 {
            self.seek(frame.first_row.saturating_add_signed(scroll).min(last));
        }
    }
}

pub(super) struct GridArea {
    pub rect: Rect,
    first_row: usize,
    columns: usize,
    rows: usize,
}

impl GridArea {
    pub fn new(ui: &Ui, viewport: TerminalViewport, frame: &Snapshot) -> Self {
        let [x, y] = viewport.origin.map(|n| n as f32 / ui.pixels_per_point());
        let visible = viewport.dimensions().expect("valid viewport");
        let grid = frame.dimensions;
        let rows = visible.rows().min(grid.rows());
        let columns = visible.columns().min(grid.columns());
        let [cw, ch] = viewport.cell.map(|n| n as f32 / ui.pixels_per_point());
        let rect =
            Rect::from_min_size(pos2(x, y), Vec2::new(columns as f32 * cw, rows as f32 * ch));
        Self {
            rect,
            first_row: frame.first_row,
            rows,
            columns,
        }
    }

    pub fn cell(&self, pos: Pos2) -> GridPoint {
        let fraction = (pos - self.rect.min) / self.rect.size();
        GridPoint {
            row: self.first_row + ((fraction.y * self.rows as f32) as usize).min(self.rows - 1),
            column: ((fraction.x * self.columns as f32) as usize).min(self.columns - 1),
        }
    }
}
