//! Saved local-forward rules and their loopback listeners.

use egui::{Button, Ui};

use crate::services::{forwards, hosts::SavedHost};

use super::{Field, WorkspaceUi, machines::input};

#[derive(Default)]
pub(super) struct ForwardForm {
    pub name: String,
    pub local_port: String,
    pub destination: String,
    pub destination_port: String,
}

impl WorkspaceUi {
    pub(super) fn port_forwarding(&mut self, ui: &mut Ui, host: &SavedHost) {
        let Some(forwards) = &self.client.forwards else {
            return;
        };
        if forwards.host_id != host.id {
            return;
        }
        let rules = forwards.rules.clone();
        let unsupported = forwards.unsupported.clone();
        let busy = self.client.storage_busy();
        ui.collapsing("Port forwarding", |ui| {
            ui.label(
                "A started forward listens on this device's loopback address. Any app on \
                 this device can connect to it while it runs.",
            );
            let mut start = None;
            let mut stop = None;
            let mut delete = None;
            for rule in &rules {
                ui.push_id(&rule.id, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(&rule.name);
                        ui.weak(rule.label());
                        match self.client.forward_status(&rule.id) {
                            Some(status) => {
                                ui.label(status);
                                if ui.button("Stop").clicked() {
                                    stop = Some(rule.id.clone());
                                }
                            }
                            None => {
                                if ui.add_enabled(!busy, Button::new("Start")).clicked() {
                                    start = Some(rule.clone());
                                }
                            }
                        }
                        if ui.add_enabled(!busy, Button::new("Delete")).clicked() {
                            delete = Some(rule.id.clone());
                        }
                    });
                });
            }
            for rule in &unsupported {
                ui.weak(format!(
                    "{} ({} forwarding is kept but does not run on Android)",
                    rule.name, rule.kind
                ));
            }
            if let Some(rule) = start
                && let Some(authentication) = host.ssh.as_ref().map(|ssh| ssh.authentication)
            {
                let secret = self.take_saved_secret(ui.ctx(), authentication);
                self.client.start_forward(host.clone(), secret, rule);
            }
            if let Some(id) = stop {
                self.client.stop_forward(&id);
            }
            if let Some(id) = delete {
                self.client.delete_forward(host.id.clone(), id);
            }
            ui.separator();
            ui.label("New local forward");
            input(
                ui,
                Field::ForwardName,
                &mut self.form.forward.name,
                "Name (optional)",
            );
            input(
                ui,
                Field::ForwardLocal,
                &mut self.form.forward.local_port,
                "Local port (empty for automatic)",
            );
            input(
                ui,
                Field::ForwardHost,
                &mut self.form.forward.destination,
                "Destination host, as the server resolves it",
            );
            input(
                ui,
                Field::ForwardPort,
                &mut self.form.forward.destination_port,
                "Destination port",
            );
            if ui.add_enabled(!busy, Button::new("Add forward")).clicked() {
                let form = &self.form.forward;
                match forwards::parse(
                    &host.id,
                    &form.name,
                    &form.local_port,
                    &form.destination,
                    &form.destination_port,
                ) {
                    Ok(rule) => {
                        if self.client.add_forward(rule) {
                            self.form.forward = ForwardForm::default();
                        }
                    }
                    Err(error) => self.client.error = Some(error.into()),
                }
            }
        });
    }
}
