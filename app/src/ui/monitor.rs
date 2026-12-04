//! Monitor sign-in, snapshots, and history on the application runtime.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use android_activity::AndroidAppWaker;
use egui::{
    Context, Id, Sense, Stroke, TextEdit, Ui, Vec2, pos2,
    text::{CCursor, CCursorRange},
};
use ruserbox_protocol::{MetricsHistoryPoint, metrics::Usage};
use tokio::{runtime::Handle, sync::oneshot, task::JoinHandle};
use zeroize::Zeroizing;

use crate::{
    platform::ime::android::Event as EditEvent,
    services::monitor::{
        Credential, Device, Endpoint, Error, MAX_PASSWORD_BYTES, MAX_TOKEN_BYTES, Session, Snapshot,
    },
    theme::Palette,
};

const REFRESH_INTERVAL: Duration = Duration::from_secs(15);
const DISPLAY_STALE_AFTER: Duration = Duration::from_secs(30);
const MAX_DISPLAYED_DEVICES: usize = 128;

pub(super) struct MonitorUi {
    runtime: Handle,
    waker: AndroidAppWaker,
    endpoint: String,
    pin: String,
    secret: Zeroizing<String>,
    allow_loopback: bool,
    watch_only: bool,
    session: Option<Arc<Session>>,
    device: Option<Arc<Device>>,
    pending: Option<Job>,
    snapshot: Option<(Box<Snapshot>, Instant)>,
    history: Vec<MetricsHistoryPoint>,
    history_minutes: u16,
    loaded_minutes: Option<u16>,
    next_update: Instant,
    error: Option<Error>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum MonitorField {
    Endpoint,
    Pin,
    Secret,
}

impl MonitorField {
    const ALL: [Self; 3] = [Self::Endpoint, Self::Pin, Self::Secret];

    fn id(self) -> Id {
        Id::new(("monitor-editor", self))
    }

    pub(super) fn mode(self) -> i32 {
        if self == Self::Secret { 2 } else { 0 }
    }

