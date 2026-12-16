//! Find's sounds (Arcade Link SPEC §8.8): the window opening, moving through
//! the list, nothing matching, a file opened, a path copied, a file shown in
//! its folder, and Esc closing. Typing and results updating are silent. Link's
//! player applies every rule (off, volume, the OS's own sound settings,
//! bursts); Find only says what happened.

use crate::ui::model::{Context, Effect, Key, KeyEvent, Overlay, ResultsInfo, Row};
use arcade_link::sound::{AppOverride, Sounds};
use find_core::settings::SoundSetting;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

/// Find's player, started on the first sound, so the resident service never loads the sound library until the
/// overlay makes a sound.
#[derive(Clone)]
pub struct Player {
    cell: Arc<OnceLock<Sounds>>,
    app: Arc<Mutex<AppOverride>>,
    start: Arc<dyn Fn() -> Sounds + Send + Sync>,
}

impl Player {
    /// The player for Find, through the system's sound output; it adds Find to the Windows Sound panel when it
    /// starts.
    pub fn system(setting: &SoundSetting, data: PathBuf, locations: arcade_link::Locations) -> Player {
        Player::new(
            setting,
            Arc::new(move || {
                let _ = arcade_link::sound::register(crate::identity::ID, crate::identity::NAME, &data);
                Sounds::start(crate::identity::ID, &locations)
            }),
        )
    }

    pub fn new(setting: &SoundSetting, start: Arc<dyn Fn() -> Sounds + Send + Sync>) -> Player {
        Player { cell: Arc::new(OnceLock::new()), app: Arc::new(Mutex::new(app_override(setting))), start }
    }

    fn get(&self) -> &Sounds {
        self.cell.get_or_init(|| {
            let s = (self.start)();
            s.set_override(*self.app.lock().unwrap_or_else(|e| e.into_inner()));
            s
        })
    }

    pub fn play(&self, event_id: &str) {
        self.get().play(event_id);
    }

    /// Settings changed: the next sound follows the new choices.
    pub fn set(&self, setting: &SoundSetting) {
        let app = app_override(setting);
        *self.app.lock().unwrap_or_else(|e| e.into_inner()) = app;
        if let Some(s) = self.cell.get() {
            s.set_override(app);
        }
    }

    #[cfg(test)]
    pub fn started(&self) -> bool {
        self.cell.get().is_some()
    }

    /// Waits until every sound asked for so far has been handed to the output (tests).
    #[cfg(test)]
    pub fn sync(&self) {
        if let Some(s) = self.cell.get() {
            s.sync();
        }
    }
}

/// What the overlay has said so far: whether "nothing matches" was already heard for the current empty list.
#[derive(Default)]
pub struct Moments {
    none: bool,
}

impl Moments {
    /// The window opened.
    pub fn shown(&mut self, p: &Player) {
        self.none = false;
        p.play("find.open");
    }

    /// Applies a key to the overlay: arrows that move the highlight are heard, and Esc that closes the window.
    pub fn key(&mut self, p: &Player, o: &mut Overlay, ev: &KeyEvent, ctx: &dyn Context) -> Vec<Effect> {
        let before = o.cursor();
        let effects = o.key(ev, ctx);
        if moves(ev) && o.cursor() != before {
            p.play("find.nav");
        }
        if ev.key == Key::Escape && effects.iter().any(|e| matches!(e, Effect::Hide)) {
            p.play("find.close");
        }
        effects
    }

    /// Applies results to the overlay: a query that stops matching anything is heard once, until something
    /// matches again or the window reopens.
    pub fn results(&mut self, p: &Player, o: &mut Overlay, seq: u64, rows: Vec<Row>, info: ResultsInfo) -> bool {
        if !o.set_results(seq, rows, info) {
            return false;
        }
        let none = o.rows.is_empty() && !o.input.text.trim().is_empty();
        if none && !self.none {
            p.play("find.none");
        }
        self.none = none;
        true
    }
}

/// A file or folder opened.
pub fn launched(p: &Player) {
    p.play("find.launch");
}

/// A path, file or text was copied.
pub fn copied(p: &Player) {
    p.play("find.copy");
}

/// A file was shown in its folder.
pub fn revealed(p: &Player) {
    p.play("find.reveal");
}

/// The keys that move the highlight (in the list, the fallbacks or the actions).
fn moves(ev: &KeyEvent) -> bool {
    match ev.key {
        Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Home | Key::End => true,
        Key::Char('n' | 'p') => ev.mods.ctrl,
        _ => false,
    }
}

