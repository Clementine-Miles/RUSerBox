//! File workspace controls. The service owns SSH, document descriptors and mutations.

use std::sync::Arc;

use android_activity::AndroidApp;
use egui::{Button, Context, Id, Label, ProgressBar, ScrollArea, Ui};
use ruserbox_ssh::RemoteEntry;
use tokio::runtime::Handle;

use crate::{
    platform::foreground::Status as BackgroundStatus,
    services::{
        client::PendingFiles,
        files::{Directory, FileWorkspace, Phase, display_path},
    },
};

mod editor;
pub(super) use editor::FilesField;
use editor::{Draft, Editor, NewEntry};

enum Connection {
    Preparing(PendingFiles),
    Open(Box<FileWorkspace>),
    Failed(String),
}

pub(super) struct FilesPane {
    connection: Connection,
    editor: Option<Editor>,
    error: Option<String>,
}

impl FilesPane {
    pub(super) fn new(pending: Result<PendingFiles, String>, ctx: &Context) -> Self {
        ctx.data_mut(|data| data.remove::<ConfirmDelete>(confirmation_id()));
        let connection = match pending {
            Ok(pending) => Connection::Preparing(pending),
            Err(error) => Connection::Failed(error),
        };
        Self {
            connection,
            editor: None,
            error: None,
        }
    }

    pub(super) fn refresh(&mut self) -> bool {
        let updated = match &mut self.connection {
            Connection::Open(workspace) => workspace.refresh(),
            _ => false,
        };
        editor::poll(&mut self.editor) || updated
    }

    pub(super) fn can_close(&self) -> bool {
        if self.editor.is_some() {
            return false;
        }
        match &self.connection {
            Connection::Open(workspace) => can_close(workspace),
            _ => true,
        }
    }

    pub(super) fn show(&mut self, ui: &mut Ui, app: &AndroidApp, runtime: &Handle) -> bool {
        if let Connection::Preparing(pending) = &mut self.connection
            && let Some(prepared) = pending.take_result()
        {
            self.connection = match prepared {
                Ok(prepared) => Connection::Open(Box::new(prepared.open(app, runtime))),
                Err(error) => Connection::Failed(error),
            };
        }
        match &mut self.connection {
            Connection::Preparing(_) => {
                ui.spinner();
                ui.label("Preparing verified file connection…");
                !ui.button("Cancel").clicked()
            }
            Connection::Open(workspace) => show(
                ui,
                workspace,
                &mut self.editor,
                &mut self.error,
                app,
                runtime,
            ),
            Connection::Failed(error) => {
                ui.colored_label(ui.visuals().error_fg_color, error.as_str());
                !ui.button("Close files").clicked()
            }
        }
    }
}

fn can_close(workspace: &FileWorkspace) -> bool {
    workspace.ready() || workspace.is_finished()
}

fn confirmation_id() -> Id {
    Id::new("file-workspace-delete-confirmation")
}

#[derive(Clone)]
struct ConfirmDelete {
    directory: Arc<Directory>,
    entry: RemoteEntry,
}

