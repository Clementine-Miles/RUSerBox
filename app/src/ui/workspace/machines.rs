use android_activity::AndroidApp;
use egui::{Button, ScrollArea, TextEdit, Ui};
use zeroize::Zeroizing;

use crate::services::{
    hosts::{Endpoint, NewHost, SavedAuth, SavedHost, SavedSsh, edit::parse_tags},
    workspace::{OpenTab, Program, ZellijMode},
    zellij::Binary,
};

use super::{Field, HostForm, Page, TerminalLaunch, WorkspaceUi};

impl WorkspaceUi {
    pub fn machines(&mut self, ui: &mut Ui, app: &AndroidApp) {
        if !self.client.storage_ready() {
            if self.client.storage_busy() {
                ui.label("Unlocking client storage…");
            } else if ui.button("Retry storage").clicked() {
                self.client.unlock_storage(app);
            }
            return;
        }
        self.take_remote_result();
        if let Some(host) = self.client.updated_host.take() {
            self.show_host(ui, Some(host));
        }
        if let Some(id) = self.client.deleted_host.take()
            && self
                .selected_host
                .as_ref()
                .is_some_and(|host| host.id == id)
        {
            self.show_host(ui, None);
        }
        ScrollArea::vertical().show(ui, |ui| {
            self.saved_list(ui);
            ui.separator();
            if let Some(host) = self.selected_host.clone() {
                self.saved_connection(ui, app, host);
            } else {
                self.quick_connection(ui, app);
            }
        });
    }

