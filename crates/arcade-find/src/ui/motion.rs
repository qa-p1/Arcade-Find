//! The overlay's open motion (Arcade motion spec v2): on show the panel's
//! content fades in and grows from 97 % to full size over 160 ms on the
//! kit's ease-out curve, cubic-bezier(0.23, 1, 0.32, 1). Hiding is instant.
//! Selection moves and typing are never animated.
//!
//! The motion is drawn on top of the normal frames: the window is mapped
//! and takes keys at once, and every animation frame is the same render the
//! overlay would draw anyway, only composited with an opacity and a scale.
//! It is off when the desktop asks for reduced motion, and on Hyprland when
//! the compositor animates layers itself (one animation, never two).

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use resvg::tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};

/// How long the content takes to come in.
pub const ENTER: Duration = Duration::from_millis(160);
/// The content's starting scale (never from 0).
pub const FROM_SCALE: f32 = 0.97;
/// Time between animation frames (about 120 per second; the display paces
/// what it shows).
pub const FRAME: Duration = Duration::from_millis(8);

/// The kit's ease-out curve, cubic-bezier(0.23, 1, 0.32, 1), at `t` in 0..=1.
pub fn ease_out(t: f32) -> f32 {
    cubic_bezier(0.23, 1.0, 0.32, 1.0, t)
}

/// A CSS cubic-bezier timing function at `x` (the share of time elapsed):
/// finds the curve parameter whose x is `x` by bisection, then returns its y.
fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x <= 0.0 || x >= 1.0 {
        return x;
    }
    let at = |a: f32, b: f32, u: f32| {
        let v = 1.0 - u;
        3.0 * v * v * u * a + 3.0 * v * u * u * b + u * u * u
    };
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    let mut u = x;
    for _ in 0..24 {
        let got = at(x1, x2, u);
        if (got - x).abs() < 1e-5 {
            break;
        }
        if got < x {
            lo = u;
        } else {
            hi = u;
        }
        u = (lo + hi) / 2.0;
    }
    at(y1, y2, u)
}

/// 0 not read yet, 1 animate, 2 don't.
static ALLOWED: AtomicU8 = AtomicU8::new(0);

/// Whether the overlay animates. Until the first read finishes (it runs off
/// the UI thread at startup) it doesn't.
pub fn allowed() -> bool {
    ALLOWED.load(Ordering::Relaxed) == 1
}

/// Reads the desktop's reduced-motion preference and, on Hyprland, whether
/// the compositor already animates layers. Blocking (a portal call or a
/// `hyprctl` run): call from a worker thread.
pub fn refresh() {
    let on = !reduced_by_env() && !reduced_by_desktop() && !compositor_animates();
    ALLOWED.store(if on { 1 } else { 2 }, Ordering::Relaxed);
}

/// `ARCADE_REDUCED_MOTION=1` (any value but 0 or empty) turns the motion off.
fn reduced_by_env() -> bool {
    env_says_reduce(std::env::var("ARCADE_REDUCED_MOTION").ok().as_deref())
}

fn env_says_reduce(v: Option<&str>) -> bool {
    v.is_some_and(|v| !v.trim().is_empty() && v.trim() != "0")
}

/// Hyprland animates layer surfaces (fade or pop-in) unless its animations
/// are off; Find's own entrance would play on top of that.
#[cfg(target_os = "linux")]
fn compositor_animates() -> bool {
    if !crate::session::hyprland() {
        return false;
    }
    // Unknown answers keep Hyprland's animation and skip Find's.
    crate::session::hyprctl_json("getoption animations:enabled").and_then(|v| v.get("int").and_then(|i| i.as_i64())).is_none_or(|i| i != 0)
}

#[cfg(not(target_os = "linux"))]
fn compositor_animates() -> bool {
    false
}

/// GNOME's (and the portal's) "enable-animations" switch.
#[cfg(target_os = "linux")]
fn reduced_by_desktop() -> bool {
    fn bool_of(v: &zbus::zvariant::Value<'_>) -> Option<bool> {
        match v {
            zbus::zvariant::Value::Bool(b) => Some(*b),
            zbus::zvariant::Value::Value(inner) => bool_of(inner),
            _ => None,
        }
    }
    let Ok(conn) = zbus::blocking::Connection::session() else { return false };
    let Ok(reply) = conn.call_method(
        Some("org.freedesktop.portal.Desktop"),
        "/org/freedesktop/portal/desktop",
        Some("org.freedesktop.portal.Settings"),
        "ReadOne",
        &("org.gnome.desktop.interface", "enable-animations"),
    ) else {
        return false;
    };
    let Ok(v) = reply.body().deserialize::<zbus::zvariant::OwnedValue>() else { return false };
    bool_of(&v) == Some(false)
}

