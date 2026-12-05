//! Projects explicitly exposed egui controls into the Android accessibility tree.

use std::sync::Mutex;

use android_activity::{AndroidApp, AndroidAppWaker};
use egui::{
    Context, Event, PlatformOutput, Rect, Response,
    accesskit::{Action, ActionRequest, NodeId, Toggled, TreeId},
    pos2,
};
use jni::{
    errors::Result,
    jni_sig, jni_str,
    objects::{JIntArray, JObjectArray, JString},
    sys,
};

use super::jni_activity;

const MAX_CONTROLS: usize = 32;
const MARKER: &str = "ruserbox.android.control";

/// Mark a real egui control using a UI-owned label. The remaining AccessKit
/// tree stays in Rust, including all editable values and remote data.
pub(crate) fn expose(response: Response, label: &'static str) -> Response {
    response.ctx.accesskit_node_builder(response.id, |node| {
        node.set_label(label);
        node.set_description(MARKER);
    });
    response
}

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
    active: bool,
    changed: bool,
    published: Option<i64>,
    click: Option<i32>,
}

#[derive(PartialEq, Eq)]
struct Control {
    target: NodeId,
    label: Box<str>,
    bounds: [i32; 4],
    flags: i32,
    virtual_id: i32,
}

pub(crate) struct Accessibility {
    id: i64,
    next_virtual_id: i32,
    frame: i64,
    scope: Option<u8>,
    controls: Vec<Control>,
    active: bool,
}

impl Accessibility {
    pub fn new(app: &AndroidApp) -> Result<Self> {
        let id = {
            let mut registry = REGISTRY.lock().unwrap();
            let id = registry.next;
            registry.next = id
                .checked_add(1)
                .expect("accessibility generations exhausted");
            registry.owner = Some(Inbox {
                id,
                waker: app.create_waker(),
                active: false,
                changed: false,
                published: None,
                click: None,
            });
            id
        };
        let accessibility = Self {
            id,
            next_virtual_id: 1,
            frame: 0,
            scope: None,
            controls: Vec::new(),
            active: false,
        };
        jni_activity::call(app, |env, activity| {
            env.call_method(
                activity,
                jni_str!("bindNativeAccessibility"),
                jni_sig!((long) -> void),
                &[id.into()],
            )?;
            Ok(())
        })?;
        Ok(accessibility)
    }

    pub fn needs_frame(&self) -> bool {
        inbox(self.id, |owner| owner.changed || owner.click.is_some()).unwrap_or(false)
    }

