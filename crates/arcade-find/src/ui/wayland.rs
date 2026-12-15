//! Wayland backend: a wlr-layer-shell surface on the overlay layer, with no
//! anchors so the compositor centers it (it grows up and down around the
//! screen center). Exclusive keyboard focus while shown; destroying the
//! surface on hide hands focus back to the previous window. Software
//! rendering into shared memory; fractional scaling through
//! `wp_fractional_scale_v1` + `wp_viewporter` when the compositor has them.
//! The surface is transparent, so the panel keeps its rounded corners and the
//! kit's `shadow-pop` in a margin that takes no input. Input methods compose
//! into the field through `zwp_text_input_v3`.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay_client_toolkit::data_device_manager::{
    data_device::{DataDevice, DataDeviceHandler},
    data_offer::{DataOfferHandler, DragOffer},
    data_source::{DataSourceHandler, DragSource},
    DataDeviceManagerState, WritePipe,
};
use smithay_client_toolkit::reexports::calloop::channel::{channel, Event as ChannelEvent};
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::{EventLoop, LoopHandle, RegistrationToken};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::protocols::wp::fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1};
use smithay_client_toolkit::reexports::protocols::wp::text_input::zv3::client::{zwp_text_input_manager_v3, zwp_text_input_v3};
use smithay_client_toolkit::reexports::protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_compositor, delegate_data_device, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer, delegate_registry, delegate_seat,
    delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent as WlKeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{CursorIcon, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::{wl_data_device, wl_data_source, wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};

use super::dnd;
use super::model::{metrics, Mods, Overlay};
use super::motion::{self, Entrance};
use super::render::Renderer;
use crate::service::{Outcome, Service, UiMsg};
use crate::theme::Palette;

const BTN_LEFT: u32 = 0x110;
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// Whether this session can show a layer-shell overlay.
pub fn available() -> bool {
    if !crate::session::wayland() {
        return false;
    }
    let Ok(conn) = Connection::connect_to_env() else { return false };
    let Ok((globals, _)) = registry_queue_init::<Probe>(&conn) else { return false };
    globals.contents().with_list(|l| l.iter().any(|g| g.interface == "zwlr_layer_shell_v1"))
}

struct Probe;
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Probe {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

struct Shown {
    layer: LayerSurface,
    viewport: Option<wp_viewport::WpViewport>,
    fractional: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    configured: bool,
    /// The logical size last requested.
    size: (u32, u32),
}

/// A drag of result rows in flight: the compositor asks the source for data.
struct Drag {
    source: DragSource,
    paths: Vec<PathBuf>,
    icon: Option<wl_surface::WlSurface>,
}

impl Drop for Drag {
    fn drop(&mut self) {
        if let Some(icon) = self.icon.take() {
            icon.destroy();
        }
    }
}

struct Wl {
    svc: Arc<Service>,
    overlay: Overlay,
    renderer: Renderer,
    accessible: super::accessibility::Shared,
    accessibility: accesskit_unix::Adapter,
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    pool: SlotPool,
    fractional_mgr: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    text_input_mgr: Option<zwp_text_input_manager_v3::ZwpTextInputManagerV3>,
    text_input: Option<zwp_text_input_v3::ZwpTextInputV3>,
    /// Input method state since the last `done`: (preedit, committed text).
    ime_pending: (Option<String>, Option<String>),
    shown: Option<Shown>,
    /// Integer buffer scale (without fractional scaling).
    int_scale: i32,
    /// Fractional scale (120ths), when the compositor sends one.
    frac_scale: Option<u32>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<ThemedPointer>,
    cursor_icon: Option<CursorIcon>,
    mods: Mods,
    has_focus: bool,
    pointer_pos: (f64, f64),
    last_click: Option<(Instant, usize)>,
    data_manager: Option<DataDeviceManagerState>,
    data_device: Option<DataDevice>,
    /// A left press on a row that may become a drag, with its serial.
    press: Option<(dnd::Press, u32)>,
    drag: Option<Drag>,
    qh: QueueHandle<Wl>,
    handle: LoopHandle<'static, Wl>,
    toast_timer: Option<RegistrationToken>,
    /// The open motion of the current show, and its frame timer.
    entrance: Entrance,
    anim_timer: Option<RegistrationToken>,
    /// When the current show was asked for, until its first frame.
    show_asked: Option<Instant>,
    exit: bool,
}

/// Runs the overlay on this thread until quit. `Err` if layer shell is missing.
pub fn run(svc: Arc<Service>, initial: Option<UiMsg>) -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
    let (globals, queue) = registry_queue_init::<Wl>(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let mut event_loop: EventLoop<'static, Wl> = EventLoop::try_new().map_err(|e| e.to_string())?;
    let handle = event_loop.handle();
    WaylandSource::new(conn.clone(), queue).insert(handle.clone()).map_err(|e| e.to_string())?;

    let compositor = CompositorState::bind(&globals, &qh).map_err(|e| format!("wl_compositor: {e}"))?;
    let layer_shell = LayerShell::bind(&globals, &qh).map_err(|e| format!("layer shell: {e}"))?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| format!("wl_shm: {e}"))?;
    let pool = SlotPool::new((metrics::WIDTH as usize) * 600 * 4, &shm).map_err(|e| e.to_string())?;
    let fractional_mgr = globals.bind::<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, _, _>(&qh, 1..=1, ()).ok();
    let viewporter = globals.bind::<wp_viewporter::WpViewporter, _, _>(&qh, 1..=1, ()).ok();
    let text_input_mgr = globals.bind::<zwp_text_input_manager_v3::ZwpTextInputManagerV3, _, _>(&qh, 1..=1, ()).ok();
    let data_manager = DataDeviceManagerState::bind(&globals, &qh).ok();

    let (tx, rx) = channel::<UiMsg>();
    let tx = std::sync::Mutex::new(tx);
    svc.attach_ui(Arc::new(move |m| {
        if let Ok(t) = tx.lock() {
            let _ = t.send(m);
        }
    }));
    handle
        .insert_source(rx, |ev, _, st: &mut Wl| {
            if let ChannelEvent::Msg(m) = ev {
                st.message(m);
            }
        })
        .map_err(|e| e.to_string())?;

    let mut overlay = Overlay::default();
    svc.configure(&mut overlay);
    let mut renderer = Renderer::new();
    renderer.shadow = metrics::SHADOW;
    let accessible = super::accessibility::Shared::new(&overlay);
    let accessibility = accesskit_unix::Adapter::new(accessible.clone(), super::accessibility::Actions(svc.clone()), super::accessibility::Deactivated);
    let mut st = Wl {
        accessible,
        accessibility,
        svc: svc.clone(),
        overlay,
        renderer,
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        compositor,
        layer_shell,
        shm,
        pool,
        fractional_mgr,
        viewporter,
        text_input_mgr,
        text_input: None,
        ime_pending: (None, None),
        shown: None,
        int_scale: 1,
        frac_scale: None,
        keyboard: None,
        pointer: None,
        cursor_icon: None,
        mods: Mods::default(),
        has_focus: false,
        pointer_pos: (0.0, 0.0),
        last_click: None,
        data_manager,
        data_device: None,
        press: None,
        drag: None,
        qh: qh.clone(),
        handle: handle.clone(),
        toast_timer: None,
        entrance: Entrance::default(),
        anim_timer: None,
        show_asked: None,
        exit: false,
    };
    if let Some(m) = initial {
        st.message(m);
    }
    while !st.exit {
        event_loop.dispatch(None, &mut st).map_err(|e| e.to_string())?;
    }
    st.hide();
    let _ = conn.flush();
    Ok(())
}

impl Wl {
    fn message(&mut self, m: UiMsg) {
        let svc = self.svc.clone();
        let out = svc.on_msg(&mut self.overlay, m);
        self.apply(out);
    }

    fn apply(&mut self, out: Outcome) {
        if out.quit {
            self.exit = true;
            return;
        }
        if out.hide {
            self.hide();
            return;
        }
        if out.show && self.shown.is_none() {
            self.show();
            return;
        }
        if out.redraw {
            self.update();
        }
    }

    fn scale(&self) -> f32 {
        match self.frac_scale {
            Some(s) if self.viewporter.is_some() => s as f32 / 120.0,
            _ => self.int_scale as f32,
        }
    }

    /// The surface's logical size: the panel plus the shadow margin.
    fn logical_size(&self) -> (u32, u32) {
        let margin = 2.0 * metrics::SHADOW;
        ((metrics::WIDTH + margin) as u32, (self.overlay.height() + margin).round() as u32)
    }

    /// Only the panel takes pointer input; the shadow margin passes through.
    fn set_input_region(&self, surface: &wl_surface::WlSurface) {
        let Ok(region) = Region::new(&self.compositor) else { return };
        let m = metrics::SHADOW as i32;
        region.add(m, m, metrics::WIDTH as i32, self.overlay.height().round() as i32);
        surface.set_input_region(Some(region.wl_region()));
    }

    /// Where the field is, for the input method's candidate window.
    fn ime_area(&self) {
        let Some(ti) = &self.text_input else { return };
        let m = metrics::SHADOW as i32;
        ti.set_cursor_rectangle(m + 52, m + 16, metrics::WIDTH as i32 - 68, 24);
        ti.commit();
    }

    fn show(&mut self) {
        if self.shown.is_some() {
            return;
        }
        self.overlay.visible = true;
        self.svc.set_visible(true);
        // Content comes in over 160 ms; the surface shows and takes keys at once.
        let now = Instant::now();
        self.show_asked = Some(now);
        self.entrance.begin(now);
        // The compositor picks the output, so fit the shortest one (FD-4).
        let screen = self.output_state.outputs().filter_map(|o| self.output_state.info(&o)?.logical_size.map(|(_, h)| h)).min();
        if let Some(h) = screen {
            self.overlay.set_max_height(h as f32 - 2.0 * metrics::SHADOW);
        }
        let surface = self.compositor.create_surface(&self.qh);
        let fractional = self.fractional_mgr.as_ref().map(|m| m.get_fractional_scale(&surface, &self.qh, ()));
        let viewport = self.viewporter.as_ref().map(|v| v.get_viewport(&surface, &self.qh, ()));
        let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Overlay, Some(crate::identity::DESKTOP_ID), None);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer.set_exclusive_zone(-1);
        let size = self.logical_size();
        layer.set_size(size.0, size.1);
        layer.commit();
        self.shown = Some(Shown { layer, viewport, fractional, configured: false, size });
    }

    fn hide(&mut self) {
        crate::debug!("wayland hide (shown={})", self.shown.is_some());
        self.press = None;
        self.drag = None;
        // Hiding is instant (motion spec v2).
        self.entrance.stop();
        self.show_asked = None;
        if let Some(t) = self.anim_timer.take() {
            self.handle.remove(t);
        }
        if let Some(s) = self.shown.take() {
            if let Some(v) = s.viewport {
                v.destroy();
            }
            if let Some(f) = s.fractional {
                f.destroy();
            }
            drop(s.layer);
        }
        if self.overlay.visible {
            self.overlay.hide();
        }
        self.svc.set_visible(false);
        self.svc.note_ui(&self.overlay);
        self.accessible.publish(&self.overlay, 1.0, metrics::SHADOW);
        self.accessibility.update_if_active(|| self.accessible.snapshot());
        self.accessibility.update_window_focus_state(false);
        self.has_focus = false;
        self.frac_scale = None;
    }

    /// Resizes (and waits for the configure) or redraws.
    fn update(&mut self) {
        let size = self.logical_size();
        let Some(s) = self.shown.as_mut() else { return };
        if s.size != size {
            s.size = size;
            s.layer.set_size(size.0, size.1);
            s.layer.commit();
            return;
        }
        if s.configured {
            self.draw();
        }
        self.schedule_toast();
    }

    fn schedule_toast(&mut self) {
        if let Some(t) = self.toast_timer.take() {
            self.handle.remove(t);
        }
        let Some(until) = self.overlay.feedback_deadline() else { return };
        let timer = Timer::from_deadline(until);
        self.toast_timer = self
            .handle
            .insert_source(timer, |_, _, st: &mut Wl| {
                st.toast_timer = None;
                st.overlay.tick(Instant::now());
                st.update();
                TimeoutAction::Drop
            })
            .ok();
    }

    fn draw(&mut self) {
        let scale = self.scale();
        let settings = self.svc.settings();
        let palette = Palette::for_theme(settings.theme);
        let previews = self.svc.can_preview(&self.overlay.targets());
        let Some(pm) = self.renderer.render(&self.overlay, &palette, scale, find_core::now_secs(), previews) else { return };
        let pm = self.entrance.apply(pm, Instant::now());
        let (w, h) = (pm.width() as i32, pm.height() as i32);
        let Some(s) = self.shown.as_ref() else { return };
        let Ok((buffer, canvas)) = self.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888) else { return };
        // tiny-skia: premultiplied RGBA; ARGB8888 little-endian: B, G, R, A.
        for (dst, src) in canvas.as_chunks_mut::<4>().0.iter_mut().zip(pm.data().as_chunks::<4>().0) {
            *dst = [src[2], src[1], src[0], src[3]];
        }
        let surface = s.layer.wl_surface();
        match &s.viewport {
            Some(vp) if self.frac_scale.is_some() => {
                surface.set_buffer_scale(1);
                vp.set_destination(s.size.0 as i32, s.size.1 as i32);
            }
            _ => {
                if let Some(vp) = &s.viewport {
                    vp.set_destination(-1, -1);
                }
                surface.set_buffer_scale(self.int_scale);
            }
        }
        surface.damage_buffer(0, 0, w, h);
        self.set_input_region(surface);
        if buffer.attach_to(surface).is_ok() {
            s.layer.commit();
            self.accessible.publish(&self.overlay, scale, metrics::SHADOW);
            self.accessibility.update_if_active(|| self.accessible.snapshot());
            if let Some(asked) = self.show_asked.take() {
                self.svc.note_first_frame(asked.elapsed());
            }
        }
        self.svc.note_ui(&self.overlay);
        self.schedule_frame();
    }

    /// While the open motion runs, draws its next frame after [`motion::FRAME`].
    fn schedule_frame(&mut self) {
        if !self.entrance.running() || self.anim_timer.is_some() {
            return;
        }
        self.anim_timer = self
            .handle
            .insert_source(Timer::from_duration(motion::FRAME), |_, _, st: &mut Wl| {
                st.anim_timer = None;
                if st.shown.as_ref().is_some_and(|s| s.configured) {
                    st.update();
                }
                TimeoutAction::Drop
            })
            .ok();
    }

    fn effects(&mut self, effects: Vec<super::model::Effect>) {
        let svc = self.svc.clone();
        let mut out = Outcome { redraw: true, ..Default::default() };
        for e in effects {
            let o = svc.effect(&mut self.overlay, e);
            out.hide |= o.hide;
            out.quit |= o.quit;
        }
        self.apply(out);
    }

    fn key(&mut self, event: WlKeyEvent) {
        crate::debug!("wayland key event (shown={})", self.shown.is_some());
        if self.shown.is_none() {
            return;
        }
        let ev = super::keys::from_keysym(event.keysym, event.utf8.as_deref(), self.mods);
        let svc = self.svc.clone();
        let effects = svc.key(&mut self.overlay, &ev);
        self.effects(effects);
    }

    /// The list row under the surface's logical y, as an absolute index.
    fn row_at(&self, y: f64) -> Option<usize> {
        self.overlay.row_at(y - metrics::SHADOW as f64)
    }

    /// Turns the pending press into a drag of its rows (the selection when
    /// the press was inside it). Copy only: the files never move.
    fn start_drag(&mut self) {
        let Some((press, serial)) = self.press.take() else { return };
        let rows = self.overlay.drag_rows(press.row);
        if rows.is_empty() {
            return;
        }
        let (Some(manager), Some(device), Some(shown)) = (&self.data_manager, &self.data_device, &self.shown) else { return };
        crate::debug!("wayland drag of {} item(s)", rows.len());
        let source = manager.create_drag_and_drop_source(&self.qh, [dnd::URI_LIST, dnd::TEXT, "text/plain", "UTF8_STRING"], DndAction::Copy);
        let icon = self.compositor.create_surface(&self.qh);
        source.start_drag(device, shown.layer.wl_surface(), Some(&icon), serial);
        // Hyprland keeps the pointer on a layer that holds exclusive keyboard focus, so a drag could never reach
        // another window there. Give up the exclusive hold while the drag runs; end_drag takes it back.
        shown.layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        shown.layer.commit();
        self.paint_drag_icon(&icon, &rows);
        let paths = rows.into_iter().map(|r| r.path).collect();
        self.drag = Some(Drag { source, paths, icon: Some(icon) });
    }

    /// Draws the drag image into the icon surface (its top-left follows the
    /// pointer hotspot).
    fn paint_drag_icon(&mut self, icon: &wl_surface::WlSurface, rows: &[super::model::Row]) {
        let scale = self.frac_scale.map(|f| f.div_ceil(120) as i32).unwrap_or(self.int_scale).max(1);
        let palette = Palette::for_theme(self.svc.settings().theme);
        let Some(image) = self.renderer.drag_image(rows, &palette, scale as f32) else { return };
        // Below and right of the hotspot, clear of the cursor.
        let gap = 14 * scale as u32;
        let Some(mut pm) = resvg::tiny_skia::Pixmap::new(image.width() + gap, image.height() + gap) else { return };
        pm.draw_pixmap(gap as i32, gap as i32, image.as_ref(), &resvg::tiny_skia::PixmapPaint::default(), resvg::tiny_skia::Transform::identity(), None);
        let (w, h) = (pm.width() as i32, pm.height() as i32);
        let Ok((buffer, canvas)) = self.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888) else { return };
        for (dst, src) in canvas.as_chunks_mut::<4>().0.iter_mut().zip(pm.data().as_chunks::<4>().0) {
            *dst = [src[2], src[1], src[0], src[3]];
        }
        icon.set_buffer_scale(scale);
        icon.damage_buffer(0, 0, w, h);
        if buffer.attach_to(icon).is_ok() {
            icon.commit();
        }
    }

    fn end_drag(&mut self, source: &wl_data_source::WlDataSource) {
        if self.drag.as_ref().is_some_and(|d| d.source.inner() == source) {
            self.drag = None;
            if let Some(shown) = &self.shown {
                shown.layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
                shown.layer.commit();
            }
        }
    }
}

