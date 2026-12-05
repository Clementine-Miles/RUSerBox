//! Bounds and navigation events from the owning Android window.

use std::sync::Mutex;

use android_activity::{AndroidApp, AndroidAppWaker};
use jni::{errors::Result, jni_sig, jni_str, sys};

use super::jni_activity;

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    next: 1,
    owner: None,
});

struct Registry {
    next: i64,
    owner: Option<Inbox>,
}

struct Inbox {
    id: i64,
    waker: AndroidAppWaker,
    insets: Option<Insets>,
    intercept_back: bool,
    back: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Insets {
    extent: [u32; 2],
    edges: [u32; 4],
}

#[derive(Default)]
pub(crate) struct Update {
    pub insets_changed: bool,
    pub back: bool,
}

pub(crate) struct SystemUi {
    id: i64,
    insets: Option<Insets>,
    appearance: Option<(bool, bool)>,
}

impl SystemUi {
    pub fn new(app: &AndroidApp) -> Result<Self> {
        let id = {
            let mut registered = REGISTRY.lock().unwrap();
            let id = registered.next;
            registered.next = id.checked_add(1).expect("system UI generation exhausted");
            registered.owner = Some(Inbox {
                id,
                waker: app.create_waker(),
                insets: None,
                intercept_back: false,
                back: false,
            });
            id
        };
        let system = Self {
            id,
            insets: None,
            appearance: None,
        };
        jni_activity::call(app, |env, activity| {
            env.call_method(
                activity,
                jni_str!("bindNativeSystemUi"),
                jni_sig!((long) -> void),
                &[id.into()],
            )?;
            Ok(())
        })?;
        Ok(system)
    }

    pub fn poll(&mut self) -> Update {
        let mut registered = REGISTRY.lock().unwrap();
        let Some(owner) = registered
            .owner
            .as_mut()
            .filter(|owner| owner.id == self.id)
        else {
            return Update::default();
        };
        let insets_changed = self.insets != owner.insets;
        self.insets = owner.insets;
        Update {
            insets_changed,
            back: std::mem::take(&mut owner.back),
        }
    }

    /// The measured Java decor and current Vulkan image must describe the same window size.
    pub fn safe_rect(&self, extent: [u32; 2]) -> Option<[u32; 4]> {
        let insets = self.insets.filter(|insets| insets.extent == extent)?;
        let [left, top, right, bottom] = insets.edges;
        let right = extent[0] - right;
        let bottom = extent[1] - bottom;
        (left < right && top < bottom).then_some([left, top, right, bottom])
    }

    /// `light` requests dark system icons suitable for the palette's light canvas.
    pub fn update(&mut self, app: &AndroidApp, light: bool, intercept_back: bool) -> Result<()> {
        let appearance = (light, intercept_back);
        if self.appearance == Some(appearance) {
            return Ok(());
        }
        {
            let mut registered = REGISTRY.lock().unwrap();
            if let Some(owner) = registered
                .owner
                .as_mut()
                .filter(|owner| owner.id == self.id)
            {
                owner.intercept_back = intercept_back;
                if !intercept_back {
                    owner.back = false;
                }
            }
        }
        jni_activity::call(app, |env, activity| {
            env.call_method(
                activity,
                jni_str!("updateNativeSystemUi"),
                jni_sig!((long, boolean, boolean) -> void),
                &[self.id.into(), light.into(), intercept_back.into()],
            )?;
            Ok(())
        })?;
        self.appearance = Some(appearance);
        Ok(())
    }
}

impl Drop for SystemUi {
    fn drop(&mut self) {
        let mut registered = REGISTRY.lock().unwrap();
        if registered
            .owner
            .as_ref()
            .is_some_and(|owner| owner.id == self.id)
        {
            registered.owner = None;
        }
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_tech_lolli_toolbox_NativeSystemUi_publishInsets(
    _env: *mut sys::JNIEnv,
    _class: sys::jclass,
    id: sys::jlong,
    width: sys::jint,
    height: sys::jint,
    left: sys::jint,
    top: sys::jint,
    right: sys::jint,
    bottom: sys::jint,
) {
    if width <= 0 || height <= 0 || left.min(top).min(right).min(bottom) < 0 {
        return;
    }
    let mut registered = REGISTRY.lock().unwrap();
    let Some(owner) = registered.owner.as_mut().filter(|owner| owner.id == id) else {
        return;
    };
    let insets = Some(Insets {
        extent: [width as u32, height as u32],
        edges: [
            left.min(width) as u32,
            top.min(height) as u32,
            right.min(width) as u32,
            bottom.min(height) as u32,
        ],
    });
    if owner.insets != insets {
        owner.insets = insets;
        owner.waker.wake();
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_tech_lolli_toolbox_NativeSystemUi_publishBack(
    _env: *mut sys::JNIEnv,
    _class: sys::jclass,
    id: sys::jlong,
) {
    let mut registered = REGISTRY.lock().unwrap();
    if let Some(owner) = registered.owner.as_mut().filter(|owner| owner.id == id)
        && owner.intercept_back
        && !owner.back
    {
        // One press owns the current route. Do not carry duplicates over its transition.
        owner.back = true;
        owner.waker.wake();
    }
}
