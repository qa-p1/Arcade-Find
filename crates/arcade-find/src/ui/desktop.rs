//! winit + softbuffer backend: X11, Windows, macOS, and Wayland desktops
//! without layer shell (GNOME). A borderless always-on-top window, centered
//! on the monitor and re-centered as it grows. Hiding it hands focus back to
//! the previous app (on macOS by hiding the app).

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowAttributes, WindowId, WindowLevel};

use super::dnd;
use super::model::{metrics, Effect, Mods, Overlay};
use super::motion::Entrance;
use super::render::Renderer;
use crate::service::{Outcome, Service, UiMsg};
use crate::theme::Palette;

const DOUBLE_CLICK: Duration = Duration::from_millis(400);
type Surface = softbuffer::Surface<Arc<Window>, Arc<Window>>;

struct App {
    svc: Arc<Service>,
    overlay: Overlay,
    renderer: Renderer,
    accessible: super::accessibility::Shared,
    accessibility: Option<accesskit_winit::Adapter>,
    window: Option<Arc<Window>>,
    surface: Option<Surface>,
    mods: Mods,
    /// Logical pointer position in the window.
    cursor: (f64, f64),
    last_click: Option<(Instant, usize)>,
    /// A left press on a row that may become a drag.
    press: Option<dnd::Press>,
    /// The drag source on Wayland (winit has none of its own).
    #[cfg(target_os = "linux")]
    wl_drag: Option<super::wl_drag::Dragger>,
    /// The screen center the window stays centered on while shown.
    center: Option<PhysicalPosition<i32>>,
    on_start: Option<Box<dyn FnOnce()>>,
    initial: Option<UiMsg>,
    /// The window is on screen (set once it is mapped, cleared on hide).
    mapped: bool,
    /// The open motion of the current show.
    entrance: Entrance,
    /// When the current show was asked for, until its first frame.
    show_asked: Option<Instant>,
}

/// Runs the overlay on this (main) thread until quit. `on_start` runs once
/// the event loop is up (tray icons on Windows and macOS need that).
pub fn run(svc: Arc<Service>, initial: Option<UiMsg>, on_start: Option<Box<dyn FnOnce()>>) -> Result<(), String> {
    let mut builder = EventLoop::<UiMsg>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory);
    }
    let event_loop = builder.build().map_err(|e| e.to_string())?;
    let proxy: Mutex<EventLoopProxy<UiMsg>> = Mutex::new(event_loop.create_proxy());
    svc.attach_ui(Arc::new(move |m| {
        if let Ok(p) = proxy.lock() {
            let _ = p.send_event(m);
        }
    }));
    let mut overlay = Overlay::default();
    svc.configure(&mut overlay);
    let mut renderer = Renderer::new();
    renderer.radius = 0.0; // The opaque fallback keeps square corners.
    let mut app = App {
        accessible: super::accessibility::Shared::new(&overlay),
        accessibility: None,
        svc,
        overlay,
        renderer,
        window: None,
        surface: None,
        mods: Mods::default(),
        cursor: (0.0, 0.0),
        last_click: None,
        press: None,
        #[cfg(target_os = "linux")]
        wl_drag: None,
        center: None,
        on_start,
        initial,
        mapped: false,
        entrance: Entrance::default(),
        show_asked: None,
    };
    event_loop.run_app(&mut app).map_err(|e| e.to_string())
}

fn attributes() -> WindowAttributes {
    #[allow(unused_mut)]
    let mut a = Window::default_attributes()
        .with_title("Search — Arcade Find")
        .with_decorations(false)
        .with_resizable(false)
        .with_visible(false)
        .with_window_level(WindowLevel::AlwaysOnTop)
        .with_inner_size(LogicalSize::new(metrics::WIDTH as f64, metrics::BAR as f64));
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use winit::platform::x11::{WindowAttributesExtX11, WindowType};
        a = a.with_name(crate::identity::DESKTOP_ID, crate::identity::DESKTOP_ID).with_x11_window_type(vec![WindowType::Utility]);
    }
    #[cfg(windows)]
    {
        use winit::platform::windows::{CornerPreference, WindowAttributesExtWindows};
        a = a.with_skip_taskbar(true).with_corner_preference(CornerPreference::DoNotRound);
    }
    a
}

