//! Saved machine search, editing, deletion, trust replacement and
//! remembered Zellij sessions.

use android_activity::AndroidApp;
use egui::{Button, Ui};

use crate::services::hosts::{
    Endpoint, SavedAuth, SavedHost,
    edit::{AuthChange, HostDraft, HostFilter, parse_tags},
};

use super::{Field, TerminalLaunch, WorkspaceUi, machines::input};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EditAuth {
    Keep,
    Prompt,
    StorePassword,
    ImportKey,
}

impl WorkspaceUi {
    pub(super) fn search_bar(&mut self, ui: &mut Ui) {
        let busy = self.client.storage_busy();
        ui.horizontal_wrapped(|ui| {
            input(
                ui,
                Field::Filter,
                &mut self.form.filter,
                "Search, or tag:name",
            );
            if ui.add_enabled(!busy, Button::new("Search")).clicked() {
                self.client.host_filter = HostFilter::parse(&self.form.filter);
                self.client.load_hosts(None);
            }
            if !self.client.host_filter.is_empty()
                && ui.add_enabled(!busy, Button::new("Clear")).clicked()
            {
                self.form.filter.clear();
                self.client.host_filter = HostFilter::default();
                self.client.load_hosts(None);
            }
        });
    }

    /// Edit, delete and trust controls for the selected machine.
    pub(super) fn host_actions(&mut self, ui: &mut Ui, host: &SavedHost) {
        let busy = self.client.storage_busy();
        ui.horizontal_wrapped(|ui| {
            if host.ssh.is_some() && ui.add_enabled(!busy, Button::new("Edit")).clicked() {
                self.begin_edit(ui.ctx(), host);
            }
            if ui.add_enabled(!busy, Button::new("Delete")).clicked() {
                self.delete_host = Some(host.clone());
            }
            if host.ssh.is_some()
                && ui
                    .add_enabled(!busy, Button::new("Review pinned host keys"))
                    .clicked()
            {
                self.client.review_trust(host.clone());
            }
        });
        if !host.tags.is_empty() {
            ui.weak(format!("Tags: {}", host.tags.join(", ")));
        }
    }