/// Return false when the user closes the file workspace.
fn show(
    ui: &mut Ui,
    workspace: &mut FileWorkspace,
    editor: &mut Option<Editor>,
    error: &mut Option<String>,
    app: &AndroidApp,
    runtime: &Handle,
) -> bool {
    let view = workspace.snapshot();
    let ready = workspace.ready();
    let mut keep_open = true;
    let confirmation = confirmation_id();
    ui.heading("Remote files");
    if let Some(status) = phase_label(view.phase) {
        ui.label(status);
    }
    if let Some((failed, message)) = &view.notice {
        if *failed {
            ui.colored_label(ui.visuals().error_fg_color, message);
        } else {
            ui.label(message);
        }
    }
    let background = workspace.background_transfer_status();
    if background == Some(BackgroundStatus::Running) {
        ui.label("Background transfer active");
    } else if workspace.can_background_transfer()
        && background != Some(BackgroundStatus::Starting)
        && ui.button("Continue transfer in background").clicked()
    {
        *error = workspace
            .start_background_transfer(app, runtime)
            .err()
            .map(|error| error.to_string());
    }
    if let Some(message) = background.and_then(BackgroundStatus::message) {
        ui.label(message);
    }
    if let Some(error) = error.as_deref() {
        ui.colored_label(ui.visuals().error_fg_color, error);
    }
    if let Some(active) = editor {
        if workspace.cancellable() && ui.button("Cancel operation").clicked() {
            workspace.cancel();
        }
        if active.show(ui, workspace, &view) {
            *editor = None;
        }
        return true;
    }
    ui.horizontal_wrapped(|ui| {
        if let Some(directory) = &view.directory {
            if ui
                .add_enabled(ready && directory.path != b"/", Button::new("Up"))
                .clicked()
            {
                workspace.up(directory);
            }
            if ui.add_enabled(ready, Button::new("Refresh")).clicked() {
                workspace.reload(&directory.path);
            }
            if ui
                .add_enabled(ready && view.can_upload, Button::new("Upload new file"))
                .clicked()
            {
                workspace.upload(directory);
            }
            let create_directory = ui
                .add_enabled(workspace.ready(), Button::new("New directory…"))
                .clicked();
            let create_file = ui
                .add_enabled(
                    workspace.ready() && view.can_upload,
                    Button::new("New empty file…"),
                )
                .clicked();
            if create_directory || create_file {
                ui.data_mut(|data| data.remove::<ConfirmDelete>(confirmation));
                *error = None;
                let operation = if create_directory {
                    NewEntry::Directory
                } else {
                    NewEntry::Empty
                };
                *editor = Some(Editor::Draft(Draft::new(directory.clone(), operation)));
            }
        } else if ui
            .add_enabled(ready, Button::new("Open home directory"))
            .clicked()
        {
            workspace.reload(b".");
        }
        if workspace.cancellable() && ui.button("Cancel operation").clicked() {
            workspace.cancel();
        }
        if ui
            .add_enabled(can_close(workspace), Button::new("Close files"))
            .clicked()
        {
            keep_open = false;
            ui.data_mut(|data| data.remove::<ConfirmDelete>(confirmation));
        }
    });
    if let Some(progress) = view.progress {
        if let Some(total) = progress.total.filter(|total| *total > 0) {
            ui.add(
                ProgressBar::new((progress.bytes as f64 / total as f64) as f32)
                    .text(format!("{} of {} bytes", progress.bytes, total)),
            );
        } else {
            ui.label(format!("{} bytes transferred", progress.bytes));
        }
    }
    let Some(directory) = &view.directory else {
        return keep_open;
    };
    ui.add(Label::new(display_path(&directory.path)).truncate());
    if directory.incomplete {
        ui.label(format!(
            "Showing {} entries within the directory limit",
            directory.entries.len()
        ));
    } else if directory.entries.is_empty() {
        ui.label("This directory is empty");
    }
    if !view.can_upload {
        ui.label("Create-only uploads require the server’s OpenSSH hard-link extension");
    }
    if let Some(confirm) = ui.data(|data| data.get_temp::<ConfirmDelete>(confirmation)) {
        if ready && Arc::ptr_eq(directory, &confirm.directory) {
            let name = display_path(&confirm.entry.name);
            ui.group(|ui| {
                if confirm.entry.is_directory() {
                    ui.label(format!("Delete the empty remote directory {name}?"));
                } else {
                    ui.label(format!("Delete the remote entry {name}?"));
                }
                ui.horizontal(|ui| {
                    if ui.button("Keep entry").clicked() {
                        ui.data_mut(|data| data.remove::<ConfirmDelete>(confirmation));
                    }
                    if ui.button("Delete entry").clicked() {
                        workspace.remove(directory, &confirm.entry);
                        ui.data_mut(|data| data.remove::<ConfirmDelete>(confirmation));
                    }
                });
            });
        } else {
            ui.data_mut(|data| data.remove::<ConfirmDelete>(confirmation));
        }
    }
    let row_height = ui.spacing().interact_size.y.max(28.0);
    ScrollArea::vertical().show_rows(ui, row_height, directory.entries.len(), |ui, rows| {
        for index in rows {
            let entry = &directory.entries[index];
            ui.push_id(index, |ui| {
                ui.horizontal(|ui| {
                    if entry.is_directory() {
                        if ui
                            .add_enabled(workspace.ready(), Button::new("Open"))
                            .clicked()
                        {
                            workspace.enter(directory, entry);
                        }
                    } else if entry.is_regular() {
                        if ui
                            .add_enabled(workspace.ready(), Button::new("Download"))
                            .clicked()
                        {
                            workspace.download(directory, entry);
                        }
                        if ui
                            .add_enabled(
                                workspace.ready() && editor.is_none(),
                                Button::new("Edit…"),
                            )
                            .clicked()
                        {
                            match workspace.read_text(directory, entry) {
                                Ok(result) => {
                                    ui.data_mut(|data| data.remove::<ConfirmDelete>(confirmation));
                                    *error = None;
                                    *editor = Some(Editor::Loading {
                                        directory: directory.clone(),
                                        source: entry.name.clone(),
                                        result,
                                    });
                                }
                                Err(reason) => *error = Some(reason),
                            }
                        }
                    } else {
                        ui.label("Entry");
                    }
                    if ui
                        .add_enabled(workspace.ready(), Button::new("Delete…"))
                        .clicked()
                    {
                        ui.data_mut(|data| {
                            data.insert_temp(
                                confirmation,
                                ConfirmDelete {
                                    directory: directory.clone(),
                                    entry: entry.clone(),
                                },
                            )
                        });
                    }
                    if !entry.is_directory()
                        && let Some(size) = entry.size
                    {
                        ui.label(format!("{size} B"));
                    }
                    ui.add(Label::new(display_path(&entry.name)).truncate());
                });
            });
        }
    });
    keep_open
}

fn phase_label(phase: Phase) -> Option<&'static str> {
    Some(match phase {
        Phase::Connecting => "Opening verified SFTP connection…",
        Phase::Listing => "Reading directory…",
        Phase::SelectUpload => "Choose a document to upload",
        Phase::Uploading => "Uploading a new remote file…",
        Phase::Downloading => "Receiving the remote file…",
        Phase::SelectDestination => "Choose where to save the download",
        Phase::SaveDocument => "Writing to the Android document…",
        Phase::ReadingText => "Reading a remote text file…",
        Phase::MakingDirectory => "Waiting for the server to confirm directory creation…",
        Phase::Removing => "Waiting for the server to confirm deletion…",
        Phase::Closed => "File connection closed",
        Phase::Ready => return None,
    })
}
