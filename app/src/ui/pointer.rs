use android_activity::input::{MotionAction, MotionEvent};
use egui::{Event, Modifiers, PointerButton, Pos2, pos2};

const MAX_EVENTS: usize = 128;

#[derive(Default)]
pub(crate) struct Pointer {
    id: Option<i32>,
    last: Pos2,
    events: Vec<Event>,
}

impl Pointer {
    pub fn motion(&mut self, event: &MotionEvent<'_>, scale: f32) -> bool {
        let action = event.action();
        match action {
            MotionAction::Down | MotionAction::Up | MotionAction::PointerUp => {
                if event.pointer_index() >= event.pointer_count() {
                    return false;
                }
                let input = event.pointer_at_index(event.pointer_index());
                let down = action == MotionAction::Down;
                if !down && self.id != Some(input.pointer_id()) {
                    return false;
                }
                self.last = pos2(input.x() / scale, input.y() / scale);
                if down {
                    self.id = Some(input.pointer_id());
                }
                self.push(Event::PointerButton {
                    pos: self.last,
                    button: PointerButton::Primary,
                    pressed: down,
                    modifiers: Modifiers::NONE,
                });
                if !down {
                    self.id = None;
                    self.push(Event::PointerGone);
                }
                true
            }
            MotionAction::Move | MotionAction::HoverMove => {
                let Some(input) = event
                    .pointers()
                    .find(|p| self.id.is_none_or(|id| p.pointer_id() == id))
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
            self.events.push(Event::PointerGone);
            self.events.push(Event::PointerButton {
                pos: self.last,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            });
        }
        self.events.push(event);
    }

    pub fn cancel(&mut self) {
        // A cancelled drag must not synthesize a click on its last widget.
        // egui treats the lost window focus as release of held inputs.
        self.id = None;
        self.push(Event::WindowFocused(false));
        self.push(Event::PointerGone);
    }

    pub fn take(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }
}