impl App {
    fn window(&self) -> Option<&Arc<Window>> {
        self.window.as_ref()
    }

    fn ensure_window(&mut self, el: &ActiveEventLoop) -> Result<(), String> {
        if self.window.is_some() {
            return Ok(());
        }
        let window = Arc::new(el.create_window(attributes()).map_err(|e| e.to_string())?);
        self.accessibility = Some(accesskit_winit::Adapter::with_direct_handlers(
            el,
            &window,
            self.accessible.clone(),
            super::accessibility::Actions(self.svc.clone()),
            super::accessibility::Deactivated,
        ));
        let context = softbuffer::Context::new(window.clone()).map_err(|e| e.to_string())?;
        let surface = softbuffer::Surface::new(&context, window.clone()).map_err(|e| e.to_string())?;
        #[cfg(target_os = "linux")]
        if is_wayland(&window) {
            if let Some(dragger) = &mut self.wl_drag {
                dragger.use_window(window.clone())?;
            } else {
                self.wl_drag = wayland_dragger(window.clone());
            }
        }
        self.surface = Some(surface);
        self.window = Some(window);
        Ok(())
    }

    fn apply(&mut self, out: Outcome) {
        if out.hide {
            self.hide();
            return;
        }
        if out.show {
            self.show();
        }
        if out.redraw || out.show {
            self.resize_and_redraw();
        }
    }

    fn logical_height(&self) -> f64 {
        self.overlay.height() as f64
    }

    fn show(&mut self) {
        let Some(w) = self.window().cloned() else { return };
        if !self.mapped {
            // Content comes in over 160 ms; the window shows and takes keys now.
            let now = Instant::now();
            self.show_asked = Some(now);
            self.entrance.begin(now);
        }
        self.overlay.visible = true;
        self.svc.set_visible(true);
        let name = crate::window_state::cursor_monitor_name();
        let monitor = name
            .and_then(|name| w.available_monitors().find(|monitor| monitor.name().as_deref() == Some(name.as_str())))
            .or_else(|| w.current_monitor())
            .or_else(|| w.primary_monitor());
        if let Some(m) = monitor {
            let (pos, size) = (m.position(), m.size());
            self.center = Some(PhysicalPosition::new(pos.x + size.width as i32 / 2, pos.y + size.height as i32 / 2));
            // Keep the whole panel on this screen; the list scrolls (FD-4).
            self.overlay.set_max_height((size.height as f64 / m.scale_factor()) as f32 - 2.0 * metrics::SHADOW);
        }
        self.place(&w);
        // Present directly while hidden: a hidden redraw callback is not
        // guaranteed to run, and mapping before this paint causes a flash.
        if !self.draw() {
            self.entrance.stop();
            self.overlay.visible = false;
            self.svc.set_visible(false);
            self.svc.note_ui(&self.overlay);
            eprintln!("arcade-find: Couldn't show search. The first frame wasn't ready.");
            return;
        }
        w.set_visible(true);
        self.mapped = true;
        // Input methods (fcitx5, IBus) compose into the search field.
        w.set_ime_allowed(true);
        w.set_ime_cursor_area(winit::dpi::LogicalPosition::new(52.0, 16.0), LogicalSize::new(metrics::WIDTH as f64 - 68.0, 24.0));
        w.focus_window();
    }

