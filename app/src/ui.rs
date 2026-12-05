//! Application layout and UI state. Vulkan consumes only the resulting paint data.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use android_activity::{AndroidApp, ndk::configuration::UiModeNight};
use ash::vk;
use egui::{Button, Color32, Context, Event, Frame, RawInput, Rect, Ui, ViewportId, pos2, vec2};

use crate::{
    graphics::{
        context::Result,
        gui::{GuiFrame, GuiTextures, MAX_TEXTURE_SIDE},
        terminal::TerminalView,
    },
    platform::{
        accessibility::{Accessibility, expose},
        ime::android::{Editor, copy_clipboard, read_clipboard},
        system_ui::SystemUi,
    },
    services::{
        client::{Client, FileSource},
        terminal::font::{FontProfile, TerminalFont},
    },
    theme::{Accent, Brightness, Contrast, Family, Mode, Rgb, Surfaces, Theme},
};

mod backup;
mod files;
mod keyboard;
mod lock;
mod monitor;
pub(crate) mod pointer;
mod workspace;

use backup::{BackupField, BackupUi};
use files::{FilesField, FilesPane};
use monitor::{MonitorField, MonitorUi};
use workspace::{Field, Page, Target, WorkspaceUi};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Backup,
    Files,
    Monitor,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditorTarget {
    Backup(BackupField),
    Files(FilesField),
    Workspace(Target),
    Monitor(MonitorField),
}

pub(crate) struct AppUi {
    context: Context,
    textures: GuiTextures,
    frame: Option<Arc<Paint>>,
    pub pointer: pointer::Pointer,
    workspace: WorkspaceUi,
    pane: Option<Pane>,
    backup: BackupUi,
    files: Option<FilesPane>,
    monitor: MonitorUi,
    keyboard: keyboard::Keyboard,
    editor: Editor,
    system: Option<SystemUi>,
    accessibility: Option<Accessibility>,
    app_lock: lock::Lock,
    edit_target: Option<EditorTarget>,
    selection: [usize; 2],
    composing: bool,
    theme: Theme,
    font_draft: Option<FontProfile>,
    appearance_loaded: bool,
    started: Instant,
    next_repaint: Option<Instant>,
    focused: bool,
}

pub(crate) struct Paint {
    pub colors: Surfaces,
    pub gui: GuiFrame,
    pub terminal: Option<TerminalView>,
}

