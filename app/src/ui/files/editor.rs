use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use egui::{
    Button, Context, Id, ScrollArea, TextEdit, Ui,
    text::{CCursor, CCursorRange},
    text_edit::TextEditState,
};
use tokio::sync::oneshot;

use crate::{
    platform::ime::android::Event as EditEvent,
    services::files::{Directory, FileWorkspace, MAX_TEXT_UNITS, View, display_path},
};

use super::FilesPane;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::ui) enum FilesField {
    Name(u64),
    Body(u64),
}

impl FilesField {
    pub(in crate::ui) fn mode(self) -> i32 {
        match self {
            Self::Name(_) => 0,
            Self::Body(_) => 4,
        }
    }

    pub(in crate::ui) fn limit(self) -> usize {
        match self {
            Self::Name(_) => 255,
            Self::Body(_) => MAX_TEXT_UNITS,
        }
    }

    fn id(self) -> Id {
        Id::new(("remote-file-editor", self))
    }
}

pub(super) enum Editor {
    Loading {
        directory: Arc<Directory>,
        source: Vec<u8>,
        result: oneshot::Receiver<String>,
    },
    Draft(Draft),
}

pub(super) enum NewEntry {
    Directory,
    Empty,
    Text { source: Vec<u8>, body: String },
}

pub(super) struct Draft {
    generation: u64,
    directory: Arc<Directory>,
    entry: NewEntry,
    name: String,
    error: Option<String>,
    preedit: Option<(FilesField, String)>,
}

impl Draft {
    pub(super) fn new(directory: Arc<Directory>, entry: NewEntry) -> Self {
        static NEXT_DRAFT: AtomicU64 = AtomicU64::new(1);
        let generation = NEXT_DRAFT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .expect("file editor generations exhausted");
        Self {
            generation,
            directory,
            entry,
            name: String::new(),
            error: None,
            preedit: None,
        }
    }

    fn fields(&self) -> [FilesField; 2] {
        [
            FilesField::Name(self.generation),
            FilesField::Body(self.generation),
        ]
    }

    fn content(&self, field: FilesField) -> Option<&str> {
        match (field, &self.entry) {
            (FilesField::Name(id), _) if id == self.generation => Some(&self.name),
            (FilesField::Body(id), NewEntry::Text { body, .. }) if id == self.generation => {
                Some(body)
            }
            _ => None,
        }
    }

    fn buffer(&mut self, field: FilesField) -> Option<&mut String> {
        match (field, &mut self.entry) {
            (FilesField::Name(id), _) if id == self.generation => Some(&mut self.name),
            (FilesField::Body(id), NewEntry::Text { body, .. }) if id == self.generation => {
                Some(body)
            }
            _ => None,
        }
    }

    fn retire_preedit(&mut self) {
        if let Some((field, committed)) = self.preedit.take()
            && let Some(buffer) = self.buffer(field)
        {
            *buffer = committed;
        }
    }

    fn show(&mut self, ui: &mut Ui, workspace: &mut FileWorkspace, view: &View) -> bool {
        if self
            .preedit
            .as_ref()
            .is_some_and(|(field, _)| !ui.ctx().memory(|memory| memory.has_focus(field.id())))
        {
            self.retire_preedit();
        }
        let [name, document] = self.fields();
        match &mut self.entry {
            NewEntry::Directory => {
                ui.heading("Create an empty directory");
            }
            NewEntry::Empty => {
                ui.heading("Create an empty file");
            }
            NewEntry::Text { source, body } => {
                ui.heading("Edit remote text");
                ui.label(format!("Source {}", display_path(source)));
                ui.label("Save a new file in this directory. The source is kept.");
                ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                    ui.add(
                        TextEdit::multiline(body)
                            .id(document.id())
                            .code_editor()
                            .char_limit(document.limit())
                            .desired_rows(6)
                            .desired_width(f32::INFINITY),
                    );
                });
            }
        }
        ui.add(
            TextEdit::singleline(&mut self.name)
                .id(name.id())
                .char_limit(name.limit())
                .hint_text("New name"),
        );
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let ready = workspace.ready()
            && view
                .directory
                .as_ref()
                .is_some_and(|dir| Arc::ptr_eq(dir, &self.directory));
        let mut close = false;
        ui.horizontal_wrapped(|ui| {
            let action = match self.entry {
                NewEntry::Directory | NewEntry::Empty => "Create",
                NewEntry::Text { .. } => "Save as new file",
            };
            if ui
                .add_enabled(ready && self.preedit.is_none(), Button::new(action))
                .clicked()
            {
                let result = match &self.entry {
                    NewEntry::Directory => workspace.make_directory(&self.directory, &self.name),
                    NewEntry::Empty => workspace.write_new(&self.directory, &self.name, ""),
                    NewEntry::Text { body, .. } => {
                        workspace.write_new(&self.directory, &self.name, body)
                    }
                };
                self.error = result.err();
            }
            if ui
                .add_enabled(
                    workspace.ready() || workspace.is_finished(),
                    Button::new("Back to files"),
                )
                .clicked()
            {
                for field in self.fields() {
                    ui.ctx()
                        .memory_mut(|memory| memory.surrender_focus(field.id()));
                    ui.ctx()
                        .data_mut(|data| data.remove::<TextEditState>(field.id()));
                }
                close = true;
            }
        });
        close
    }
}

