use android_activity::AndroidApp;

use super::{Client, TabId};
use crate::platform::foreground::{Error, Kind, Lease, Status};

pub(super) struct BackgroundTerminal {
    tab: TabId,
    lease: Lease,
}

impl Client {
    pub(crate) fn start_background_terminal(
        &mut self,
        app: &AndroidApp,
        tab: TabId,
    ) -> Result<(), Error> {
        if self
            .background_terminal
            .as_ref()
            .is_some_and(|owner| !owner.lease.status().finished())
        {
            return Err(Error::Busy);
        }
        let (cancel, finished) = self
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.background_tokens(tab))
            .ok_or(Error::OperationEnded)?;
        self.background_terminal = None;
        let repaint = self.repaint.clone();
        let lease = Lease::start(
            app,
            self.runtime(),
            Kind::Terminal,
            cancel,
            finished,
            move || {
                repaint.signal();
            },
        )?;
        self.background_terminal = Some(BackgroundTerminal { tab, lease });
        Ok(())
    }

    pub(crate) fn background_terminal_status(&self, tab: TabId) -> Option<Status> {
        self.background_terminal
            .as_ref()
            .filter(|owner| owner.tab == tab)
            .map(|owner| owner.lease.status())
    }
}