/// Windows: "Show animations in Windows" (Settings → Accessibility → Visual effects).
#[cfg(windows)]
fn reduced_by_desktop() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION};
    let mut on: i32 = 1;
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL into `on`.
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&mut on as *mut i32).cast(), 0) };
    ok != 0 && on == 0
}

/// macOS: Accessibility → Display → Reduce motion.
#[cfg(target_os = "macos")]
fn reduced_by_desktop() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
fn reduced_by_desktop() -> bool {
    false
}

/// The open motion of one show.
#[derive(Debug, Default)]
pub struct Entrance {
    start: Option<Instant>,
    /// A frame-sized pixmap reused between animation frames, dropped at rest.
    spare: Option<Pixmap>,
}

impl Entrance {
    /// Starts the motion at `now` when it is allowed.
    pub fn begin(&mut self, now: Instant) {
        self.start = allowed().then_some(now);
    }

    /// Starts the motion at `now` whatever the desktop's preference (tests).
    pub fn begin_always(&mut self, now: Instant) {
        self.start = Some(now);
    }

    /// Ends the motion at once (hide, quit).
    pub fn stop(&mut self) {
        self.start = None;
        self.spare = None;
    }

    pub fn running(&self) -> bool {
        self.start.is_some()
    }

    /// The eased progress (0..1) for a frame drawn at `now`, or `None` at
    /// rest. The frame at or past the end ends the motion.
    pub fn progress(&mut self, now: Instant) -> Option<f32> {
        let start = self.start?;
        let t = now.saturating_duration_since(start).as_secs_f32() / ENTER.as_secs_f32();
        if t >= 1.0 {
            self.start = None;
            return None;
        }
        Some(ease_out(t))
    }

    /// When the next frame is due, while the motion runs.
    pub fn next_frame(&self, now: Instant) -> Option<Instant> {
        self.start.map(|_| now + FRAME)
    }
}

impl Entrance {
    /// The frame to present for `panel` (a full still frame) at `now`: the
    /// panel itself at rest, else the animated frame. Reuses one buffer
    /// while the motion runs and frees it when it ends.
    pub fn apply(&mut self, panel: Pixmap, now: Instant) -> Pixmap {
        let Some(p) = self.progress(now) else {
            self.spare = None;
            return panel;
        };
        let out = match self.spare.take() {
            Some(pm) if pm.width() == panel.width() && pm.height() == panel.height() => Some(pm),
            _ => Pixmap::new(panel.width(), panel.height()),
        };
        let Some(mut out) = out else { return panel };
        compose_into(&mut out, &panel, p);
        self.spare = Some(panel);
        out
    }
}

/// The frame at eased progress `p`: `panel` drawn at opacity `p`, scaled
/// from [`FROM_SCALE`] around its center, on a transparent pixmap of the
/// same size (the backends composite it as they do a still frame).
pub fn compose(panel: &Pixmap, p: f32) -> Option<Pixmap> {
    let mut out = Pixmap::new(panel.width(), panel.height())?;
    compose_into(&mut out, panel, p);
    Some(out)
}

