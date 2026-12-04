use android_activity::input::{Axis, MetaState, MotionAction, MotionEvent};
use egui::{Event, Modifiers, MouseWheelUnit, PointerButton, Pos2, pos2, vec2};

const MAX_EVENTS: usize = 128;

#[derive(Default)]
pub(crate) struct Pointer {
    pressed: Option<(i32, PointerButton)>,
    last: Pos2,
    events: Vec<Event>,
}

impl Pointer {
    pub fn motion(&mut self, event: &MotionEvent<'_>, scale: f32) -> bool {
        let action = event.action();
        match action {
            MotionAction::Scroll => {
                let Some(input) = event.pointers().next() else {
                    return false;
                };
                let delta = vec2(
                    input.axis_value(Axis::Hscroll),
                    input.axis_value(Axis::Vscroll),
                );
                if !delta.x.is_finite() || !delta.y.is_finite() {
                    return false;
                }
                self.last = pos2(input.x() / scale, input.y() / scale);
                self.push(Event::PointerMoved(self.last));
                self.push(Event::MouseWheel {
                    unit: MouseWheelUnit::Line,
                    delta,
                    phase: egui::TouchPhase::Move,
                    modifiers: modifiers(event.meta_state()),
                });
                true
            }
            MotionAction::Down | MotionAction::Up | MotionAction::PointerUp => {
                if event.pointer_index() >= event.pointer_count() {
                    return false;
                }
                let input = event.pointer_at_index(event.pointer_index());
                let down = action == MotionAction::Down;
                self.last = pos2(input.x() / scale, input.y() / scale);
                let button = if down {
                    let buttons = event.button_state();
                    let button = if buttons.secondary() {
                        PointerButton::Secondary
                    } else if buttons.teriary() {
                        PointerButton::Middle
                    } else {
                        PointerButton::Primary
                    };
                    self.pressed = Some((input.pointer_id(), button));
                    button
                } else {
                    let Some((id, button)) = self.pressed else {
                        return false;
                    };
                    if id != input.pointer_id() {
                        return false;
                    }
                    self.pressed = None;
                    button
                };
                self.push(Event::PointerButton {
                    pos: self.last,
                    button,
                    pressed: down,
                    modifiers: modifiers(event.meta_state()),
                });
                if !down {
                    self.push(Event::PointerGone);
                }
                true
            }
            MotionAction::Move | MotionAction::HoverMove => {
                let Some(input) = event
                    .pointers()
                    .find(|p| self.pressed.is_none_or(|(id, _)| p.pointer_id() == id))
                else {
                    return false;
                };
                self.last = pos2(input.x() / scale, input.y() / scale);
                self.push(Event::PointerMoved(self.last));
                true
            }
            MotionAction::Cancel | MotionAction::HoverExit => {
                self.cancel();
                true
            }
            _ => false,
        }
    }

    fn push(&mut self, event: Event) {
        if matches!(
            (&event, self.events.last()),
            (Event::PointerMoved(_), Some(Event::PointerMoved(_)))
        ) {
            self.events.pop();
        }
        if self.events.len() == MAX_EVENTS {
            // Ignore an overlong batch and reset the egui gesture state.
            self.events.clear();
            self.events.push(Event::WindowFocused(false));
            self.events.push(Event::PointerGone);
        }
        self.events.push(event);
    }

    pub fn cancel(&mut self) {
        // A cancelled drag must not synthesize a click on its last widget.
        // egui treats the lost window focus as release of held inputs.
        self.pressed = None;
        self.push(Event::WindowFocused(false));
        self.push(Event::PointerGone);
    }

    pub fn take(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }
}

fn modifiers(meta: MetaState) -> Modifiers {
    Modifiers {
        alt: meta.alt_on(),
        ctrl: meta.ctrl_on(),
        shift: meta.shift_on(),
        mac_cmd: false,
        command: meta.ctrl_on(),
    }
}