impl AppUi {
    pub fn new(app: &AndroidApp) -> std::io::Result<Self> {
        let context = Context::default();
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            context.style_mut_of(theme, |style| {
                style.spacing.interact_size.y = 42.0;
            });
        }
        let mut workspace = WorkspaceUi::new(app)?;
        if workspace.client.focused().is_some() {
            workspace.page = Page::Workspace;
        }
        let monitor = MonitorUi::new(workspace.client.runtime().clone(), app.create_waker());
        Ok(Self {
            context,
            textures: GuiTextures::default(),
            frame: None,
            pointer: pointer::Pointer::default(),
            workspace,
            pane: None,
            backup: BackupUi::default(),
            files: None,
            monitor,
            keyboard: keyboard::Keyboard::default(),
            editor: Editor::default(),
            system: SystemUi::new(app).ok(),
            accessibility: Accessibility::new(app).ok(),
            app_lock: lock::Lock::default(),
            edit_target: None,
            selection: [0; 2],
            composing: false,
            theme: Theme::default(),
            font_draft: None,
            appearance_loaded: false,
            started: Instant::now(),
            next_repaint: None,
            focused: true,
        })
    }

    pub(crate) fn retain_for_recreation(mut self, app: &AndroidApp) {
        self.suspend(app);
        self.app_lock.cancel(app);
        self.workspace.client.retain_for_recreation();
    }

    pub fn invalidate(&mut self) {
        self.frame = None;
    }

    pub fn set_focus(&mut self, focused: bool) {
        if self.focused != focused {
            self.focused = focused;
            if !focused {
                self.pointer.cancel();
                self.workspace.clear_modifiers();
                self.keyboard.reset();
            }
            self.invalidate();
        }
    }

    pub fn refresh(&mut self, app: &AndroidApp, visible: bool) -> bool {
        let platform = self.system.as_mut().map(SystemUi::poll).unwrap_or_default();
        if visible && platform.back && self.focused {
            self.handle_back(app);
        }
        let was_blocked = self.app_lock.blocks(&self.workspace.client);
        let edited = self.drain_editor();
        let mut updated = self
            .workspace
            .refresh(visible && self.pane.is_none() && !was_blocked)
            || edited;
        updated |= self
            .app_lock
            .refresh(app, &mut self.workspace.client, visible);
        let blocked = self.app_lock.blocks(&self.workspace.client);
        updated |= platform.insets_changed || platform.back;
        updated |= self
            .accessibility
            .as_ref()
            .is_some_and(Accessibility::needs_frame);
        if blocked != was_blocked {
            self.workspace.client.observe(
                visible
                    && !blocked
                    && self.pane.is_none()
                    && self.workspace.page == Page::Workspace,
            );
            updated = true;
        }
        updated |= self.backup.refresh();
        updated |= self.monitor.refresh();
        updated |= self.files.as_mut().is_some_and(FilesPane::refresh);
        if !self.appearance_loaded
            && let Some(result) = &self.workspace.client.persisted_theme
        {
            if let Ok(theme) = result {
                self.theme = *theme;
            }
            self.appearance_loaded = true;
            updated = true;
        }
        if let Some(theme) = self.workspace.client.take_restored_theme() {
            self.theme = theme;
            updated = true;
        }
        if updated {
            self.invalidate();
        }
        updated
    }

    fn drain_editor(&mut self) -> bool {
        let rejected = self.editor.take_rejection();
        if let Some(error) = rejected {
            self.workspace.client.error = Some(error.into());
        }
        if let Some(target) = self.edit_target
            && let Some(event) = self.editor.take_visual()
        {
            self.composing = match target {
                EditorTarget::Backup(field) => {
                    self.backup.apply_editor(&self.context, field, event)
                }
                EditorTarget::Files(field) => self
                    .files
                    .as_mut()
                    .is_some_and(|files| files.apply_editor(&self.context, field, event)),
                EditorTarget::Workspace(target) => {
                    self.workspace.apply_editor(&self.context, target, event)
                }
                EditorTarget::Monitor(field) => {
                    self.monitor.apply_editor(&self.context, field, event)
                }
            };
            true
        } else {
            rejected.is_some()
        }
    }

    pub fn suspend(&mut self, app: &AndroidApp) {
        self.hide_editor(app);
        if let Some(accessibility) = &mut self.accessibility {
            accessibility.hide(app, &self.context);
        }
        self.app_lock.suspend();
        self.workspace.clear_password(&self.context);
        self.backup.clear_secrets(&self.context);
        self.monitor.clear_secrets(&self.context);
    }

    pub fn hide_editor(&mut self, app: &AndroidApp) {
        self.drain_editor();
        self.editor.close(app);
        self.workspace.close_keyboard();
        self.edit_target = None;
        self.composing = false;
        self.context.memory_mut(|memory| {
            if let Some(focused) = memory.focused() {
                memory.surrender_focus(focused);
            }
        });
        self.invalidate();
    }

    fn sync_editor(&mut self, app: &AndroidApp) {
        let target = if !self.focused
            || self.app_lock.blocks(&self.workspace.client)
            || self.workspace.client.prompt.is_some()
        {
            None
        } else {
            match self.pane {
                Some(Pane::Backup) => self
                    .backup
                    .editor_field(&self.context)
                    .map(EditorTarget::Backup),
                Some(Pane::Files) => self
                    .files
                    .as_ref()
                    .and_then(|files| files.editor_field(&self.context))
                    .map(EditorTarget::Files),
                Some(Pane::Monitor) => self
                    .monitor
                    .editor_field(&self.context)
                    .map(EditorTarget::Monitor),
                None => self
                    .workspace
                    .editor_target(&self.context)
                    .map(EditorTarget::Workspace),
            }
        };
        if self.edit_target != target {
            self.workspace.preedit.clear();
            self.composing = false;
            self.edit_target = None;
            let result = match target {
                Some(EditorTarget::Workspace(Target::Terminal(_))) => {
                    let Some(terminal) = self.workspace.client.terminal_editor() else {
                        self.editor.close(app);
                        return;
                    };
                    self.editor.open(app, 3, 4096, "", [0; 2], Some(terminal))
                }
                Some(target) => {
                    let Some((mode, limit, text, selection)) = text_editor(
                        &self.context,
                        &self.workspace,
                        &self.monitor,
                        &self.backup,
                        self.files.as_ref(),
                        target,
                    ) else {
                        self.editor.close(app);
                        return;
                    };
                    self.selection = selection;
                    self.editor.open(app, mode, limit, text, selection, None)
                }
                None => {
                    self.editor.close(app);
                    Ok(())
                }
            };
            if let Err(error) = result {
                self.workspace.client.error = Some(format!("Keyboard unavailable: {error}"));
            } else {
                self.edit_target = target;
            }
        } else if !self.composing
            && let Some((_, _, _, selection)) = target.and_then(|target| {
                text_editor(
                    &self.context,
                    &self.workspace,
                    &self.monitor,
                    &self.backup,
                    self.files.as_ref(),
                    target,
                )
            })
            && selection != self.selection
        {
            let _ = self.editor.select(app, selection);
            self.selection = selection;
        }
    }

    pub fn key(&mut self, app: &AndroidApp, event: &android_activity::input::KeyEvent<'_>) -> bool {
        use android_activity::input::{KeyAction, Keycode};
        if self.app_lock.blocks(&self.workspace.client) {
            return self.keyboard.event(app, event, false, &mut self.workspace);
        }
        if event.key_code() == Keycode::Back {
            if self.system.is_some() || !self.intercepts_back() {
                return false;
            }
            if event.action() == KeyAction::Down {
                self.handle_back(app);
            }
            return true;
        }
        // The framework editor owns field mutations while its input lease is live.
        if matches!(
            self.edit_target,
            Some(
                EditorTarget::Workspace(Target::Field(_))
                    | EditorTarget::Monitor(_)
                    | EditorTarget::Backup(_)
                    | EditorTarget::Files(_)
            )
        ) && !matches!(
            event.key_code(),
            Keycode::Tab | Keycode::Escape | Keycode::DpadUp | Keycode::DpadDown
        ) {
            return false;
        }
        let terminal = self.pane.is_none() && self.workspace.keys_target_terminal();
        if !terminal && event.action() == KeyAction::Down && event.meta_state().ctrl_on() {
            let clipboard = match event.key_code() {
                Keycode::V => read_clipboard(app).ok().flatten().map(Event::Paste),
                Keycode::C => Some(Event::Copy),
                Keycode::X => Some(Event::Cut),
                _ => None,
            };
            if let Some(clipboard) = clipboard {
                self.keyboard.push(clipboard);
                return true;
            }
        }
        self.keyboard
            .event(app, event, terminal, &mut self.workspace)
    }

    fn intercepts_back(&self) -> bool {
        !self.app_lock.blocks(&self.workspace.client)
            && (self.workspace.client.prompt.is_some()
                || self.pane.is_some()
                || self.edit_target.is_some()
                || self.workspace.handles_back())
    }

    fn accessibility_scope(&self) -> Option<u8> {
        if self.app_lock.blocks(&self.workspace.client) {
            return Some(
                if matches!(self.workspace.client.app_lock_policy, Some(Ok(true))) {
                    1
                } else {
                    2
                },
            );
        }
        // AccessKit activation bypasses pointer hit-testing. Retire the
        // underlying controls whenever a confirmation owns the window.
        if self.workspace.client.prompt.is_some() || self.workspace.has_confirmation() {
            return None;
        }
        match self.pane {
            Some(Pane::Files) => None,
            Some(Pane::Backup) => Some(3),
            Some(Pane::Monitor) => Some(4),
            None => Some(match self.workspace.page {
                Page::Machines => 5,
                Page::Workspace => 6,
                Page::Settings => 7,
            }),
        }
    }

    fn handle_back(&mut self, app: &AndroidApp) {
        if !self.intercepts_back() {
            return;
        }
        if self.workspace.client.prompt.is_some() {
            self.workspace.client.decide(false);
        } else if self.edit_target.is_some() {
            self.hide_editor(app);
        } else if self.pane.is_some() {
            self.close_pane(app);
        } else if self.workspace.navigate_back(&self.context) {
            self.invalidate();
        }
    }

    fn close_pane(&mut self, app: &AndroidApp) {
        if self.files.as_ref().is_some_and(|files| !files.can_close()) {
            return;
        }
        self.files = None;
        self.pane = None;
        self.hide_editor(app);
        self.backup.clear_secrets(&self.context);
        self.monitor.clear_secrets(&self.context);
    }

    pub fn next_repaint(&self) -> Option<Duration> {
        self.next_repaint
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
    }

    pub fn pixels_per_point(&self, app: &AndroidApp) -> f32 {
        density(app) * self.context.zoom_factor()
    }

    pub fn is_current(&self, paint: &Arc<Paint>) -> bool {
        self.frame
            .as_ref()
            .is_some_and(|frame| Arc::ptr_eq(frame, paint))
    }

    pub fn paint(&mut self, app: &AndroidApp, extent: vk::Extent2D) -> Result<Arc<Paint>> {
        if self.frame.is_none() || self.next_repaint().is_some_and(|d| d.is_zero()) {
            let now = Instant::now();
            let scale = self.pixels_per_point(app);
            let rect = app.content_rect();
            let whole = Rect::from_min_size(
                pos2(0.0, 0.0),
                vec2(extent.width as f32, extent.height as f32),
            );
            let native = Rect::from_min_max(
                pos2(rect.left as f32, rect.top as f32),
                pos2(rect.right as f32, rect.bottom as f32),
            )
            .intersect(whole);
            let visible = self
                .system
                .as_ref()
                .and_then(|system| system.safe_rect([extent.width, extent.height]))
                .map(|[left, top, right, bottom]| {
                    Rect::from_min_max(
                        pos2(left as f32, top as f32),
                        pos2(right as f32, bottom as f32),
                    )
                })
                .unwrap_or(if native.is_positive() { native } else { whole });
            let screen = Rect::from_min_max(visible.min / scale, visible.max / scale);
            let brightness = match app.config().ui_mode_night() {
                UiModeNight::No => Brightness::Light,
                _ => Brightness::Dark,
            };
            let palette = self.theme.resolve(brightness);
            let gui_theme = match palette.brightness {
                Brightness::Light => egui::Theme::Light,
                Brightness::Dark => egui::Theme::Dark,
            };
            self.context.set_theme(gui_theme);
            self.context
                .set_visuals_of(gui_theme, visuals(gui_theme, palette.surfaces));
            let mut events = self.pointer.take();
            events.extend(self.keyboard.take());
            let prior_scope = self.accessibility_scope();
            if let Some(accessibility) = &mut self.accessibility {
                if let Some(scope) = prior_scope {
                    events.extend(accessibility.input(&self.context, scope));
                } else {
                    accessibility.hide(app, &self.context);
                }
            }
            let mut input = RawInput {
                screen_rect: Some(screen),
                max_texture_side: Some(MAX_TEXTURE_SIDE),
                time: Some((now - self.started).as_secs_f64()),
                events,
                focused: self.focused,
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(density(app));
            let previous = self.theme;
            let previous_pane = self.pane;
            let blocked = self.app_lock.blocks(&self.workspace.client);
            let output = self.context.run_ui(input, |ui| {
                if blocked {
                    self.app_lock
                        .show_blocked(ui, app, &mut self.workspace.client);
                    return;
                }
                egui::Panel::top("application")
                    .resizable(false)
                    .frame(
                        Frame::new()
                            .fill(color(palette.surfaces.panel))
                            .inner_margin(8),
                    )
                    .show(ui, |ui| {
                        if self.pane.is_some() {
                            if self.pane != Some(Pane::Files)
                                && expose(ui.button("Back"), "Back").clicked()
                            {
                                self.pane = None;
                            }
                        } else {
                            self.workspace.toolbar(ui);
                            ui.horizontal_wrapped(|ui| {
                                if ui.button("Monitor").clicked() {
                                    self.pane = Some(Pane::Monitor);
                                }
                                if self.workspace.page == Page::Settings
                                    && ui.button("Encrypted backup").clicked()
                                {
                                    self.pane = Some(Pane::Backup);
                                }
                                let files_available = match self.workspace.page {
                                    Page::Machines => self.workspace.can_open_saved_files(),
                                    Page::Workspace => self.workspace.client.focused().is_some(),
                                    Page::Settings => false,
                                };
                                if ui
                                    .add_enabled(files_available, Button::new("Files"))
                                    .clicked()
                                {
                                    let source = match self.workspace.page {
                                        Page::Machines => self
                                            .workspace
                                            .selected_file_login(ui.ctx())
                                            .map(|(host, secret)| {
                                                FileSource::Machine(Box::new(host), secret)
                                            }),
                                        Page::Workspace => Some(FileSource::Focused),
                                        Page::Settings => None,
                                    };
                                    if let Some(source) = source {
                                        let pending = self.workspace.client.prepare_files(source);
                                        self.files = Some(FilesPane::new(pending, ui.ctx()));
                                        self.pane = Some(Pane::Files);
                                    }
                                }
                            });
                        }
                    });
                match self.pane {
                    Some(Pane::Backup) => self.backup.show(
                        ui,
                        app,
                        self.workspace.client.runtime(),
                        self.workspace.client.backup_access(),
                    ),
                    Some(Pane::Files) => {
                        let keep_open = self.files.as_mut().is_some_and(|files| {
                            files.show(ui, app, self.workspace.client.runtime())
                        });
                        if !keep_open {
                            self.files = None;
                            self.pane = None;
                        }
                    }
                    Some(Pane::Monitor) => self.monitor.show(ui, palette),
                    None => match self.workspace.page {
                        Page::Machines => self.workspace.machines(ui, app),
                        Page::Workspace => self.workspace.terminal(ui, app, palette),
                        Page::Settings => {
                            egui::ScrollArea::vertical().show(ui, |ui| {
                                appearance(ui, app, &mut self.theme, &mut self.workspace.client);
                                ui.separator();
                                terminal_font(ui, &mut self.font_draft, &mut self.workspace.client);
                                ui.separator();
                                self.app_lock.show_settings(ui, app, &self.workspace.client);
                            });
                        }
                    },
                }
                if let Some(error) = &self.workspace.client.error {
                    egui::Panel::bottom("error")
                        .resizable(false)
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new(error).color(color(palette.status.error)));
                        });
                }
                if self.workspace.client.prompt.is_some() {
                    self.workspace.host_key_dialog(ui);
                } else {
                    self.workspace.machine_dialogs(ui);
                }
            });
            if !matches!(
                self.edit_target,
                Some(
                    EditorTarget::Workspace(Target::Field(Field::Password))
                        | EditorTarget::Monitor(MonitorField::Secret)
                        | EditorTarget::Backup(_)
                )
            ) {
                for command in &output.platform_output.commands {
                    if let egui::OutputCommand::CopyText(text) = command {
                        let _ = copy_clipboard(app, text);
                    }
                }
            }
            if self.pane != previous_pane {
                self.hide_editor(app);
                self.workspace.clear_password(&self.context);
                self.workspace.clear_modifiers();
                self.backup.clear_secrets(&self.context);
                self.monitor.clear_secrets(&self.context);
                self.workspace
                    .client
                    .observe(self.pane.is_none() && self.workspace.page == Page::Workspace);
            }
            self.sync_editor(app);
            let scope = self.accessibility_scope();
            if let Some(accessibility) = &mut self.accessibility {
                if let Some(scope) = scope {
                    let _ =
                        accessibility.publish(app, &output.platform_output, screen, scale, scope);
                } else {
                    accessibility.hide(app, &self.context);
                }
            }
            let intercept_back = self.intercepts_back();
            if let Some(system) = &mut self.system {
                let _ = system.update(app, palette.brightness == Brightness::Light, intercept_back);
            }
            self.next_repaint = if self.theme != previous || scope != prior_scope {
                Some(now)
            } else {
                output
                    .viewport_output
                    .get(&ViewportId::ROOT)
                    .and_then(|root| now.checked_add(root.repaint_delay))
            };
            let gui = self.textures.frame(&self.context, output)?;
            let terminal = (!blocked && self.pane.is_none())
                .then(|| self.workspace.render_terminal(palette))
                .flatten();
            self.frame = Some(Arc::new(Paint {
                colors: palette.surfaces,
                gui,
                terminal,
            }));
        }
        Ok(self.frame.as_ref().unwrap().clone())
    }
}

