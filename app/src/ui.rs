//! Application layout and UI state. Vulkan consumes only the resulting paint data.
use std::time::{Duration, Instant};

use android_activity::{AndroidApp, ndk::configuration::UiModeNight};
use ash::vk;
use egui::{Color32, Context, Frame, RawInput, Rect, Ui, ViewportId, pos2, vec2};

use crate::{
    graphics::{
        context::Result,
        gui::{GuiFrame, GuiTextures, MAX_TEXTURE_SIDE},
    },
    theme::{Accent, Brightness, Contrast, Family, Mode, Rgb, Surfaces, Theme},
};

pub(crate) mod pointer;

pub(crate) struct AppUi {
    context: Context,
    textures: GuiTextures,
    frame: Option<Paint>,
    pub pointer: pointer::Pointer,
    theme: Theme,
    started: Instant,
    next_repaint: Option<Instant>,
    focused: bool,
}

pub(crate) struct Paint {
    pub colors: Surfaces,
    pub gui: GuiFrame,
}

impl AppUi {
    pub fn new() -> Self {
        let context = Context::default();
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            context.style_mut_of(theme, |style| {
                style.spacing.interact_size.y = 42.0;
            });
        }
        Self {
            context,
            textures: GuiTextures::default(),
            frame: None,
            pointer: pointer::Pointer::default(),
            theme: Theme::default(),
            started: Instant::now(),
            next_repaint: None,
            focused: true,
        }
    }

    pub fn invalidate(&mut self) {
        self.frame = None;
    }

    pub fn set_focus(&mut self, focused: bool) {
        if self.focused != focused {
            self.focused = focused;
            if !focused {
                self.pointer.cancel();
            }
            self.invalidate();
        }
    }

    pub fn next_repaint(&self) -> Option<Duration> {
        self.next_repaint
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
    }

    pub fn paint(&mut self, app: &AndroidApp, extent: vk::Extent2D) -> Result<&Paint> {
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
            let mut input = RawInput {
                screen_rect: Some(screen),
                max_texture_side: Some(MAX_TEXTURE_SIDE),
                time: Some((now - self.started).as_secs_f64()),
                events: self.pointer.take(),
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
                egui::Panel::bottom("appearance")
                    .resizable(false)
                    .frame(
                        Frame::new()
                            .fill(color(palette.surfaces.panel))
                            .inner_margin(12),
                    )
                    .show(ui, |ui| appearance(ui, &mut self.theme));
            });
            self.next_repaint = if self.theme != previous {
                Some(now)
            } else {
                output
                    .viewport_output
                    .get(&ViewportId::ROOT)
                    .and_then(|root| now.checked_add(root.repaint_delay))
            };
            let gui = self.textures.frame(&self.context, output)?;
            self.frame = Some(Paint {
                colors: palette.surfaces,
                gui,
            });
        }
        Ok(self.frame.as_ref().unwrap())
    }
}

pub(crate) fn density(app: &AndroidApp) -> f32 {
    (app.config().density().unwrap_or(160) as f32 / 160.0).clamp(0.75, 5.0)
}

fn appearance(ui: &mut Ui, theme: &mut Theme) {
    ui.heading("Appearance");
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