impl CompositorHandler for Wl {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, factor: i32) {
        if self.int_scale != factor {
            self.int_scale = factor.max(1);
            self.update();
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for Wl {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for Wl {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        // The compositor removed the surface (output gone): just hide.
        self.hide();
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, _cfg: LayerSurfaceConfigure, _serial: u32) {
        let Some(s) = self.shown.as_mut() else { return };
        if s.layer.wl_surface() != layer.wl_surface() {
            return;
        }
        s.configured = true;
        self.draw();
        self.schedule_toast();
    }
}

impl SeatHandler for Wl {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        crate::debug!("wayland seat capability + {capability:?}");
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            let handle = self.handle.clone();
            self.keyboard = self.seat_state.get_keyboard_with_repeat(qh, &seat, None, handle, Box::new(|st: &mut Wl, _, ev| st.key(ev))).ok();
            if self.text_input.is_none() {
                self.text_input = self.text_input_mgr.as_ref().map(|m| m.get_text_input(&seat, qh, ()));
            }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            let cursor_surface = self.compositor.create_surface(qh);
            self.pointer = self.seat_state.get_pointer_with_theme(qh, &seat, self.shm.wl_shm(), cursor_surface, ThemeSpec::default()).ok();
            self.cursor_icon = None;
            if self.data_device.is_none() {
                self.data_device = self.data_manager.as_ref().map(|m| m.get_data_device(qh, &seat));
            }
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        crate::debug!("wayland seat capability - {capability:?}");
        if capability == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
        if capability == Capability::Pointer {
            self.pointer = None;
            self.cursor_icon = None;
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for Wl {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, surface: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {
        if self.shown.as_ref().is_some_and(|s| s.layer.wl_surface() == surface) {
            self.has_focus = true;
            self.accessibility.update_window_focus_state(true);
        }
        crate::debug!("wayland keyboard enter (ours={})", self.has_focus);
    }

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, surface: &wl_surface::WlSurface, _: u32) {
        crate::debug!("wayland keyboard leave");
        // Focus moving away never closes the popup (fleet rule, FD-2): only
        // Escape, a choice or the shortcut do.
        if self.has_focus && self.shown.as_ref().is_some_and(|s| s.layer.wl_surface() == surface) {
            self.has_focus = false;
            self.accessibility.update_window_focus_state(false);
        }
    }

    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: WlKeyEvent) {
        self.key(event);
    }

    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: WlKeyEvent) {}

    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, m: Modifiers, _: u32) {
        self.mods = Mods { ctrl: m.ctrl, shift: m.shift, alt: m.alt, logo: m.logo };
    }
}