fn text_editor<'a>(
    ctx: &Context,
    workspace: &'a WorkspaceUi,
    monitor: &'a MonitorUi,
    backup: &'a BackupUi,
    files: Option<&'a FilesPane>,
    target: EditorTarget,
) -> Option<(i32, usize, &'a str, [usize; 2])> {
    match target {
        EditorTarget::Backup(field) => {
            let (text, selection) = backup.editor_content(ctx, field);
            Some((field.mode(), field.limit(), text, selection))
        }
        EditorTarget::Files(field) => {
            let (text, selection) = files?.editor_content(ctx, field)?;
            Some((field.mode(), field.limit(), text, selection))
        }
        EditorTarget::Workspace(Target::Field(field)) => {
            let (text, selection) = workspace.editor_content(ctx, field);
            Some((field.mode(), field.limit(), text, selection))
        }
        EditorTarget::Monitor(field) => {
            let (text, selection) = monitor.editor_content(ctx, field);
            Some((field.mode(), field.limit(), text, selection))
        }
        EditorTarget::Workspace(Target::Terminal(_)) => None,
    }
}

pub(crate) fn density(app: &AndroidApp) -> f32 {
    (app.config().density().unwrap_or(160) as f32 / 160.0).clamp(0.75, 5.0)
}

fn appearance(ui: &mut Ui, app: &AndroidApp, theme: &mut Theme, client: &mut Client) {
    ui.heading("Appearance");
    let persisted = match &client.persisted_theme {
        Some(Ok(theme)) => *theme,
        Some(Err(error)) => {
            ui.label(error);
            return;
        }
        None => {
            if client.storage_busy() {
                ui.label("Unlocking appearance settings…");
            } else if ui.button("Retry storage").clicked() {
                client.unlock_storage(app);
            }
            return;
        }
    };
    ui.horizontal_wrapped(|ui| {
        choice(
            ui,
            &mut theme.mode,
            [
                (Mode::System, "System"),
                (Mode::Light, "Light"),
                (Mode::Dark, "Dark"),
            ],
        );
    });
    ui.horizontal_wrapped(|ui| {
        choice(
            ui,
            &mut theme.family,
            [
                (Family::Gruvbox, "Gruvbox"),
                (Family::Material, "Gruvbox Material"),
            ],
        );
    });
    if theme.family == Family::Material {
        ui.horizontal_wrapped(|ui| {
            choice(
                ui,
                &mut theme.contrast,
                [
                    (Contrast::Hard, "Hard"),
                    (Contrast::Medium, "Medium"),
                    (Contrast::Soft, "Soft"),
                ],
            );
        });
    }
    ui.horizontal_wrapped(|ui| {
        choice(
            ui,
            &mut theme.accent,
            [(Accent::Green, "Green"), (Accent::Blue, "Blue")],
        );
    });
    if ui
        .add_enabled(
            *theme != persisted && !client.storage_busy(),
            Button::new("Save appearance"),
        )
        .clicked()
    {
        client.save_appearance(*theme);
    }
}

