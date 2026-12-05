//! Host-only WSI fixture. The APK exclusively uses VK_KHR_android_surface.
use super::{
    context::InstanceOwner,
    frame::{Outcome, Renderer},
    surface::{Surface, extent},
};
use ash::{ext, khr, vk};
use std::{
    ffi::{CStr, c_void},
    ptr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use x11_dl::xlib;

pub(super) fn create_instance(
    entry: &ash::Entry,
    info: vk::InstanceCreateInfo<'_>,
    names: &[*const std::ffi::c_char],
) -> Result<ash::Instance, vk::Result> {
    let layers = [c"VK_LAYER_KHRONOS_validation".as_ptr()];
    let mut extensions = names.to_vec();
    extensions.extend([
        ext::debug_utils::NAME.as_ptr(),
        ext::validation_features::NAME.as_ptr(),
    ]);
    let enabled = [vk::ValidationFeatureEnableEXT::SYNCHRONIZATION_VALIDATION];
    let mut validation = vk::ValidationFeaturesEXT::default().enabled_validation_features(&enabled);
    let info = info
        .enabled_layer_names(&layers)
        .enabled_extension_names(&extensions)
        .push_next(&mut validation);
    unsafe { entry.create_instance(&info, None) }
}

#[test]
fn swapchain_extent_respects_window_and_surface_bounds() {
    let mut caps = vk::SurfaceCapabilitiesKHR::default()
        .current_extent(size(u32::MAX, u32::MAX))
        .min_image_extent(size(16, 32))
        .max_image_extent(size(256, 128));
    assert_eq!(extent(&caps, size(500, 2)), Some(size(256, 32)));
    assert_eq!(extent(&caps, size(0, 100)), None);
    caps.current_extent = size(100, 64);
    assert_eq!(extent(&caps, size(192, 96)), Some(size(100, 64)));
    caps.current_extent = size(0, 0);
    assert_eq!(extent(&caps, size(192, 96)), None);
}

fn size(width: u32, height: u32) -> vk::Extent2D {
    vk::Extent2D { width, height }
}

unsafe extern "system" fn message(
    _: vk::DebugUtilsMessageSeverityFlagsEXT,
    _: vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    user: *mut c_void,
) -> vk::Bool32 {
    unsafe {
        (*user.cast::<AtomicUsize>()).fetch_add(1, Ordering::Relaxed);
        eprintln!(
            "Vulkan validation: {}",
            CStr::from_ptr((*data).p_message).to_string_lossy()
        );
    }
    vk::FALSE
}

/// Counts validation warnings and errors for the instance's lifetime.
struct Messages {
    debug: ext::debug_utils::Instance,
    messenger: vk::DebugUtilsMessengerEXT,
    issues: Box<AtomicUsize>,
}

impl Messages {
    fn new(owner: &InstanceOwner) -> Self {
        let issues = Box::new(AtomicUsize::new(0));
        let debug = ext::debug_utils::Instance::new(&owner.entry, &owner.instance);
        let info = vk::DebugUtilsMessengerCreateInfoEXT::default()
            .message_severity(
                vk::DebugUtilsMessageSeverityFlagsEXT::WARNING
                    | vk::DebugUtilsMessageSeverityFlagsEXT::ERROR,
            )
            .message_type(
                vk::DebugUtilsMessageTypeFlagsEXT::GENERAL
                    | vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION
                    | vk::DebugUtilsMessageTypeFlagsEXT::PERFORMANCE,
            )
            .pfn_user_callback(Some(message))
            .user_data((&raw const *issues).cast_mut().cast());
        let messenger = unsafe { debug.create_debug_utils_messenger(&info, None) }.unwrap();
        Self {
            debug,
            messenger,
            issues,
        }
    }

    /// Destroys the messenger and returns the count; call after the renderer is gone.
    fn finish(self) -> usize {
        unsafe {
            self.debug
                .destroy_debug_utils_messenger(self.messenger, None)
        };
        self.issues.load(Ordering::Relaxed)
    }
}

struct TestWindow {
    x: xlib::Xlib,
    display: *mut xlib::Display,
    id: xlib::Window,
}

impl TestWindow {
    fn new() -> Self {
        let x = xlib::Xlib::open().unwrap();
        unsafe {
            let display = (x.XOpenDisplay)(ptr::null());
            assert!(
                !display.is_null(),
                "DISPLAY must refer to an X11 test server"
            );
            let root = (x.XDefaultRootWindow)(display);
            let id = (x.XCreateSimpleWindow)(display, root, 0, 0, 80, 64, 0, 0, 0);
            (x.XMapWindow)(display, id);
            (x.XSync)(display, 0);
            Self { x, display, id }
        }
    }

    fn pixel(&self, x: i32, y: i32) -> u64 {
        unsafe {
            let img = (self.x.XGetImage)(self.display, self.id, x, y, 1, 1, !0, xlib::ZPixmap);
            assert!(!img.is_null());
            let pixel = (self.x.XGetPixel)(img, 0, 0);
            (self.x.XDestroyImage)(img);
            pixel
        }
    }

    fn surface(&self, owner: Arc<InstanceOwner>) -> Surface {
        let xlib = khr::xlib_surface::Instance::new(&owner.entry, &owner.instance);
        let info = vk::XlibSurfaceCreateInfoKHR::default()
            .dpy(self.display.cast())
            .window(self.id);
        Surface::new(
            owner,
            unsafe { xlib.create_xlib_surface(&info, None) }.unwrap(),
        )
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        unsafe {
            (self.x.XDestroyWindow)(self.display, self.id);
            (self.x.XCloseDisplay)(self.display);
        }
    }
}

fn present_color(
    window: &TestWindow,
    renderer: &mut Renderer,
    extent: vk::Extent2D,
    colors: crate::theme::Surfaces,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(
            Instant::now() < deadline,
            "acquire/present did not make progress"
        );
        match renderer.draw(colors).unwrap() {
            Outcome::Presented => break,
            Outcome::Busy => thread::sleep(Duration::from_millis(1)),
            Outcome::Reconfigure => renderer.resize(extent).unwrap(),
            Outcome::ZeroExtent => panic!("unexpected zero extent"),
        }
    }
    let [r, g, b] = colors.canvas;
    let expected = u64::from(u32::from_be_bytes([0, r, g, b]));
    // Presentation can finish after graphics. Check the far edge of the new extent too.
    while [
        window.pixel(0, 0),
        window.pixel(extent.width as i32 - 1, extent.height as i32 - 1),
    ] != [expected; 2]
    {
        assert!(
            Instant::now() < deadline,
            "presented image did not contain {expected:#08x}"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
#[ignore = "requires an unobscured 24-bit X11 test display, Vulkan 1.3 and Khronos validation layers"]
fn present_readback_and_resize_with_sync_validation() {
    present_readback_and_resize(true);
}

/// The path of Android 13 drivers without `VK_EXT_swapchain_maintenance1`:
/// present semaphores are reused per image and retired swapchains wait for
/// the present queue. Synchronization validation must stay silent.
#[test]
#[ignore = "requires an unobscured 24-bit X11 test display, Vulkan 1.3 and Khronos validation layers"]
fn present_without_presentation_fences_with_sync_validation() {
    present_readback_and_resize(false);
}

fn present_readback_and_resize(present_fences: bool) {
    use crate::theme::{Brightness, Surfaces, Theme};

    let dark = Theme::default().resolve(Brightness::Dark).surfaces;
    let light = Theme::default().resolve(Brightness::Light).surfaces;
    let window = TestWindow::new();
    let owner =
        InstanceOwner::with_present_fences(khr::xlib_surface::NAME, present_fences).unwrap();
    let messages = Messages::new(&owner);
    let mut renderer = Renderer::new(window.surface(owner.clone()), size(80, 64), None).unwrap();
    eprintln!(
        "WSI device: {} (presentation fences: {})",
        renderer.ctx.name, renderer.ctx.present_fences
    );
    if !present_fences {
        assert!(!renderer.ctx.present_fences);
    }
    for (round, (w, h)) in [(80, 64), (120, 72), (192, 96)].into_iter().enumerate() {
        if round > 0 {
            unsafe {
                (window.x.XResizeWindow)(window.display, window.id, w, h);
                (window.x.XSync)(window.display, 0);
            }
            renderer.resize(size(w, h)).unwrap();
        }
        for n in 0..8 {
            let colors = match n {
                0 => dark,
                1 => light,
                _ => Surfaces {
                    canvas: [8 + n, 23 + round as u8, 180 + n],
                    ..dark
                },
            };
            present_color(&window, &mut renderer, size(w, h), colors);
        }
    }
    // Submit without pixel readback between frames, then immediately retire
    // the last swapchain. No reacquire of its final presented image occurs.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut sent = 0;
    while sent < 64 {
        assert!(Instant::now() < deadline);
        let colors = Surfaces {
            canvas: [sent, 0, 0],
            ..dark
        };
        match renderer.draw(colors).unwrap() {
            Outcome::Presented => sent += 1,
            Outcome::Busy => thread::sleep(Duration::from_millis(1)),
            Outcome::Reconfigure => renderer.resize(size(192, 96)).unwrap(),
            Outcome::ZeroExtent => panic!("unexpected zero extent"),
        }
    }
    let ctx = renderer.detach().unwrap();
    drop(window);

    let replacement = TestWindow::new();
    let extent = size(80, 64);
    let mut renderer = Renderer::new(
        replacement.surface(owner.clone()),
        extent,
        Some(ctx.clone()),
    )
    .unwrap();
    assert!(Arc::ptr_eq(&ctx, &renderer.ctx));
    drop(ctx);
    present_color(&replacement, &mut renderer, extent, light);
    #[cfg(feature = "sdf-validation")]
    {
        use super::{preview, sdf::GlyphField, sdf_validation};

        sdf_validation::check(&renderer.ctx);
        let glyph = GlyphField::new(
            renderer.ctx.clone(),
            sdf_validation::EXTENT,
            &sdf_validation::EDGES,
        )
        .unwrap();
        renderer.set_glyph(glyph).unwrap();
        let packed = |[r, g, b]: [u8; 3]| u64::from(u32::from_be_bytes([0, r, g, b]));
        for colors in [dark, light] {
            present_color(&replacement, &mut renderer, extent, colors);
            assert_eq!(replacement.pixel(8, 8), packed(colors.foreground));
            assert_eq!(replacement.pixel(15, 15), packed(colors.canvas));
            assert_ne!(replacement.pixel(4, 8), packed(colors.canvas));
        }
        let extent = size(64, 48);
        unsafe {
            (replacement.x.XResizeWindow)(
                replacement.display,
                replacement.id,
                extent.width,
                extent.height,
            );
            (replacement.x.XSync)(replacement.display, 0);
        }
        renderer.resize(extent).unwrap();
        present_color(&replacement, &mut renderer, extent, dark);
        assert_eq!(replacement.pixel(8, 8), packed(dark.foreground));

        let title = preview::title(renderer.ctx.clone()).unwrap();
        renderer.set_glyph(title).unwrap();
        present_color(&replacement, &mut renderer, extent, light);
        let lit = (8..36)
            .step_by(2)
            .flat_map(|y| (8..62).step_by(2).map(move |x| (x, y)))
            .filter(|&(x, y)| replacement.pixel(x, y) == packed(light.foreground))
            .count();
        assert!(
            lit > 12,
            "bundled title did not paint enough foreground samples: {lit}"
        );
        eprintln!(
            "direct swapchain SDF rendering preserved the hole, survived resize, changed theme colors, and clipped the shaped title"
        );
        gui_overlay(&replacement, &mut renderer, extent, light);
        terminal_overlay(&replacement, &mut renderer, extent);
    }
    drop(renderer);
    assert_eq!(messages.finish(), 0);
}

#[cfg(feature = "sdf-validation")]
fn terminal_overlay(window: &TestWindow, renderer: &mut Renderer, extent: vk::Extent2D) {
    use crate::graphics::gui::GuiTextures;
    use crate::services::terminal::snapshot;
    use ruserbox_terminal::{Dimensions, Terminal};

    let ctx = egui::Context::default();
    let mut textures = GuiTextures::default();
    let mut terminal = Terminal::new(Dimensions::new(2, 5).unwrap());
    terminal.feed(
        b"\x1b[?25l\x1b[48;2;255;0;0m \x1b[0m\x1b[38;2;0;255;0mO",
        |_| {},
    );
    for revision in 0..3 {
        if revision == 1 {
            terminal.feed(b"\x1b[2;1H\x1b[38;2;255;255;0mB", |_| {});
        }
        draw_terminal_and_check(
            window,
            renderer,
            extent,
            Arc::new(snapshot(&terminal, revision)),
            revision != 0,
            &ctx,
            &mut textures,
        );
    }
    eprintln!(
        "direct terminal quads verified SGR backgrounds, MSDF glyph colors, atlas updates and egui overlay order"
    );
}

/// Draws the grid with a blue egui square on top and waits for: a red SGR
/// background in cell (0, 0), GPU-generated green glyph pixels in cell
/// (0, 1), optionally a yellow glyph in cell (1, 0), and the overlay.
#[cfg(feature = "sdf-validation")]
fn draw_terminal_and_check(
    window: &TestWindow,
    renderer: &mut Renderer,
    extent: vk::Extent2D,
    grid: Arc<crate::services::terminal::Snapshot>,
    second_row: bool,
    ctx: &egui::Context,
    textures: &mut super::gui::GuiTextures,
) {
    use crate::graphics::terminal::{TerminalView, TerminalViewport};
    use crate::theme::{Brightness, Theme};
    use egui::{Color32, RawInput, Rect, pos2, vec2};

    let palette = Theme::default().resolve(Brightness::Dark);
    let view = TerminalView {
        grid,
        viewport: TerminalViewport::new([4, 4], [52, 40], 1.0, Default::default()),
        palette,
        selection: None,
        search: None,
    };
    assert!(!renderer.terminal_ready(&view));
    renderer.prepare_terminal(view).unwrap();
    let output = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(
                pos2(0.0, 0.0),
                vec2(extent.width as f32, extent.height as f32),
            )),
            ..Default::default()
        },
        |ui| {
            ui.painter().rect_filled(
                Rect::from_min_max(pos2(6.0, 7.0), pos2(11.0, 12.0)),
                0.0,
                Color32::BLUE,
            );
        },
    );
    let frame = textures.frame(ctx, output).unwrap();
    if !renderer.gui_ready(&frame.textures) {
        renderer.upload_gui(&frame.textures).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline);
        match renderer.draw_gui(palette.surfaces, &frame, true).unwrap() {
            Outcome::Presented => break,
            Outcome::Busy => thread::sleep(Duration::from_millis(1)),
            Outcome::Reconfigure => renderer.resize(extent).unwrap(),
            Outcome::ZeroExtent => panic!("terminal viewport is empty"),
        }
    }
    loop {
        let green = (14..24)
            .flat_map(|x| (5..24).map(move |y| (x, y)))
            .filter(|&(x, y)| window.pixel(x, y) == 0x00ff00)
            .count();
        let yellow = !second_row
            || (4..14)
                .flat_map(|x| (26..44).map(move |y| (x, y)))
                .any(|(x, y)| window.pixel(x, y) == 0xffff00);
        if green >= 4 && yellow && window.pixel(5, 16) == 0xff0000 && window.pixel(8, 9) == 0x0000ff
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "terminal SGR cells, GPU glyphs or overlay are incorrect (green={green}, yellow={yellow})"
        );
        thread::sleep(Duration::from_millis(2));
    }
    assert!(!renderer.terminal_needs_redraw());
}

