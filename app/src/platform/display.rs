use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread,
    time::Duration,
};

use super::window::WindowState;
use crate::graphics::{
    context::{Context, InstanceOwner, Result},
    frame::{Outcome, Renderer},
    gui::TextureSet,
    surface::Surface,
    terminal::TerminalView,
};
use android_activity::AndroidApp;
use android_activity::ndk::native_window::NativeWindow;
use ash::{khr, vk};

struct Display {
    generation: u64,
    size: vk::Extent2D,
    renderer: Renderer,
    reported: bool,
}

enum Job {
    Create(u64, NativeWindow, vk::Extent2D, Option<Arc<Context>>),
    Resize(Box<Display>, vk::Extent2D),
    GuiTextures(Box<Display>, TextureSet),
    Terminal(Box<Display>, Box<TerminalView>),
    Detach(Box<Display>),
    Discard(Box<Display>),
}

enum Completed {
    Attached(Box<Display>),
    Detached(Arc<Context>),
    Discarded,
}

impl Job {
    fn run(self) -> Result<Completed> {
        match self {
            Self::Create(generation, window, size, reusable) => {
                let owner = match &reusable {
                    Some(ctx) => ctx.instance.clone(),
                    None => InstanceOwner::new(khr::android_surface::NAME)?,
                };
                let surface = Surface::android(owner, &window)?;
                let renderer = Renderer::new(surface, size, reusable)?;
                Ok(Completed::Attached(Box::new(Display {
                    generation,
                    size,
                    renderer,
                    reported: false,
                })))
            }
            Self::Resize(mut display, size) => {
                display.renderer.resize(size)?;
                display.size = size;
                Ok(Completed::Attached(display))
            }
            Self::GuiTextures(mut display, textures) => {
                display.renderer.upload_gui(&textures)?;
                Ok(Completed::Attached(display))
            }
            Self::Terminal(mut display, view) => {
                display.renderer.prepare_terminal(*view)?;
                Ok(Completed::Attached(display))
            }
            Self::Detach(display) => Ok(Completed::Detached(display.renderer.detach()?)),
            Self::Discard(_display) => Ok(Completed::Discarded),
        }
    }
}

pub struct Presentation {
    work: Option<SyncSender<Job>>,
    results: Option<Receiver<Result<Completed>>>,
    pending: Option<u64>,
    live: Option<Box<Display>>,
    reusable: Option<Arc<Context>>,
    prepared: Option<Arc<crate::ui::Paint>>,
    reconfigure: bool,
    recoveries: u8,
}

impl Presentation {
    pub fn new(app: &AndroidApp) -> Self {
        let (work, jobs) = mpsc::sync_channel::<Job>(1);
        let (done, results) = mpsc::sync_channel(1);
        let wake = app.create_waker();
        thread::spawn(move || {
            while let Ok(job) = jobs.recv() {
                if done.send(job.run()).is_err() {
                    break;
                }
                wake.wake();
            }
        });
        Self {
            work: Some(work),
            results: Some(results),
            pending: None,
            live: None,
            reusable: None,
            prepared: None,
            reconfigure: false,
            recoveries: 0,
        }
    }

    fn schedule(
        &mut self,
        app: &AndroidApp,
        state: &mut WindowState,
        generation: u64,
        job: Job,
    ) -> bool {
        let job = match self.work.as_ref().unwrap().try_send(job) {
            Ok(()) => {
                self.pending = Some(generation);
                return true;
            }
            Err(TrySendError::Full(job) | TrySendError::Disconnected(job)) => job,
        };
        // The failed send returns the renderer. Retire it off the looper.
        thread::spawn(move || drop(job));
        self.stop_worker(app, state);
        false
    }

    fn stop_worker(&mut self, app: &AndroidApp, state: &mut WindowState) {
        self.work.take();
        self.pending = None;
        self.prepared = None;
        state.rendered();
        status(app, "Vulkan maintenance worker stopped");
    }

    pub fn new_window(&mut self) {
        self.prepared = None;
        self.reconfigure = false;
        self.recoveries = 0;
    }