fn choice<T: Copy + PartialEq, const N: usize>(
    ui: &mut Ui,
    value: &mut T,
    options: [(T, &str); N],
) {
    for (option, label) in options {
        ui.selectable_value(value, option, label);
    }
}

fn terminal_font(ui: &mut Ui, draft: &mut Option<FontProfile>, client: &mut Client) {
    ui.heading("Terminal font");
    let persisted = match &client.persisted_font {
        Some(Ok(profile)) => *profile,
        Some(Err(error)) => {
            ui.label(error);
            return;
        }
        None => return,
    };
    let draft = draft.get_or_insert(persisted);
    ui.horizontal_wrapped(|ui| {
        choice(
            ui,
            &mut draft.family,
            [
                (TerminalFont::JetBrainsMono, "JetBrains Mono"),
                (TerminalFont::Hack, "Hack"),
            ],
        );
    });
    ui.add(egui::Slider::new(&mut draft.size, FontProfile::SIZE_RANGE).text("Size"));
    if ui
        .add_enabled(
            *draft != persisted && !client.storage_busy(),
            Button::new("Save terminal font"),
        )
        .clicked()
    {
        client.save_terminal_font(*draft);
    }
}

fn color([r, g, b]: Rgb) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn visuals(theme: egui::Theme, colors: Surfaces) -> egui::Visuals {
    let mut styles = match theme {
        egui::Theme::Dark => egui::Visuals::dark(),
        egui::Theme::Light => egui::Visuals::light(),
    };
    styles.override_text_color = Some(color(colors.foreground));
    styles.panel_fill = color(colors.canvas);
    styles.window_fill = color(colors.panel);
    styles.extreme_bg_color = color(colors.canvas);
    styles.faint_bg_color = color(colors.elevated);
    styles.selection.bg_fill = color(colors.selection);
    styles.selection.stroke.color = color(colors.accent);
    styles.widgets.inactive.weak_bg_fill = color(colors.elevated);
    styles.widgets.hovered.weak_bg_fill = color(colors.selection);
    styles.widgets.active.weak_bg_fill = color(colors.selection);
    styles
}
