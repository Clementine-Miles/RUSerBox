//! Status and services of a saved machine, read through the shared parsers.

use egui::{Button, Ui};
use sbm_parser::libvirt::{Guest, PowerAction};
use sbm_parser::service::{ServiceAction, ServiceManagerType, ServiceUnit};

use crate::services::{
    admin::{MAX_SHOWN_DISKS, Services, StatusSummary},
    hosts::SavedHost,
    remote::Request,
};

use super::WorkspaceUi;

/// Units listed before "Show all".
const SHOWN_UNITS: usize = 40;

#[derive(Default)]
pub(super) struct ServerView {
    host_id: String,
    status: Option<StatusSummary>,
    /// CPU use between the last two readings.
    cpu_percent: Option<f64>,
    services: Option<Services>,
    guests: Option<Vec<Guest>>,
    show_all: bool,
}

pub(super) enum PendingAction {
    Service {
        host: SavedHost,
        manager: ServiceManagerType,
        unit: ServiceUnit,
        action: ServiceAction,
    },
    Guest {
        host: SavedHost,
        guest: Guest,
        action: PowerAction,
    },
}

impl PendingAction {
    fn host(&self) -> &SavedHost {
        match self {
            Self::Service { host, .. } | Self::Guest { host, .. } => host,
        }
    }

    fn request(self) -> Request {
        match self {
            Self::Service {
                manager,
                unit,
                action,
                ..
            } => Request::ServiceAction(manager, Box::new(unit), action),
            Self::Guest { guest, action, .. } => Request::GuestPower(Box::new(guest), action),
        }
    }

    /// The dialog's title and the cautions that apply.
    fn describe(&self) -> (String, Vec<&'static str>) {
        match self {
            Self::Service {
                manager,
                unit,
                action,
                ..
            } => {
                let mut notes = Vec::new();
                if action.destructive() {
                    notes.push("This can interrupt whatever the unit is serving.");
                }
                if manager.needs_root(unit) {
                    notes.push("Runs as root, through sudo without a password prompt.");
                }
                (
                    format!("{} {}?", capitalized(action.as_str()), unit.full_name),
                    notes,
                )
            }
            Self::Guest { guest, action, .. } => (
                format!("{action:?} guest {}?", guest.name),
                if action.destructive() {
                    vec!["Force stop discards the guest's unsaved state, like pulling the plug."]
                } else {
                    Vec::new()
                },
            ),
        }
    }
}

impl WorkspaceUi {
    fn server_view(&mut self, host_id: &str) -> &mut ServerView {
        if self.server.host_id != host_id {
            self.server = ServerView {
                host_id: host_id.to_owned(),
                ..ServerView::default()
            };
        }
        &mut self.server
    }

    pub(super) fn take_status(&mut self, host_id: &str, summary: StatusSummary) {
        let view = self.server_view(host_id);
        view.cpu_percent = view
            .status
            .as_ref()
            .and_then(|earlier| summary.cpu_percent_since(earlier));
        view.status = Some(summary);
    }

    pub(super) fn take_guests(&mut self, host_id: &str, guests: Vec<Guest>) {
        self.server_view(host_id).guests = Some(guests);
    }

    pub(super) fn take_services(&mut self, host_id: &str, services: Services) {
        self.server_view(host_id).services = Some(services);
    }