/// [`compose`] into `out` (the panel's size), clearing it first.
fn compose_into(out: &mut Pixmap, panel: &Pixmap, p: f32) {
    let p = p.clamp(0.0, 1.0);
    out.fill(resvg::tiny_skia::Color::TRANSPARENT);
    if p <= 0.0 {
        return;
    }
    let k = FROM_SCALE + (1.0 - FROM_SCALE) * p;
    let (cx, cy) = (panel.width() as f32 / 2.0, panel.height() as f32 / 2.0);
    let t = Transform::from_translate(cx, cy).pre_scale(k, k).pre_translate(-cx, -cy);
    let paint = PixmapPaint { opacity: p, quality: FilterQuality::Bilinear, ..PixmapPaint::default() };
    out.draw_pixmap(0, 0, panel.as_ref(), &paint, t, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_curve_starts_at_0_ends_at_1_and_never_goes_back() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        let mut last = 0.0;
        for i in 1..=100 {
            let y = ease_out(i as f32 / 100.0);
            assert!(y >= last - 1e-4, "not monotonic at {i}: {y} < {last}");
            assert!(y <= 1.0 + 1e-4, "overshoots at {i}: {y}");
            last = y;
        }
        // An ease-out: most of the way there early on.
        assert!(ease_out(0.25) > 0.6, "{}", ease_out(0.25));
        assert!(ease_out(0.5) > 0.85, "{}", ease_out(0.5));
    }

    #[test]
    fn a_linear_bezier_is_the_identity() {
        for i in 0..=10 {
            let x = i as f32 / 10.0;
            assert!((cubic_bezier(1.0 / 3.0, 1.0 / 3.0, 2.0 / 3.0, 2.0 / 3.0, x) - x).abs() < 1e-3);
        }
    }

    #[test]
    fn the_entrance_runs_160_ms_then_rests() {
        let t0 = Instant::now();
        let mut e = Entrance::default();
        assert_eq!(e.progress(t0), None, "at rest before a show");
        e.begin_always(t0);
        assert_eq!(e.progress(t0), Some(0.0));
        assert!(e.next_frame(t0).is_some());
        let mid = e.progress(t0 + Duration::from_millis(80)).unwrap();
        assert!(mid > 0.5 && mid < 1.0, "{mid}");
        assert_eq!(e.progress(t0 + ENTER), None, "the last frame ends it");
        assert!(!e.running());
        assert_eq!(e.next_frame(t0), None);
    }

    #[test]
    fn stop_ends_the_entrance_at_once() {
        let t0 = Instant::now();
        let mut e = Entrance::default();
        e.begin_always(t0);
        e.stop();
        assert_eq!(e.progress(t0 + Duration::from_millis(10)), None);
    }

    #[test]
    fn apply_passes_still_frames_through_and_frees_its_buffer_at_rest() {
        let t0 = Instant::now();
        let mut panel = Pixmap::new(20, 10).unwrap();
        panel.fill(resvg::tiny_skia::Color::from_rgba8(0, 0, 255, 255));
        let mut e = Entrance::default();
        assert_eq!(e.apply(panel.clone(), t0).data(), panel.data(), "at rest the frame is untouched");
        e.begin_always(t0);
        let first = e.apply(panel.clone(), t0);
        assert!(first.data().iter().all(|b| *b == 0), "the first frame is fully transparent");
        let later = e.apply(panel.clone(), t0 + Duration::from_millis(100));
        assert!(later.pixel(10, 5).unwrap().alpha() > 200);
        assert!(e.spare.is_some());
        let end = e.apply(panel.clone(), t0 + ENTER);
        assert_eq!(end.data(), panel.data());
        assert!(e.spare.is_none(), "the buffer is released when the motion ends");
    }

    #[test]
    fn reduced_motion_by_environment() {
        assert!(!env_says_reduce(None));
        assert!(!env_says_reduce(Some("")));
        assert!(!env_says_reduce(Some("0")));
        assert!(env_says_reduce(Some("1")));
        assert!(env_says_reduce(Some("true")));
    }

    #[test]
    fn compose_fades_and_scales_around_the_center() {
        let mut panel = Pixmap::new(100, 40).unwrap();
        panel.fill(resvg::tiny_skia::Color::from_rgba8(255, 0, 0, 255));
        // At 0 nothing shows; at 1 the frame is the panel.
        let start = compose(&panel, 0.0).unwrap();
        assert!(start.data().iter().all(|b| *b == 0));
        let end = compose(&panel, 1.0).unwrap();
        assert_eq!(end.data(), panel.data());
        // Halfway: the center is half opaque, the corner is outside the 98.5 % panel.
        let half = compose(&panel, 0.5).unwrap();
        let center = half.pixel(50, 20).unwrap();
        assert!((120..=135).contains(&center.alpha()), "{}", center.alpha());
        assert!(half.pixel(0, 0).unwrap().alpha() < 100, "scaled in from the edges");
        assert_eq!((half.width(), half.height()), (100, 40));
    }
}
