use android_activity::AndroidApp;
use egui::text::{CCursor, CCursorRange};
use egui::{Button, Color32, Context, Frame, Id, ScrollArea, TextEdit, Ui, Vec2};
use ruserbox_ssh::{ConnectionPolicy, ConnectionRoute, Credential, HostIdentity, Login, PtySize};
use ruserbox_terminal::{Key, Modifiers};
use zeroize::Zeroizing;

use crate::{
    graphics::terminal::TerminalViewport,
    platform::ime::android::{Event as EditEvent, read_clipboard},
    services::workspace::TabId,
    services::{
        client::{Client, TerminalInput},
        terminal::Phase,
        workspace::{OpenError, OpenTab, Program, TabState, ZellijMode},
        zellij::Binary,
    },
    theme::{Palette, Rgb},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    Machines,
    Workspace,
    Settings,
}

pub(super) struct WorkspaceUi {
    pub client: Client,
    pub page: Page,
    form: HostForm,
    modifiers: Modifiers,
    viewport: Option<TerminalViewport>,
    keyboard_open: bool,
    pub preedit: String,
}

struct HostForm {
    host: String,
    port: String,
    user: String,
    password: Zeroizing<String>,
    zellij: bool,
    session: String,
    executable: String,
}

impl WorkspaceUi {
    pub fn new(app: &AndroidApp) -> std::io::Result<Self> {
        Ok(Self {
            client: Client::new(app)?,
            page: Page::Machines,
            form: HostForm {
                host: String::new(),
                port: "22".into(),
                user: String::new(),
                password: Zeroizing::new(String::new()),
                zellij: false,
                session: String::new(),
                executable: "/usr/bin/zellij".into(),
            },
            modifiers: Modifiers::default(),
            viewport: None,
            keyboard_open: false,
            preedit: String::new(),
        })
    }

    pub fn refresh(&mut self, visible: bool) -> bool {
        self.client.observe(visible && self.page == Page::Workspace);
        self.client.refresh()
    }

    pub fn clear_modifiers(&mut self) {
        self.modifiers = Modifiers::default();
    }

    pub fn keys_target_terminal(&self) -> bool {
        self.page == Page::Workspace && self.client.accepts_input()
    }

    pub fn key(&mut self, key: Key, physical: Modifiers) {
        let modifiers = Modifiers {
            ctrl: physical.ctrl || self.modifiers.ctrl,
            alt: physical.alt || self.modifiers.alt,
            shift: physical.shift || self.modifiers.shift,
            meta: physical.meta,
        };
        if self.client.send(TerminalInput::Key(key, modifiers)) {
            self.clear_modifiers();
        }
    }

