use android_activity::AndroidApp;
use egui::{Button, ScrollArea, TextEdit, Ui};
use zeroize::Zeroizing;

use crate::services::{
    hosts::{DirectSsh, Endpoint, NewHost, SavedHost},
    workspace::{OpenTab, Program, ZellijMode},
    zellij::Binary,
};

use super::{Field, HostForm, Page, WorkspaceUi};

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
        if let Some(host) = self.client.updated_host.take() {
            self.show_host(ui, Some(host));
        }
        ScrollArea::vertical().show(ui, |ui| {
            self.saved_list(ui);
            ui.separator();
            if let Some(host) = self.selected_host.clone() {
                self.saved_connection(ui, host);
            } else {
                self.quick_connection(ui);
            }
        });
    }

    fn saved_list(&mut self, ui: &mut Ui) {
        ui.heading("Saved machines");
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

    fn saved_connection(&mut self, ui: &mut Ui, host: SavedHost) {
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
        let Some(DirectSsh {
            endpoint,
            remembered,
        }) = &host.ssh
        else {
            ui.label("This machine requires a different connection policy.");
            return;
        };
        ui.label(endpoint.label());
        if *remembered {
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
        let enter_password = !remembered || !self.use_remembered_password;
        if enter_password {
            self.form.password_field(ui);
        }
        self.form.program_fields(ui);
        if ui
            .add_enabled(!self.client.storage_busy(), Button::new("Connect"))
            .clicked()
        {
            match self.form.program() {
                Ok(program) => {
                    let password = enter_password.then(|| self.form.take_password(ui.ctx()));
                    if self.client.connect_saved(host, password, program) {
                        self.enter_workspace();
                    }
                }
                Err(error) => self.client.error = Some(error.into()),
            }
        }
    }

    fn quick_connection(&mut self, ui: &mut Ui) {
        ui.heading("Quick connect");
        input(ui, Field::Host, &mut self.form.host, "SSH host");
        input(ui, Field::Port, &mut self.form.port, "Port");
        input(ui, Field::User, &mut self.form.user, "Username");
        self.form.password_field(ui);
        self.form.program_fields(ui);
        if ui.button("Connect").clicked() {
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
            ui.checkbox(&mut self.form.remember, "Store SSH password on this device");
            if ui
                .add_enabled(!self.client.storage_busy(), Button::new("Save machine"))
                .clicked()
            {
                match self.form.endpoint() {
                    Ok(endpoint) => {
                        if self.form.remember && self.form.password.is_empty() {
                            self.client.error = Some("Enter the password to store".into());
                            return;
                        }
                        let password = self
                            .form
                            .remember
                            .then(|| self.form.take_password(ui.ctx()));
                        if self.client.save_host(NewHost {
                            endpoint,
                            name: self.form.name.clone(),
                            password,
                        }) {
                            self.form.remember = false;
                        }
                    }
                    Err(error) => self.client.error = Some(error.into()),
                }
            }
        });
    }

    fn show_host(&mut self, ui: &Ui, host: Option<SavedHost>) {
        self.selected_host = host;
        self.use_remembered_password = true;
        drop(self.form.take_password(ui.ctx()));
        ui.memory_mut(|memory| {
            if let Some(id) = memory.focused() {
                memory.surrender_focus(id);
            }
        });
    }

    pub fn password_dialog(&mut self, ui: &Ui) {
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
        ui.checkbox(&mut self.zellij, "Remote Zellij");
        if self.zellij {
            input(ui, Field::Session, &mut self.session, "Session name");
            input(
                ui,
                Field::Executable,
                &mut self.executable,
                "Zellij absolute path",
            );
        }
    }

    fn program(&self) -> Result<Program, &'static str> {
        if !self.zellij {
            return Ok(Program::Shell);
        }
        if self.session.trim().is_empty() {
            return Err("Enter a Zellij session name");
        }
        Ok(Program::Zellij {
            binary: Binary::at(self.executable.trim().to_owned())
                .map_err(|_| "Enter an absolute path ending in /zellij")?,
            name: self.session.trim().to_owned(),
            mode: ZellijMode::CreateIfAbsent {
                working_directory: None,
            },
        })
    }

    fn password_field(&mut self, ui: &mut Ui) {
        // The real buffer belongs to the framework editor. egui can copy
        // its edit buffer into an undo snapshot even in password mode.
        let mut masked = "•".repeat(self.password.chars().count());
        ui.add(
            TextEdit::singleline(&mut masked)
                .id(Field::Password.id())
                .hint_text("Password")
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

fn input(ui: &mut Ui, field: Field, text: &mut String, hint: &str) {
    ui.add(
        TextEdit::singleline(text)
            .id(field.id())
            .hint_text(hint)
            .char_limit(field.limit()),
    );
}
