//! The resident service: owns the engine, frecency, pins, the Link presence
//! and registry, and carries out what the overlay asks for. Work happens on
//! worker threads; results come back to the UI thread as [`UiMsg`]s.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant};

use arcade_link::perf::FirstFrameStats;
use arcade_link::{Locations, Presence, SharedRegistry};
use serde_json::{json, Value};

use find_core::content::{self as rg, ContentEnd, ContentRequest, Ripgrep};
use find_core::engine::EngineEvent;
use find_core::frecency::{Frecency, Pins};
use find_core::index::IdMap;
use find_core::kind::Kind;
use find_core::paths::{tilde, AppPaths};
use find_core::query::{path_within, KindFilter, TermKind};
use find_core::{matcher, Engine, Hit, Phase, Query, SearchOptions, Settings};

mod root_search;
pub use root_search::forget_learning;

use crate::instance::Command;
use crate::link::{self, Item, PeerOffer, Selection};
use crate::ui::model::{
    ActionId, ActionItem, AppGlyph, Context, Effect, Fallback, Glyph, IndexState, KeyEvent, Overlay, PeerAction, Preview, ResultsInfo, Row, ToastKind,
};

/// Results the overlay keeps per query (it scrolls beyond the visible rows).
pub const RESULT_LIMIT: usize = 200;
const EMPTY_STATE_MAX: usize = 30;
const CONTENT_LIMIT: usize = 500;
const CONTENT_TIMEOUT: Duration = Duration::from_secs(20);
/// Messages kept for a UI that has not attached yet (index statuses collapse to one).
const EARLY_LIMIT: usize = 64;

/// Messages for the UI thread.
#[derive(Debug, Clone)]
pub enum UiMsg {
    Show {
        query: Option<String>,
        reveal: Option<PathBuf>,
    },
    Toggle,
    Hide,
    Results {
        seq: u64,
        rows: Vec<Row>,
        info: ResultsInfo,
    },
    Status(IndexState),
    Toast(String, ToastKind),
    /// The index changed: re-run the query.
    Refresh,
    Paste(String),
    PasteFiles(Vec<PathBuf>),
    Accessibility(accesskit::ActionRequest),
    /// Settings were reloaded: re-read display settings.
    Settings,
    /// The system theme changed.
    Theme,
    Tray(arcade_link::trayhost::TrayState),
    Shortcut {
        accelerator: String,
        reply: std::sync::mpsc::SyncSender<crate::hotkey::State>,
        deadline: Instant,
    },
    /// Other apps' rows for query `seq` (root search).
    PeerResults {
        seq: u64,
        rows: Vec<Row>,
    },
    /// The preview pane's facts for a file.
    Preview(Preview),
    Quit,
}

pub type UiSender = Arc<dyn Fn(UiMsg) + Send + Sync>;

/// What the window should do after a message or effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Outcome {
    pub redraw: bool,
    pub show: bool,
    pub hide: bool,
    pub quit: bool,
}

impl Outcome {
    fn redraw() -> Outcome {
        Outcome { redraw: true, ..Default::default() }
    }
    fn merge(&mut self, o: Outcome) {
        self.redraw |= o.redraw;
        self.show |= o.show;
        self.hide |= o.hide;
        self.quit |= o.quit;
    }
}

/// Shared between the engine listener and the service.
#[derive(Default)]
struct Hub {
    ui: OnceLock<UiSender>,
    /// What arrived before the UI attached (a `--show` sent right after start,
    /// the first index status): replayed in order when it attaches.
    early: Mutex<Vec<UiMsg>>,
    engine: OnceLock<Weak<Engine>>,
    visible: AtomicBool,
    last_refresh: Mutex<Option<Instant>>,
}

impl Hub {
    fn send(&self, m: UiMsg) {
        if let Some(f) = self.ui.get() {
            return f(m);
        }
        let mut early = self.early.lock().unwrap_or_else(|e| e.into_inner());
        // The UI may have attached while this waited for the lock.
        if let Some(f) = self.ui.get() {
            drop(early);
            return f(m);
        }
        match m {
            // Only the latest index status matters.
            UiMsg::Status(_) => early.retain(|e| !matches!(e, UiMsg::Status(_))),
            _ if early.len() >= EARLY_LIMIT => return,
            _ => {}
        }
        early.push(m);
    }

    /// Delivers what arrived early, then lets messages through directly.
    /// Holding the lock while replaying keeps the order: a sender that missed
    /// the fast path waits here and goes after the replay.
    fn attach(&self, ui: UiSender) {
        let mut early = self.early.lock().unwrap_or_else(|e| e.into_inner());
        if self.ui.get().is_some() {
            return;
        }
        for m in early.drain(..) {
            ui(m);
        }
        let _ = self.ui.set(ui);
    }

    fn on_engine(&self, ev: EngineEvent) {
        let Some(engine) = self.engine.get().and_then(Weak::upgrade) else { return };
        match ev {
            EngineEvent::Progress | EngineEvent::Status => self.send(UiMsg::Status(index_state(&engine))),
            EngineEvent::ScanDone => {
                self.send(UiMsg::Status(index_state(&engine)));
                if self.visible.load(Ordering::Relaxed) {
                    self.send(UiMsg::Refresh);
                }
            }
            EngineEvent::Changed => {
                if !self.visible.load(Ordering::Relaxed) {
                    return;
                }
                // While crawling the index changes constantly: refresh at most
                // every 400 ms (ScanDone brings the final refresh).
                if engine.phase() == Phase::Crawling {
                    let mut last = self.last_refresh.lock().unwrap_or_else(|e| e.into_inner());
                    if last.is_some_and(|t| t.elapsed() < Duration::from_millis(400)) {
                        return;
                    }
                    *last = Some(Instant::now());
                }
                self.send(UiMsg::Refresh);
            }
        }
    }
}

/// A query from `--search`: content searches and malformed filters are
/// errors, even next to valid terms (FD-5).
pub fn cli_query(text: &str) -> Result<Query, String> {
    let q = Query::parse_local(text, find_core::now_secs());
    if q.content.is_some() {
        return Err("Content search isn't available from the command line".into());
    }
    if let Some(e) = q.errors.first() {
        return Err(e.clone());
    }
    if q.is_empty() {
        return Err("Empty query".into());
    }
    Ok(q)
}

/// `--search` results as JSON. The limit is the caller's, uncapped (FD-6).
pub fn cli_search(engine: &Engine, q: &Query, limit: usize, hidden: bool) -> Value {
    let opts = SearchOptions { limit: limit.max(1), show_hidden: hidden, now: find_core::now_secs(), ..Default::default() };
    let (hits, r) = engine.search_hits(q, &opts);
    json!({ "ok": true, "matched": r.matched, "elapsedMs": r.elapsed.as_secs_f64() * 1000.0,
            "results": hits.iter().map(|h| json!({"path": h.path.to_string_lossy(), "isDir": h.is_dir, "size": h.size, "modified": h.mtime})).collect::<Vec<_>>() })
}

/// The bar's index status: only while the index is not yet usable or complete.
/// The index as the overlay shows it: loading, the first scan, the last error.
pub fn index_state(engine: &Engine) -> IndexState {
    let st = engine.status();
    let indexing = (engine.phase() == Phase::Crawling).then(|| st.entries.max(st.progress.entries));
    IndexState { loading: engine.phase() == Phase::Loading, indexing, error: st.last_error.clone() }
}

struct SearchReq {
    seq: u64,
    text: String,
    hidden: bool,
}

#[derive(Default)]
struct SearchSlot {
    next: Mutex<Option<SearchReq>>,
    wake: Condvar,
    /// Cancels the running content search.
    cancel: Mutex<Arc<AtomicBool>>,
    latest: AtomicU64,
    stopped: AtomicBool,
}