    pub(super) fn limit(self) -> usize {
        match self {
            Self::Endpoint => 512,
            Self::Pin => 64,
            Self::Secret => MAX_PASSWORD_BYTES,
        }
    }
}

enum Update {
    Connected(Arc<Session>),
    Snapshot(Box<Snapshot>),
    History(u16, Vec<MetricsHistoryPoint>),
}

struct Job {
    result: oneshot::Receiver<Result<Update, Error>>,
    task: JoinHandle<()>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MonitorUi {
    pub(super) fn new(runtime: Handle, waker: AndroidAppWaker) -> Self {
        Self {
            runtime,
            waker,
            endpoint: String::new(),
            pin: String::new(),
            secret: Zeroizing::new(String::new()),
            allow_loopback: false,
            watch_only: false,
            session: None,
            device: None,
            pending: None,
            snapshot: None,
            history: Vec::new(),
            history_minutes: 60,
            loaded_minutes: None,
            next_update: Instant::now(),
            error: None,
        }
    }

    pub(super) fn show(&mut self, ui: &mut Ui, palette: Palette) {
        ui.heading("Monitor");
        if let Some(error) = self.error {
            ui.label(error.to_string());
        }
        if self.pending.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                if ui.button("Cancel request").clicked() {
                    self.pending = None;
                    self.next_update = Instant::now() + REFRESH_INTERVAL;
                }
            });
        }
        if self.session.is_some() {
            self.connected(ui, palette);
        } else {
            self.sign_in_form(ui);
        }
    }

    fn sign_in_form(&mut self, ui: &mut Ui) {
        ui.add_enabled_ui(self.pending.is_none(), |ui| {
            ui.label("Server URL");
            ui.add(
                TextEdit::singleline(&mut self.endpoint)
                    .id(MonitorField::Endpoint.id())
                    .char_limit(MonitorField::Endpoint.limit())
                    .hint_text("https://monitor.example:9443"),
            );
            ui.label("SHA-256 certificate pin (optional)");
            ui.add(
                TextEdit::singleline(&mut self.pin)
                    .id(MonitorField::Pin.id())
                    .char_limit(MonitorField::Pin.limit())
                    .hint_text("64 hexadecimal digits"),
            );
            ui.checkbox(
                &mut self.allow_loopback,
                "Allow HTTP to a numeric loopback address",
            );
            if ui
                .checkbox(&mut self.watch_only, "Use a read-only watch token")
                .changed()
            {
                self.clear_secret(ui.ctx());
            }
            ui.label(if self.watch_only {
                "Watch token"
            } else {
                "Password"
            });
            let limit = self.secret_limit();
            let mut masked: String =
                std::iter::repeat_n('•', self.secret.chars().count().min(limit)).collect();
            ui.add(
                TextEdit::singleline(&mut masked)
                    .id(MonitorField::Secret.id())
                    .password(true)
                    .char_limit(limit),
            );
            if ui
                .add_enabled(!self.secret.is_empty(), egui::Button::new("Connect"))
                .clicked()
            {
                let endpoint = match Endpoint::parse(&self.endpoint, &self.pin, self.allow_loopback)
                {
                    Ok(endpoint) => endpoint,
                    Err(error) => {
                        self.error = Some(error);
                        return;
                    }
                };
                let secret = std::mem::take(&mut self.secret);
                self.clear_secret(ui.ctx());
                let credential = if self.watch_only {
                    Credential::Watch(secret)
                } else {
                    Credential::Owner(secret)
                };
                let known_device = self.device.clone();
                self.launch(async move {
                    endpoint
                        .connect(credential, known_device)
                        .await
                        .map(Arc::new)
                        .map(Update::Connected)
                });
            }
        });
    }

    fn connected(&mut self, ui: &mut Ui, palette: Palette) {
        let session = self.session.as_ref().expect("connected view");
        ui.label(format!(
            "{} · {}",
            session.endpoint.origin(),
            if session.owner { "Owner" } else { "Read-only" }
        ));
        let version = measurement_label(&session.capabilities.version);
        let retention = session.capabilities.retention_days;
        ui.label(format!(
            "Monitor {version} · {retention} days of history retained"
        ));
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    self.pending.is_none(),
                    egui::Button::new("Refresh measurements"),
                )
                .clicked()
            {
                self.load_snapshot();
            }
            if ui.button("Disconnect").clicked() {
                self.sign_out();
                self.error = None;
            }
        });
        if self.session.is_none() {
            return;
        }
        let remaining = self.next_update.saturating_duration_since(Instant::now());
        if self.pending.is_none() {
            if remaining.is_zero() {
                self.load_snapshot();
            } else {
                ui.ctx().request_repaint_after(remaining);
            }
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            if let Some((snapshot, at)) = &self.snapshot {
                if at.elapsed() >= DISPLAY_STALE_AFTER
                    || self.error == Some(Error::MetricsUnavailable)
                {
                    ui.label("Stale measurement");
                } else {
                    ui.label("Latest received measurement");
                }
                measurements(ui, snapshot);
            } else if self.pending.is_none() {
                ui.label("Waiting for measurements");
            }
            ui.separator();
            ui.heading("History");
            ui.horizontal_wrapped(|ui| {
                for (minutes, label) in [
                    (15, "15 min"),
                    (60, "1 hour"),
                    (360, "6 hours"),
                    (1440, "24 hours"),
                ] {
                    ui.selectable_value(&mut self.history_minutes, minutes, label);
                }
                if ui
                    .add_enabled(self.pending.is_none(), egui::Button::new("Load history"))
                    .clicked()
                {
                    let session = self.session.as_ref().expect("connected view").clone();
                    let minutes = self.history_minutes;
                    self.launch(async move {
                        session
                            .history(minutes)
                            .await
                            .map(|points| Update::History(minutes, points))
                    });
                }
            });
            if let Some(minutes) = self.loaded_minutes {
                ui.label(format!("Requested window · {minutes} min"));
                history(ui, &self.history, minutes, palette);
            }
        });
    }

    fn load_snapshot(&mut self) {
        let session = self.session.as_ref().expect("connected view").clone();
        self.next_update = Instant::now() + REFRESH_INTERVAL;
        self.launch(async move { session.snapshot().await.map(Box::new).map(Update::Snapshot) });
    }

    fn launch(&mut self, operation: impl Future<Output = Result<Update, Error>> + Send + 'static) {
        let (sender, result) = oneshot::channel();
        let waker = self.waker.clone();
        let task = self.runtime.spawn(async move {
            let result = operation.await;
            if sender.send(result).is_ok() {
                waker.wake();
            }
        });
        self.pending = Some(Job { result, task });
        self.error = None;
    }

    pub(super) fn refresh(&mut self) -> bool {
        use oneshot::error::TryRecvError;
        let Some(job) = &mut self.pending else {
            return false;
        };
        let result = match job.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Closed) => Err(Error::Network),
        };
        self.pending = None;
        match result {
            Ok(Update::Connected(session)) => {
                self.device = session.device.clone();
                self.session = Some(session);
                self.next_update = Instant::now();
            }
            Ok(Update::Snapshot(snapshot)) => self.snapshot = Some((snapshot, Instant::now())),
            Ok(Update::History(minutes, points)) => {
                self.history = points;
                self.loaded_minutes = Some(minutes);
            }
            Err(error) => {
                if matches!(
                    error,
                    Error::Unauthorized
                        | Error::UnsupportedProtocol
                        | Error::PinMismatch
                        | Error::Certificate
                ) {
                    self.sign_out();
                }
                self.error = Some(error);
                self.next_update = Instant::now() + REFRESH_INTERVAL;
            }
        }
        true
    }

    fn sign_out(&mut self) {
        self.pending = None;
        self.session = None;
        self.snapshot = None;
        self.history.clear();
        self.loaded_minutes = None;
    }

    fn secret_limit(&self) -> usize {
        if self.watch_only {
            MAX_TOKEN_BYTES
        } else {
            MAX_PASSWORD_BYTES
        }
    }

    pub(super) fn editor_field(&self, ctx: &Context) -> Option<MonitorField> {
        if self.session.is_some() || self.pending.is_some() {
            return None;
        }
        ctx.memory(|memory| {
            MonitorField::ALL
                .into_iter()
                .find(|field| memory.has_focus(field.id()))
        })
    }

    pub(super) fn editor_content(&self, ctx: &Context, field: MonitorField) -> (&str, [usize; 2]) {
        let text = match field {
            MonitorField::Endpoint => &self.endpoint,
            MonitorField::Pin => &self.pin,
            MonitorField::Secret => &self.secret,
        };
        let selection = TextEdit::load_state(ctx, field.id())
            .and_then(|state| state.cursor.char_range())
            .map_or_else(
                || [text.encode_utf16().count(); 2],
                |range| {
                    [range.secondary.index, range.primary.index]
                        .map(|end| text.chars().take(end.into()).map(char::len_utf16).sum())
                },
            );
        (text, selection)
    }

    pub(super) fn apply_editor(
        &mut self,
        ctx: &Context,
        field: MonitorField,
        event: EditEvent,
    ) -> bool {
        let EditEvent::Edit {
            mut text,
            selection,
            composition,
        } = event
        else {
            return false;
        };
        let max = if field == MonitorField::Secret {
            self.secret_limit()
        } else {
            field.limit()
        };
        if text.chars().count() > max {
            return false;
        }
        match field {
            MonitorField::Endpoint => self.endpoint = std::mem::take(&mut *text),
            MonitorField::Pin => self.pin = std::mem::take(&mut *text),
            MonitorField::Secret => self.secret = text,
        }
        let mut state = TextEdit::load_state(ctx, field.id()).unwrap_or_default();
        state.cursor.set_char_range(Some(CCursorRange::two(
            CCursor::new(selection[0]),
            CCursor::new(selection[1]),
        )));
        if field == MonitorField::Secret {
            state.clear_undoer();
        }
        TextEdit::store_state(ctx, field.id(), state);
        composition.is_some()
    }

    pub(super) fn clear_secrets(&mut self, ctx: &Context) {
        self.clear_secret(ctx);
        self.pending = None;
    }

    fn clear_secret(&mut self, ctx: &Context) {
        self.secret = Zeroizing::new(String::new());
        let id = MonitorField::Secret.id();
        if let Some(mut state) = TextEdit::load_state(ctx, id) {
            state.clear_undoer();
            TextEdit::store_state(ctx, id, state);
        }
        ctx.memory_mut(|memory| memory.surrender_focus(id));
    }
}

