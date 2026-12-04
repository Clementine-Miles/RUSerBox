use android_activity::AndroidApp;
use egui::{
    Button, Context, Id, TextEdit, Ui,
    text::{CCursor, CCursorRange},
};
use tokio::runtime::Handle;
use zeroize::{Zeroize, Zeroizing};

use crate::{
    platform::ime::android::Event as EditEvent,
    services::{
        backup::{BackupTask, Operation, Outcome},
        client::BackupAccess,
    },
};

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) enum BackupField {
    Passphrase,
    Confirm,
}

impl BackupField {
    fn id(self) -> Id {
        Id::new(("backup-field", self))
    }

    pub fn mode(self) -> i32 {
        2
    }

    pub fn limit(self) -> usize {
        256
    }
}

#[derive(Default)]
pub(super) struct BackupUi {
    operation: Operation,
    passphrase: Zeroizing<String>,
    confirm: Zeroizing<String>,
    task: Option<BackupTask>,
    message: Option<String>,
}

impl BackupUi {
    pub fn show(
        &mut self,
        ui: &mut Ui,
        app: &AndroidApp,
        runtime: &Handle,
        access: Option<BackupAccess>,
    ) {
        ui.heading("Encrypted backup");
        if let Some(task) = &self.task {
            ui.label("Backup operation in progress");
            if ui.button("Cancel").clicked() {
                task.cancel();
            }
            return;
        }

        let before = self.operation;
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.operation, Operation::Export, "Export");
            ui.selectable_value(&mut self.operation, Operation::Restore, "Restore");
        });
        if before != self.operation {
            self.clear_secrets(ui.ctx());
        }
        ui.label(match self.operation {
            Operation::Export => "Includes saved machines, SSH credentials, jump routes, forwarding rules and appearance. Verify server fingerprints on the destination device.",
            Operation::Restore => "Adds saved records and reuses exact matches. Existing conflicts cancel the restore.",
        });
        self.masked_editor(ui, BackupField::Passphrase, "Backup passphrase");
        if self.operation == Operation::Export {
            self.masked_editor(ui, BackupField::Confirm, "Confirm passphrase");
        }
        let valid = !self.passphrase.is_empty()
            && (self.operation == Operation::Restore || self.passphrase == self.confirm);
        let label = match self.operation {
            Operation::Export => "Choose export destination",
            Operation::Restore => "Select encrypted backup",
        };
        if ui
            .add_enabled(valid && access.is_some(), Button::new(label))
            .clicked()
            && let Some(access) = access
        {
            let passphrase = std::mem::take(&mut self.passphrase);
            self.clear_secrets(ui.ctx());
            self.message = None;
            match BackupTask::start(app, runtime, access, self.operation, passphrase) {
                Ok(task) => self.task = Some(task),
                Err(error) => self.message = Some(error),
            }
        }
        if let Some(message) = &self.message {
            ui.label(message);
        }
    }

    pub fn refresh(&mut self) -> bool {
        let Some(result) = self.task.as_mut().and_then(BackupTask::take_result) else {
            return false;
        };
        self.task = None;
        self.message = Some(match result {
            Ok(Outcome::Exported) => "Encrypted backup saved".into(),
            Ok(Outcome::Restored(summary)) => {
                format!(
                    "Restored {} machines, {} passwords and {} private keys",
                    summary.hosts, summary.credentials, summary.private_keys,
                )
            }
            Err(error) => error,
        });
        true
    }

    fn text(&self, field: BackupField) -> &str {
        match field {
            BackupField::Passphrase => &self.passphrase,
            BackupField::Confirm => &self.confirm,
        }
    }

    fn masked_editor(&self, ui: &mut Ui, field: BackupField, label: &str) {
        let mut mask = "•".repeat(self.text(field).chars().count());
        ui.add(
            TextEdit::singleline(&mut mask)
                .id(field.id())
                .password(true)
                .hint_text(label),
        );
    }

    pub fn editor_field(&self, ctx: &Context) -> Option<BackupField> {
        if self.task.is_some() {
            return None;
        }
        let focused = ctx.memory(|memory| memory.focused())?;
        [BackupField::Passphrase, BackupField::Confirm]
            .into_iter()
            .filter(|field| {
                self.operation == Operation::Export || *field == BackupField::Passphrase
            })
            .find(|field| field.id() == focused)
    }

    pub fn editor_content(&self, ctx: &Context, field: BackupField) -> (&str, [usize; 2]) {
        let text = self.text(field);
        let indexes = TextEdit::load_state(ctx, field.id())
            .and_then(|state| state.cursor.char_range())
            .map_or([text.chars().count(); 2], |range| {
                [range.secondary.index.into(), range.primary.index.into()]
            });
        (
            text,
            indexes.map(|index| text.chars().take(index).map(char::len_utf16).sum()),
        )
    }

    pub fn apply_editor(&mut self, ctx: &Context, field: BackupField, event: EditEvent) -> bool {
        if self.editor_field(ctx) != Some(field) {
            return false;
        }
        let EditEvent::Edit {
            text,
            selection: [anchor, caret],
            composition,
        } = event
        else {
            return false;
        };
        let mut state = TextEdit::load_state(ctx, field.id()).unwrap_or_default();
        state.cursor.set_char_range(Some(CCursorRange::two(
            CCursor::new(anchor),
            CCursor::new(caret),
        )));
        state.clear_undoer();
        TextEdit::store_state(ctx, field.id(), state);
        match field {
            BackupField::Passphrase => self.passphrase = text,
            BackupField::Confirm => self.confirm = text,
        }
        composition.is_some()
    }

    pub fn clear_secrets(&mut self, ctx: &Context) {
        self.passphrase.zeroize();
        self.confirm.zeroize();
        for field in [BackupField::Passphrase, BackupField::Confirm] {
            if let Some(mut state) = TextEdit::load_state(ctx, field.id()) {
                state.clear_undoer();
                state.cursor.set_char_range(None);
                TextEdit::store_state(ctx, field.id(), state);
            }
            ctx.memory_mut(|memory| memory.surrender_focus(field.id()));
        }
    }
}