/// Renders a snapshot taken from a live remote terminal session (see
/// `openssh_terminal_output_reaches_the_vulkan_renderer`) through the
/// production terminal path in a fresh window under synchronization validation.
#[cfg(feature = "sdf-validation")]
pub(crate) fn render_remote_snapshot(grid: Arc<crate::services::terminal::Snapshot>) {
    let window = TestWindow::new();
    let owner = InstanceOwner::new(khr::xlib_surface::NAME).unwrap();
    let messages = Messages::new(&owner);
    let extent = size(80, 64);
    let mut renderer = Renderer::new(window.surface(owner.clone()), extent, None).unwrap();
    let ctx = egui::Context::default();
    let mut textures = super::gui::GuiTextures::default();
    draw_terminal_and_check(
        &window,
        &mut renderer,
        extent,
        grid,
        true,
        &ctx,
        &mut textures,
    );
    drop(renderer);
    assert_eq!(messages.finish(), 0);
}

/// Renders an arbitrary remote snapshot until every visible glyph is
/// resident and returns how many sampled pixels differ from the canvas.
#[cfg(feature = "sdf-validation")]
pub(crate) fn render_snapshot_ink(grid: Arc<crate::services::terminal::Snapshot>) -> usize {
    use crate::graphics::terminal::{TerminalView, TerminalViewport};
    use crate::theme::{Brightness, Theme};

    let window = TestWindow::new();
    let extent = size(400, 300);
    unsafe {
        (window.x.XResizeWindow)(window.display, window.id, extent.width, extent.height);
        (window.x.XSync)(window.display, 0);
    }
    let owner = InstanceOwner::new(khr::xlib_surface::NAME).unwrap();
    let messages = Messages::new(&owner);
    let mut renderer = Renderer::new(window.surface(owner.clone()), extent, None).unwrap();
    let ctx = egui::Context::default();
    let mut textures = super::gui::GuiTextures::default();
    let palette = Theme::default().resolve(Brightness::Dark);
    let view = TerminalView {
        grid,
        viewport: TerminalViewport::new([0, 0], [400, 300], 1.0, Default::default()),
        palette,
        selection: None,
        search: None,
    };
    let output = ctx.run_ui(egui::RawInput::default(), |_| {});
    let frame = textures.frame(&ctx, output).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut frames = 0;
    loop {
        assert!(Instant::now() < deadline, "glyphs did not become resident");
        if !renderer.terminal_ready(&view) {
            renderer.prepare_terminal(view.clone()).unwrap();
        }
        if !renderer.gui_ready(&frame.textures) {
            renderer.upload_gui(&frame.textures).unwrap();
        }
        match renderer.draw_gui(palette.surfaces, &frame, true).unwrap() {
            Outcome::Presented => {
                frames += 1;
                if !renderer.terminal_needs_redraw() {
                    break;
                }
            }
            Outcome::Busy => thread::sleep(Duration::from_millis(1)),
            Outcome::Reconfigure => renderer.resize(extent).unwrap(),
            Outcome::ZeroExtent => panic!("terminal viewport is empty"),
        }
    }
    let [r, g, b] = palette.surfaces.canvas;
    let canvas = u64::from(u32::from_be_bytes([0, r, g, b]));
    thread::sleep(Duration::from_millis(50));
    let ink = (0..300)
        .step_by(2)
        .flat_map(|y| (0..400).step_by(2).map(move |x| (x, y)))
        .filter(|&(x, y)| window.pixel(x, y) != canvas)
        .count();
    eprintln!(
        "remote snapshot rendered in {frames} frames; {ink} sampled pixels differ from the canvas"
    );
    drop(renderer);
    assert_eq!(messages.finish(), 0);
    ink
}