    pub(super) fn server_admin(&mut self, ui: &mut Ui, host: &SavedHost) {
        let busy = self.client.storage_busy() || self.client.remote_busy();
        ui.collapsing("Server", |ui| {
            let (status, services, guests) = ui
                .horizontal_wrapped(|ui| {
                    (
                        ui.add_enabled(!busy, Button::new("Read status")).clicked(),
                        ui.add_enabled(!busy, Button::new("List services"))
                            .clicked(),
                        ui.add_enabled(!busy, Button::new("List guests")).clicked(),
                    )
                })
                .inner;
            if guests {
                self.run_admin(ui.ctx(), host, Request::Guests);
            }
            if status {
                self.run_admin(ui.ctx(), host, Request::Status);
            }
            if services {
                // Keep the manager the person chose, if they chose one.
                let preferred = self
                    .server_view(&host.id)
                    .services
                    .as_ref()
                    .map(|services| services.manager.clone());
                self.run_admin(ui.ctx(), host, Request::Services(preferred));
            }
            let view = self.server_view(&host.id);
            if let Some(summary) = &view.status {
                status_lines(ui, summary, view.cpu_percent);
            }
            let mut power = None;
            if let Some(guests) = &view.guests {
                ui.separator();
                ui.label(format!("libvirt guests — {}", guests.len()));
                for guest in guests {
                    ui.push_id(&guest.id, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(&guest.name);
                            ui.weak(format!("{:?}", guest.state).to_lowercase());
                            for action in &guest.actions {
                                if ui
                                    .add_enabled(!busy, Button::new(format!("{action:?}…")))
                                    .clicked()
                                {
                                    power = Some((guest.clone(), *action));
                                }
                            }
                        });
                    });
                }
            }
            if let Some((guest, action)) = power {
                self.service_action = Some(PendingAction::Guest {
                    host: host.clone(),
                    guest,
                    action,
                });
                return;
            }
            let view = self.server_view(&host.id);
            let Some(services) = &view.services else {
                return;
            };
            let manager = services.manager.kind;
            let mut chosen = None;
            let mut switch = None;
            ui.separator();
            ui.label(format!(
                "{} — {} units",
                services.description,
                services.listing.units.len()
            ));
            if services.available.len() > 1 {
                // Several managers coexist (a Dinit user instance beside
                // systemd, s6-rc over s6): the person picks which to list.
                ui.horizontal_wrapped(|ui| {
                    ui.weak("Also on this machine:");
                    for other in services
                        .available
                        .iter()
                        .filter(|other| **other != services.manager)
                    {
                        let label = match &other.location {
                            Some(location) => format!("{} ({location})", other.kind.display_name()),
                            None => other.kind.display_name().to_owned(),
                        };
                        if ui.add_enabled(!busy, Button::new(label)).clicked() {
                            switch = Some(other.clone());
                        }
                    }
                });
            }
            if let Some(detail) = &services.listing.detail {
                ui.weak(detail);
            } else if services.listing.notice.is_some() {
                ui.weak("Part of the listing is unavailable");
            }
            let mut units: Vec<&ServiceUnit> = services.listing.units.iter().collect();
            units.sort_by(|a, b| sbm_parser::service::compare_services(a, b));
            let shown = if view.show_all {
                units.len()
            } else {
                SHOWN_UNITS
            };
            for unit in units.iter().take(shown) {
                ui.push_id(unit.key(), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let state = format!("{:?}", unit.state).to_lowercase();
                        if unit.needs_attention {
                            ui.colored_label(ui.visuals().warn_fg_color, &unit.full_name);
                        } else {
                            ui.label(&unit.full_name);
                        }
                        ui.weak(state);
                        for action in &unit.actions {
                            if ui
                                .add_enabled(!busy, Button::new(format!("{}…", action.as_str())))
                                .clicked()
                            {
                                chosen = Some(((*unit).clone(), *action));
                            }
                        }
                    });
                });
            }
            if units.len() > shown && ui.button(format!("Show all {}", units.len())).clicked() {
                view.show_all = true;
            }
            if let Some(other) = switch {
                self.run_admin(ui.ctx(), host, Request::Services(Some(other)));
                return;
            }
            if let Some((unit, action)) = chosen {
                self.service_action = Some(PendingAction::Service {
                    host: host.clone(),
                    manager,
                    unit,
                    action,
                });
            }
        });
    }

    fn run_admin(&mut self, ctx: &egui::Context, host: &SavedHost, request: Request) {
        let Some(authentication) = host.ssh.as_ref().map(|ssh| ssh.authentication) else {
            return;
        };
        let secret = self.take_saved_secret(ctx, authentication);
        self.client.remote(host.clone(), secret, request);
    }

    /// Every service or guest action changes the server, so each one is confirmed.
    pub(super) fn service_action_dialog(&mut self, ui: &Ui) {
        let Some(pending) = &self.service_action else {
            return;
        };
        let busy = self.client.storage_busy() || self.client.remote_busy();
        let response = egui::Modal::new(egui::Id::new("service_action")).show(ui.ctx(), |ui| {
            let (title, notes) = pending.describe();
            ui.heading(title);
            ui.label(format!("On {}", pending.host().name));
            for note in notes {
                ui.label(note);
            }
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    Some(false)
                } else if ui.add_enabled(!busy, Button::new("Confirm")).clicked() {
                    Some(true)
                } else {
                    None
                }
            })
            .inner
        });
        if response.inner == Some(true) {
            let pending = self.service_action.take().expect("pending action");
            let host = pending.host().clone();
            self.run_admin(ui.ctx(), &host, pending.request());
        } else if response.inner == Some(false) || response.should_close() {
            self.service_action = None;
        }
    }

    pub(super) fn service_done(&mut self, unit: String, action: ServiceAction) {
        self.client.notice = Some(format!(
            "{unit}: {} confirmed by the service manager. List services again to see its \
             new state",
            action.as_str()
        ));
    }
}

fn status_lines(ui: &mut Ui, summary: &StatusSummary, cpu_percent: Option<f64>) {
    if let Some(host) = &summary.host {
        ui.label(format!("Host {host}"));
    }
    if let Some(system) = &summary.system {
        ui.label(system);
    }
    if let Some(uptime) = &summary.uptime {
        ui.label(format!("Up {uptime}"));
    }
    let cpu = match (cpu_percent, summary.cpu_percent_since_boot()) {
        (Some(now), _) => format!("CPU {now:.0}% since the last reading"),
        (None, Some(average)) => format!("CPU {average:.0}% average since boot"),
        (None, None) => "CPU unavailable".into(),
    };
    let brand = summary.cpu_brand.as_deref().unwrap_or("CPU");
    ui.label(format!("{cpu} — {} × {brand}", summary.cores));
    if let Some((used, total)) = summary.memory {
        ui.label(format!("Memory {} of {}", kib(used), kib(total)));
    }
    for disk in summary.disks.iter().take(MAX_SHOWN_DISKS) {
        ui.label(format!(
            "{} {}% ({} of {})",
            disk.mount,
            disk.used_percent,
            kib(disk.used_kib),
            kib(disk.size_kib)
        ));
    }
    if summary.disks.len() > MAX_SHOWN_DISKS {
        ui.weak(format!(
            "{} more filesystems",
            summary.disks.len() - MAX_SHOWN_DISKS
        ));
    }
    if !summary.ips.is_empty() {
        ui.weak(summary.ips.join(", "));
    }
}

fn kib(value: u64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut amount = value as f64;
    let mut unit = 0;
    while amount >= 1024.0 && unit + 1 < UNITS.len() {
        amount /= 1024.0;
        unit += 1;
    }
    format!("{amount:.1} {}", UNITS[unit])
}

fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}