    /// Consume at most one click against the last painted, still current tree.
    /// A scope change retires all IDs before the next layout round.
    pub fn input(&mut self, ctx: &Context, scope: u8) -> Option<Event> {
        let (active, click) = inbox(self.id, |owner| {
            owner.changed = false;
            if self.scope != Some(scope) {
                owner.published = None;
                owner.click = None;
            }
            (owner.active, owner.click.take())
        })?;
        if self.scope != Some(scope) || self.active != active {
            self.controls.clear();
        }
        self.scope = Some(scope);
        self.active = active;
        if active {
            ctx.enable_accesskit();
        } else {
            ctx.disable_accesskit();
        }
        let control = self
            .controls
            .iter()
            .find(|control| Some(control.virtual_id) == click && control.flags & 1 != 0)?;
        Some(Event::AccessKitActionRequest(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: control.target,
            data: None,
        }))
    }

    pub fn publish(
        &mut self,
        app: &AndroidApp,
        output: &PlatformOutput,
        screen: Rect,
        scale: f32,
        scope: u8,
    ) -> Result<()> {
        if !self.active {
            return Ok(());
        }
        let mut next = Vec::new();
        if self.scope == Some(scope)
            && let Some(tree) = &output.accesskit_update
        {
            for (target, node) in &tree.nodes {
                if node.description() != Some(MARKER) || node.is_hidden() {
                    continue;
                }
                let (Some(label), Some(bounds)) = (node.label(), node.bounds()) else {
                    continue;
                };
                let bounds = Rect::from_min_max(
                    pos2(bounds.x0 as f32, bounds.y0 as f32),
                    pos2(bounds.x1 as f32, bounds.y1 as f32),
                );
                let visible = bounds.intersect(screen);
                if !bounds.is_finite() || !visible.is_positive() {
                    continue;
                }
                let virtual_id =
                    match self.controls.iter().find(|control| {
                        control.target == *target && control.label.as_ref() == label
                    }) {
                        Some(control) => control.virtual_id,
                        None => {
                            let id = self.next_virtual_id;
                            let Some(after) = id.checked_add(1) else {
                                break;
                            };
                            self.next_virtual_id = after;
                            id
                        }
                    };
                let flags = i32::from(!node.is_disabled() && node.supports_action(Action::Click))
                    | (i32::from(node.toggled() == Some(Toggled::True)) << 1);
                next.push(Control {
                    target: *target,
                    label: label.into(),
                    bounds: [
                        (visible.min.x * scale).floor() as i32,
                        (visible.min.y * scale).floor() as i32,
                        (visible.max.x * scale).ceil() as i32,
                        (visible.max.y * scale).ceil() as i32,
                    ],
                    flags,
                    virtual_id,
                });
                if next.len() == MAX_CONTROLS {
                    break;
                }
            }
        }
        next.sort_by_key(|control| (control.bounds[1], control.bounds[0], control.virtual_id));
        if next != self.controls || inbox(self.id, |owner| owner.published.is_none()) == Some(true)
        {
            self.replace(app, next)?;
        }
        Ok(())
    }

    pub fn hide(&mut self, app: &AndroidApp, ctx: &Context) {
        self.scope = None;
        ctx.disable_accesskit();
        if !self.controls.is_empty() {
            let _ = self.replace(app, Vec::new());
        }
        self.controls.clear();
        inbox(self.id, |owner| {
            owner.published = None;
            owner.click = None;
            owner.changed = false;
        });
    }

    fn replace(&mut self, app: &AndroidApp, controls: Vec<Control>) -> Result<()> {
        self.frame = self
            .frame
            .checked_add(1)
            .expect("accessibility frame exhausted");
        let frame = self.frame;
        inbox(self.id, |owner| {
            owner.published = owner.active.then_some(frame);
            owner.click = None;
        });
        let encoded = controls
            .iter()
            .flat_map(|control| {
                let [left, top, right, bottom] = control.bounds;
                [control.virtual_id, left, top, right, bottom, control.flags]
            })
            .collect::<Vec<i32>>();
        let result = jni_activity::call(app, |env, activity| {
            env.with_local_frame(MAX_CONTROLS + 8, |env| -> Result<()> {
                let data = JIntArray::new(env, encoded.len())?;
                data.set_region(env, 0, &encoded)?;
                let empty = env.new_string("")?;
                let names = JObjectArray::<JString>::new(env, controls.len(), &empty)?;
                for (index, control) in controls.iter().enumerate() {
                    let name = env.new_string(&*control.label)?;
                    names.set_element(env, index, &name)?;
                }
                env.call_method(
                    activity,
                    jni_str!("publishNativeAccessibility"),
                    jni_sig!((long, long, [int], [java.lang.String]) -> void),
                    &[
                        self.id.into(),
                        frame.into(),
                        (&data).into(),
                        (&names).into(),
                    ],
                )?;
                Ok(())
            })
        });
        if result.is_ok() {
            self.controls = controls;
        } else {
            inbox(self.id, |owner| owner.published = None);
        }
        result
    }
}

impl Drop for Accessibility {
    fn drop(&mut self) {
        if let Ok(mut registered) = REGISTRY.lock()
            && registered
                .owner
                .as_ref()
                .is_some_and(|owner| owner.id == self.id)
        {
            registered.owner = None;
        }
    }
}

fn inbox<T>(id: i64, with: impl FnOnce(&mut Inbox) -> T) -> Option<T> {
    let mut registry = REGISTRY.lock().ok()?;
    registry
        .owner
        .as_mut()
        .filter(|owner| owner.id == id)
        .map(with)
}

#[unsafe(no_mangle)]
extern "system" fn Java_tech_lolli_toolbox_NativeAccessibility_stateChanged(
    _env: *mut sys::JNIEnv,
    _class: sys::jclass,
    id: sys::jlong,
    active: sys::jboolean,
) {
    inbox(id, |owner| {
        if owner.active != active {
            owner.active = active;
            owner.changed = true;
            owner.published = None;
            owner.click = None;
            owner.waker.wake();
        }
    });
}

#[unsafe(no_mangle)]
extern "system" fn Java_tech_lolli_toolbox_NativeAccessibility_click(
    _env: *mut sys::JNIEnv,
    _class: sys::jclass,
    id: sys::jlong,
    frame: sys::jlong,
    control: sys::jint,
) -> sys::jboolean {
    inbox(id, |owner| {
        if !owner.active || owner.published != Some(frame) || owner.click.is_some() {
            return false;
        }
        owner.click = Some(control);
        owner.waker.wake();
        true
    })
    .unwrap_or(false)
}