    fn hide(&mut self) {
        // Hiding is instant (motion spec v2): no exit animation holds the window.
        self.entrance.stop();
        self.mapped = false;
        self.show_asked = None;
        if self.overlay.visible {
            self.overlay.hide();
        }
        self.svc.set_visible(false);
        self.svc.note_ui(&self.overlay);
        self.accessible.publish(&self.overlay, 1.0, 0.0);
        if let Some(adapter) = &mut self.accessibility {
            adapter.update_if_active(|| self.accessible.snapshot());
        }
        // winit cannot hide a Wayland toplevel. Release its role, then create
        // a fresh one on Show. The drag helper keeps an active origin alive.
        #[cfg(target_os = "linux")]
        let release = self.window().is_some_and(|window| is_wayland(window));
        #[cfg(not(target_os = "linux"))]
        let release = false;
        if release {
            self.accessibility = None;
            self.surface = None;
            self.window = None;
            #[cfg(target_os = "linux")]
            if let Some(dragger) = &mut self.wl_drag {
                dragger.forget_window();
            }
        } else if let Some(window) = self.window() {
            window.set_visible(false);
        }
        return_focus();
    }

    /// Sizes the window for the overlay and keeps it centered.
    fn place(&self, w: &Window) {
        let scale = w.scale_factor();
        let _ = w.request_inner_size(LogicalSize::new(metrics::WIDTH as f64, self.logical_height()));
        if let Some(c) = self.center {
            let pw = (metrics::WIDTH as f64 * scale).round() as i32;
            let ph = (self.logical_height() * scale).round() as i32;
            w.set_outer_position(PhysicalPosition::new(c.x - pw / 2, c.y - ph / 2));
        }
    }

    fn resize_and_redraw(&mut self) {
        let Some(w) = self.window().cloned() else { return };
        if !self.overlay.visible {
            return;
        }
        let want = (metrics::WIDTH as f64 * w.scale_factor()).round() as u32;
        let want_h = (self.logical_height() * w.scale_factor()).round() as u32;
        let size = w.inner_size();
        if size.width != want || size.height != want_h {
            self.place(&w);
        }
        w.request_redraw();
    }