pub struct Service {
    /// What Find did with other apps lately (Settings › Connected apps).
    activity: Mutex<std::collections::VecDeque<(i64, String)>>,
    pub paths: AppPaths,
    pub locations: Locations,
    pub background: bool,
    pub(crate) settings: RwLock<Settings>,
    pub(crate) settings_changes: Mutex<()>,
    pub engine: Arc<Engine>,
    frecency: Mutex<Frecency>,
    pub(crate) pins: Mutex<Pins>,
    registry: OnceLock<SharedRegistry>,
    presence: Mutex<Option<Arc<Presence>>>,
    /// The catalog's offer rules and the user's offer choices, re-read when
    /// the registry changes and each time the overlay shows.
    offer_rules: RwLock<(arcade_link::offers::Rules, arcade_link::offers::Prefs)>,
    hub: Arc<Hub>,
    search: Arc<SearchSlot>,
    last_query: Mutex<String>,
    boosts: Mutex<(u64, u64, Arc<IdMap<i32>>)>,
    ripgrep: OnceLock<Option<Ripgrep>>,
    /// A peer action is running (one at a time).
    peer_busy: AtomicBool,
    content_busy: AtomicBool,
    pub(crate) tray_watcher: Mutex<Option<arcade_link::trayhost::TrayHostWatcher>>,
    tray_state: Mutex<arcade_link::trayhost::TrayState>,
    /// How the global shortcut works now (for Settings and `--status`).
    shortcut: Mutex<Value>,
    /// What the overlay shows (for `--status` and end-to-end tests).
    ui_state: Mutex<Value>,
    /// Request-to-first-frame times of the last 20 shows (PERF-3), for
    /// `--status` and Link's `app.status`.
    first_frames: Mutex<FirstFrameStats>,
    /// The overlay's previous query, so each keystroke narrows its results.
    narrow: Mutex<find_core::search::Narrowing>,
    /// Root search: other apps' rows, aliases and their frecency.
    root: Mutex<root_search::RootState>,
    /// Find's sounds (Link SPEC §8.8); the player starts on the first sound.
    pub sounds: crate::sounds::Player,
    moments: Mutex<crate::sounds::Moments>,
}

impl Service {
    /// Loads settings, frecency and pins, and starts the engine (which loads
    /// the saved index synchronously; the crawl runs in the background).
    pub fn start(paths: AppPaths, background: bool) -> Arc<Service> {
        Self::start_at(paths, background, Locations::discover())
    }

    /// Explicit Link locations for isolated hosts/tests, without global env.
    pub fn start_at(paths: AppPaths, background: bool, locations: Locations) -> Arc<Service> {
        let (settings, _) = Settings::load(&paths.settings_file());
        let hub = Arc::new(Hub::default());
        let listener_hub = hub.clone();
        let engine = Engine::start(paths.index_file(), settings.clone(), Arc::new(move |ev| listener_hub.on_engine(ev)));
        let _ = hub.engine.set(Arc::downgrade(&engine));
        let sounds = crate::sounds::Player::system(&settings.sound, paths.data.clone(), locations.clone());
        let svc = Arc::new(Service {
            activity: Mutex::new(std::collections::VecDeque::new()),
            sounds,
            moments: Mutex::new(Default::default()),
            locations,
            background,
            frecency: Mutex::new(Frecency::load(&paths.frecency_file())),
            pins: Mutex::new(Pins::load(&paths.pins_file())),
            settings: RwLock::new(settings),
            settings_changes: Mutex::new(()),
            engine,
            registry: OnceLock::new(),
            presence: Mutex::new(None),
            offer_rules: RwLock::new(Default::default()),
            hub,
            search: Arc::new(SearchSlot::default()),
            last_query: Mutex::new(String::new()),
            boosts: Mutex::new((0, 0, Arc::new(IdMap::default()))),
            ripgrep: OnceLock::new(),
            peer_busy: AtomicBool::new(false),
            content_busy: AtomicBool::new(false),
            tray_watcher: Mutex::new(None),
            tray_state: Mutex::new(arcade_link::trayhost::TrayState::None),
            shortcut: Mutex::new(json!({ "mode": "off" })),
            ui_state: Mutex::new(json!({ "visible": false })),
            first_frames: Mutex::new(FirstFrameStats::new()),
            narrow: Mutex::new(Default::default()),
            root: Mutex::new(root_search::RootState::load(&paths.data)),
            paths,
        });
        let worker = Arc::downgrade(&svc);
        let search = svc.search.clone();
        let _ = std::thread::Builder::new().name("find-search".into()).spawn(move || search_loop(worker, search));
        let worker = Arc::downgrade(&svc);
        let _ = std::thread::Builder::new().name("find-login".into()).spawn(move || {
            if let Some(svc) = worker.upgrade() {
                let _change = svc.settings_changes.lock().unwrap_or_else(|e| e.into_inner());
                #[cfg(target_os = "linux")]
                if let Err(error) = crate::installer::migrate_integration(&svc.paths) {
                    eprintln!("arcade-find: Couldn't update desktop integration. {error}");
                }
                let mut settings = svc.settings();
                let before = settings.start_at_login;
                if let Err(e) = crate::autostart::sync(&svc.paths, &mut settings) {
                    eprintln!("arcade-find: start at login: {e}");
                }
                if before != settings.start_at_login && settings.save(&svc.paths.settings_file()).is_ok() {
                    *svc.settings.write().unwrap_or_else(|e| e.into_inner()) = settings;
                }
            }
        });
        svc
    }

    /// Connects the UI. Starts Link off the first-frame path.
    pub fn attach_ui(self: &Arc<Self>, ui: UiSender) {
        self.hub.attach(ui);
        self.hub.send(UiMsg::Status(index_state(&self.engine)));
        let me = self.clone();
        let _ = std::thread::Builder::new().name("find-link".into()).spawn(move || me.start_link());
    }

