//! Window work may complete after rotation, pause, or Activity teardown.
#[derive(Default)]
pub struct WindowState {
    pub generation: u64,
    available: bool,
    resumed: bool,
    dirty: bool,
}

impl WindowState {
    pub fn set_window(&mut self, available: bool) {
        self.generation += 1;
        self.available = available;
        self.dirty = available;
    }

    pub fn set_resumed(&mut self, resumed: bool) {
        self.resumed = resumed;
        if resumed {
            self.redraw();
        }
    }

    pub fn redraw(&mut self) {
        self.dirty = true;
    }
    pub fn rendered(&mut self) {
        self.dirty = false;
    }
    pub fn needs_frame(&self) -> bool {
        self.can_render() && self.dirty
    }

    pub fn can_render(&self) -> bool {
        self.resumed && self.available
    }
}

#[cfg(test)]
mod tests {
    use super::WindowState;

    #[test]
    fn window_can_arrive_before_resume() {
        let mut state = WindowState::default();
        state.set_window(true);
        assert!(!state.needs_frame());
        state.set_resumed(true);
        assert!(state.needs_frame());
        state.rendered();
        assert!(!state.needs_frame());
    }

    #[test]
    fn paused_output_redraws_once_after_resume() {
        let mut state = WindowState::default();
        state.set_resumed(true);
        assert!(!state.needs_frame());
        state.set_window(true);
        state.rendered();
        state.set_resumed(false);
        state.redraw();
        assert!(!state.needs_frame());
        state.set_resumed(true);
        assert!(state.needs_frame());
        state.rendered();
        assert!(!state.needs_frame());
    }

    #[test]
    fn a_revoked_window_invalidates_work_even_if_replaced_while_paused() {
        let mut state = WindowState::default();
        state.set_window(true);
        let original = state.generation;
        state.set_window(false);
        state.set_resumed(true);
        assert!(!state.needs_frame());
        state.set_window(true);
        assert_ne!(state.generation, original);
        assert!(state.needs_frame());
    }
}