fn measurements(ui: &mut Ui, snapshot: &Snapshot) {
    let live = &snapshot.live;
    ui.heading(measurement_label(&live.server_name));
    ui.label(measurement_label(&live.timestamp));
    if let Some(system) = &live.sys {
        ui.label(measurement_label(system));
    }
    if let Some(uptime) = &live.uptime {
        ui.label(format!("Uptime · {}", measurement_label(uptime)));
    }
    ui.label(format!("CPU {:.1}%", live.cpu_usage));
    usage(ui, "Memory", &live.memory);
    usage(ui, "Swap", &live.swap);
    usage(ui, "Disk", &live.disk);
    let velocity = &snapshot.velocity;
    if velocity.is_ready {
        ui.label(format!(
            "Network · RX {} · TX {}",
            measurement_label(
                velocity
                    .network
                    .rx_speed_formatted
                    .as_deref()
                    .unwrap_or("Unavailable")
            ),
            measurement_label(
                velocity
                    .network
                    .tx_speed_formatted
                    .as_deref()
                    .unwrap_or("Unavailable")
            ),
        ));
    } else {
        ui.label("Network speed unavailable");
    }
    ui.label(format!(
        "Network totals · RX {} · TX {}",
        bytes(live.network.rx_bytes),
        bytes(live.network.tx_bytes)
    ));
    if let Some(temperature) = live.temperature {
        ui.label(format!("Temperature {temperature:.1} °C"));
    }

    ui.collapsing("Devices", |ui| {
        for (index, core) in live
            .cpu_cores
            .iter()
            .take(MAX_DISPLAYED_DEVICES)
            .enumerate()
        {
            let utilization = core
                .usage_percent
                .map_or_else(|| "Unavailable".into(), |usage| format!("{usage:.1}%"));
            ui.label(format!("CPU {} · {utilization}", index + 1));
        }
        for mount in live.disk_details.iter().take(MAX_DISPLAYED_DEVICES) {
            let name = if mount.mount.is_empty() {
                &mount.path
            } else {
                &mount.mount
            };
            ui.label(format!(
                "{} · {} / {}",
                measurement_label(name),
                bytes(mount.used),
                bytes(mount.total)
            ));
        }
        for nic in live.ifaces.iter().take(MAX_DISPLAYED_DEVICES) {
            ui.label(format!(
                "{} · RX {} · TX {}",
                measurement_label(&nic.name),
                bytes(nic.counters.rx_bytes),
                bytes(nic.counters.tx_bytes)
            ));
        }
        for disk in live.diskio.iter().take(MAX_DISPLAYED_DEVICES) {
            let sectors = |count: i64| {
                u64::try_from(count)
                    .map_or_else(|_| "Unavailable".into(), |count| count.to_string())
            };
            ui.label(format!(
                "{} · Sectors read {} · Written {}",
                measurement_label(&disk.dev),
                sectors(disk.sectors_read),
                sectors(disk.sectors_write),
            ));
        }
        for temp in live.temps.iter().take(MAX_DISPLAYED_DEVICES) {
            ui.label(format!(
                "{} · {:.1} °C",
                measurement_label(&temp.device),
                temp.value
            ));
        }
        for gpu in live.gpus.iter().flatten().take(MAX_DISPLAYED_DEVICES) {
            let use_percent = gpu
                .usage_percent
                .map_or_else(|| "Unavailable".into(), |usage| format!("{usage:.1}%"));
            let mut label = format!("{} · {use_percent}", measurement_label(&gpu.name));
            if let (Some(used), Some(total), Some(unit)) =
                (gpu.memory_used, gpu.memory_total, &gpu.memory_unit)
                && used >= 0
                && total > 0
            {
                label.push_str(&format!(
                    " · VRAM {used} / {total} {}",
                    measurement_label(unit)
                ));
            }
            if let Some(temperature) = gpu.temperature {
                label.push_str(&format!(" · {temperature} °C"));
            }
            ui.label(label);
        }
        for battery in live.batteries.iter().flatten().take(MAX_DISPLAYED_DEVICES) {
            let charge = battery
                .percent
                .map_or_else(|| "Unavailable".into(), |value| format!("{value}%"));
            ui.label(format!(
                "{} · {}",
                measurement_label(battery.name.as_deref().unwrap_or("Battery")),
                charge
            ));
        }
        let truncated = [
            live.cpu_cores.len(),
            live.disk_details.len(),
            live.diskio.len(),
            live.ifaces.len(),
            live.temps.len(),
            live.gpus.as_ref().map_or(0, Vec::len),
            live.batteries.as_ref().map_or(0, Vec::len),
        ]
        .into_iter()
        .any(|len| len > MAX_DISPLAYED_DEVICES);
        if truncated {
            ui.label("Device display limited to 128 entries per category");
        }
    });
}