    fn saved_list(&mut self, ui: &mut Ui) {
        ui.heading("Saved machines");
        self.search_bar(ui);
        let busy = self.client.storage_busy();
        let mut selected = None;
        for host in &self.client.hosts.hosts {
            ui.push_id(&host.id, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let current = self.selected_host.as_ref().is_some_and(|h| h.id == host.id);
                    if ui.selectable_label(current, &host.name).clicked() {
                        selected = Some(host.clone());
                    }
                    if let Some(ssh) = &host.ssh {
                        ui.weak(ssh.endpoint.label());
                    }
                    for tag in &host.tags {
                        ui.weak(format!("#{tag}"));
                    }
                });
            });
        }
        if let Some(host) = selected {
            self.show_host(ui, Some(host));
        }
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(!busy, Button::new("Refresh")).clicked() {
                self.client.load_hosts(self.client.hosts.after.clone());
            }
            if self.client.hosts.after.is_some()
                && ui.add_enabled(!busy, Button::new("First page")).clicked()
            {
                self.client.load_hosts(None);
            }
            if let Some(next) = &self.client.hosts.next
                && ui.add_enabled(!busy, Button::new("Next page")).clicked()
            {
                self.client.load_hosts(Some(next.clone()));
            }
        });
    }

    fn saved_connection(&mut self, ui: &mut Ui, app: &AndroidApp, host: SavedHost) {
        let quick = ui
            .horizontal_wrapped(|ui| {
                ui.heading(&host.name);
                ui.button("Quick connect").clicked()
            })
            .inner;
        if quick {
            self.show_host(ui, None);
            return;
        }
        if self
            .form
            .editing
            .as_ref()
            .is_some_and(|editing| editing.id == host.id)
        {
            self.edit_form(ui, app, &host);
            return;
        }
        self.host_actions(ui, &host);
        let Some(SavedSsh {
            endpoint,
            authentication,
        }) = &host.ssh
        else {
            ui.label("This machine requires a different connection policy.");
            return;
        };
        ui.label(endpoint.label());
        if matches!(authentication, SavedAuth::Password { remembered: true }) {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .checkbox(&mut self.use_remembered_password, "Use stored SSH password")
                    .changed()
                {
                    drop(self.form.take_password(ui.ctx()));
                }
                if ui
                    .add_enabled(!self.client.storage_busy(), Button::new("Forget password"))
                    .clicked()
                {
                    self.forget_host = Some(host.clone());
                }
            });
        }
        match authentication {
            SavedAuth::PrivateKey => {
                ui.label("Stored SSH private key");
                self.form
                    .password_field(ui, "Key passphrase (if encrypted)");
            }
            SavedAuth::Password { remembered } if !remembered || !self.use_remembered_password => {
                self.form.password_field(ui, "Password");
            }
            _ => {}
        }
        self.remembered_sessions(ui, &host);
        self.remote_zellij(ui, &host);
        self.server_admin(ui, &host);
        self.port_forwarding(ui, &host);
        self.form.program_fields(ui);
        if ui
            .add_enabled(!self.client.storage_busy(), Button::new("Connect"))
            .clicked()
        {
            match self.form.program() {
                Ok(program) => {
                    let password = self.take_saved_secret(ui.ctx(), *authentication);
                    if self.client.connect_saved(host, password, program) {
                        self.enter_workspace();
                    }
                }
                Err(error) => self.client.error = Some(error.into()),
            }
        }
    }

    pub(crate) fn can_open_saved_files(&self) -> bool {
        !self.client.storage_busy()
            && self
                .selected_host
                .as_ref()
                .is_some_and(|host| host.ssh.is_some())
    }

    pub(crate) fn selected_file_login(
        &mut self,
        ctx: &egui::Context,
    ) -> Option<(SavedHost, Option<Zeroizing<String>>)> {
        if !self.can_open_saved_files() {
            return None;
        }
        let host = self.selected_host.clone()?;
        let authentication = host.ssh.as_ref()?.authentication;
        let secret = self.take_saved_secret(ctx, authentication);
        Some((host, secret))
    }

    pub(super) fn take_saved_secret(
        &mut self,
        ctx: &egui::Context,
        authentication: SavedAuth,
    ) -> Option<Zeroizing<String>> {
        let secret = self.form.take_password(ctx);
        match authentication {
            SavedAuth::PrivateKey => (!secret.is_empty()).then_some(secret),
            SavedAuth::Password { remembered: true } if self.use_remembered_password => None,
            SavedAuth::Password { .. } => Some(secret),
        }
    }

    fn quick_connection(&mut self, ui: &mut Ui, app: &AndroidApp) {
        ui.heading("Quick connect");
        input(ui, Field::Host, &mut self.form.host, "SSH host");
        input(ui, Field::Port, &mut self.form.port, "Port");
        input(ui, Field::User, &mut self.form.user, "Username");
        self.form.password_field(ui, "Password");
        self.form.program_fields(ui);
        if !self.form.jumps.is_empty() {
            ui.label("Save the machine to connect through its jump route.");
        }
        if ui
            .add_enabled(self.form.jumps.is_empty(), Button::new("Connect"))
            .clicked()
        {
            match self
                .form
                .endpoint()
                .and_then(|endpoint| self.form.program().map(|program| (endpoint, program)))
            {
                Ok((endpoint, program)) => {
                    let name = endpoint.host.address().to_owned();
                    let login = endpoint.login(self.form.take_password(ui.ctx()));
                    if self
                        .client
                        .open_tab(name, OpenTab::interactive(login, program))
                    {
                        self.enter_workspace();
                    }
                }
                Err(error) => self.client.error = Some(error.into()),
            }
        }
        ui.collapsing("Save machine", |ui| {
            input(
                ui,
                Field::Name,
                &mut self.form.name,
                "Display name (optional)",
            );
            input(
                ui,
                Field::Tags,
                &mut self.form.tags,
                "Tags, separated by commas",
            );
            self.jump_choices(ui);
            ui.checkbox(&mut self.form.remember, "Store SSH password on this device");
            let busy = self.client.storage_busy();
            let (save, import) = ui
                .horizontal_wrapped(|ui| {
                    let save = ui.add_enabled(!busy, Button::new("Save machine")).clicked();
                    let import = ui
                        .add_enabled(!busy, Button::new("Save with key file…"))
                        .clicked();
                    (save, import)
                })
                .inner;
            if save || import {
                match self
                    .form
                    .endpoint()
                    .and_then(|endpoint| parse_tags(&self.form.tags).map(|tags| (endpoint, tags)))
                {
                    Ok((endpoint, tags)) => {
                        if save && self.form.remember && self.form.password.is_empty() {
                            self.client.error = Some("Enter the password to store".into());
                            return;
                        }
                        let secret = self.form.take_password(ui.ctx());
                        let host = NewHost {
                            endpoint,
                            name: self.form.name.clone(),
                            tags,
                            password: (save && self.form.remember).then_some(secret),
                            jumps: self.form.jumps.iter().map(|(id, _)| id.clone()).collect(),
                        };
                        let accepted = if import {
                            self.client.save_host_with_key(app, host)
                        } else {
                            self.client.save_host(host)
                        };
                        if accepted {
                            self.form.remember = false;
                            self.form.tags.clear();
                        }
                    }
                    Err(error) => self.client.error = Some(error.into()),
                }
            }
        });
    }

    pub(super) fn jump_choices(&mut self, ui: &mut Ui) {
        ui.collapsing("SSH jump route", |ui| {
            ui.label("Add saved machines in connection order, starting with the first server this device can reach.");
            ui.label("Each jump requires a saved password or a private key without a passphrase.");
            let mut remove = None;
            for (index, (id, name)) in self.form.jumps.iter().enumerate() {
                ui.push_id(id, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("{}. {name}", index + 1));
                        if ui.button("Remove").clicked() {
                            remove = Some(index);
                        }
                    });
                });
            }
            if let Some(index) = remove {
                self.form.jumps.remove(index);
            }
            for host in &self.client.hosts.hosts {
                let Some(ssh) = &host.ssh else { continue };
                if !matches!(ssh.authentication, SavedAuth::Password { remembered: true } | SavedAuth::PrivateKey) {
                    continue;
                }
                if self.form.jumps.iter().any(|(id, _)| id == &host.id)
                    || self.form.editing.as_ref().is_some_and(|editing| editing.id == host.id)
                {
                    continue;
                }
                let available = self.form.jumps.len() < ruserbox_storage::MAX_SSH_ROUTE_HOPS;
                ui.push_id((&host.id, "jump"), |ui| {
                    if ui.add_enabled(available, Button::new(format!("Add {}", host.name))).clicked() {
                        self.form.jumps.push((host.id.clone(), host.name.clone()));
                    }
                });
            }
        });
    }

    fn show_host(&mut self, ui: &Ui, host: Option<SavedHost>) {
        if self.form.editing.is_some() {
            self.cancel_edit(ui.ctx());
        }
        if let Some(host) = &host
            && host.ssh.is_some()
        {
            // Best effort: a busy storage worker leaves the list unloaded.
            self.client.load_details(host.id.clone());
        }
        self.selected_host = host;
        self.use_remembered_password = true;
        drop(self.form.take_password(ui.ctx()));
        ui.memory_mut(|memory| {
            if let Some(id) = memory.focused() {
                memory.surrender_focus(id);
            }
        });
    }

    pub(super) fn password_dialog(&mut self, ui: &Ui) {
        let Some(host) = &self.forget_host else {
            return;
        };
        let response =
            egui::Modal::new(egui::Id::new("forget_ssh_password")).show(ui.ctx(), |ui| {
                ui.heading("Forget saved SSH password?");
                ui.label(&host.name);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        Some(false)
                    } else if ui
                        .add_enabled(!self.client.storage_busy(), Button::new("Forget"))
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
            let host = self.forget_host.take().unwrap();
            self.client.forget_password(host);
        } else if response.inner == Some(false) || response.should_close() {
            self.forget_host = None;
        }
    }

    fn enter_workspace(&mut self) {
        self.page = Page::Workspace;
        self.clear_modifiers();
        self.client.observe(true);
    }
}