/// Find's own Sounds setting as Link reads it.
pub fn app_override(s: &SoundSetting) -> AppOverride {
    AppOverride { enabled: s.enabled, volume: s.volume.map(|v| v.min(100)), frequent: s.frequent }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::model::Mods;
    use arcade_link::sound::testing::Recorder;
    use arcade_link::sound::{Options, OsGates};
    use std::time::{Duration, Instant};

    struct Ctx;
    impl Context for Ctx {
        fn can_preview(&self, _: &[Row]) -> bool {
            false
        }
    }

    fn player(tag: &str, setting: &SoundSetting) -> (Recorder, Player, Arc<Mutex<u32>>) {
        let rec = Recorder::default();
        let starts = Arc::new(Mutex::new(0));
        let (r, n, tag) = (rec.clone(), starts.clone(), tag.to_string());
        let p = Player::new(
            setting,
            Arc::new(move || {
                *n.lock().unwrap() += 1;
                let dir = std::env::temp_dir().join(format!("find-sounds-{tag}-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                let options = Options { started: Instant::now() - Duration::from_secs(5), os: OsGates::default, ..Options::default() };
                Sounds::with("arcade.find", &arcade_link::Locations::under(&dir), Box::new(r.clone()), options)
            }),
        );
        (rec, p, starts)
    }

    fn clips(rec: &Recorder) -> Vec<String> {
        rec.events().into_iter().map(|e| e.0).collect()
    }

    fn gap() {
        std::thread::sleep(Duration::from_millis(110));
    }

    fn rows(n: usize) -> Vec<Row> {
        let row = |i| {
            let mut r = crate::service::row_from_path(&PathBuf::from(format!("/tmp/find-sound-{i}.txt")), None, false);
            r.missing = false;
            r
        };
        (0..n).map(row).collect()
    }

    /// Types `text`, answering each search with `matches(query)` rows.
    fn typed(m: &mut Moments, p: &Player, o: &mut Overlay, text: &str, matches: impl Fn(&str) -> usize) {
        for c in text.chars() {
            for e in m.key(p, o, &KeyEvent::ch(c), &Ctx) {
                if let Effect::Search { seq, text, .. } = e {
                    m.results(p, o, seq, rows(matches(&text)), ResultsInfo::default());
                }
            }
        }
    }

    fn open(m: &mut Moments, p: &Player, o: &mut Overlay) {
        o.show(None, None);
        m.shown(p);
    }

    #[test]
    fn search_nav_open() {
        let (rec, p, _) = player("nav", &SoundSetting::default());
        let (mut m, mut o) = (Moments::default(), Overlay::default());
        open(&mut m, &p, &mut o);
        typed(&mut m, &p, &mut o, "report", |_| 5);
        for _ in 0..3 {
            gap();
            m.key(&p, &mut o, &KeyEvent::new(Key::Down), &Ctx);
        }
        gap();
        let effects = m.key(&p, &mut o, &KeyEvent::new(Key::Enter), &Ctx);
        assert!(matches!(effects[..], [Effect::Open(_)]), "{effects:?}");
        launched(&p);
        p.sync();
        assert_eq!(clips(&rec), ["open", "nav", "nav", "nav", "select"]);
    }

    #[test]
    fn typing_is_silent() {
        let (rec, p, starts) = player("typing", &SoundSetting::default());
        let (mut m, mut o) = (Moments::default(), Overlay::default());
        typed(&mut m, &p, &mut o, "quarterly-report-v2x", |q| 21 - q.len());
        assert_eq!(o.input.text.len(), 20);
        p.sync();
        assert!(clips(&rec).is_empty(), "{:?}", clips(&rec));
        assert_eq!(*starts.lock().unwrap(), 0, "nothing to hear leaves the sound library unloaded");
    }

    #[test]
    fn no_match_once() {
        let (rec, p, _) = player("none", &SoundSetting::default());
        let (mut m, mut o) = (Moments::default(), Overlay::default());
        typed(&mut m, &p, &mut o, "zq", |q| usize::from(q == "z"));
        typed(&mut m, &p, &mut o, "xwv", |_| 0);
        p.sync();
        assert_eq!(clips(&rec), ["none"], "three more keystrokes with no match stay quiet");
        // Something matches again, then nothing again: heard again.
        m.key(&p, &mut o, &KeyEvent::new(Key::Backspace), &Ctx);
        let seq = o.seq;
        m.results(&p, &mut o, seq, rows(2), ResultsInfo::default());
        gap();
        typed(&mut m, &p, &mut o, "k", |_| 0);
        p.sync();
        assert_eq!(clips(&rec), ["none", "none"]);
    }

    #[test]
    fn copy_reveal_and_close() {
        let (rec, p, _) = player("close", &SoundSetting::default());
        let (mut m, mut o) = (Moments::default(), Overlay::default());
        open(&mut m, &p, &mut o);
        typed(&mut m, &p, &mut o, "a", |_| 3);
        gap();
        let ctrl = Mods { ctrl: !cfg!(target_os = "macos"), logo: cfg!(target_os = "macos"), ..Mods::default() };
        let effects = m.key(&p, &mut o, &KeyEvent::ch('c').with(ctrl), &Ctx);
        assert!(matches!(effects[..], [Effect::CopyPaths(_)]), "{effects:?}");
        copied(&p);
        gap();
        revealed(&p);
        gap();
        // Esc clears the query first (silent), then closes.
        assert!(m.key(&p, &mut o, &KeyEvent::new(Key::Escape), &Ctx).iter().all(|e| !matches!(e, Effect::Hide)));
        m.key(&p, &mut o, &KeyEvent::new(Key::Escape), &Ctx);
        p.sync();
        assert_eq!(clips(&rec), ["open", "copy", "sub", "close"]);
    }

    #[test]
    fn arrows_at_the_end_of_the_list_are_silent() {
        let (rec, p, _) = player("edge", &SoundSetting::default());
        let (mut m, mut o) = (Moments::default(), Overlay::default());
        typed(&mut m, &p, &mut o, "a", |_| 1);
        m.key(&p, &mut o, &KeyEvent::new(Key::Up), &Ctx);
        p.sync();
        assert!(clips(&rec).is_empty(), "{:?}", clips(&rec));
    }

    #[test]
    fn the_setting_applies_to_the_started_player() {
        let (rec, p, starts) = player("lazy", &SoundSetting::default());
        p.set(&SoundSetting { volume: Some(30), ..SoundSetting::default() });
        let mut m = Moments::default();
        m.shown(&p);
        p.sync();
        assert_eq!(*starts.lock().unwrap(), 1);
        let events = rec.events();
        assert_eq!(events.len(), 1);
        assert!((events[0].1 - 0.3).abs() < 0.05, "{}", events[0].1);
    }
}