    fn start_link(self: &Arc<Self>) {
        let _ = crate::diagnostics::event(&self.paths, "started");
        let registry = SharedRegistry::load(&self.locations);
        let weak = Arc::downgrade(self);
        registry.watch(move |_| {
            if let Some(s) = weak.upgrade() {
                s.refresh_offer_rules();
            }
        });
        let _ = self.registry.set(registry);
        let settings = self.settings();
        let handler = Arc::new(link::FindHandler { host: Arc::new(LinkHost(Arc::downgrade(self))), background: self.background });
        let presence = Presence::start_document(self.locations.clone(), link::document(&settings, &self.paths), handler);
        *self.presence.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(presence));
        self.refresh_offer_rules();
    }

    pub fn settings(&self) -> Settings {
        self.settings.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn registry(&self) -> Option<&SharedRegistry> {
        self.registry.get()
    }

    pub fn presence(&self) -> Option<Arc<Presence>> {
        self.presence.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_visible(&self, v: bool) {
        let was = self.hub.visible.swap(v, Ordering::Relaxed);
        // The user may have pinned, hidden or picked a default in another app's menu since: two small reads.
        if v && !was && self.registry.get().is_some() {
            self.refresh_offer_rules();
        }
    }

    pub fn send(&self, m: UiMsg) {
        self.hub.send(m);
    }

    /// Find's global shortcut fired (the native hotkey, or `--toggle` from a desktop or Hyprland binding):
    /// tells `app.event` subscribers (`shortcut.used`, Link 1.4) off the calling thread, so a slow peer
    /// never delays the overlay. Nothing happens before Link has started or when no one subscribed.
    pub fn shortcut_used(&self) {
        crate::debug!("shortcut used: {}", link::SHORTCUT_ID);
        if let Some(p) = self.presence() {
            let _ = std::thread::Builder::new()
                .name("find-event".into())
                .spawn(move || p.publish_event(arcade_link::manifest::events::SHORTCUT_USED, json!({ "text": link::SHORTCUT_ID })));
        }
    }

    pub fn set_shortcut_state(&self, v: Value) {
        *self.shortcut.lock().unwrap_or_else(|e| e.into_inner()) = v;
    }

    /// Records what the overlay shows (called by the backends after drawing).
    pub fn note_ui(&self, o: &Overlay) {
        use crate::ui::model::Mode;
        let mode = match o.mode {
            Mode::Results => "results",
            Mode::Actions { .. } => "actions",
            Mode::Rename { .. } => "rename",
            Mode::ConfirmTrash { .. } => "confirm-trash",
            Mode::Details { .. } => "details",
            Mode::Alias { .. } => "alias",
        };
        let selected_path = o.rows.get(o.sel).map(|r| r.path.to_string_lossy().into_owned());
        let actions = match &o.mode {
            Mode::Actions { items, .. } => items.iter().map(|item| json!({"title": item.title, "disabled": item.disabled})).collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        let v = json!({ "visible": o.visible, "mode": mode, "query": o.input.text, "rows": o.rows.len(),
                        "selected": o.sel, "selectedPath": selected_path, "selectedCount": o.targets().len(),
                        "toast": o.toast.as_ref().map(|toast| &toast.text), "actions": actions,
                        "tooltip": o.tooltip_row().map(|row| &row.name), "height": o.height(),
                        "fallbacks": o.fallbacks().iter().map(|f| f.title(&o.input.text)).collect::<Vec<_>>(),
                        "firstFrameMs": self.first_frame_ms() });
        *self.ui_state.lock().unwrap_or_else(|e| e.into_inner()) = v;
    }

    /// A show reached the screen `elapsed` after it was asked for.
    pub fn note_first_frame(&self, elapsed: Duration) {
        let ms = elapsed.as_micros().div_ceil(1000).min(u32::MAX as u128) as u32;
        self.first_frames.lock().unwrap_or_else(|e| e.into_inner()).record(ms);
        crate::debug!("first frame {:.1} ms after the show request", elapsed.as_secs_f64() * 1000.0);
    }

    /// PERF-3's report: `{last, p95, samples}` over the last 20 shows.
    pub fn first_frame_ms(&self) -> Value {
        self.first_frames.lock().unwrap_or_else(|e| e.into_inner()).to_json()
    }

    pub fn shortcut_state(&self) -> Value {
        self.shortcut.lock().map(|v| v.clone()).unwrap_or(Value::Null)
    }

    /// Re-reads settings from disk (after the settings window saved them).
    pub fn reload_settings(&self) {
        let _change = self.settings_changes.lock().unwrap_or_else(|e| e.into_inner());
        let (s, _) = Settings::load(&self.paths.settings_file());
        *self.settings.write().unwrap_or_else(|e| e.into_inner()) = s.clone();
        self.engine.set_settings(s.clone());
        self.sounds.set(&s.sound);
        if let Some(p) = self.presence() {
            p.update_document(link::document(&s, &self.paths));
        }
        if let Some(w) = self.tray_watcher.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            w.set_link_enabled(s.link.enabled);
        }
        self.send(UiMsg::Settings);
    }

    /// Reads the catalog's offer rules and the user's choices (pinned,
    /// hidden, defaults) off the UI thread, for the action list.
    fn refresh_offer_rules(&self) {
        let rules = arcade_link::catalog::Catalog::load(&self.locations).rules;
        let prefs = arcade_link::offers::Prefs::load(&self.locations);
        *self.offer_rules.write().unwrap_or_else(|e| e.into_inner()) = (rules, prefs);
    }

    // -----------------------------------------------------------------------
    // Search

    pub fn request_search(&self, seq: u64, text: String, hidden: bool) {
        self.search.latest.store(seq, Ordering::SeqCst);
        // Stop a running content search right away.
        self.search.cancel.lock().unwrap_or_else(|e| e.into_inner()).store(true, Ordering::SeqCst);
        *self.search.next.lock().unwrap_or_else(|e| e.into_inner()) = Some(SearchReq { seq, text, hidden });
        self.search.wake.notify_one();
    }

    fn boosts(&self, now: i64) -> Arc<IdMap<i32>> {
        let fgen = self.frecency.lock().map(|f| f.generation).unwrap_or(0);
        let igen = self.engine.generation();
        let mut cache = self.boosts.lock().unwrap_or_else(|e| e.into_inner());
        if cache.0 == fgen && cache.1 == igen {
            return cache.2.clone();
        }
        let (paths, scores): (Vec<PathBuf>, Vec<i32>) = {
            let f = self.frecency.lock().unwrap_or_else(|e| e.into_inner());
            f.iter().map(|(p, v)| (p.clone(), Frecency::boost(v.score(now)))).filter(|(_, b)| *b > 0).unzip()
        };
        let ids = self.engine.resolve(&paths);
        let map: IdMap<i32> = ids.into_iter().zip(scores).filter_map(|(id, b)| id.map(|i| (i, b))).collect();
        *cache = (fgen, igen, Arc::new(map));
        cache.2.clone()
    }

    fn run_search(self: &Arc<Self>, req: SearchReq) {
        let now = find_core::now_secs();
        let started = Instant::now();
        if req.text.trim().is_empty() {
            let rows = self.empty_state();
            let info = ResultsInfo { matched: rows.len(), empty_state: true, elapsed_ms: ms(started), ..Default::default() };
            self.send(UiMsg::Results { seq: req.seq, rows, info });
            return;
        }
        let q = Query::parse_local(&req.text, now);
        let note = q.errors.first().cloned();
        if q.content.is_some() {
            self.content_search(req, q, note);
            return;
        }
        if q.is_empty() {
            let info = ResultsInfo { note, ..Default::default() };
            self.send(UiMsg::Results { seq: req.seq, rows: vec![], info });
            return;
        }
        let opts = SearchOptions { limit: RESULT_LIMIT, show_hidden: req.hidden, boosts: (*self.boosts(now)).clone(), now, threads: 0 };
        let (hits, r) = {
            let mut nw = self.narrow.lock().unwrap_or_else(|e| e.into_inner());
            self.engine.search_hits_narrowing(&q, &opts, &mut nw)
        };
        if self.search.latest.load(Ordering::SeqCst) != req.seq {
            return;
        }
        let pins = self.pins.lock().map(|p| p.clone()).unwrap_or_default();
        let mut rows: Vec<Row> = hits.iter().map(|h| row_from_hit(h, &q, &pins)).collect();
        // The user's alias for a file puts it first (Link 1.4 ranking).
        if let Some(path) = self.alias_file(&req.text) {
            let row = match rows.iter().position(|r| r.path == path) {
                Some(i) => rows.remove(i),
                None => row_from_path(&path, None, pins.contains(&path)),
            };
            rows.insert(0, row);
        }
        let note = note.or_else(|| (self.engine.phase() == Phase::Crawling).then(|| "Still indexing: more results will appear".to_string()));
        let fallbacks = if rows.is_empty() { self.text_fallbacks(&req.text) } else { Vec::new() };
        let info = ResultsInfo { matched: r.matched, elapsed_ms: r.elapsed.as_secs_f32() * 1000.0, note, fallbacks, ..Default::default() };
        self.send(UiMsg::Results { seq: req.seq, rows, info });
        self.query_peers(req.seq, req.text);
    }

    /// Pinned, then recent items (the empty query).
    fn empty_state(&self) -> Vec<Row> {
        let pins = self.pins.lock().map(|p| p.clone()).unwrap_or_default();
        let recent = self.frecency.lock().map(|f| f.recent(EMPTY_STATE_MAX)).unwrap_or_default();
        let mut rows = Vec::new();
        for p in &pins.items {
            rows.push(row_from_path(p, Some("Pinned"), true));
        }
        for p in recent.iter().filter(|p| !pins.contains(p)) {
            if rows.len() >= EMPTY_STATE_MAX {
                break;
            }
            rows.push(row_from_path(p, Some("Recent"), false));
        }
        rows
    }

    fn content_search(&self, req: SearchReq, q: Query, note: Option<String>) {
        let settings = self.settings();
        let fail = |msg: &str| {
            let info = ResultsInfo { content: true, note: Some(msg.to_string()), ..Default::default() };
            self.send(UiMsg::Results { seq: req.seq, rows: vec![], info });
        };
        if !settings.content_search {
            return fail("Content search is turned off in Settings");
        }
        let Some(rg) = self.ripgrep.get_or_init(|| rg::detect(&[])).clone() else {
            return fail("Content search needs ripgrep (rg). Install it from your package manager");
        };
        let creq = ContentRequest::for_query(&q, &settings, req.hidden, CONTENT_LIMIT, CONTENT_TIMEOUT);
        let cancel = Arc::new(AtomicBool::new(false));
        *self.search.cancel.lock().unwrap_or_else(|e| e.into_inner()) = cancel.clone();
        if self.search.latest.load(Ordering::SeqCst) != req.seq {
            return;
        }
        let started = Instant::now();
        let pins = self.pins.lock().map(|p| p.clone()).unwrap_or_default();
        let mut rows: Vec<Row> = Vec::new();
        let mut last_sent = Instant::now();
        let mut sent = 0;
        let send = |rows: &Vec<Row>, streaming: bool, note: Option<String>| {
            let info = ResultsInfo { matched: rows.len(), elapsed_ms: ms(started), content: true, streaming, note, ..Default::default() };
            self.send(UiMsg::Results { seq: req.seq, rows: rows.clone(), info });
        };
        send(&rows, true, note.clone());
        self.content_busy.store(true, Ordering::SeqCst);
        let end = rg::run(&rg, &creq, &cancel, |path| {
            let mut r = row_from_path(&path, None, pins.contains(&path));
            if !content_filters_pass(&q, &r) {
                return;
            }
            r.section = None;
            rows.push(r);
            if last_sent.elapsed() > Duration::from_millis(120) && rows.len() > sent {
                sent = rows.len();
                last_sent = Instant::now();
                send(&rows, true, None);
            }
        });
        self.content_busy.store(false, Ordering::SeqCst);
        let note = match end {
            ContentEnd::Cancelled => return,
            ContentEnd::Limit => Some(format!("Showing the first {CONTENT_LIMIT} files")),
            ContentEnd::Timeout => Some("Stopped after 20 seconds".into()),
            ContentEnd::Failed(e) => Some(format!("ripgrep failed: {e}")),
            ContentEnd::Done => note,
        };
        if rows.is_empty() {
            // Nothing inside files either: offer what's left (a Box tool, the web).
            let fallbacks = self.text_fallbacks(&req.text);
            let info = ResultsInfo { elapsed_ms: ms(started), content: true, note, fallbacks, ..Default::default() };
            self.send(UiMsg::Results { seq: req.seq, rows: vec![], info });
            return;
        }
        send(&rows, false, note);
    }

    // -----------------------------------------------------------------------
    // Rows → Link

    fn disabled_peers(&self) -> Vec<String> {
        let s = self.settings.read().unwrap_or_else(|e| e.into_inner());
        if s.link.enabled {
            s.link.disabled_peers.clone()
        } else {
            vec!["*".into()]
        }
    }

    fn link_on(&self) -> bool {
        self.settings.read().map(|s| s.link.enabled).unwrap_or(true)
    }

    pub fn can_preview(&self, rows: &[Row]) -> bool {
        if !self.link_on() {
            return false;
        }
        let Some(reg) = self.registry.get() else { return false };
        let sel = selection_of(rows);
        reg.with(|r| link::look_previews(r, &self.disabled_peers(), &sel))
    }

    /// Peer actions for these rows, from the cached registry (no disk or IPC).
    pub fn peer_offers(&self, rows: &[Row]) -> Vec<PeerOffer> {
        if !self.link_on() {
            return vec![];
        }
        let Some(reg) = self.registry.get() else { return vec![] };
        let sel = selection_of(rows);
        let rules = self.offer_rules.read().unwrap_or_else(|e| e.into_inner());
        reg.with(|r| link::peer_offers(r, &rules.0, &rules.1, &self.disabled_peers(), &sel))
    }

    /// The next moves for a query that matched nothing, besides searching
    /// inside files: Arcade Box's tools on the text when Box is installed and
    /// takes text, then a web search unless the text looks private.
    pub fn text_fallbacks(&self, query: &str) -> Vec<Fallback> {
        let text = crate::ui::model::fallback_text(query);
        if text.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        if let Some((action, app_name)) = self.text_action(link::BOX, "box.open", text) {
            out.push(Fallback::Peer { action, app_name });
        }
        if crate::ui::model::web_safe(text) {
            out.push(Fallback::Web);
        }
        out
    }

    /// `app`'s `action` for this text, when Link is on, the app is installed
    /// and enabled, and the action takes text (from the cached registry).
    fn text_action(&self, app: &str, action: &str, text: &str) -> Option<(PeerAction, String)> {
        if !self.link_on() || self.disabled_peers().iter().any(|d| d == app || d == "*") {
            return None;
        }
        let reg = self.registry.get()?;
        let sel = Selection { inputs: vec![link::text_content(text)], ..Default::default() };
        reg.with(|r| {
            let m = r.get(app)?;
            let a = m.usable_actions().find(|a| a.id == action)?;
            (link::offer(m, a, &sel) == Some(link::Offer::Ready)).then(|| {
                let pa = PeerAction {
                    app: m.id.clone(),
                    action: a.id.clone(),
                    version: a.version,
                    preset: a.preset.clone(),
                    options: json!({}),
                    interactive: a.interactive || a.has_effect("opens-ui"),
                };
                (pa, m.name.clone())
            })
        })
    }

    /// The action list for `rows` (Tab).
    pub fn actions_for(&self, rows: &[Row]) -> Vec<ActionItem> {
        if let Some(peer) = rows.first().and_then(|r| r.peer.clone()) {
            return peer_actions(&peer);
        }
        let n = rows.len();
        let one = n == 1;
        let mut items = Vec::new();
        let preview = self.can_preview(rows);
        if preview {
            items.push(ActionItem::new(ActionId::Preview, "Quick Look", Glyph::Preview).hint("Enter"));
        }
        items.push(ActionItem::new(ActionId::Open, if one { "Open with default app" } else { "Open all with default app" }, Glyph::Open).hint(if preview {
            "Shift+Enter"
        } else {
            "Enter"
        }));
        items.push(ActionItem::new(ActionId::Reveal, "Show in folder", Glyph::Reveal).hint("Ctrl+Enter"));
        items.push(ActionItem::new(ActionId::CopyPath, if one { "Copy path".to_string() } else { format!("Copy {n} paths") }, Glyph::Copy).hint("Ctrl+C"));
        if rows.iter().all(|r| !r.is_dir) || !cfg!(windows) {
            items.push(
                ActionItem::new(ActionId::CopyFile, if one { "Copy file".to_string() } else { format!("Copy {n} files") }, Glyph::CopyFile)
                    .hint("Ctrl+Shift+C"),
            );
        }
        let sel = selection_of(rows);
        for o in self.peer_offers(rows) {
            let disabled = matches!(o.offer, link::Offer::Disabled(_));
            let detail = match &o.offer {
                link::Offer::Disabled(why) => Some(why.clone()),
                link::Offer::Ready if o.outbound() || o.persists() => Some(sel.preview()),
                _ => None,
            };
            items.push(ActionItem {
                outbound: o.outbound(),
                detail,
                group: o.action.group.clone(),
                disabled,
                keywords: o.app_name.clone(),
                ..ActionItem::new(
                    ActionId::Peer(PeerAction {
                        app: o.app.clone(),
                        action: o.action.id.clone(),
                        version: o.action.version,
                        preset: o.action.preset.clone(),
                        options: o.options.clone(),
                        interactive: o.opens_ui(),
                    }),
                    o.title.clone(),
                    Glyph::App(AppGlyph::of(&o.app)),
                )
            });
        }
        if one {
            items.push(ActionItem::new(ActionId::Rename, "Rename", Glyph::Rename).hint("F2"));
            let pinned = rows[0].pinned;
            items.push(
                ActionItem::new(if pinned { ActionId::Unpin } else { ActionId::Pin }, if pinned { "Unpin" } else { "Pin" }, Glyph::Pin).hint("Ctrl+Shift+P"),
            );
            items.push(ActionItem::new(ActionId::Details, "Details", Glyph::Info).hint("Ctrl+I"));
            items.push(ActionItem { keywords: "alias shortcut word".into(), ..ActionItem::new(ActionId::Alias, "Assign alias", Glyph::Rename) });
        }
        items.push(ActionItem { danger: true, ..ActionItem::new(ActionId::Trash, "Move to Trash", Glyph::Trash).hint("Del") });
        items
    }

    // -----------------------------------------------------------------------
    // Effects (called on the UI thread; slow work moves to threads)

    fn record(&self, rows: &[Row]) {
        let now = find_core::now_secs();
        let mut f = self.frecency.lock().unwrap_or_else(|e| e.into_inner());
        for r in rows {
            f.record(&r.path, now);
        }
        let _ = f.save(&self.paths.frecency_file());
    }

    fn worker(self: &Arc<Self>, name: &str, f: impl FnOnce(&Arc<Service>) + Send + 'static) {
        let me = self.clone();
        let _ = std::thread::Builder::new().name(name.into()).spawn(move || f(&me));
    }

    /// A copy worked: its toast and its sound.
    fn copied(&self, text: impl Into<String>, kind: ToastKind) {
        crate::sounds::copied(&self.sounds);
        self.toast(text, kind);
    }

    /// Applies a key to the overlay, with its sounds (arrows that move the highlight, Esc that closes).
    pub fn key(&self, o: &mut Overlay, ev: &KeyEvent) -> Vec<Effect> {
        let mut m = self.moments.lock().unwrap_or_else(|e| e.into_inner());
        m.key(&self.sounds, o, ev, self)
    }

    fn toast(&self, text: impl Into<String>, kind: ToastKind) {
        if crate::notifications::should_notify(self.settings().notifications, self.hub.visible.load(Ordering::Relaxed), kind == ToastKind::Error) {
            crate::notifications::attention();
        }
        self.send(UiMsg::Toast(text.into(), kind));
    }

    /// Carries out one effect from the overlay.
    pub fn effect(self: &Arc<Self>, o: &mut Overlay, e: Effect) -> Outcome {
        let mut out = Outcome::redraw();
        match e {
            Effect::Search { seq, text, hidden } => self.request_search(seq, text, hidden),
            Effect::Hide => out.hide = true,
            Effect::Preview(rows) => {
                *self.last_query.lock().unwrap_or_else(|e| e.into_inner()) = o.input.text.clone();
                out.hide = true;
                self.worker("find-preview", move |s| s.preview(rows));
            }
            Effect::Open(rows) => {
                out.hide = true;
                self.worker("find-open", move |s| {
                    let mut opened = false;
                    for r in &rows {
                        match crate::os::open(&r.path) {
                            Ok(()) => opened = true,
                            Err(e) => s.toast(e, ToastKind::Error),
                        }
                    }
                    if opened {
                        crate::sounds::launched(&s.sounds);
                    }
                    s.record(&rows);
                });
            }
            Effect::Reveal(row) => {
                out.hide = true;
                self.worker("find-reveal", move |s| {
                    match crate::os::reveal(&row.path) {
                        Ok(()) => crate::sounds::revealed(&s.sounds),
                        Err(e) => s.toast(e, ToastKind::Error),
                    }
                    s.record(std::slice::from_ref(&row));
                });
            }
            Effect::CopyPaths(rows) => {
                let text = rows.iter().map(|r| r.path.to_string_lossy()).collect::<Vec<_>>().join("\n");
                let n = rows.len();
                self.worker("find-copy", move |s| match crate::os::copy_text(text) {
                    Ok(()) => s.copied(
                        if n == 1 { "Copied".to_string() } else { format!("Copied {} paths", arcade_link::design::format::format_count(n as i64)) },
                        ToastKind::Copied,
                    ),
                    Err(e) => s.toast(e, ToastKind::Error),
                });
            }
            Effect::CopyFiles(rows) => {
                let paths: Vec<PathBuf> = rows.iter().map(|r| r.path.clone()).collect();
                let n = paths.len();
                self.worker("find-copy", move |s| match crate::os::copy_files(paths) {
                    Ok(()) => s.copied(
                        if n == 1 { "Copied".to_string() } else { format!("Copied {} paths", arcade_link::design::format::format_count(n as i64)) },
                        ToastKind::Copied,
                    ),
                    Err(e) => s.toast(e, ToastKind::Error),
                });
            }
            Effect::CopyText(t) => self.worker("find-copy", move |s| match crate::os::copy_text(t) {
                Ok(()) => s.copied("Copied", ToastKind::Copied),
                Err(e) => s.toast(e, ToastKind::Error),
            }),
            Effect::Rename { row, new_name } => self.worker("find-rename", move |s| match crate::os::rename_noreplace(&row.path, &new_name) {
                Ok(to) => {
                    s.engine.touched(&row.path);
                    s.engine.touched(&to);
                    if let Ok(mut f) = s.frecency.lock() {
                        f.rename(&row.path, &to);
                        let _ = f.save(&s.paths.frecency_file());
                    }
                    if let Ok(mut p) = s.pins.lock() {
                        p.rename(&row.path, &to);
                        let _ = p.save(&s.paths.pins_file());
                    }
                    s.rename_alias_file(&row.path, &to);
                    s.toast(format!("Renamed to {}", crate::os::display_name(&to)), ToastKind::Info);
                    s.send(UiMsg::Refresh);
                }
                Err(e) => s.toast(e, ToastKind::Error),
            }),
            Effect::Trash(rows) => self.worker("find-trash", move |s| {
                let paths: Vec<PathBuf> = rows.iter().map(|r| r.path.clone()).collect();
                match crate::os::trash(&paths) {
                    Ok(()) => {
                        for p in &paths {
                            s.engine.touched(p);
                            if let Ok(mut f) = s.frecency.lock() {
                                f.forget(p);
                            }
                            if let Ok(mut pins) = s.pins.lock() {
                                pins.remove(p);
                            }
                        }
                        if let Ok(f) = s.frecency.lock() {
                            let _ = f.save(&s.paths.frecency_file());
                        }
                        if let Ok(p) = s.pins.lock() {
                            let _ = p.save(&s.paths.pins_file());
                        }
                        let n = paths.len();
                        s.toast(if n == 1 { "Moved to Trash".to_string() } else { format!("Moved {n} items to Trash") }, ToastKind::Info);
                        s.send(UiMsg::Refresh);
                    }
                    Err(e) => s.toast(e, ToastKind::Error),
                }
            }),
            Effect::TogglePin(row) => {
                let pinned = {
                    let mut p = self.pins.lock().unwrap_or_else(|e| e.into_inner());
                    let now = p.toggle(&row.path);
                    let _ = p.save(&self.paths.pins_file());
                    now
                };
                o.toast(if pinned { "Pinned" } else { "Unpinned" }, ToastKind::Info);
                for e in o.refresh() {
                    out.merge(self.effect(o, e));
                }
            }
            Effect::Peer { action, title, targets } => {
                *self.last_query.lock().unwrap_or_else(|e| e.into_inner()) = o.input.text.clone();
                if action.interactive {
                    out.hide = true;
                }
                self.worker("find-peer", move |s| s.run_peer(action, title, targets));
            }
            Effect::Paste => self.worker("find-paste", move |s| match crate::os::paste_value() {
                Some(crate::os::ClipboardValue::Text(t)) => s.send(UiMsg::Paste(t)),
                Some(crate::os::ClipboardValue::Files(paths)) => s.send(UiMsg::PasteFiles(paths)),
                None => s.send(UiMsg::Toast("Couldn't read the clipboard. Copy text or files, then try again.".into(), ToastKind::Error)),
            }),
            Effect::OpenSettings => {
                out.hide = true;
                self.open_settings();
            }
            Effect::OpenGuide => {
                self.worker("find-guide", move |_| {
                    let _ = open::that(crate::identity::GUIDE_URL);
                });
            }
            Effect::Quit => {
                out.hide = true;
                out.quit = true;
                self.send(UiMsg::Quit);
            }
            Effect::WantActions(rows) => {
                let items = self.actions_for(&rows);
                o.set_actions(rows, items);
            }
            Effect::PeerText { action, title, text } => {
                *self.last_query.lock().unwrap_or_else(|e| e.into_inner()) = o.input.text.clone();
                if action.interactive {
                    out.hide = true;
                }
                self.worker("find-peer", move |s| s.run_peer_text(action, title, text));
            }
            Effect::RunItem { row, app, action } => {
                out.hide = true;
                self.worker("find-run-item", move |s| s.run_item(row, app, action));
            }
            Effect::WantPreview(row) => self.worker("find-pane", move |s| s.fill_preview(row)),
            Effect::SetAlias { key, alias, name } => self.set_alias(&key, &alias, &name),
            Effect::WebSearch(text) => {
                out.hide = true;
                self.worker("find-web", move |s| {
                    if open::that_detached(web_search_url(&text)).is_err() {
                        s.toast("Couldn't open your browser. Check your default browser, then try again.", ToastKind::Error);
                    }
                });
            }
        }
        out
    }

    /// Hands text to a peer's action (a fallback row). On failure Find comes
    /// back with the query and the standard message.
    fn run_peer_text(self: &Arc<Self>, pa: PeerAction, title: String, text: String) {
        let Some(m) = self.registry.get().and_then(|r| r.with(|r| r.get(&pa.app).cloned())) else {
            let name = link::apps::name(&self.locations, &pa.app);
            return self.peer_failed(&pa, format!("{name} isn't installed."), &[]);
        };
        let Some(mut action) = m.action(&pa.action).cloned() else {
            return self.peer_failed(&pa, format!("{} can't do this right now.", m.name), &[]);
        };
        action.version = pa.version;
        if self.peer_busy.swap(true, Ordering::SeqCst) {
            self.toast("Another action is still running", ToastKind::Info);
            return;
        }
        let req = link::request(&action, vec![link::text_content(&text)], pa.options.clone());
        let ui = self.clone();
        let name = m.name.clone();
        let mut launching = move || ui.toast(format!("Starting {name}…"), ToastKind::Info);
        let result = link::invoke(&self.locations, &m, &req, None, Some(&mut launching));
        self.peer_busy.store(false, Ordering::SeqCst);
        match result {
            Ok(r) => {
                if !pa.interactive {
                    self.toast(r.message.unwrap_or_else(|| format!("{title}: done")), ToastKind::Info);
                }
                self.note_activity(format!("{title} with {}", m.name));
            }
            Err(e) => self.peer_failed(&pa, e.user_message(&m.name), &[]),
        }
    }

    /// Look's preview (Enter / Space). On failure Find comes back with the
    /// standard message.
    fn preview(self: &Arc<Self>, rows: Vec<Row>) {
        let sel = selection_of(&rows);
        let Some(m) = self.registry.get().and_then(|r| r.with(|r| r.get(link::LOOK).cloned())) else {
            return self.fail_and_reshow("Arcade Look isn't installed.".into(), &rows);
        };
        let Some(action) = m.action("look.preview").cloned() else {
            return self.fail_and_reshow("Arcade Look can't do this right now.".into(), &rows);
        };
        let req = link::request(&action, sel.inputs, json!({}));
        match link::invoke(&self.locations, &m, &req, None, None) {
            Ok(_) => self.record(&rows),
            Err(e) => self.fail_and_reshow(e.user_message(&m.name), &rows),
        }
    }

    fn fail_and_reshow(&self, msg: String, rows: &[Row]) {
        let query = self.last_query.lock().map(|q| q.clone()).unwrap_or_default();
        self.send(UiMsg::Show { query: Some(query).filter(|q| !q.is_empty()), reveal: rows.first().map(|r| r.path.clone()) });
        self.toast(msg, ToastKind::Error);
    }

    fn run_peer(self: &Arc<Self>, pa: PeerAction, title: String, rows: Vec<Row>) {
        let Some(m) = self.registry.get().and_then(|r| r.with(|r| r.get(&pa.app).cloned())) else {
            let name = link::apps::name(&self.locations, &pa.app);
            return self.peer_failed(&pa, format!("{name} isn't installed."), &rows);
        };
        let lookup = pa.preset.as_ref().map(|p| format!("{}#{p}", pa.action.split('#').next().unwrap_or(&pa.action)));
        let Some(mut action) = lookup.and_then(|id| m.action(&id).cloned()).or_else(|| m.action(&pa.action).cloned()) else {
            return self.peer_failed(&pa, format!("{} can't do this right now.", m.name), &rows);
        };
        action.version = pa.version;
        if self.peer_busy.swap(true, Ordering::SeqCst) {
            self.toast("Another action is still running", ToastKind::Info);
            return;
        }
        let sel = selection_of(&rows);
        if sel.skipped > 0 && sel.is_empty() {
            self.peer_busy.store(false, Ordering::SeqCst);
            return self.peer_failed(&pa, "These items' names can't be sent to other apps.".into(), &rows);
        }
        let req = link::request(&action, sel.inputs.clone(), pa.options.clone());
        let ui = self.clone();
        let name = m.name.clone();
        let name_for_log = m.name.clone();
        let mut launching = move || ui.toast(format!("Starting {name}…"), ToastKind::Info);
        let result = link::invoke(&self.locations, &m, &req, None, Some(&mut launching));
        self.peer_busy.store(false, Ordering::SeqCst);
        match result {
            Ok(r) => {
                let mut msg = r.message.unwrap_or_else(|| format!("{title}: done"));
                if sel.skipped > 0 {
                    msg.push_str(&format!(" · {} not sent (unsupported file name)", sel.skipped));
                }
                if !pa.interactive {
                    self.toast(msg, ToastKind::Info);
                }
                let what = if rows.len() == 1 { rows[0].name.clone() } else { format!("{} items", rows.len()) };
                self.note_activity(format!("{title} with {name_for_log}: {what}"));
                self.record(&rows);
            }
            Err(e) => self.peer_failed(&pa, e.user_message(&m.name), &rows),
        }
    }

    fn peer_failed(&self, pa: &PeerAction, msg: String, rows: &[Row]) {
        if pa.interactive {
            self.fail_and_reshow(msg, rows);
        } else {
            self.toast(msg, ToastKind::Error);
        }
    }

    pub fn open_settings(&self) {
        if let Err(e) = self.try_open_settings() {
            self.toast(e.to_string(), ToastKind::Error);
        }
    }

    pub fn try_open_settings(&self) -> Result<(), arcade_link::LinkError> {
        self.open_settings_page(None)
    }

    /// Opens Settings on `page` ("about"), or where it was last.
    pub fn open_settings_page(&self, page: Option<&str>) -> Result<(), arcade_link::LinkError> {
        self.send(UiMsg::Hide);
        let exe = std::env::current_exe().unwrap_or_default();
        let mut cmd = arcade_link::process::command(exe);
        if let Some(page) = page {
            cmd.env(crate::settings_ui::PAGE_ENV, page);
        }
        cmd.arg("--settings-window")
            .stdin(std::process::Stdio::null())
            .spawn()
            .map(|mut c| {
                std::thread::spawn(move || {
                    let _ = c.wait();
                });
            })
            .map_err(|e| arcade_link::LinkError::unavailable(format!("Couldn't open Settings: {e}")))
    }

    // -----------------------------------------------------------------------
    // UI messages (on the UI thread)

    /// Applies a message to the overlay.
    pub fn on_msg(self: &Arc<Self>, o: &mut Overlay, msg: UiMsg) -> Outcome {
        let mut out = Outcome::redraw();
        match msg {
            UiMsg::Show { query, reveal } => {
                out.show = true;
                if !o.visible {
                    self.moments.lock().unwrap_or_else(|e| e.into_inner()).shown(&self.sounds);
                }
                for e in o.show(query.as_deref(), reveal) {
                    out.merge(self.effect(o, e));
                }
            }
            UiMsg::Toggle => {
                if o.visible {
                    out.hide = true;
                } else {
                    out.show = true;
                    self.moments.lock().unwrap_or_else(|e| e.into_inner()).shown(&self.sounds);
                    for e in o.show(None, None) {
                        out.merge(self.effect(o, e));
                    }
                }
            }
            UiMsg::Hide => out.hide = true,
            UiMsg::Results { seq, rows, info } => out.redraw = self.moments.lock().unwrap_or_else(|e| e.into_inner()).results(&self.sounds, o, seq, rows, info),
            UiMsg::PeerResults { seq, rows } => out.redraw = o.set_peer_results(seq, rows),
            UiMsg::Preview(p) => out.redraw = o.set_preview(p),
            UiMsg::Status(s) => o.index = s,
            UiMsg::Toast(t, k) => o.toast(t, k),
            UiMsg::Refresh => {
                for e in o.refresh() {
                    out.merge(self.effect(o, e));
                }
            }
            UiMsg::Paste(t) => {
                for e in o.paste(&t) {
                    out.merge(self.effect(o, e));
                }
            }
            UiMsg::PasteFiles(paths) => {
                let pins = self.pins.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let rows: Vec<_> = paths.iter().map(|path| row_from_path(path, None, pins.contains(path))).collect();
                if rows.iter().any(|row| row.missing) {
                    o.toast("Couldn't read a pasted file. Check that it still exists, then try again.", ToastKind::Error);
                } else {
                    self.search.cancel.lock().unwrap_or_else(|e| e.into_inner()).store(true, Ordering::SeqCst);
                    o.paste_files(rows);
                    self.search.latest.store(o.seq, Ordering::SeqCst);
                    out.show = true;
                }
            }
            UiMsg::Accessibility(request) => {
                for effect in crate::ui::accessibility::apply(o, request, &**self) {
                    out.merge(self.effect(o, effect));
                }
            }
            UiMsg::Settings => {
                self.reload_root();
                let s = self.settings();
                o.rows_cfg = s.rows.clone();
                o.recent_on_open = s.show_recent_on_open;
                o.show_hidden = s.show_hidden;
                o.content_search = s.content_search;
                // On the UI (main) thread, as global shortcuts require.
                crate::hotkey::apply(self);
            }
            UiMsg::Theme => {}
            UiMsg::Tray(state) => crate::tray::set_state(self, state),
            UiMsg::Shortcut { accelerator, reply, deadline } => {
                if Instant::now() < deadline {
                    let state = crate::hotkey::replace_native(self, &accelerator);
                    let _ = reply.send(state);
                }
            }
            UiMsg::Quit => out.quit = true,
        }
        out
    }

    /// Sets up a fresh overlay from settings.
    pub fn configure(&self, o: &mut Overlay) {
        let s = self.settings();
        o.rows_cfg = s.rows.clone();
        o.recent_on_open = s.show_recent_on_open;
        o.show_hidden = s.show_hidden;
        o.index = index_state(&self.engine);
        o.content_search = s.content_search;
    }

    // -----------------------------------------------------------------------
    // Instance commands (from a second launch or the settings window)

    pub fn command(self: &Arc<Self>, c: Command) -> Value {
        match c {
            Command::Ping => json!({ "ok": true, "version": crate::VERSION }),
            Command::Show { query, reveal } => {
                self.send(UiMsg::Show { query, reveal });
                json!({ "ok": true })
            }
            Command::Toggle => {
                // `--toggle` is what the desktop or Hyprland binding of Find's shortcut runs.
                self.shortcut_used();
                self.send(UiMsg::Toggle);
                json!({ "ok": true })
            }
            Command::Hide => {
                self.send(UiMsg::Hide);
                json!({ "ok": true })
            }
            Command::Settings => {
                self.open_settings();
                json!({ "ok": true })
            }
            Command::WindowClosed => {
                crate::notifications::background_once(self.paths.clone(), self.settings().notifications);
                json!({ "ok": true })
            }
            Command::Quit => {
                crate::settings_ui::request_close(&self.paths);
                self.send(UiMsg::Quit);
                json!({ "ok": true })
            }
            Command::Restart => match self.restart("normal") {
                Ok(()) => {
                    json!({ "ok": true })
                }
                Err(e) => json!({ "ok": false, "error": e }),
            },
            Command::Status => {
                let st = self.engine.status();
                json!({ "ok": true, "running": true, "version": crate::VERSION, "pid": std::process::id(), "background": self.background,
                        "engine": st, "shortcut": self.shortcut_state(), "tray": self.tray_state().as_str(),
                        "ui": self.ui_state.lock().map(|v| v.clone()).unwrap_or(Value::Null),
                        "activity": self.activity.lock().map(|a| a.iter().map(|(at, text)| json!({ "at": at, "text": text })).collect::<Vec<_>>()).unwrap_or_default(),
                        "link": { "listening": self.presence().map(|p| p.listening()).unwrap_or(false),
                                  "lastError": self.presence().and_then(|p| p.last_error()) } })
            }
            Command::Rescan => {
                self.engine.request_rescan();
                json!({ "ok": true })
            }
            Command::Reload => {
                self.reload_settings();
                json!({ "ok": true })
            }
            Command::Search { query, limit, hidden } => match cli_query(&query) {
                Ok(q) => cli_search(&self.engine, &q, limit.unwrap_or(20), hidden.unwrap_or(false)),
                Err(e) => json!({ "ok": false, "error": e }),
            },
        }
    }

    /// Saves frecency and the index before exit.
    pub fn shutdown(&self) {
        crate::settings_ui::request_close(&self.paths);
        self.search.cancel.lock().unwrap_or_else(|e| e.into_inner()).store(true, Ordering::SeqCst);
        {
            // The predicate and notification use the same mutex as wait(),
            // preventing shutdown from landing between its check and wait.
            let mut next = self.search.next.lock().unwrap_or_else(|e| e.into_inner());
            self.search.stopped.store(true, Ordering::SeqCst);
            next.take();
            self.search.wake.notify_all();
        }
        if let Some(w) = self.tray_watcher.lock().unwrap_or_else(|e| e.into_inner()).take() {
            // Quitting: don't show our own icon for the last moments when Tools hosts it.
            w.finish();
        }
        let _ = crate::diagnostics::event(&self.paths, "stopped");
        if let Ok(f) = self.frecency.lock() {
            let _ = f.save(&self.paths.frecency_file());
        }
        if let Some(p) = self.presence() {
            p.stop();
        }
        self.engine.shutdown();
    }

    /// Keeps the last 50 things Find did with other apps.
    pub fn note_activity(&self, text: String) {
        let mut a = self.activity.lock().unwrap_or_else(|e| e.into_inner());
        a.push_front((find_core::now_secs(), text));
        a.truncate(50);
    }

    pub fn tray_state(&self) -> arcade_link::trayhost::TrayState {
        *self.tray_state.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn note_tray(&self, state: arcade_link::trayhost::TrayState) {
        *self.tray_state.lock().unwrap_or_else(|e| e.into_inner()) = state;
    }
    pub fn busy(&self) -> bool {
        self.peer_busy.load(Ordering::SeqCst) || self.content_busy.load(Ordering::SeqCst) || self.engine.phase() != Phase::Ready
    }
    pub fn restart_ready(&self, mode: &str) -> Result<(), arcade_link::LinkError> {
        if !["normal", "force"].contains(&mode) {
            return Err(arcade_link::LinkError::denied("invalid restart mode"));
        }
        if mode != "force" && self.busy() {
            return Err(arcade_link::LinkError::busy());
        }
        Ok(())
    }
    pub fn restart(&self, mode: &str) -> Result<(), arcade_link::LinkError> {
        self.restart_ready(mode)?;
        restart_successor().map_err(arcade_link::LinkError::unavailable)?;
        self.send(UiMsg::Quit);
        Ok(())
    }
}

impl Context for Service {
    fn can_preview(&self, rows: &[Row]) -> bool {
        Service::can_preview(self, rows)
    }

    fn alias_of(&self, key: &str) -> Option<String> {
        self.alias_for(key)
    }
}

/// Starts a successor that waits for this instance to exit.
pub fn restart_successor() -> Result<(), String> {
    // AppImages must restart their stable file, not a FUSE mount that vanishes
    // when the predecessor exits. Clear inherited mount variables.
    let exe = arcade_link::manifest::current_executable();
    let mut command = arcade_link::process::command(exe);
    // A program from another image: it mustn't keep this one mounted.
    arcade_link::childenv::sanitize(&mut command)
        .args(["--background", "--successor-of", &std::process::id().to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .env_remove("APPIMAGE")
        .env_remove("APPDIR")
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Couldn't restart: {e}"))
}

/// A DuckDuckGo search for `text` (percent-encoded; spaces as `+`).
pub fn web_search_url(text: &str) -> String {
    let mut q = String::with_capacity(text.len() * 3);
    for b in text.trim().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => q.push(b as char),
            b' ' => q.push('+'),
            _ => q.push_str(&format!("%{b:02X}")),
        }
    }
    format!("https://duckduckgo.com/?q={q}")
}

fn ms(t: Instant) -> f32 {
    t.elapsed().as_secs_f32() * 1000.0
}

fn search_loop(svc: Weak<Service>, search: Arc<SearchSlot>) {
    loop {
        let req = {
            let mut next = search.next.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if search.stopped.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(r) = next.take() {
                    break r;
                }
                // Don't keep the service alive while waiting.
                next = search.wake.wait(next).unwrap_or_else(|e| e.into_inner());
            }
        };
        let Some(s) = svc.upgrade() else { return };
        if req.seq == search.latest.load(Ordering::SeqCst) {
            s.run_search(req);
        }
    }
}

/// Ctrl+K on another app's row: the owner's actions (the default first gets
/// Enter), then merged copies' actions in their apps, then an alias.
fn peer_actions(peer: &crate::ui::model::PeerRow) -> Vec<ActionItem> {
    let mut items = Vec::new();
    let default = peer.item.default_action().map(|a| a.id.clone());
    let mut add = |app: &str, app_name: Option<&str>, a: &crate::root::ItemAction| {
        let title = match app_name {
            Some(name) => format!("{} in {name}", a.title),
            None => a.title.clone(),
        };
        let mut item = ActionItem {
            outbound: a.effects.iter().any(|e| matches!(e.as_str(), "network" | "uploads-content" | "sends-to-device")),
            danger: a.effects.iter().any(|e| matches!(e.as_str(), "deletes-files" | "overwrites-files")),
            keywords: peer.app_name.clone(),
            ..ActionItem::new(
                ActionId::Item { app: app.to_string(), action: a.id.clone() },
                title,
                Glyph::App(AppGlyph::for_id(app).unwrap_or(AppGlyph::Other)),
            )
        };
        if app_name.is_none() && default.as_deref() == Some(a.id.as_str()) {
            item = item.hint("Enter");
        }
        items.push(item);
    };
    for a in &peer.item.actions {
        add(&peer.app, None, a);
    }
    for (app, name, item) in &peer.others {
        for a in &item.actions {
            add(app, Some(name), a);
        }
    }
    items.push(ActionItem { keywords: "alias shortcut word".into(), ..ActionItem::new(ActionId::Alias, "Assign alias", Glyph::Rename) });
    items
}

/// Encodes overlay rows for Link.
pub fn selection_of(rows: &[Row]) -> Selection {
    link::selection(rows.iter().filter(|r| !r.missing).map(|r| Item { path: &r.path, is_dir: r.is_dir, link_type: r.link_type(), size: r.size }))
}

fn highlights(name: &str, q: &Query) -> Vec<(usize, usize)> {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for t in &q.terms {
        let text = match t.kind {
            TermKind::Name => t.text.as_str(),
            TermKind::Path => t.text.rsplit(['/', '\\']).next().unwrap_or(""),
            TermKind::Glob => continue,
        };
        spans.extend(matcher::highlight(name, text));
    }
    spans.sort();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in spans {
        match merged.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    merged
}

pub fn row_from_hit(h: &Hit, q: &Query, pins: &Pins) -> Row {
    Row {
        path: h.path.clone(),
        name: h.name.clone(),
        parent: tilde(&h.parent),
        size: (!h.is_dir).then_some(h.size),
        mtime: h.mtime,
        is_dir: h.is_dir,
        is_symlink: h.is_symlink,
        kind: Kind::of(&h.name, h.is_dir),
        highlights: highlights(&h.name, q),
        pinned: pins.contains(&h.path),
        section: None,
        missing: false,
        peer: None,
    }
}

/// A row for a path outside a search (recent, pinned, content hits).
pub fn row_from_path(p: &Path, section: Option<&'static str>, pinned: bool) -> Row {
    let meta = std::fs::symlink_metadata(p).ok();
    let is_symlink = meta.as_ref().is_some_and(|m| m.file_type().is_symlink());
    let target = if is_symlink { std::fs::metadata(p).ok() } else { meta.clone() };
    let is_dir = target.as_ref().is_some_and(|m| m.is_dir());
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string());
    let mtime = meta.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
    Row {
        path: p.to_path_buf(),
        parent: p.parent().map(tilde).unwrap_or_default(),
        size: target.as_ref().filter(|m| m.is_file()).map(|m| m.len()),
        mtime,
        is_dir,
        is_symlink,
        kind: Kind::of(&name, is_dir),
        name,
        highlights: Vec::new(),
        pinned,
        section,
        missing: meta.is_none(),
        peer: None,
    }
}

/// Filters ripgrep can't apply itself.
fn content_filters_pass(q: &Query, r: &Row) -> bool {
    if r.missing || q.kind == KindFilter::Dirs {
        return false;
    }
    if !q.within.is_empty() && !path_within(&r.path, &q.within) {
        return false;
    }
    if let Some((lo, hi)) = q.size {
        let s = r.size.unwrap_or(0);
        if s < lo || s > hi {
            return false;
        }
    }
    if let Some((lo, hi)) = q.modified {
        if r.mtime < lo || r.mtime > hi {
            return false;
        }
    }
    true
}

/// Serves `find.search` and `find.show` for the resident instance.
struct LinkHost(Weak<Service>);

impl link::Host for LinkHost {
    fn methods(&self) -> Vec<String> {
        arcade_link::wire::method::OPTIONAL.iter().map(|m| (*m).into()).collect()
    }
    fn settings(&self) -> Result<(), arcade_link::LinkError> {
        self.service()?.try_open_settings()
    }
    fn restart_ready(&self, mode: &str) -> Result<(), arcade_link::LinkError> {
        self.service()?.restart_ready(mode)
    }
    fn restart(&self, mode: &str) -> Result<(), arcade_link::LinkError> {
        self.service()?.restart(mode)
    }
    fn menu_invoke(&self, id: &str) -> Result<(), arcade_link::LinkError> {
        if id != link::RESCAN_MENU_ID {
            return Err(arcade_link::LinkError::denied("unknown menu item"));
        }
        self.service()?.engine.request_rescan();
        Ok(())
    }
    fn shortcuts_set(&self, id: &str, key: &str) -> Result<arcade_link::app::ShortcutSetResult, arcade_link::LinkError> {
        self.service()?.set_shortcut(id, key)
    }
    fn settings_export(&self) -> Result<Vec<arcade_link::Content>, arcade_link::LinkError> {
        self.service()?.export_settings()
    }
    fn settings_import(&self, inputs: &[arcade_link::Content]) -> Result<arcade_link::app::ImportResult, arcade_link::LinkError> {
        self.service()?.import_settings(inputs)
    }
    fn search(&self, query: &Query, limit: usize, hidden: bool) -> Result<link::SearchOut, arcade_link::LinkError> {
        let s = self.0.upgrade().ok_or_else(|| arcade_link::LinkError::new(arcade_link::ErrorCode::NotRunning, "shutting down"))?;
        // No frecency boosts: ranking must not reveal what the user opened.
        let opts = SearchOptions { limit, show_hidden: hidden, now: find_core::now_secs(), ..Default::default() };
        let (hits, r) = s.engine.search_hits(query, &opts);
        Ok(link::SearchOut { hits, matched: r.matched, elapsed_ms: r.elapsed.as_secs_f64() * 1000.0, indexing: s.engine.phase() == Phase::Crawling })
    }

    fn show(&self, query: Option<String>, reveal: Option<PathBuf>) -> Result<(), arcade_link::LinkError> {
        let s = self.0.upgrade().ok_or_else(|| arcade_link::LinkError::new(arcade_link::ErrorCode::NotRunning, "shutting down"))?;
        s.send(UiMsg::Show { query, reveal });
        Ok(())
    }

    fn status(&self) -> Value {
        match self.0.upgrade() {
            Some(s) => {
                let st = s.engine.status();
                json!({ "phase": st.phase, "entries": st.entries, "tray": s.tray_state().as_str(), "busy": s.busy(),
                        "firstFrameMs": s.first_frame_ms() })
            }
            None => Value::Null,
        }
    }

    fn quit(&self) -> Result<(), arcade_link::LinkError> {
        if let Some(s) = self.0.upgrade() {
            s.send(UiMsg::Quit);
        }
        Ok(())
    }
}

impl LinkHost {
    fn service(&self) -> Result<Arc<Service>, arcade_link::LinkError> {
        self.0.upgrade().ok_or_else(|| arcade_link::LinkError::unavailable("shutting down"))
    }
}

#[cfg(test)]
mod hub_tests {
    use super::*;

    #[test]
    fn first_frame_stats_follow_the_link_vectors() {
        let v: Value = serde_json::from_str(include_str!("../tests/vectors/first-frame.json")).unwrap();
        assert_eq!(v["window"].as_u64(), Some(arcade_link::perf::FIRST_FRAME_WINDOW as u64));
        for case in v["cases"].as_array().unwrap() {
            let mut f = FirstFrameStats::new();
            for s in case["samples"].as_array().unwrap() {
                f.record(s.as_u64().unwrap() as u32);
            }
            assert_eq!(f.to_json(), case["expect"], "{case}");
        }
    }

    #[test]
    fn messages_before_the_ui_attaches_are_replayed_in_order() {
        let hub = Hub::default();
        hub.send(UiMsg::Status(IndexState::default()));
        hub.send(UiMsg::Show { query: Some("report".into()), reveal: None });
        hub.send(UiMsg::Status(IndexState::default()));
        hub.send(UiMsg::Toggle);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        hub.attach(Arc::new(move |m| sink.lock().unwrap().push(format!("{m:?}"))));
        hub.send(UiMsg::Hide);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 4, "{seen:?}");
        assert!(seen[0].starts_with("Show") && seen[0].contains("report"), "{seen:?}");
        assert!(seen[1].starts_with("Status") && seen[2] == "Toggle" && seen[3] == "Hide", "{seen:?}");
        assert!(hub.early.lock().unwrap().is_empty());
    }

    #[test]
    fn early_messages_are_bounded() {
        let hub = Hub::default();
        for _ in 0..EARLY_LIMIT * 2 {
            hub.send(UiMsg::Refresh);
            hub.send(UiMsg::Status(IndexState::default()));
        }
        assert_eq!(hub.early.lock().unwrap().len(), EARLY_LIMIT);
    }

    #[test]
    fn shutdown_releases_the_idle_search_worker_and_service() {
        let root = std::env::temp_dir().join(format!("find-lifecycle-{}", arcade_link::endpoint::new_token().unwrap()));
        std::fs::create_dir_all(root.join("files")).unwrap();
        for i in 0..16 {
            let paths = AppPaths::under(&root.join(format!("find-{i}")), "");
            let settings = Settings { roots: vec![root.join("files").to_string_lossy().into()], ..Settings::default() };
            settings.save(&paths.settings_file()).unwrap();
            let svc = Service::start_at(paths, true, Locations::under(&root));
            assert!(svc.engine.wait_ready(Duration::from_secs(3)));
            let weak_service = Arc::downgrade(&svc);
            // The search slot is also held by the worker while it waits.
            // Releasing it proves that shutdown terminates that worker.
            let weak_search = Arc::downgrade(&svc.search);
            svc.shutdown();
            drop(svc);
            let deadline = Instant::now() + Duration::from_secs(2);
            while weak_service.strong_count() != 0 || weak_search.strong_count() != 0 {
                assert!(Instant::now() < deadline, "shutdown retained the service or idle search worker");
                std::thread::yield_now();
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restart_requires_force_while_content_or_peer_work_is_busy() {
        let root = std::env::temp_dir().join(format!("find-restart-{}", arcade_link::endpoint::new_token().unwrap()));
        let paths = AppPaths::under(&root.join("find"), "");
        std::fs::create_dir_all(root.join("files")).unwrap();
        let settings = Settings { roots: vec![root.join("files").to_string_lossy().into()], ..Settings::default() };
        settings.save(&paths.settings_file()).unwrap();
        let svc = Service::start_at(paths, true, Locations::under(&root));
        assert!(svc.engine.wait_ready(Duration::from_secs(3)));
        assert!(svc.restart_ready("normal").is_ok());
        svc.content_busy.store(true, Ordering::SeqCst);
        assert_eq!(svc.restart_ready("normal").unwrap_err().code, arcade_link::ErrorCode::Busy);
        assert!(svc.restart_ready("force").is_ok());
        svc.content_busy.store(false, Ordering::SeqCst);
        svc.peer_busy.store(true, Ordering::SeqCst);
        assert_eq!(svc.restart_ready("normal").unwrap_err().code, arcade_link::ErrorCode::Busy);
        assert!(svc.restart_ready("force").is_ok());
        assert_eq!(svc.restart_ready("invalid").unwrap_err().code, arcade_link::ErrorCode::Denied);
        svc.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }
}