impl PointerHandler for Wl {
    fn pointer_frame(&mut self, conn: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for ev in events {
            if !self.shown.as_ref().is_some_and(|s| s.layer.wl_surface() == &ev.surface) {
                continue;
            }
            self.pointer_pos = ev.position;
            if matches!(ev.kind, PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. }) {
                let icon = if self.row_at(ev.position.1).is_some() {
                    CursorIcon::Pointer
                } else if ev.position.1 >= metrics::SHADOW as f64 && ev.position.1 < (metrics::SHADOW + metrics::BAR) as f64 {
                    CursorIcon::Text
                } else {
                    CursorIcon::Default
                };
                if matches!(ev.kind, PointerEventKind::Enter { .. }) || self.cursor_icon != Some(icon) {
                    if let Some(pointer) = &self.pointer {
                        if pointer.set_cursor(conn, icon).is_ok() {
                            self.cursor_icon = Some(icon);
                        }
                    }
                }
            }
            match ev.kind {
                PointerEventKind::Press { button: BTN_LEFT, serial, .. } => {
                    self.overlay.hover(None);
                    let Some(i) = self.row_at(ev.position.1) else { continue };
                    let now = Instant::now();
                    let double = self.last_click.is_some_and(|(t, j)| j == i && now - t < DOUBLE_CLICK);
                    self.last_click = if double { None } else { Some((now, i)) };
                    let extend = self.mods.shift;
                    // Inside a multi-selection the click waits for release,
                    // so the whole selection can be dragged.
                    let deferred = !extend && !double && self.overlay.in_multi_selection(i);
                    self.press = Some((dnd::Press { row: i, at: ev.position, deferred_click: deferred }, serial));
                    if !deferred {
                        let svc = self.svc.clone();
                        let effects = self.overlay.click(i, double, extend, &*svc);
                        self.effects(effects);
                    }
                }
                PointerEventKind::Motion { .. } => {
                    if self.drag.is_none() && self.press.as_ref().is_some_and(|(p, _)| p.moved_past(ev.position)) {
                        self.start_drag();
                    }
                    let row = self.row_at(ev.position.1).filter(|_| self.press.is_none() && self.drag.is_none());
                    if self.overlay.hover(row) {
                        self.update();
                    }
                }
                PointerEventKind::Release { button: BTN_LEFT, .. } => {
                    if let Some((p, _)) = self.press.take() {
                        if p.deferred_click {
                            let svc = self.svc.clone();
                            let effects = self.overlay.click(p.row, false, false, &*svc);
                            self.effects(effects);
                        }
                    }
                }
                PointerEventKind::Leave { .. } => {
                    self.cursor_icon = None;
                    if self.overlay.hover(None) {
                        self.update();
                    }
                    if self.drag.is_none() {
                        self.press = None;
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    let lines = if vertical.discrete != 0 { vertical.discrete as isize } else { (vertical.absolute / 20.0).round() as isize };
                    if lines != 0 {
                        self.overlay.scroll_by(lines);
                        self.update();
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for Wl {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Wl {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

impl Dispatch<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, ()> for Wl {
    fn event(
        _: &mut Self,
        _: &wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        _: wp_fractional_scale_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for Wl {
    fn event(
        st: &mut Self,
        obj: &wp_fractional_scale_v1::WpFractionalScaleV1,
        ev: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = ev {
            let ours = st.shown.as_ref().and_then(|s| s.fractional.as_ref()).is_some_and(|f| f.id() == obj.id());
            if ours && st.frac_scale != Some(scale) {
                st.frac_scale = Some(scale);
                if st.shown.as_ref().is_some_and(|s| s.configured) {
                    st.draw();
                }
            }
        }
    }
}

impl Dispatch<wp_viewporter::WpViewporter, ()> for Wl {
    fn event(_: &mut Self, _: &wp_viewporter::WpViewporter, _: wp_viewporter::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<wp_viewport::WpViewport, ()> for Wl {
    fn event(_: &mut Self, _: &wp_viewport::WpViewport, _: wp_viewport::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<zwp_text_input_manager_v3::ZwpTextInputManagerV3, ()> for Wl {
    fn event(
        _: &mut Self,
        _: &zwp_text_input_manager_v3::ZwpTextInputManagerV3,
        _: zwp_text_input_manager_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// text-input-v3: enabled while the overlay's surface has text focus;
/// preedit and commits apply together on `done`.
impl Dispatch<zwp_text_input_v3::ZwpTextInputV3, ()> for Wl {
    fn event(st: &mut Self, ti: &zwp_text_input_v3::ZwpTextInputV3, ev: zwp_text_input_v3::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use zwp_text_input_v3::{ContentHint, ContentPurpose, Event};
        match ev {
            Event::Enter { surface } => {
                if st.shown.as_ref().is_some_and(|s| s.layer.wl_surface() == &surface) {
                    ti.enable();
                    ti.set_content_type(ContentHint::None, ContentPurpose::Normal);
                    st.ime_area();
                }
            }
            Event::Leave { .. } => {
                ti.disable();
                ti.commit();
                st.ime_pending = (None, None);
                st.overlay.ime_preedit("");
            }
            Event::PreeditString { text, .. } => st.ime_pending.0 = Some(text.unwrap_or_default()),
            Event::CommitString { text } => st.ime_pending.1 = text,
            Event::Done { .. } => {
                let (preedit, commit) = std::mem::take(&mut st.ime_pending);
                let mut effects = Vec::new();
                if let Some(text) = commit {
                    effects = st.overlay.ime_commit(&text);
                }
                st.overlay.ime_preedit(&preedit.unwrap_or_default());
                st.effects(effects);
            }
            _ => {}
        }
    }
}

impl DataSourceHandler for Wl {
    fn accept_mime(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_source::WlDataSource, _: Option<String>) {}

    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &wl_data_source::WlDataSource, mime: String, mut fd: WritePipe) {
        let Some(drag) = self.drag.as_ref().filter(|d| d.source.inner() == source) else { return };
        if let Some(bytes) = dnd::payload(&drag.paths, &mime) {
            if let Err(e) = fd.write_all(&bytes) {
                crate::debug!("drag data ({mime}) not sent: {e}");
            }
        }
    }

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &wl_data_source::WlDataSource) {
        crate::debug!("wayland drag cancelled");
        self.end_drag(source);
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_source::WlDataSource) {}

    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &wl_data_source::WlDataSource) {
        crate::debug!("wayland drag finished");
        self.end_drag(source);
    }

    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_source::WlDataSource, _: DndAction) {}
}

// Find is never a drop target; offers from other clients are ignored.
impl DataDeviceHandler for Wl {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice, _: f64, _: f64, _: &wl_surface::WlSurface) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice) {}
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice, _: f64, _: f64) {}
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice) {}
    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice) {}
}

impl DataOfferHandler for Wl {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}

delegate_compositor!(Wl);
delegate_data_device!(Wl);
delegate_output!(Wl);
delegate_shm!(Wl);
delegate_seat!(Wl);
delegate_keyboard!(Wl);
delegate_pointer!(Wl);
delegate_layer!(Wl);
delegate_registry!(Wl);