    fn draw(&mut self) -> bool {
        if !self.overlay.visible {
            return false;
        }
        let Some(w) = self.window().cloned() else { return false };
        let Some(surface) = self.surface.as_mut() else { return false };
        let scale = w.scale_factor() as f32;
        let palette = Palette::for_theme(self.svc.settings().theme);
        let previews = self.svc.can_preview(&self.overlay.targets());
        let Some(pm) = self.renderer.render(&self.overlay, &palette, scale, find_core::now_secs(), previews) else { return false };
        let pm = self.entrance.apply(pm, Instant::now());
        let size = w.inner_size();
        let (Some(bw), Some(bh)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else { return false };
        if surface.resize(bw, bh).is_err() {
            return false;
        }
        let Ok(mut buf) = surface.buffer_mut() else { return false };
        // The window is opaque: composite the panel over its own color.
        let bg = palette.panel;
        let (pw, ph) = (pm.width() as usize, pm.height() as usize);
        let data = pm.data();
        let (bw, bh) = (bw.get() as usize, bh.get() as usize);
        for y in 0..bh {
            for x in 0..bw {
                let px = if x < pw && y < ph {
                    let o = (y * pw + x) * 4;
                    let a = data[o + 3] as u32;
                    let inv = 255 - a;
                    let r = data[o] as u32 + bg.r as u32 * inv / 255;
                    let g = data[o + 1] as u32 + bg.g as u32 * inv / 255;
                    let b = data[o + 2] as u32 + bg.b as u32 * inv / 255;
                    (r.min(255) << 16) | (g.min(255) << 8) | b.min(255)
                } else {
                    ((bg.r as u32) << 16) | ((bg.g as u32) << 8) | bg.b as u32
                };
                buf[y * bw + x] = px;
            }
        }
        let ready = buf.present().is_ok();
        if ready {
            if let Some(asked) = self.show_asked.take() {
                self.svc.note_first_frame(asked.elapsed());
            }
        }
        self.svc.note_ui(&self.overlay);
        if ready {
            self.accessible.publish(&self.overlay, scale, 0.0);
            if let Some(adapter) = &mut self.accessibility {
                adapter.update_if_active(|| self.accessible.snapshot());
            }
        }
        ready
    }

    fn effects(&mut self, effects: Vec<Effect>) {
        let svc = self.svc.clone();
        let mut out = Outcome { redraw: true, ..Default::default() };
        for e in effects {
            let o = svc.effect(&mut self.overlay, e);
            out.hide |= o.hide;
        }
        self.apply(out);
    }

    /// Drags the pressed rows out (the selection when the press was inside
    /// it). The drag runs on its own; the overlay keeps drawing.
    fn start_drag(&mut self) {
        let Some(press) = self.press.take() else { return };
        let paths: Vec<std::path::PathBuf> = self.overlay.drag_rows(press.row).into_iter().map(|r| r.path).collect();
        let Some(w) = self.window().cloned() else { return };
        if paths.is_empty() {
            return;
        }
        let n = paths.len();
        let rows = self.overlay.drag_rows(press.row);
        let palette = Palette::for_theme(self.svc.settings().theme);
        #[cfg(target_os = "linux")]
        if let Some(dragger) = self.wl_drag.as_ref() {
            // Wayland buffers have an integer scale.
            let scale = w.scale_factor().ceil().max(1.0) as u32;
            let image = self.renderer.drag_image(&rows, &palette, scale as f32).and_then(|i| wayland_drag_image(&i, scale));
            if let Err(e) = dragger.drag(paths, image) {
                crate::debug!("drag of {n} item(s) not started: {e}");
            }
            return;
        }
        let image = self.renderer.drag_image(&rows, &palette, w.scale_factor() as f32);
        if let Err(e) = drag_out(&w, paths, image.as_ref(), [palette.panel.r, palette.panel.g, palette.panel.b]) {
            crate::debug!("drag of {n} item(s) not started: {e}");
        }
    }

    fn row_at(&self, y: f64) -> Option<usize> {
        self.overlay.row_at(y)
    }
}

impl App {
    /// A drag out of the window is in flight.
    fn dragging(&self) -> bool {
        #[cfg(target_os = "linux")]
        if let Some(dragger) = self.wl_drag.as_ref() {
            return dragger.dragging();
        }
        false
    }
}

impl ApplicationHandler<UiMsg> for App {
    fn exiting(&mut self, _el: &ActiveEventLoop) {
        // run_app consumes the event loop. Its Wayland display can disappear
        // before App is dropped, so stop the borrowed-display worker here,
        // while that connection is still alive, then release native surfaces.
        #[cfg(target_os = "linux")]
        {
            self.wl_drag = None;
        }
        self.accessibility = None;
        self.surface = None;
        self.window = None;
    }

    fn new_events(&mut self, _el: &ActiveEventLoop, cause: StartCause) {
        if let StartCause::ResumeTimeReached { .. } = cause {
            self.overlay.tick(Instant::now());
            if let Some(w) = self.window() {
                w.request_redraw();
            }
        }
    }