#[cfg(feature = "sdf-validation")]
fn gui_overlay(
    window: &TestWindow,
    renderer: &mut Renderer,
    extent: vk::Extent2D,
    colors: crate::theme::Surfaces,
) {
    use crate::graphics::gui::{GuiTextures, MAX_TEXTURE_SIDE};
    use egui::{Color32, RawInput, Rect, pos2, vec2};

    let ctx = egui::Context::default();
    let mut textures = GuiTextures::default();
    for (label, ink, expected) in [
        ("A", Color32::RED, 0xff0000),
        ("㐀ßM", Color32::BLUE, 0x0000ff),
    ] {
        let output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(
                    pos2(0.0, 0.0),
                    vec2(extent.width as f32, extent.height as f32),
                )),
                max_texture_side: Some(MAX_TEXTURE_SIDE),
                ..Default::default()
            },
            |ui| {
                ui.label(label);
                ui.painter().rect_filled(
                    Rect::from_min_max(pos2(20.0, 15.0), pos2(38.0, 32.0)),
                    0.0,
                    ink,
                );
            },
        );
        let frame = textures.frame(&ctx, output).unwrap();
        if !renderer.gui_ready(&frame.textures) {
            renderer.upload_gui(&frame.textures).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline);
            match renderer.draw_gui(colors, &frame, false).unwrap() {
                Outcome::Presented => break,
                Outcome::Busy => thread::sleep(Duration::from_millis(1)),
                Outcome::Reconfigure => renderer.resize(extent).unwrap(),
                Outcome::ZeroExtent => panic!("egui overlay viewport is empty"),
            }
        }
        while window.pixel(28, 22) != expected {
            assert!(
                Instant::now() < deadline,
                "egui did not compose into the acquired image"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }
}
