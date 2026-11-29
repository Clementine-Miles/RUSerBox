use std::{
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    thread,
    time::Duration,
};

use super::window::WindowState;
use crate::graphics::{
    context::Result,
    frame::{Outcome, Renderer},
    surface::Surface,
};
use android_activity::AndroidApp;
use android_activity::ndk::configuration::UiModeNight;
use android_activity::ndk::native_window::NativeWindow;
use ash::vk;

struct Display {
    generation: u64,
    size: vk::Extent2D,
    renderer: Renderer,
    reported: bool,
}

enum Job {
    Create(u64, NativeWindow, vk::Extent2D),
    Resize(Box<Display>, vk::Extent2D),
    Retire(Box<Display>),
}

impl Job {
    fn run(self) -> Result<Option<Box<Display>>> {
        match self {
            Self::Create(generation, window, size) => {
                let renderer = Renderer::new(Surface::android(&window)?, size)?;
                Ok(Some(Box::new(Display {
                    generation,
                    size,
                    renderer,
                    reported: false,
                })))
            }
            Self::Resize(mut display, size) => {
                display.renderer.resize(size)?;
                display.size = size;
                Ok(Some(display))
            }
            Self::Retire(_display) => Ok(None),
        }
    }
}

pub struct Presentation {
    work: Option<SyncSender<Job>>,
    results: Option<Receiver<Result<Option<Box<Display>>>>>,
    pending: Option<u64>,
    live: Option<Box<Display>>,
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
            reconfigure: false,
            recoveries: 0,
        }
    }

    fn schedule(&mut self, generation: u64, job: Job) {
        // Only one job may be in flight. No worker wait on the looper.
        assert!(self.pending.is_none());
        self.work
            .as_ref()
            .unwrap()
            .try_send(job)
            .expect("graphics maintenance worker stopped");
        self.pending = Some(generation);
    }

    pub fn new_window(&mut self) {
        self.reconfigure = false;
        self.recoveries = 0;
    }

    pub fn step(&mut self, app: &AndroidApp, state: &mut WindowState) -> Option<Duration> {
        if let Some(generation) = self.pending {
            match self.results.as_ref().unwrap().try_recv() {
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    status(app, "Vulkan maintenance worker stopped");
                    state.rendered();
                    return None;
                }
                Ok(result) => {
                    self.pending = None;
                    match result {
                        Ok(display) => self.live = display,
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
            let old = self.live.take().unwrap();
            self.schedule(state.generation, Job::Retire(old));
            return None;
        }
        if !state.needs_frame() {
            return None;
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
            self.schedule(
                state.generation,
                Job::Create(state.generation, window, size),
            );
            return None;
        };
        if display.size != size || self.reconfigure {
            self.reconfigure = false;
            let old = self.live.take().unwrap();
            self.schedule(state.generation, Job::Resize(old, size));
            return None;
        }
        let background = match app.config().ui_mode_night() {
            UiModeNight::No => crate::theme::LIGHT_SURFACE,
            _ => crate::theme::DARK_SURFACE,
        };
        match display.renderer.draw(background) {
            Ok(Outcome::Presented) => {
                if !display.reported {
                    status(
                        app,
                        &format!("Vulkan frame presented on {}", display.renderer.ctx.name),
                    );
                    display.reported = true;
                }
                self.recoveries = 0;
                state.rendered();
                None
            }
            Ok(Outcome::Busy) => Some(Duration::from_millis(8)),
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
                self.schedule(state.generation, Job::Retire(old));
                self.failed(app, state, &err)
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
        let results = self.results.take().unwrap();
        thread::spawn(move || {
            drop(live);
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