    fn resumed(&mut self, el: &ActiveEventLoop) {
        if let Err(error) = self.ensure_window(el) {
            eprintln!("arcade-find: Couldn't create the search window. {error}");
            el.exit();
            return;
        }
        if let Some(f) = self.on_start.take() {
            f();
        }
        if let Some(m) = self.initial.take() {
            self.user_event(el, m);
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, m: UiMsg) {
        let svc = self.svc.clone();
        let out = svc.on_msg(&mut self.overlay, m);
        if out.quit {
            self.hide();
            el.exit();
            return;
        }
        if out.show {
            if let Err(error) = self.ensure_window(el) {
                eprintln!("arcade-find: Couldn't create the search window. {error}");
                self.hide();
                return;
            }
        }
        self.apply(out);
    }

    fn window_event(&mut self, _el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.window().is_none_or(|window| window.id() != id) {
            return;
        }
        if let (Some(adapter), Some(window)) = (&mut self.accessibility, &self.window) {
            adapter.process_event(window, &event);
        }
        if matches!(event, WindowEvent::Focused(_) | WindowEvent::CloseRequested | WindowEvent::Resized(_)) {
            crate::debug!("winit window lifecycle {event:?}");
        }
        match event {
            WindowEvent::RedrawRequested => {
                self.draw();
            }
            WindowEvent::CloseRequested => self.hide(),
            // Focus moving away never closes the popup (fleet rule, FD-2):
            // only Escape, a choice or the shortcut do.
            WindowEvent::ScaleFactorChanged { .. } => self.resize_and_redraw(),
            WindowEvent::ThemeChanged(theme) => {
                #[cfg(any(windows, target_os = "macos"))]
                crate::theme::native_system_theme(theme == winit::window::Theme::Dark);
                #[cfg(not(any(windows, target_os = "macos")))]
                let _ = theme;
                self.resize_and_redraw();
            }
            WindowEvent::ModifiersChanged(m) => {
                let s = m.state();
                self.mods = Mods { ctrl: s.control_key(), shift: s.shift_key(), alt: s.alt_key(), logo: s.super_key() };
            }
            // Synthetic presses replay keys held while focus arrived (the
            // Enter that opened us, the shortcut's keys): never act on them.
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } if event.state == ElementState::Pressed && self.overlay.visible => {
                let ev = super::keys::from_winit(&event.logical_key, event.text.as_deref(), self.mods);
                let svc = self.svc.clone();
                let effects = svc.key(&mut self.overlay, &ev);
                self.effects(effects);
            }
            WindowEvent::Ime(ime) if self.overlay.visible => {
                let effects = match ime {
                    winit::event::Ime::Preedit(text, _) => {
                        self.overlay.ime_preedit(&text);
                        vec![]
                    }
                    winit::event::Ime::Commit(text) => self.overlay.ime_commit(&text),
                    winit::event::Ime::Enabled | winit::event::Ime::Disabled => {
                        self.overlay.ime_preedit("");
                        vec![]
                    }
                };
                self.effects(effects);
            }
            WindowEvent::CursorMoved { position, .. } => {
                let scale = self.window().map_or(1.0, |w| w.scale_factor());
                self.cursor = (position.x / scale, position.y / scale);
                if self.press.as_ref().is_some_and(|p| p.moved_past(self.cursor)) {
                    self.start_drag();
                }
                let row = self.row_at(self.cursor.1);
                if self.overlay.hover(row.filter(|_| self.press.is_none() && !self.dragging())) {
                    self.resize_and_redraw();
                }
                if let Some(window) = self.window() {
                    window.set_cursor(if row.is_some() {
                        winit::window::CursorIcon::Pointer
                    } else if self.cursor.1 < metrics::BAR as f64 {
                        winit::window::CursorIcon::Text
                    } else {
                        winit::window::CursorIcon::Default
                    });
                }
            }
            WindowEvent::CursorLeft { .. } => {
                if self.overlay.hover(None) {
                    self.resize_and_redraw();
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                self.overlay.hover(None);
                let Some(i) = self.row_at(self.cursor.1) else { return };
                let now = Instant::now();
                let double = self.last_click.is_some_and(|(t, j)| j == i && now - t < DOUBLE_CLICK);
                self.last_click = if double { None } else { Some((now, i)) };
                let extend = self.mods.shift;
                // Inside a multi-selection the click waits for release, so
                // the whole selection can be dragged.
                let deferred = !extend && !double && self.overlay.in_multi_selection(i);
                self.press = Some(dnd::Press { row: i, at: self.cursor, deferred_click: deferred });
                if !deferred {
                    let svc = self.svc.clone();
                    let effects = self.overlay.click(i, double, extend, &*svc);
                    self.effects(effects);
                }
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. } => {
                if let Some(p) = self.press.take() {
                    if p.deferred_click {
                        let svc = self.svc.clone();
                        let effects = self.overlay.click(p.row, false, false, &*svc);
                        self.effects(effects);
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lines = match delta {
                    MouseScrollDelta::LineDelta(_, y) => -(y.round() as isize),
                    MouseScrollDelta::PixelDelta(p) => -((p.y / metrics::ROW as f64).round() as isize),
                };
                if lines != 0 {
                    self.overlay.scroll_by(lines);
                    if let Some(w) = self.window() {
                        w.request_redraw();
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let frame = if self.overlay.visible { self.entrance.next_frame(Instant::now()) } else { None };
        match self.overlay.feedback_deadline().into_iter().chain(frame).min() {
            Some(until) => el.set_control_flow(ControlFlow::WaitUntil(until)),
            None => el.set_control_flow(ControlFlow::Wait),
        }
    }
}

/// The Wayland drag source for `w`, when winit runs on Wayland.
#[cfg(target_os = "linux")]
fn wayland_dragger(window: Arc<Window>) -> Option<super::wl_drag::Dragger> {
    match super::wl_drag::Dragger::new(window) {
        Ok(dragger) => Some(dragger),
        Err(e) => {
            crate::debug!("wayland drag source unavailable: {e}");
            None
        }
    }
}

#[cfg(target_os = "linux")]
fn is_wayland(window: &Window) -> bool {
    use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
    window.display_handle().is_ok_and(|handle| matches!(handle.as_raw(), RawDisplayHandle::Wayland(_)))
}

/// The drag image for a Wayland icon surface: its top-left is the pointer
/// hotspot, so the pill sits below and right of the cursor.
#[cfg(target_os = "linux")]
fn wayland_drag_image(image: &resvg::tiny_skia::Pixmap, scale: u32) -> Option<super::wl_drag::Image> {
    let gap = 14 * scale;
    let mut pm = resvg::tiny_skia::Pixmap::new(image.width() + gap, image.height() + gap)?;
    pm.draw_pixmap(gap as i32, gap as i32, image.as_ref(), &resvg::tiny_skia::PixmapPaint::default(), resvg::tiny_skia::Transform::identity(), None);
    Some(super::wl_drag::Image { width: pm.width(), height: pm.height(), rgba: pm.take(), scale: scale as i32 })
}

/// Starts the platform drag of `paths` from the overlay window.
#[allow(unused_variables)]
fn drag_out(w: &Window, paths: Vec<std::path::PathBuf>, image: Option<&resvg::tiny_skia::Pixmap>, background: [u8; 3]) -> Result<(), String> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = w.window_handle().map_err(|e| e.to_string())?.as_raw();
    #[cfg(target_os = "linux")]
    let x_image = || image.map(|p| super::xdnd::Image { width: p.width() as u16, height: p.height() as u16, rgba: p.data().to_vec(), background });
    // X11: the XDND loop has its own connection, on its own thread, until
    // the button is released.
    #[cfg(target_os = "linux")]
    let x11 = |own: u32| {
        let image = x_image();
        let n = paths.len();
        std::thread::Builder::new()
            .name("drag".into())
            .spawn(move || crate::debug!("x11 drag of {n} item(s): {:?}", super::xdnd::drag(paths, own, image)))
            .map(|_| ())
            .map_err(|e| e.to_string())
    };
    match handle {
        #[cfg(target_os = "linux")]
        RawWindowHandle::Xlib(h) => x11(h.window as u32),
        #[cfg(target_os = "linux")]
        RawWindowHandle::Xcb(h) => x11(h.window.get()),
        // The shell's modal drag loop, with its own drag image.
        #[cfg(windows)]
        RawWindowHandle::Win32(h) => super::drag_win::drag(h.hwnd.get(), &paths).map(|dropped| crate::debug!("drag dropped: {dropped}")),
        #[cfg(target_os = "macos")]
        RawWindowHandle::AppKit(h) => super::drag_mac::drag(h.ns_view.as_ptr(), &paths),
        _ => Err("dragging out isn't supported in this session".into()),
    }
}

/// Gives focus back to the app that had it before the overlay.
fn return_focus() {
    #[cfg(target_os = "macos")]
    {
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
            app.hide(None);
        }
    }
}
