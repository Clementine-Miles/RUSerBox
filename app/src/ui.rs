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
    platform::ime::android::{Editor, copy_clipboard, read_clipboard},
    services::client::Client,
    theme::{Accent, Brightness, Contrast, Family, Mode, Rgb, Surfaces, Theme},
};

mod keyboard;
pub(crate) mod pointer;
mod workspace;

use workspace::{Field, Page, Target, WorkspaceUi};

pub(crate) struct AppUi {
    context: Context,
    textures: GuiTextures,
    frame: Option<Arc<Paint>>,
    pub pointer: pointer::Pointer,
    workspace: WorkspaceUi,
    keyboard: keyboard::Keyboard,
    editor: Editor,
    edit_target: Option<Target>,
    selection: [usize; 2],
    composing: bool,
    theme: Theme,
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
        Ok(Self {
            context,
            textures: GuiTextures::default(),
            frame: None,
            pointer: pointer::Pointer::default(),
            workspace,
            keyboard: keyboard::Keyboard::default(),
            editor: Editor::default(),
            edit_target: None,
            selection: [0; 2],
            composing: false,
            theme: Theme::default(),
            appearance_loaded: false,
            started: Instant::now(),
            next_repaint: None,
            focused: true,
        })
    }

    pub(crate) fn retain_for_recreation(mut self, app: &AndroidApp) {
        self.suspend(app);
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

    pub fn refresh(&mut self, visible: bool) -> bool {
        let edited = self.drain_editor();
        let mut updated = self.workspace.refresh(visible) || edited;
        if !self.appearance_loaded
            && let Some(result) = &self.workspace.client.persisted_theme
        {
            if let Ok(theme) = result {
                self.theme = *theme;
            }
            self.appearance_loaded = true;
            updated = true;
        }
        if updated {
            self.invalidate();
        }
        updated
    }

    fn drain_editor(&mut self) -> bool {
        if let Some(target) = self.edit_target
            && let Some(event) = self.editor.take_visual()
        {
            self.composing = self.workspace.apply_editor(&self.context, target, event);
            true
        } else {
            false
        }
    }

    pub fn suspend(&mut self, app: &AndroidApp) {
        self.hide_editor(app);
        self.workspace.clear_password(&self.context);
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
        let target = self
            .focused
            .then(|| self.workspace.editor_target(&self.context))
            .flatten();
        if self.edit_target != target {
            self.workspace.preedit.clear();
            self.composing = false;
            self.edit_target = None;
            let result = match target {
                Some(Target::Field(field)) => {
                    let (text, selection) = self.workspace.editor_content(&self.context, field);
                    self.selection = selection;
                    self.editor
                        .open(app, field.mode(), field.limit(), text, selection, None)
                }
                Some(Target::Terminal(_)) => {
                    let Some(terminal) = self.workspace.client.terminal_editor() else {
                        self.editor.close(app);
                        return;
                    };
                    self.editor.open(app, 3, 4096, "", [0; 2], Some(terminal))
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
        } else if let Some(Target::Field(field)) = target
            && !self.composing
        {
            let (_, selection) = self.workspace.editor_content(&self.context, field);
            if selection != self.selection {
                let _ = self.editor.select(app, selection);
                self.selection = selection;
            }
        }
    }

    pub fn key(&mut self, app: &AndroidApp, event: &android_activity::input::KeyEvent<'_>) -> bool {
        use android_activity::input::{KeyAction, Keycode};
        // The framework editor owns field mutations while its input lease is live.
        if matches!(self.edit_target, Some(Target::Field(_)))
            && !matches!(
                event.key_code(),
                Keycode::Tab | Keycode::Escape | Keycode::DpadUp | Keycode::DpadDown
            )
        {
            return false;
        }
        let terminal = self.workspace.keys_target_terminal();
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

    pub fn next_repaint(&self) -> Option<Duration> {
        self.next_repaint
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
    }

    pub fn is_current(&self, paint: &Arc<Paint>) -> bool {
        self.frame
            .as_ref()
            .is_some_and(|frame| Arc::ptr_eq(frame, paint))
    }

    pub fn paint(&mut self, app: &AndroidApp, extent: vk::Extent2D) -> Result<Arc<Paint>> {
        if self.frame.is_none() || self.next_repaint().is_some_and(|d| d.is_zero()) {
            let now = Instant::now();
            let scale = density(app) * self.context.zoom_factor();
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
            let visible = if native.is_positive() { native } else { whole };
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
            let output = self.context.run_ui(input, |ui| {
                egui::Panel::top("application")
                    .resizable(false)
                    .frame(
                        Frame::new()
                            .fill(color(palette.surfaces.panel))
                            .inner_margin(8),
                    )
                    .show(ui, |ui| self.workspace.toolbar(ui));
                match self.workspace.page {
                    Page::Machines => self.workspace.machines(ui, app),
                    Page::Workspace => self.workspace.terminal(ui, app, palette),
                    Page::Settings => {
                        appearance(ui, app, &mut self.theme, &mut self.workspace.client)
                    }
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
                    self.workspace.password_dialog(ui);
                }
            });
            if !matches!(self.edit_target, Some(Target::Field(Field::Password))) {
                for command in &output.platform_output.commands {
                    if let egui::OutputCommand::CopyText(text) = command {
                        let _ = copy_clipboard(app, text);
                    }
                }
            }
            self.sync_editor(app);
            self.next_repaint = if self.theme != previous {
                Some(now)
            } else {
                output
                    .viewport_output
                    .get(&ViewportId::ROOT)
                    .and_then(|root| now.checked_add(root.repaint_delay))
            };
            let gui = self.textures.frame(&self.context, output)?;
            let terminal = self.workspace.viewport().and_then(|viewport| {
                Some(TerminalView {
                    grid: self.workspace.client.snapshot()?,
                    viewport,
                    palette,
                    selection: None,
                })
            });
            self.frame = Some(Arc::new(Paint {
                colors: palette.surfaces,
                gui,
                terminal,
            }));
        }
        Ok(self.frame.as_ref().unwrap().clone())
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