    pub fn step(
        &mut self,
        app: &AndroidApp,
        state: &mut WindowState,
        ui: &mut crate::ui::AppUi,
    ) -> Option<Duration> {
        self.work.as_ref()?;
        if let Some(generation) = self.pending {
            match self.results.as_ref().unwrap().try_recv() {
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    self.stop_worker(app, state);
                    return None;
                }
                Ok(result) => {
                    self.pending = None;
                    match result {
                        Ok(Completed::Attached(display)) => self.live = Some(display),
                        Ok(Completed::Detached(ctx)) => self.reusable = Some(ctx),
                        Ok(Completed::Discarded) => {}
                        Err(err) if generation == state.generation => {
                            return self.failed(app, state, &*err);
                        }
                        Err(_) => {}
                    }
                }
            }
        }
        if self
            .live
            .as_ref()
            .is_some_and(|d| d.generation != state.generation)
        {
            self.prepared = None;
            let old = self.live.take().unwrap();
            self.schedule(app, state, old.generation, Job::Detach(old));
            return None;
        }
        if state.can_render() && ui.next_repaint().is_some_and(|time| time.is_zero()) {
            state.redraw();
        }
        if !state.needs_frame() {
            self.prepared = None;
            return state.can_render().then(|| ui.next_repaint()).flatten();
        }
        let window = app.native_window()?;
        let size = vk::Extent2D {
            width: window.width().max(0) as u32,
            height: window.height().max(0) as u32,
        };
        if size.width == 0 || size.height == 0 {
            return None;
        }
        let Some(display) = self.live.as_mut() else {
            let reusable = self.reusable.take();
            self.schedule(
                app,
                state,
                state.generation,
                Job::Create(state.generation, window, size, reusable),
            );
            return None;
        };
        if display.size != size || self.reconfigure {
            self.prepared = None;
            ui.invalidate();
            self.reconfigure = false;
            let old = self.live.take().unwrap();
            self.schedule(app, state, state.generation, Job::Resize(old, size));
            return None;
        }
        // Finish a frame already handed to the maintenance worker. The next
        // redraw catches up if the UI advanced while that work was in flight.
        let paint = match self.prepared.take().map_or_else(|| ui.paint(app, size), Ok) {
            Ok(paint) => paint,
            Err(error) => return self.failed(app, state, &*error),
        };
        if !display.renderer.gui_ready(&paint.gui.textures) {
            let old = self.live.take().unwrap();
            if self.schedule(
                app,
                state,
                state.generation,
                Job::GuiTextures(old, paint.gui.textures.clone()),
            ) {
                self.prepared = Some(paint);
            }
            return None;
        }
        if let Some(view) = &paint.terminal
            && !display.renderer.terminal_ready(view)
        {
            let old = self.live.take().unwrap();
            if self.schedule(
                app,
                state,
                state.generation,
                Job::Terminal(old, Box::new(view.clone())),
            ) {
                self.prepared = Some(paint);
            }
            return None;
        }
        let terminal = paint.terminal.is_some();
        match display
            .renderer
            .draw_gui(paint.colors, &paint.gui, terminal)
        {
            Ok(Outcome::Presented) => {
                if !display.reported {
                    status(
                        app,
                        &format!("Vulkan frame presented on {}", display.renderer.ctx.name),
                    );
                    display.reported = true;
                }
                self.recoveries = 0;
                if !ui.is_current(&paint) {
                    Some(Duration::ZERO)
                } else if terminal && display.renderer.terminal_needs_redraw() {
                    Some(Duration::from_millis(8))
                } else {
                    state.rendered();
                    ui.next_repaint()
                }
            }
            Ok(Outcome::Busy) => {
                self.prepared = Some(paint);
                Some(Duration::from_millis(8))
            }
            Ok(Outcome::Reconfigure) => {
                self.reconfigure = true;
                Some(Duration::from_millis(16))
            }
            Ok(Outcome::ZeroExtent) => {
                // Wait for a new window event before querying capabilities again.
                self.reconfigure = true;
                state.rendered();
                None
            }
            Err(err) => {
                let old = self.live.take().unwrap();
                if self.schedule(app, state, state.generation, Job::Discard(old)) {
                    self.failed(app, state, &*err)
                } else {
                    None
                }
            }
        }
    }

    fn failed(
        &mut self,
        app: &AndroidApp,
        state: &mut WindowState,
        err: &(dyn std::error::Error + 'static),
    ) -> Option<Duration> {
        status(app, &format!("Vulkan frame unavailable: {err}"));
        if matches!(
            err.downcast_ref::<vk::Result>().copied(),
            Some(
                vk::Result::ERROR_DEVICE_LOST
                    | vk::Result::ERROR_SURFACE_LOST_KHR
                    | vk::Result::ERROR_OUT_OF_DATE_KHR
            )
        ) && self.recoveries < 2
        {
            self.recoveries += 1;
            return Some(Duration::from_millis(50));
        }
        state.rendered();
        None
    }
}

impl Drop for Presentation {
    fn drop(&mut self) {
        // Stop submitting immediately. The worker or a queued reply may still own
        // the last device/surface. Drain both away from Android's Destroy callback.
        self.work.take();
        let live = self.live.take();
        let reusable = self.reusable.take();
        let results = self.results.take().unwrap();
        thread::spawn(move || {
            drop(live);
            drop(reusable);
            for result in results {
                drop(result);
            }
        });
    }
}

fn status(app: &AndroidApp, message: &str) {
    if let Err(err) = crate::report_status(app, message) {
        eprintln!("Could not report surface status: {err}")
    }
}
