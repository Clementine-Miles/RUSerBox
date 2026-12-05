use egui::Context;

use super::{Field, Page, WorkspaceUi};

impl WorkspaceUi {
    pub(crate) fn has_confirmation(&self) -> bool {
        self.forget_host.is_some()
    }

    pub(crate) fn handles_back(&self) -> bool {
        self.forget_host.is_some() || self.page != Page::Machines
    }

    pub(crate) fn navigate_back(&mut self, ctx: &Context) -> bool {
        if self.forget_host.take().is_some() {
            return true;
        }
        if self.page == Page::Workspace && self.review.active() {
            self.review.close();
            ctx.memory_mut(|memory| memory.surrender_focus(Field::Search.id()));
            return true;
        }
        if self.page != Page::Machines {
            self.page = Page::Machines;
            self.clear_password(ctx);
            self.close_keyboard();
            self.client.observe(false);
            return true;
        }
        false
    }
}
