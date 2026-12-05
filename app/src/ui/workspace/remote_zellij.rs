//! Remote Zellij discovery, listing and explicit termination for a saved machine.

use egui::{Button, Ui};

use crate::services::{
    hosts::SavedHost,
    remote::{Outcome, Request},
    zellij::Binary,
};

use super::{TerminalLaunch, WorkspaceUi};

impl WorkspaceUi {
    /// Apply a finished remote operation for the selected machine.
    pub(super) fn take_remote_result(&mut self) {
        let Some((host_id, result)) = self.client.remote_result.take() else {
            return;
        };
        match result {
            Ok(Outcome::ZellijFound(Some(binary))) => {
                self.form.executable = binary.path().to_owned();
            }
            Ok(Outcome::ZellijFound(None)) => {
                self.client.notice = Some("Zellij was not found in the remote login PATH".into());
            }
            Ok(Outcome::ZellijSessions(names)) => self.remote_sessions = Some((host_id, names)),
            Ok(Outcome::ZellijTerminated(name)) => {
                if let Some((owner, names)) = &mut self.remote_sessions
                    && owner == &host_id
                {
                    names.retain(|known| known != &name);
                }
                self.client.forget_session(host_id, name.clone());
                self.client.notice = Some(format!("Ended remote Zellij session {name}"));
            }
            Ok(Outcome::Status(summary)) => self.take_status(&host_id, *summary),
            Ok(Outcome::Services(services)) => self.take_services(&host_id, *services),
            Ok(Outcome::ServiceDone(unit, action)) => self.service_done(unit, action),
            Ok(Outcome::Guests(guests)) => self.take_guests(&host_id, guests),
            Ok(Outcome::GuestPowered(name, action)) => {
                self.client.notice = Some(format!(
                    "libvirt accepted {action:?} for {name}. List guests again to see its state"
                ));
            }
            Err(error) => self.client.error = Some(error),
        }
    }

    pub(super) fn remote_zellij(&mut self, ui: &mut Ui, host: &SavedHost) {
        let busy = self.client.storage_busy() || self.client.remote_busy();
        ui.collapsing("Remote Zellij", |ui| {
            ui.label("Uses the credential above over a reused verified connection.");
            let (find, list) = ui
                .horizontal_wrapped(|ui| {
                    (
                        ui.add_enabled(!busy, Button::new("Find Zellij")).clicked(),
                        ui.add_enabled(!busy, Button::new("List sessions"))
                            .clicked(),
                    )
                })
                .inner;
            if find {
                self.run_remote(ui.ctx(), host, Request::ZellijFind);
            }
            if list {
                match self.binary() {
                    Ok(binary) => self.run_remote(ui.ctx(), host, Request::ZellijList(binary)),
                    Err(error) => self.client.error = Some(error.into()),
                }
            }
            let Some((owner, names)) = &self.remote_sessions else {
                return;
            };
            if owner != &host.id {
                return;
            }
            if names.is_empty() {
                ui.label("No live sessions.");
            }
            let mut chosen = None;
            let mut end = None;
            for name in names {
                ui.push_id(name, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(name);
                        if ui.button("Use").clicked() {
                            chosen = Some(name.clone());
                        }
                        if ui.add_enabled(!busy, Button::new("End session…")).clicked() {
                            end = Some(name.clone());
                        }
                    });
                });
            }
            if let Some(name) = chosen {
                self.form.launch = TerminalLaunch::AttachZellij;
                self.form.session = name;
            }
            if let Some(name) = end {
                self.terminate_session = Some((host.clone(), name));
            }
        });
    }

    fn binary(&self) -> Result<Binary, &'static str> {
        Binary::at(self.form.executable.trim().to_owned())
            .map_err(|_| "Enter an absolute path ending in /zellij, or use Find Zellij")
    }

    fn run_remote(&mut self, ctx: &egui::Context, host: &SavedHost, request: Request) {
        let Some(authentication) = host.ssh.as_ref().map(|ssh| ssh.authentication) else {
            return;
        };
        let secret = self.take_saved_secret(ctx, authentication);
        self.client.remote(host.clone(), secret, request);
    }

    /// Ending a session is explicit: it stops every program in it.
    pub(super) fn terminate_dialog(&mut self, ui: &Ui) {
        let Some((host, name)) = &self.terminate_session else {
            return;
        };
        let busy = self.client.storage_busy() || self.client.remote_busy();
        let response = egui::Modal::new(egui::Id::new("terminate_zellij")).show(ui.ctx(), |ui| {
            ui.heading("End remote Zellij session?");
            ui.label(format!("{name} on {}", host.name));
            ui.label("Every program running in the session stops.");
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    Some(false)
                } else if ui.add_enabled(!busy, Button::new("End session")).clicked() {
                    Some(true)
                } else {
                    None
                }
            })
            .inner
        });
        if response.inner == Some(true) {
            let (host, name) = self.terminate_session.take().unwrap();
            match self.binary() {
                Ok(binary) => {
                    self.run_remote(ui.ctx(), &host, Request::ZellijTerminate(binary, name))
                }
                Err(error) => self.client.error = Some(error.into()),
            }
        } else if response.inner == Some(false) || response.should_close() {
            self.terminate_session = None;
        }
    }
}