impl Editor {
    pub(super) fn show(&mut self, ui: &mut Ui, workspace: &mut FileWorkspace, view: &View) -> bool {
        match self {
            Self::Loading { .. } => false,
            Self::Draft(draft) => draft.show(ui, workspace, view),
        }
    }
}

pub(super) fn poll(editor: &mut Option<Editor>) -> bool {
    let Some(Editor::Loading {
        directory,
        source,
        result,
    }) = editor
    else {
        return false;
    };
    match result.try_recv() {
        Ok(body) => {
            let entry = NewEntry::Text {
                source: std::mem::take(source),
                body,
            };
            *editor = Some(Editor::Draft(Draft::new(directory.clone(), entry)));
            true
        }
        Err(oneshot::error::TryRecvError::Empty) => false,
        Err(oneshot::error::TryRecvError::Closed) => {
            *editor = None;
            true
        }
    }
}

impl FilesPane {
    pub(in crate::ui) fn editor_field(&self, ctx: &Context) -> Option<FilesField> {
        let Some(Editor::Draft(draft)) = &self.editor else {
            return None;
        };
        ctx.memory(|memory| {
            draft
                .fields()
                .into_iter()
                .find(|field| draft.content(*field).is_some() && memory.has_focus(field.id()))
        })
    }

    pub(in crate::ui) fn editor_content(
        &self,
        ctx: &Context,
        field: FilesField,
    ) -> Option<(&str, [usize; 2])> {
        let Some(Editor::Draft(draft)) = &self.editor else {
            return None;
        };
        let text = draft.content(field)?;
        let selection = TextEdit::load_state(ctx, field.id())
            .and_then(|state| state.cursor.char_range())
            .map_or_else(
                || [text.encode_utf16().count(); 2],
                |range| {
                    [range.secondary.index, range.primary.index]
                        .map(|index| text.chars().take(index.into()).map(char::len_utf16).sum())
                },
            );
        Some((text, selection))
    }

    pub(in crate::ui) fn apply_editor(
        &mut self,
        ctx: &Context,
        field: FilesField,
        event: EditEvent,
    ) -> bool {
        let (
            Some(Editor::Draft(draft)),
            EditEvent::Edit {
                mut text,
                selection,
                composition,
            },
        ) = (&mut self.editor, event)
        else {
            return false;
        };
        if draft.content(field).is_none() {
            return false;
        }
        let composing = composition.is_some();
        if draft
            .preedit
            .as_ref()
            .is_some_and(|(prior, _)| *prior != field)
        {
            draft.retire_preedit();
        }
        let buffer = draft.buffer(field).expect("validated editor field");
        let prior = std::mem::replace(buffer, std::mem::take(&mut *text));
        if composing {
            draft.preedit.get_or_insert((field, prior));
        } else {
            draft.preedit = None;
        }
        let mut state = TextEdit::load_state(ctx, field.id()).unwrap_or_default();
        state.cursor.set_char_range(Some(CCursorRange::two(
            CCursor::new(selection[0]),
            CCursor::new(selection[1]),
        )));
        TextEdit::store_state(ctx, field.id(), state);
        composing
    }
}
