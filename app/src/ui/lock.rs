//! Gate the app's UI until platform authentication succeeds for this Activity.

use android_activity::AndroidApp;
use egui::{Button, Ui};
use jni::{jni_sig, jni_str};

use crate::{
    platform::{accessibility::expose, app_lock::Prompt, jni_activity},
    services::client::Client,
};

#[derive(Clone, Copy)]
enum Action {
    Unlock,
    SetPolicy(bool),
}

#[derive(Default)]
pub(super) struct Lock {
    prompt: Prompt,
    action: Option<Action>,
    unlocked: bool,
    saving: Option<bool>,
    window_protected: Option<bool>,
    message: Option<String>,
}

impl Lock {
    pub(super) fn blocks(&self, client: &Client) -> bool {
        match client.app_lock_policy {
            Some(Ok(enabled)) => enabled && !self.unlocked,
            _ => true,
        }
    }

    pub(super) fn suspend(&mut self) {
        self.unlocked = false;
        if self.prompt.take_result().is_some() {
            // An approval already delivered before this pause cannot unlock
            // the next foreground. A system credential prompt may still be open.
            self.action = None;
            self.window_protected = None;
        }
    }

    pub(super) fn cancel(&mut self, app: &AndroidApp) {
        self.prompt.cancel(app);
        self.action = None;
    }

    pub(super) fn refresh(&mut self, app: &AndroidApp, client: &mut Client, visible: bool) -> bool {
        let mut redraw = false;
        if self.saving.is_some() {
            let result = client.take_app_lock_write().or_else(|| {
                (!client.storage_busy()).then(|| Err("Saving app lock settings stopped".into()))
            });
            if let Some(result) = result {
                self.saving = None;
                self.message = result.err();
                redraw = true;
            }
        }
        // Device credentials can send the Activity through Pause. A callback
        // grants access only once the same Activity can present again.
        if visible && let Some(result) = self.prompt.take_result() {
            let action = self.action.take();
            self.window_protected = None;
            match (result, action) {
                (Ok(()), Some(Action::Unlock)) => self.unlocked = true,
                (Ok(()), Some(Action::SetPolicy(enabled))) => match client.save_app_lock(enabled) {
                    Ok(()) => {
                        self.saving = Some(enabled);
                        self.unlocked = true;
                    }
                    Err(error) => self.message = Some(error),
                },
                (Err(error), _) => self.message = Some(error.to_string()),
                _ => {}
            }
            redraw = true;
        }
        let protect = !matches!(client.app_lock_policy, Some(Ok(false)))
            || self.saving == Some(true)
            || self.prompt.is_pending();
        if self.window_protected != Some(protect) {
            // The Activity starts secure and also sets the flag on the main
            // thread before starting a prompt. A failed clear stays secure.
            let _ = jni_activity::call(app, |env, activity| {
                env.call_method(
                    activity,
                    jni_str!("setNativeContentProtected"),
                    jni_sig!((boolean) -> void),
                    &[protect.into()],
                )?;
                Ok(())
            });
            self.window_protected = Some(protect);
        }
        redraw
    }

    pub(super) fn show_blocked(&mut self, ui: &mut Ui, app: &AndroidApp, client: &mut Client) {
        match &client.app_lock_policy {
            Some(Ok(true)) => {
                ui.heading("RUSerBox is locked");
                if self.prompt.is_pending() {
                    ui.spinner();
                    if expose(ui.button("Cancel authentication"), "Cancel authentication").clicked()
                    {
                        self.cancel(app);
                        self.message = None;
                    }
                } else if self.saving.is_some() {
                    ui.label("Saving app lock settings…");
                } else if expose(ui.button("Unlock RUSerBox"), "Unlock RUSerBox").clicked() {
                    self.begin(app, Action::Unlock);
                }
            }
            Some(Err(error)) => {
                ui.heading("App lock policy unavailable");
                ui.label(error);
            }
            _ => {
                ui.heading("Opening encrypted client settings");
                if let Some(error) = &client.error {
                    ui.label(error);
                }
                if !client.storage_busy()
                    && expose(ui.button("Retry storage"), "Retry storage").clicked()
                {
                    client.unlock_storage(app);
                }
            }
        }
        if let Some(message) = &self.message {
            ui.label(message);
        }
    }

    pub(super) fn show_settings(&mut self, ui: &mut Ui, app: &AndroidApp, client: &Client) {
        ui.heading("App lock");
        let Some(Ok(enabled)) = client.app_lock_policy else {
            return;
        };
        ui.label("Require Android authentication when reopening RUSerBox.");
        let action = if enabled {
            "Turn off app lock"
        } else {
            "Turn on app lock"
        };
        let available =
            !client.storage_busy() && self.saving.is_none() && !self.prompt.is_pending();
        if ui.add_enabled(available, Button::new(action)).clicked() {
            self.begin(app, Action::SetPolicy(!enabled));
        }
        if self.prompt.is_pending() {
            ui.spinner();
            if ui.button("Cancel authentication").clicked() {
                self.cancel(app);
            }
        }
        if let Some(message) = &self.message {
            ui.label(message);
        }
    }

    fn begin(&mut self, app: &AndroidApp, action: Action) {
        self.message = match self.prompt.begin(app) {
            Ok(()) => {
                self.action = Some(action);
                None
            }
            Err(error) => Some(error.to_string()),
        };
    }
}