impl HostForm {
    fn endpoint(&self) -> Result<Endpoint, &'static str> {
        let port = self.port.trim().parse().map_err(|_| "Invalid SSH port")?;
        Endpoint::new("quick-connect", &self.host, port, &self.user)
    }

    fn program_fields(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.launch, TerminalLaunch::Shell, "Shell");
            ui.selectable_value(
                &mut self.launch,
                TerminalLaunch::AttachZellij,
                "Attach to Zellij",
            );
            ui.selectable_value(
                &mut self.launch,
                TerminalLaunch::CreateZellij,
                "Attach or create Zellij",
            );
        });
        if self.launch == TerminalLaunch::Shell {
            return;
        }
        input(ui, Field::Session, &mut self.session, "Session name");
        input(
            ui,
            Field::Executable,
            &mut self.executable,
            "Zellij absolute path",
        );
        if self.launch == TerminalLaunch::CreateZellij {
            input(
                ui,
                Field::WorkingDirectory,
                &mut self.working_directory,
                "Working directory (optional absolute path)",
            );
        }
    }

    fn program(&self) -> Result<Program, &'static str> {
        let mode = match self.launch {
            TerminalLaunch::Shell => return Ok(Program::Shell),
            TerminalLaunch::AttachZellij => ZellijMode::Existing,
            TerminalLaunch::CreateZellij => ZellijMode::CreateIfAbsent {
                working_directory: (!self.working_directory.is_empty())
                    .then(|| self.working_directory.clone()),
            },
        };
        if self.session.trim().is_empty() {
            return Err("Enter a Zellij session name");
        }
        Ok(Program::Zellij {
            binary: Binary::at(self.executable.trim().to_owned())
                .map_err(|_| "Enter an absolute path ending in /zellij")?,
            name: self.session.clone(),
            mode,
        })
    }

    pub(super) fn password_field(&mut self, ui: &mut Ui, hint: &str) {
        // The real buffer belongs to the framework editor. egui can copy
        // its edit buffer into an undo snapshot even in password mode.
        let mut masked = "•".repeat(self.password.chars().count());
        ui.add(
            TextEdit::singleline(&mut masked)
                .id(Field::Password.id())
                .hint_text(hint)
                .password(true)
                .char_limit(Field::Password.limit()),
        );
    }

    pub(super) fn take_password(&mut self, ctx: &egui::Context) -> Zeroizing<String> {
        let id = Field::Password.id();
        if let Some(mut state) = TextEdit::load_state(ctx, id) {
            state.clear_undoer();
            TextEdit::store_state(ctx, id, state);
        }
        ctx.memory_mut(|memory| memory.surrender_focus(id));
        std::mem::take(&mut self.password)
    }
}

pub(super) fn input(ui: &mut Ui, field: Field, text: &mut String, hint: &str) {
    ui.add(
        TextEdit::singleline(text)
            .id(field.id())
            .hint_text(hint)
            .char_limit(field.limit()),
    );
}