fn measurement_label(text: &str) -> String {
    const MAX_LABEL_CHARS: usize = 128;
    let mut chars = text.chars().filter(|c| !c.is_control());
    let mut label: String = chars.by_ref().take(MAX_LABEL_CHARS).collect();
    if chars.next().is_some() {
        label.push('…');
    }
    label
}

fn usage(ui: &mut Ui, unit: &str, usage: &Usage) {
    if usage.total == 0 {
        ui.label(format!("{unit} capacity unavailable"));
    } else {
        ui.label(format!(
            "{unit} {:.1}% · {} / {}",
            usage.usage_percent,
            bytes(usage.used),
            bytes(usage.total)
        ));
    }
}

fn bytes(value: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    if value >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", value as f64 / (MIB * 1024.0))
    } else if value >= 1024 * 1024 {
        format!("{:.2} MiB", value as f64 / MIB)
    } else if value >= 1024 {
        format!("{:.2} KiB", value as f64 / 1024.0)
    } else {
        format!("{value} B")
    }
}

fn history(ui: &mut Ui, points: &[MetricsHistoryPoint], minutes: u16, palette: Palette) {
    let values: Vec<_> = points
        .iter()
        .filter_map(|point| {
            let timestamp = chrono::DateTime::parse_from_rfc3339(&point.timestamp)
                .ok()?
                .timestamp();
            Some((timestamp, [point.cpu, point.memory, point.disk]))
        })
        .collect();
    let (Some(&(first, _)), Some(&(last, latest))) = (values.first(), values.last()) else {
        ui.label("No history in the requested window");
        return;
    };
    let span = last.saturating_sub(first).max(1) as f32;
    let gap = i64::from((u32::from(minutes) * 60).div_ceil(119).max(5)) * 3;
    let columns = [
        ("CPU", palette.charts.cpu),
        ("Memory", palette.charts.memory),
        ("Disk", palette.charts.disk_read),
    ];
    for (i, (name, [r, g, b])) in columns.into_iter().enumerate() {
        let ink = egui::Color32::from_rgb(r, g, b);
        ui.label(format!("{name} · {:.1}%", latest[i]));
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::hover());
        let mut previous = None;
        for &(timestamp, percentages) in &values {
            let value = percentages[i];
            if !(0.0..=100.0).contains(&value) {
                previous = None;
                continue;
            }
            let x = rect.left()
                + rect.width() * (timestamp.saturating_sub(first) as f32 / span).clamp(0.0, 1.0);
            let y = rect.bottom() - rect.height() * value as f32 / 100.0;
            let point = pos2(x, y);
            if let Some((prior, position)) = previous
                && (1..=gap).contains(&timestamp.saturating_sub(prior))
            {
                ui.painter()
                    .line_segment([position, point], Stroke::new(1.5, ink));
            } else {
                ui.painter().circle_filled(point, 1.5, ink);
            }
            previous = Some((timestamp, point));
        }
    }
}
