pub mod services;

pub mod theme;

#[cfg(target_os = "android")]
mod ui;

#[cfg(any(target_os = "android", test))]
mod platform {
    #[cfg(target_os = "android")]
    pub mod accessibility;
    #[cfg(target_os = "android")]
    pub mod app_lock;
    #[cfg(target_os = "android")]
    pub mod display;
    #[cfg(target_os = "android")]
    pub mod fonts;
    #[cfg(target_os = "android")]
    pub mod foreground;
    pub mod ime;
    #[cfg(target_os = "android")]
    pub mod jni_activity;
    #[cfg(target_os = "android")]
    pub mod keystore;
    #[cfg(any(target_os = "android", all(test, unix)))]
    pub mod saf;
    #[cfg(target_os = "android")]
    pub mod system_ui;
    pub mod window;
}

#[cfg(target_os = "android")]
pub use platform::fonts::{AndroidFont, AndroidFontError, FontMatcher, SystemFonts};
#[cfg(target_os = "android")]
pub use platform::keystore::AndroidKeystore;
#[cfg(target_os = "android")]
pub use platform::saf::{DocumentPicker, SafError};

#[cfg(any(target_os = "android", test))]
mod graphics;

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    use android_activity::input::InputEvent;
    use android_activity::{InputStatus, MainEvent, PollEvent};
    let mut state = platform::window::WindowState::default();
    let mut presentation = platform::display::Presentation::new(&app);
    let mut ui = match ui::AppUi::new(&app) {
        Ok(ui) => ui,
        Err(error) => {
            let _ = report_status(&app, &format!("Application runtime unavailable: {error}"));
            return;
        }
    };
    let mut timeout = None;
    let mut running = true;
    let mut recreating = false;
    while running {
        app.poll_events(timeout, |event| match event {
            PollEvent::Main(MainEvent::InitWindow { .. }) => {
                state.set_window(true);
                presentation.new_window();
                ui.invalidate();
            }
            PollEvent::Main(MainEvent::TerminateWindow { .. }) => state.set_window(false),
            PollEvent::Main(MainEvent::Resume { .. }) => state.set_resumed(true),
            PollEvent::Main(MainEvent::Pause | MainEvent::Stop) => {
                ui.suspend(&app);
                state.set_resumed(false);
            }
            PollEvent::Main(MainEvent::GainedFocus) => {
                ui.set_focus(true);
                state.redraw();
            }
            PollEvent::Main(MainEvent::LostFocus) => {
                ui.set_focus(false);
                ui.hide_editor(&app);
                state.redraw();
            }
            PollEvent::Main(
                MainEvent::WindowResized { .. }
                | MainEvent::RedrawNeeded { .. }
                | MainEvent::ContentRectChanged { .. }
                | MainEvent::ConfigChanged { .. },
            ) => {
                ui.invalidate();
                state.redraw();
            }
            PollEvent::Main(MainEvent::InputAvailable) => {
                if let Ok(mut events) = app.input_events_iter() {
                    while events.next(|event| {
                        let handled = match event {
                            InputEvent::MotionEvent(event) => {
                                let scale = ui.pixels_per_point(&app);
                                ui.pointer.motion(event, scale)
                            }
                            InputEvent::KeyEvent(event) => ui.key(&app, event),
                            _ => false,
                        };
                        if handled {
                            ui.invalidate();
                            state.redraw();
                            return InputStatus::Handled;
                        }
                        InputStatus::Unhandled
                    }) {}
                }
            }
            PollEvent::Main(MainEvent::Destroy) => {
                recreating = changing_configurations(&app);
                running = false;
            }
            _ => {}
        });
        if running {
            if ui.refresh(&app, state.can_render()) {
                state.redraw();
            }
            timeout = presentation.step(&app, &mut state, &mut ui);
        }
    }
    if recreating {
        ui.retain_for_recreation(&app);
    }
}

#[cfg(target_os = "android")]
fn changing_configurations(app: &android_activity::AndroidApp) -> bool {
    use jni::{jni_sig, jni_str};

    platform::jni_activity::call(app, |env, activity| {
        env.call_method(
            activity,
            jni_str!("isChangingConfigurations"),
            jni_sig!(() -> boolean),
            &[],
        )?
        .z()
    })
    .unwrap_or(false)
}

#[cfg(target_os = "android")]
fn report_status(app: &android_activity::AndroidApp, status: &str) -> jni::errors::Result<()> {
    use jni::{jni_sig, jni_str};

    platform::jni_activity::call(app, |env, activity| {
        let text = env.new_string(status)?;
        env.call_method(
            activity,
            jni_str!("reportSurfaceStatus"),
            jni_sig!((java.lang.String) -> void),
            &[(&text).into()],
        )?;
        Ok(())
    })
}