    pub fn toolbar(&mut self, ui: &mut Ui) {
        let prior = self.page;
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.page, Page::Machines, "Machines");
            ui.selectable_value(&mut self.page, Page::Workspace, "Workspace");
            ui.selectable_value(&mut self.page, Page::Settings, "Settings");
        });
        if self.page != prior {
            self.clear_modifiers();
            self.client.observe(self.page == Page::Workspace);
            self.keyboard_open = false;
        }
    }

    pub fn machines(&mut self, ui: &mut Ui, app: &AndroidApp) {
        ScrollArea::vertical().show(ui, |ui| {
            ui.heading("Quick connect");
            ui.add(
                TextEdit::singleline(&mut self.form.host)
                    .id(Field::Host.id())
                    .hint_text("SSH host")
                    .char_limit(253),
            );
            ui.add(
                TextEdit::singleline(&mut self.form.port)
                    .id(Field::Port.id())
                    .hint_text("Port")
                    .char_limit(5),
            );
            ui.add(
                TextEdit::singleline(&mut self.form.user)
                    .id(Field::User.id())
                    .hint_text("Username")
                    .char_limit(128),
            );
            ui.add(
                TextEdit::singleline(&mut *self.form.password)
                    .id(Field::Password.id())
                    .hint_text("Password")
                    .password(true)
                    .char_limit(2048),
            );
            ui.checkbox(&mut self.form.zellij, "Remote Zellij");
            if self.form.zellij {
                ui.add(
                    TextEdit::singleline(&mut self.form.session)
                        .id(Field::Session.id())
                        .hint_text("Session name")
                        .char_limit(128),
                );
                ui.add(
                    TextEdit::singleline(&mut self.form.executable)
                        .id(Field::Executable.id())
                        .hint_text("Zellij absolute path")
                        .char_limit(1024),
                );
            }
            let booting = self.client.booting();
            if ui
                .add_enabled(
                    !booting,
                    Button::new(if booting {
                        "Unlocking storage…"
                    } else {
                        "Connect"
                    }),
                )
                .clicked()
            {
                match self.form.request() {
                    Ok((name, request)) => {
                        self.client.connect(app, name, request);
                        if self.client.error.is_none() {
                            self.page = Page::Workspace;
                            self.client.observe(true);
                        }
                    }
                    Err(error) => self.client.error = Some(error.into()),
                }
            }
        });
    }

    /// Lays out the chrome while leaving the terminal viewport transparent.
    pub fn terminal(&mut self, ui: &mut Ui, app: &AndroidApp, palette: Palette) {
        let mut focus = None;
        let mut close = None;
        let mut disconnect = None;
        egui::Panel::top("sessions")
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(color(palette.surfaces.panel))
                    .inner_margin(8),
            )
            .show(ui, |ui| {
                if self.client.booting() {
                    ui.label("Unlocking client storage…");
                }
                let selected = self.client.focused();
                ui.horizontal_wrapped(|ui| {
                    for (id, host) in self.client.tabs() {
                        if ui.selectable_label(selected == Some(id), host).clicked() {
                            focus = Some(id);
                        }
                    }
                });
                if let Some(selected) = selected {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(self.status());
                        if self.live_connection() && ui.button("Disconnect").clicked() {
                            disconnect = Some(selected);
                        }
                        if ui.button("Close tab").clicked() {
                            close = Some(selected);
                        }
                    });
                } else if !self.client.booting() {
                    ui.label("Open a host from Machines.");
                }
            });
        if let Some(id) = focus {
            self.client.focus(id);
            self.clear_modifiers();
        }
        if let Some(id) = disconnect {
            self.client.disconnect(id);
            self.clear_modifiers();
        }
        if let Some(id) = close {
            self.client.close(id);
            self.clear_modifiers();
        }
        if self.keys_target_terminal() {
            egui::Panel::bottom("terminal_keys")
                .resizable(false)
                .frame(
                    Frame::new()
                        .fill(color(palette.surfaces.panel))
                        .inner_margin(8),
                )
                .show(ui, |ui| {
                    if !self.preedit.is_empty() {
                        ui.label(&self.preedit);
                    }
                    self.keybar(ui, app);
                });
        }
        let bounds = ui.available_rect_before_wrap();
        let scale = ui.pixels_per_point();
        let a = (bounds.min.to_vec2() * scale).ceil();
        let b = (bounds.max.to_vec2() * scale).floor();
        self.viewport = (self.client.focused().is_some() && (b - a).min_elem() > 1.0)
            .then(|| viewport(a, b, scale));
    }

    pub fn viewport(&mut self) -> Option<TerminalViewport> {
        let viewport = self.viewport.take();
        self.client.set_viewport(viewport.and_then(|view| {
            let grid = view.dimensions()?;
            Some(PtySize {
                columns: grid.columns() as u32,
                rows: grid.rows() as u32,
                pixel_width: view.extent[0],
                pixel_height: view.extent[1],
            })
        }));
        viewport
    }

    fn live_connection(&self) -> bool {
        matches!(self.client.focused_state(), Some(TabState::Opening))
            || matches!(self.client.focused_state(), Some(TabState::Terminal(control))
                if control.subscribe().borrow().phase == Phase::Connected)
    }

    fn status(&self) -> String {
        match self.client.focused_state() {
            Some(TabState::Opening) => {
                use ruserbox_ssh::Phase::*;
                match self.client.connection_phase() {
                    Some(VerifyingHostKey) => "Checking host key".into(),
                    Some(Authenticating) => "Authenticating".into(),
                    Some(OpeningChannel) => "Opening remote terminal".into(),
                    Some(Failed(error)) => error.to_string(),
                    _ => "Connecting…".into(),
                }
            }
            Some(TabState::Failed(OpenError::Ssh(error))) => error.to_string(),
            Some(TabState::Failed(OpenError::Zellij(error))) => format!("Zellij: {error:?}"),
            Some(TabState::Cancelled) => "Cancelled".into(),
            Some(TabState::Terminal(control)) => match control.subscribe().borrow().phase {
                Phase::Connected => "Connected".into(),
                Phase::Finished(_) => "Disconnected".into(),
                Phase::Failed(error) => format!("Terminal: {error:?}"),
            },
            None => String::new(),
        }
    }

    fn keybar(&mut self, ui: &mut Ui, app: &AndroidApp) {
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(if self.keyboard_open {
                    "Hide keyboard"
                } else {
                    "Keyboard"
                })
                .clicked()
            {
                self.keyboard_open = !self.keyboard_open;
            }
            if ui.button("Paste").clicked() {
                match read_clipboard(app) {
                    Ok(Some(text)) => {
                        self.client.send(TerminalInput::Paste(text));
                    }
                    Ok(None) => {}
                    Err(_) => self.client.error = Some("Clipboard is unavailable".into()),
                }
            }
            if ui.selectable_label(self.modifiers.ctrl, "Ctrl").clicked() {
                self.modifiers.ctrl = !self.modifiers.ctrl;
            }
            if ui.selectable_label(self.modifiers.alt, "Alt").clicked() {
                self.modifiers.alt = !self.modifiers.alt;
            }
            for (label, key) in [
                ("Esc", Key::Escape),
                ("Tab", Key::Tab),
                ("Enter", Key::Enter),
                ("⌫", Key::Backspace),
                ("←", Key::Left),
                ("↑", Key::Up),
                ("↓", Key::Down),
                ("→", Key::Right),
            ] {
                if ui.button(label).clicked() {
                    self.key(key, Modifiers::default());
                }
            }
            ui.menu_button("More keys", |ui| {
                for (label, key) in [
                    ("Home", Key::Home),
                    ("End", Key::End),
                    ("Page Up", Key::PageUp),
                    ("Page Down", Key::PageDown),
                    ("Delete", Key::Delete),
                ] {
                    if ui.button(label).clicked() {
                        self.key(key, Modifiers::default());
                    }
                }
                for key in 1..=12 {
                    if ui.button(format!("F{key}")).clicked() {
                        self.key(Key::Function(key), Modifiers::default());
                    }
                }
            });
        });
    }

    pub fn editor_target(&self, ctx: &Context) -> Option<Target> {
        if self.client.prompt.is_some() {
            return None;
        }
        match self.page {
            Page::Machines => {
                let id = ctx.memory(|memory| memory.focused())?;
                Field::ALL
                    .into_iter()
                    .find(|field| field.id() == id)
                    .map(Target::Field)
            }
            Page::Workspace if self.keyboard_open && self.keys_target_terminal() => {
                self.client.focused().map(Target::Terminal)
            }
            _ => None,
        }
    }

    pub fn editor_content(&self, ctx: &Context, field: Field) -> (&str, [usize; 2]) {
        let text = self.form.text(field);
        let selection = TextEdit::load_state(ctx, field.id())
            .and_then(|state| state.cursor.char_range())
            .map_or([text.chars().count(); 2], |range| {
                [range.secondary.index.into(), range.primary.index.into()]
            });
        (
            text,
            selection.map(|index| text.chars().take(index).map(char::len_utf16).sum()),
        )
    }

    pub fn apply_editor(&mut self, ctx: &Context, target: Target, event: EditEvent) -> bool {
        match (target, event) {
            (
                Target::Field(field),
                EditEvent::Edit {
                    mut text,
                    selection: [a, c],
                    composition,
                },
            ) => {
                let mut state = TextEdit::load_state(ctx, field.id()).unwrap_or_default();
                state
                    .cursor
                    .set_char_range(Some(CCursorRange::two(CCursor::new(a), CCursor::new(c))));
                if field == Field::Password {
                    state.clear_undoer();
                }
                TextEdit::store_state(ctx, field.id(), state);
                self.form.set(field, std::mem::take(&mut *text));
                composition.is_some()
            }
            (Target::Terminal(id), input) if self.client.focused() == Some(id) => {
                match input {
                    EditEvent::Preedit(text) => self.preedit = text,
                    EditEvent::Commit(text) => {
                        self.preedit.clear();
                        if matches!(text.as_str(), "\r" | "\n") {
                            self.key(Key::Enter, Modifiers::default());
                        } else {
                            self.client.send(TerminalInput::Commit(text));
                        }
                    }
                    EditEvent::Delete { before, after } => {
                        self.client.send(TerminalInput::Delete { before, after });
                    }
                    EditEvent::Enter => self.key(Key::Enter, Modifiers::default()),
                    _ => {}
                }
                false
            }
            _ => false,
        }
    }

    pub fn close_keyboard(&mut self) {
        self.keyboard_open = false;
        self.preedit.clear();
    }

    pub fn host_key_dialog(&mut self, ui: &mut Ui) {
        if let Some(prompt) = &self.client.prompt {
            let host = &prompt.scope.host;
            let endpoint = format!("{}:{}", host.address(), host.port());
            let fingerprint = prompt.fingerprint().to_owned();
            let algorithm = prompt.scope.algorithm.clone();
            let mut decision = None;
            egui::Modal::new(egui::Id::new("host_key")).show(ui.ctx(), |ui| {
                ui.heading("Verify host key");
                ui.label(endpoint);
                ui.label(algorithm);
                ui.label(fingerprint);
                ui.label("Confirm this fingerprint against the server administrator’s record.");
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Confirm fingerprint").clicked() {
                        decision = Some(true);
                    }
                    if ui.button("Reject").clicked() {
                        decision = Some(false);
                    }
                });
            });
            if let Some(accept) = decision {
                self.client.decide(accept);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    Field(Field),
    Terminal(TabId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Field {
    Host,
    Port,
    User,
    Password,
    Session,
    Executable,
}

impl Field {
    const ALL: [Self; 6] = [
        Self::Host,
        Self::Port,
        Self::User,
        Self::Password,
        Self::Session,
        Self::Executable,
    ];

    fn id(self) -> Id {
        Id::new(("host-field", self))
    }

    pub fn mode(self) -> i32 {
        match self {
            Self::Port => 1,
            Self::Password => 2,
            _ => 0,
        }
    }

    pub fn limit(self) -> usize {
        match self {
            Self::Host => 253,
            Self::Port => 5,
            Self::User | Self::Session => 128,
            Self::Password => 4096,
            Self::Executable => 1024,
        }
    }
}

impl HostForm {
    fn text(&self, field: Field) -> &str {
        match field {
            Field::Host => &self.host,
            Field::Port => &self.port,
            Field::User => &self.user,
            Field::Password => &self.password,
            Field::Session => &self.session,
            Field::Executable => &self.executable,
        }
    }

    fn set(&mut self, field: Field, text: String) {
        match field {
            Field::Host => self.host = text,
            Field::Port => self.port = text,
            Field::User => self.user = text,
            Field::Password => self.password = Zeroizing::new(text),
            Field::Session => self.session = text,
            Field::Executable => self.executable = text,
        }
    }

    fn request(&mut self) -> Result<(String, OpenTab), &'static str> {
        let port = self.port.trim().parse().map_err(|_| "Invalid SSH port")?;
        // Quick connections share a trust namespace. The repository scopes
        // the public-key pin to the canonical address, port and algorithm.
        let host = HostIdentity::new("quick-connect", self.host.trim(), port)
            .map_err(|_| "Invalid SSH endpoint")?;
        let user = self.user.trim();
        if user.is_empty() || user.chars().any(char::is_control) {
            return Err("Enter an SSH username");
        }
        let program = if self.zellij {
            if self.session.trim().is_empty() {
                return Err("Enter a Zellij session name");
            }
            Program::Zellij {
                binary: Binary::at(self.executable.trim().to_owned())
                    .map_err(|_| "Enter an absolute path ending in /zellij")?,
                name: self.session.trim().to_owned(),
                mode: ZellijMode::CreateIfAbsent {
                    working_directory: None,
                },
            }
        } else {
            Program::Shell
        };
        let name = host.address().to_owned();
        let login = Login {
            host,
            user: user.into(),
            credential: Credential::Password(std::mem::take(&mut self.password)),
        };
        Ok((
            name,
            OpenTab {
                login,
                route: ConnectionRoute::default(),
                policy: ConnectionPolicy::default(),
                terminal_type: "vt100".into(),
                size: PtySize {
                    columns: 80,
                    rows: 24,
                    pixel_width: 0,
                    pixel_height: 0,
                },
                program,
            },
        ))
    }
}

fn viewport(min: Vec2, max: Vec2, scale: f32) -> TerminalViewport {
    TerminalViewport::new(
        [min.x as u32, min.y as u32],
        [(max.x - min.x) as u32, (max.y - min.y) as u32],
        scale,
    )
}

fn color([r, g, b]: Rgb) -> Color32 {
    Color32::from_rgb(r, g, b)
}