    pub(super) fn remembered_sessions(&mut self, ui: &mut Ui, host: &SavedHost) {
        let Some((owner, sessions)) = &self.client.sessions else {
            return;
        };
        if owner != &host.id || sessions.is_empty() {
            return;
        }
        let busy = self.client.storage_busy();
        let mut chosen = None;
        let mut forget = None;
        ui.collapsing("Remembered Zellij sessions", |ui| {
            ui.label("Reattach through a new verified SSH connection.");
            for session in sessions {
                ui.push_id(&session.session, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(&session.session);
                        if let Some(dir) = &session.working_directory {
                            ui.weak(dir);
                        }
                        if ui.button("Use").clicked() {
                            chosen = Some(session.session.clone());
                        }
                        if ui.add_enabled(!busy, Button::new("Forget")).clicked() {
                            forget = Some(session.session.clone());
                        }
                    });
                });
            }
        });
        if let Some(name) = chosen {
            self.form.launch = TerminalLaunch::AttachZellij;
            self.form.session = name;
        }
        if let Some(name) = forget {
            self.client.forget_session(host.id.clone(), name);
        }
    }

    fn begin_edit(&mut self, ctx: &egui::Context, host: &SavedHost) {
        let Some(ssh) = &host.ssh else {
            return;
        };
        drop(self.form.take_password(ctx));
        self.form.name = host.name.clone();
        self.form.tags = host.tags.join(", ");
        self.form.host = ssh.endpoint.host.address().to_owned();
        self.form.port = ssh.endpoint.host.port().to_string();
        self.form.user = ssh.endpoint.user.clone();
        self.form.jumps = host
            .jumps
            .iter()
            .map(|id| {
                let name = self
                    .client
                    .hosts
                    .hosts
                    .iter()
                    .find(|known| &known.id == id)
                    .map_or_else(|| id.clone(), |known| known.name.clone());
                (id.clone(), name)
            })
            .collect();
        self.form.edit_auth = EditAuth::Keep;
        self.form.editing = Some(host.clone());
    }

    pub(super) fn cancel_edit(&mut self, ctx: &egui::Context) {
        self.form.editing = None;
        self.form.jumps.clear();
        self.form.tags.clear();
        drop(self.form.take_password(ctx));
    }

    /// The edit form replaces the connection controls while it is open.
    pub(super) fn edit_form(&mut self, ui: &mut Ui, app: &AndroidApp, host: &SavedHost) {
        ui.label("Edit saved machine");
        input(ui, Field::Name, &mut self.form.name, "Display name");
        input(ui, Field::Host, &mut self.form.host, "SSH host");
        input(ui, Field::Port, &mut self.form.port, "Port");
        input(ui, Field::User, &mut self.form.user, "Username");
        input(
            ui,
            Field::Tags,
            &mut self.form.tags,
            "Tags, separated by commas",
        );
        ui.label("Changing the host or port forgets its pinned host keys.");
        let current = host.ssh.as_ref().map(|ssh| ssh.authentication);
        ui.horizontal_wrapped(|ui| {
            let keep = match current {
                Some(SavedAuth::PrivateKey) => "Keep stored key",
                Some(SavedAuth::Password { remembered: true }) => "Keep stored password",
                _ => "Keep authentication",
            };
            ui.selectable_value(&mut self.form.edit_auth, EditAuth::Keep, keep);
            ui.selectable_value(&mut self.form.edit_auth, EditAuth::Prompt, "Ask each time");
            ui.selectable_value(
                &mut self.form.edit_auth,
                EditAuth::StorePassword,
                "Store new password",
            );
            ui.selectable_value(
                &mut self.form.edit_auth,
                EditAuth::ImportKey,
                "Import key file",
            );
        });
        if self.form.edit_auth == EditAuth::StorePassword {
            self.form.password_field(ui, "New SSH password");
        }
        self.jump_choices(ui);
        let busy = self.client.storage_busy();
        let (save, cancel) = ui
            .horizontal_wrapped(|ui| {
                let save = ui.add_enabled(!busy, Button::new("Save changes")).clicked();
                (save, ui.button("Cancel").clicked())
            })
            .inner;
        if cancel {
            self.cancel_edit(ui.ctx());
            return;
        }
        if !save {
            return;
        }
        let draft = match self.draft(ui.ctx(), host) {
            Ok(draft) => draft,
            Err(error) => {
                self.client.error = Some(error.into());
                return;
            }
        };
        let accepted = if self.form.edit_auth == EditAuth::ImportKey {
            self.client.update_host_with_key(app, host.clone(), draft)
        } else {
            self.client.update_host(host.clone(), draft)
        };
        if accepted {
            self.form.editing = None;
            self.form.jumps.clear();
        }
    }

    fn draft(&mut self, ctx: &egui::Context, host: &SavedHost) -> Result<HostDraft, &'static str> {
        let port = self
            .form
            .port
            .trim()
            .parse()
            .map_err(|_| "Invalid SSH port")?;
        let endpoint = Endpoint::new(&host.id, &self.form.host, port, &self.form.user)?;
        let tags = parse_tags(&self.form.tags)?;
        let authentication = match self.form.edit_auth {
            EditAuth::Keep => AuthChange::Keep,
            EditAuth::Prompt => AuthChange::PromptPassword,
            EditAuth::StorePassword => {
                if self.form.password.is_empty() {
                    return Err("Enter the password to store");
                }
                AuthChange::StorePassword(self.form.take_password(ctx))
            }
            // Replaced with the selected document's contents on the storage worker.
            EditAuth::ImportKey => AuthChange::Keep,
        };
        Ok(HostDraft {
            endpoint,
            name: self.form.name.clone(),
            tags,
            authentication,
            jumps: Some(self.form.jumps.iter().map(|(id, _)| id.clone()).collect()),
        })
    }

    /// Confirmation dialogs for destructive saved-machine operations.
    pub fn machine_dialogs(&mut self, ui: &Ui) {
        self.password_dialog(ui);
        self.delete_dialog(ui);
        self.trust_dialog(ui);
        self.terminate_dialog(ui);
        self.service_action_dialog(ui);
        if let Some(notice) = self.client.notice.clone() {
            let response = egui::Modal::new(egui::Id::new("machine_notice")).show(ui.ctx(), |ui| {
                ui.label(notice);
                ui.button("OK").clicked()
            });
            if response.inner || response.should_close() {
                self.client.notice = None;
            }
        }
    }

    fn delete_dialog(&mut self, ui: &Ui) {
        let Some(host) = &self.delete_host else {
            return;
        };
        let busy = self.client.storage_busy();
        let response = egui::Modal::new(egui::Id::new("delete_machine")).show(ui.ctx(), |ui| {
            ui.heading("Delete saved machine?");
            ui.label(&host.name);
            ui.label(
                "Its port forwards, pinned host keys, remembered Zellij sessions and \
                 credentials used by no other machine are removed. Remote sessions keep running.",
            );
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    Some(false)
                } else if ui.add_enabled(!busy, Button::new("Delete")).clicked() {
                    Some(true)
                } else {
                    None
                }
            })
            .inner
        });
        if response.inner == Some(true) {
            let host = self.delete_host.take().unwrap();
            if self.selected_host.as_ref().is_some_and(|s| s.id == host.id) {
                self.selected_host = None;
                self.form.editing = None;
            }
            self.client.delete_host(host);
        } else if response.inner == Some(false) || response.should_close() {
            self.delete_host = None;
        }
    }

    fn trust_dialog(&mut self, ui: &Ui) {
        let Some(review) = &self.client.trust_review else {
            return;
        };
        let busy = self.client.storage_busy();
        let response = egui::Modal::new(egui::Id::new("replace_trust")).show(ui.ctx(), |ui| {
            ui.heading("Pinned host keys");
            ui.label(&review.host.name);
            if review.fingerprints.is_empty() {
                ui.label("No host key is pinned. The next connection asks for confirmation.");
                return ui.button("Close").clicked().then_some(false);
            }
            for (algorithm, fingerprint) in &review.fingerprints {
                ui.label(format!("{algorithm}  {fingerprint}"));
            }
            ui.label(
                "Forget these keys only after the server administrator confirms that the \
                 host key changed. The next connection shows the new fingerprint for \
                 confirmation.",
            );
            ui.horizontal(|ui| {
                if ui.button("Keep").clicked() {
                    Some(false)
                } else if ui
                    .add_enabled(!busy, Button::new("Forget pinned keys"))
                    .clicked()
                {
                    Some(true)
                } else {
                    None
                }
            })
            .inner
        });
        if response.inner == Some(true) {
            self.client.replace_trust();
        } else if response.inner == Some(false) || response.should_close() {
            self.client.trust_review = None;
        }
    }
}
