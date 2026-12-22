//! The overlay's state and keyboard behavior, independent of any window
//! system. Backends feed it key events and draw what it holds; it answers
//! with [`Effect`]s that the controller carries out.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use find_core::kind::Kind;
use find_core::settings::Rows;

use super::input::TextInput;

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub path: PathBuf,
    pub name: String,
    /// The folder, shown with `~`.
    pub parent: String,
    pub size: Option<u64>,
    pub mtime: i64,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub kind: Kind,
    /// Byte ranges of `name` to highlight.
    pub highlights: Vec<(usize, usize)>,
    pub pinned: bool,
    /// Empty state: "Pinned" or "Recent".
    pub section: Option<&'static str>,
    /// The file no longer exists (empty state only).
    pub missing: bool,
    /// Another Arcade app's row (root search); `path` is then only a key.
    pub peer: Option<Arc<PeerRow>>,
}

impl Row {
    pub fn link_type(&self) -> &'static str {
        self.kind.link_type()
    }

    pub fn is_peer(&self) -> bool {
        self.peer.is_some()
    }

    /// The key an alias points at: `file:<path>` or `peer:<app>/<id>`.
    pub fn alias_key(&self) -> String {
        match &self.peer {
            Some(p) => crate::root::peer_key(&p.app, &p.item.id),
            None => crate::root::file_key(&self.path),
        }
    }
}

/// A decoded picture (a peer's icon, Look's thumbnail), shared, compared by identity.
#[derive(Clone)]
pub struct Picture(pub Arc<resvg::tiny_skia::Pixmap>);

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture({}x{})", self.0.width(), self.0.height())
    }
}

impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// A row another Arcade app answered for the query (root search). Find only
/// lists it; the app runs it (`search.run`).
#[derive(Debug, Clone, PartialEq)]
pub struct PeerRow {
    pub app: String,
    pub app_name: String,
    pub item: crate::root::SearchItem,
    /// The app writes a snapshot (it may have to be started to run a pick).
    pub snapshot: bool,
    /// The section goes before files (an exact alias or title match).
    pub lead: bool,
    /// Other apps' copies of the same thing (same `mergeKey`): (app, app name, item).
    pub others: Vec<(String, String, crate::root::SearchItem)>,
    pub icon: Option<Picture>,
}

impl PeerRow {
    /// A row for `item`: its key path, title, subtitle and section.
    pub fn row(self, section: &'static str, highlights: Vec<(usize, usize)>) -> Row {
        let parent = self.item.subtitle.clone().unwrap_or_else(|| self.app_name.clone());
        Row {
            path: PathBuf::from(format!("arcade-peer://{}", crate::root::item_key(&self.app, &self.item.id))),
            name: self.item.title.clone(),
            parent,
            size: None,
            mtime: 0,
            is_dir: false,
            is_symlink: false,
            kind: Kind::Other,
            highlights,
            pinned: false,
            section: Some(section),
            missing: false,
            peer: Some(Arc::new(self)),
        }
    }
}

/// A section label for text that isn't known at build time (an app's
/// section title): kept for the life of the process, at most 32 of them.
pub fn section_label(text: &str) -> &'static str {
    static LABELS: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut labels = LABELS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(l) = labels.iter().find(|l| **l == text) {
        return l;
    }
    if labels.len() >= 32 {
        return "Other apps";
    }
    let leaked: &'static str = Box::leak(text.to_string().into_boxed_str());
    labels.push(leaked);
    leaked
}

/// The label over file rows when other apps' rows show too.
pub const FILES: &str = "Files";

/// What the inline preview pane shows for one file: Find's own facts at once,
/// then Arcade Look's thumbnail and summary when it answers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Preview {
    pub path: PathBuf,
    /// The first lines of a text file (read by Find).
    pub lines: Vec<String>,
    /// From Look: a better title, label/value facts, a text excerpt, a thumbnail.
    pub title: Option<String>,
    pub details: Vec<(String, String)>,
    pub excerpt: Vec<String>,
    pub thumb: Option<Picture>,
    /// Look was asked and hasn't answered yet.
    pub looking: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResultsInfo {
    pub matched: usize,
    pub elapsed_ms: f32,
    pub empty_state: bool,
    pub content: bool,
    /// Content search still running.
    pub streaming: bool,
    pub note: Option<String>,
    /// Next moves from outside Find when nothing matched (another app, the
    /// web), worked out by the service; content search is the model's own.
    pub fallbacks: Vec<Fallback>,
}

/// A next move offered instead of a dead end when nothing matches.
#[derive(Debug, Clone, PartialEq)]
pub enum Fallback {
    /// Search inside files for the query (content search).
    Contents,
    /// Hand the query to the app that owns the verb (Arcade Box's tools).
    Peer { action: PeerAction, app_name: String },
    /// Search the web for the query in the browser. Only ever run when picked.
    Web,
}

impl Fallback {
    /// The row's label for `query`.
    pub fn title(&self, query: &str) -> String {
        let q = fallback_text(query);
        match self {
            Fallback::Contents => format!("Search inside files for \u{201c}{q}\u{201d}"),
            Fallback::Peer { app_name, .. } => {
                let short = app_name.strip_prefix("Arcade ").unwrap_or(app_name);
                format!("Run a {short} tool on \u{201c}{q}\u{201d}")
            }
            Fallback::Web => format!("Search the web for \u{201c}{q}\u{201d}"),
        }
    }

    /// The row's second line.
    pub fn detail(&self) -> String {
        match self {
            Fallback::Contents => "Arcade Find · content search".into(),
            Fallback::Peer { app_name, .. } => format!("Opens {app_name} with this text"),
            Fallback::Web => "Opens DuckDuckGo in your browser".into(),
        }
    }
}

/// The text a fallback works on: the query without content search's `/`.
pub fn fallback_text(query: &str) -> &str {
    let q = query.trim();
    q.strip_prefix('/').map(str::trim_start).unwrap_or(q)
}

/// Whether `q` may be offered as a web search: not when it looks like a path,
/// a Find filter, an address, a token, a key or a password.
pub fn web_safe(q: &str) -> bool {
    let q = q.trim();
    if q.is_empty() || q.chars().count() > 200 {
        return false;
    }
    // Paths, filters (ext:pdf) and addresses.
    if q.contains(['/', '\\', ':', '@']) || q.starts_with(['~', '.', '$', '%']) {
        return false;
    }
    // Long numbers, spaced or not: cards, accounts, phone numbers.
    if q.chars().filter(|c| c.is_ascii_digit()).count() >= 12 {
        return false;
    }
    for word in q.split_whitespace() {
        let n = word.chars().count();
        let lower = word.chars().any(|c| c.is_lowercase());
        let upper = word.chars().any(|c| c.is_uppercase());
        let digit = word.chars().any(|c| c.is_ascii_digit());
        let symbol = word.chars().any(|c| !c.is_alphanumeric());
        let lw = word.to_ascii_lowercase();
        // Well-known secret prefixes (GitHub, GitLab, OpenAI, Slack, AWS, Google, JWT).
        if ["ghp_", "gho_", "ghs_", "github_pat_", "glpat-", "sk-", "sk_", "pk_", "xox", "akia", "aiza", "eyj"].iter().any(|p| lw.starts_with(p)) && n >= 12 {
            return false;
        }
        // Long letter-and-digit runs: keys, hashes, ids.
        if n >= 16 && digit && (lower || upper) {
            return false;
        }
        // Long numbers: cards, accounts, phone numbers.
        if word.chars().filter(|c| c.is_ascii_digit()).count() >= 9 {
            return false;
        }
        // A password-shaped word: three of lower, upper, digit, symbol.
        if n >= 8 && [lower, upper, digit, symbol].iter().filter(|b| **b).count() >= 3 {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Space,
    F1,
    F2,
    F5,
    Other,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub logo: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KeyEvent {
    pub key: Key,
    /// Text the key produces (with the keyboard layout applied).
    pub text: Option<String>,
    pub mods: Mods,
}

impl KeyEvent {
    pub fn new(key: Key) -> KeyEvent {
        KeyEvent { key, text: None, mods: Mods::default() }
    }
    pub fn ch(c: char) -> KeyEvent {
        KeyEvent { key: Key::Char(c), text: Some(c.to_string()), mods: Mods::default() }
    }
    pub fn with(mut self, m: Mods) -> KeyEvent {
        self.mods = m;
        self
    }
    /// The primary modifier: Cmd on macOS, Ctrl elsewhere.
    pub fn primary(&self) -> bool {
        if cfg!(target_os = "macos") {
            self.mods.logo || self.mods.ctrl
        } else {
            self.mods.ctrl
        }
    }
}

/// Something an action-list entry does.
#[derive(Debug, Clone, PartialEq)]
pub enum ActionId {
    Preview,
    Open,
    Reveal,
    CopyPath,
    CopyFile,
    Rename,
    Pin,
    Unpin,
    Trash,
    Details,
    /// Another Arcade app's action.
    Peer(PeerAction),
    /// An action of a peer row's item, run by `app` (the row's owner or an app
    /// whose copy was merged into it) through `search.run`.
    Item {
        app: String,
        action: String,
    },
    /// Give the row a short word that finds it first.
    Alias,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PeerAction {
    pub app: String,
    pub action: String,
    pub version: u32,
    pub preset: Option<String>,
    pub options: serde_json::Value,
    pub interactive: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    Preview,
    Open,
    Reveal,
    Copy,
    CopyFile,
    Rename,
    Pin,
    Trash,
    Info,
    /// An Arcade app's glyph by canonical id index.
    App(AppGlyph),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppGlyph {
    Box,
    Look,
    Wheel,
    Clipboard,
    Lens,
    Tools,
    Shelf,
    Control,
    /// An app without a glyph in the vendored Link assets.
    Other,
}

impl AppGlyph {
    pub fn for_id(id: &str) -> Option<AppGlyph> {
        Some(match id {
            "arcade.box" => AppGlyph::Box,
            "arcade.look" => AppGlyph::Look,
            "arcade.wheel" => AppGlyph::Wheel,
            "arcade.clipboard" => AppGlyph::Clipboard,
            "arcade.lens" => AppGlyph::Lens,
            "arcade.tools" => AppGlyph::Tools,
            "arcade.shelf" => AppGlyph::Shelf,
            "arcade.control" => AppGlyph::Control,
            _ => return None,
        })
    }

    /// The app's glyph, or the generic one.
    pub fn of(id: &str) -> AppGlyph {
        AppGlyph::for_id(id).unwrap_or(AppGlyph::Other)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActionItem {
    pub id: ActionId,
    pub title: String,
    /// A shortcut shown at the right, e.g. "⏎".
    pub hint: Option<String>,
    pub glyph: Glyph,
    /// Sends content off this device (↗ plus a payload preview).
    pub outbound: bool,
    pub detail: Option<String>,
    pub danger: bool,
    pub group: Option<String>,
    /// Shown but can't run; `detail` says why.
    pub disabled: bool,
    /// Extra words the filter matches (the owning app's name).
    pub keywords: String,
}

impl ActionItem {
    pub fn new(id: ActionId, title: impl Into<String>, glyph: Glyph) -> ActionItem {
        ActionItem {
            id,
            title: title.into(),
            hint: None,
            glyph,
            outbound: false,
            detail: None,
            danger: false,
            group: None,
            disabled: false,
            keywords: String::new(),
        }
    }

    pub fn hint(mut self, h: &str) -> ActionItem {
        self.hint = Some(h.into());
        self
    }

    fn matches(&self, f: &str) -> bool {
        f.is_empty() || self.title.to_lowercase().contains(f) || self.keywords.to_lowercase().contains(f)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Mode {
    Results,
    Actions {
        items: Vec<ActionItem>,
        all: Vec<ActionItem>,
        sel: usize,
        scroll: usize,
        filter: TextInput,
        targets: Vec<Row>,
    },
    Rename {
        row: usize,
        input: TextInput,
    },
    ConfirmTrash {
        targets: Vec<Row>,
    },
    /// The inline preview pane (Space, Right, Ctrl+I) for the selected row.
    Details {
        row: Row,
    },
    /// Typing an alias for `row`.
    Alias {
        row: Row,
        input: TextInput,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    /// A copy finished ("Copied", "Copied 3 paths"): shown for 1.5 s.
    Copied,
    /// Stays until the next key or until the overlay closes.
    Error,
}

/// The index as the overlay shows it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IndexState {
    /// The saved index is loading.
    pub loading: bool,
    /// The first scan is running: items so far.
    pub indexing: Option<u64>,
    /// The engine's last error, already worded for people.
    pub error: Option<String>,
}

/// The section label above the fallback rows.
pub const NO_MATCHES: &str = "No matching files";

/// One line of the visible list: a section label, a row, or (when nothing
/// matched) a fallback row by its index in [`Overlay::fallbacks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Section(&'static str),
    Row(usize),
    Fallback(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Toast {
    pub text: String,
    pub kind: ToastKind,
    pub until: Instant,
}

/// What the controller should do.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Search {
        seq: u64,
        text: String,
        hidden: bool,
    },
    Hide,
    Preview(Vec<Row>),
    Open(Vec<Row>),
    Reveal(Row),
    CopyPaths(Vec<Row>),
    CopyFiles(Vec<Row>),
    CopyText(String),
    Rename {
        row: Row,
        new_name: String,
    },
    Trash(Vec<Row>),
    TogglePin(Row),
    Peer {
        action: PeerAction,
        title: String,
        targets: Vec<Row>,
    },
    /// Fetch clipboard text or file references.
    Paste,
    OpenSettings,
    OpenGuide,
    Quit,
    /// Fill the action list for these rows ([`Overlay::set_actions`]).
    WantActions(Vec<Row>),
    /// Hand text to another app's action (a fallback row).
    PeerText {
        action: PeerAction,
        title: String,
        text: String,
    },
    /// Open a web search for the text (a fallback row the user picked).
    WebSearch(String),
    /// Run a peer row's action (`search.run` in the app that owns it).
    RunItem {
        row: Row,
        app: String,
        action: String,
    },
    /// Fill the preview pane for this file ([`Overlay::set_preview`]).
    WantPreview(Row),
    /// Save `alias` for the row with this key.
    SetAlias {
        key: String,
        alias: String,
        name: String,
    },
}

/// Asks the controller things the model can't know.
pub trait Context {
    /// Look is installed, enabled and accepts these rows.
    fn can_preview(&self, rows: &[Row]) -> bool;
    /// The user's alias for a row's [`Row::alias_key`], if any.
    fn alias_of(&self, _key: &str) -> Option<String> {
        None
    }
}

/// Overlay sizes in logical pixels, all from the Arcade design kit
/// (Template B, launcher variant).
pub mod metrics {
    use arcade_link::design::{radius, size, SPACE};

    pub const WIDTH: f32 = size::LAUNCHER_WIDTH;
    /// The search field.
    pub const BAR: f32 = size::LAUNCHER_SEARCH;
    /// A two-line result or action row: launcher size, taller than the kit's
    /// 52 px overlay row so 15/14 px text reads at arm's length.
    pub const ROW: f32 = 56.0;
    /// Rows the preview pane takes.
    pub const PREVIEW_ROWS: usize = 5;
    /// Space above and below the list.
    pub const LIST_PAD: f32 = SPACE[2];
    /// A section label ("Pinned", "Recent").
    pub const SECTION: f32 = size::CONTROL_SM;
    /// The footer hint bar.
    pub const FOOTER: f32 = size::HINT_BAR;
    /// The toast strip, which takes the footer's place while shown.
    pub const TOAST: f32 = size::ROW_OVERLAY;
    pub const RADIUS: f32 = radius::LG;
    /// Transparent margin around the panel for `shadow-pop`, where the
    /// window itself can be transparent (layer shell).
    pub const SHADOW: f32 = SPACE[11];
    /// Where the list starts, from the panel's top.
    pub const LIST_TOP: f32 = BAR + LIST_PAD;
}

pub struct Overlay {
    pub visible: bool,
    pub input: TextInput,
    pub rows: Vec<Row>,
    pub info: ResultsInfo,
    pub sel: usize,
    /// Multi-selection anchor (Shift+arrows).
    pub anchor: Option<usize>,
    pub scroll: usize,
    /// Focus moved into the list (Space previews instead of typing).
    pub nav: bool,
    pub mode: Mode,
    pub show_hidden: bool,
    pub seq: u64,
    /// The newest results are for `seq` (the query is settled).
    pub shown_seq: u64,
    pub toast: Option<Toast>,
    /// Loading, first scan and errors of the index.
    pub index: IndexState,
    /// Text an input method is composing (shown at the caret, not yet typed).
    pub preedit: String,
    /// Content search is on in Settings (offered when nothing matches).
    pub content_search: bool,
    pub rows_cfg: Rows,
    /// The tallest the panel may be, in logical pixels (the monitor's work
    /// area); 0 means the screen is unknown.
    pub max_height: f32,
    /// Show recent items right away (setting).
    pub recent_on_open: bool,
    /// Showing the empty state because the user asked (Down on an empty query).
    pub empty_open: bool,
    /// After results arrive, select this path (find.show "reveal").
    pub want_select: Option<PathBuf>,
    /// A delayed full-name tooltip for the result under the pointer.
    pub hovered_row: Option<(usize, Instant)>,
    hover_ready: bool,
    /// The fallback row the user moved to; `None` is the default one.
    pub fallback_sel: Option<usize>,
    /// The file rows of the current results (`rows` adds other apps' rows).
    file_rows: Vec<Row>,
    /// Other apps' rows for query `peer_seq` (root search).
    peer_rows: Vec<Row>,
    peer_seq: u64,
    /// The preview pane's content for the row it shows.
    pub preview: Option<Preview>,
}

impl Default for Overlay {
    fn default() -> Self {
        Overlay {
            visible: false,
            input: TextInput::default(),
            rows: Vec::new(),
            info: ResultsInfo::default(),
            sel: 0,
            anchor: None,
            scroll: 0,
            nav: false,
            mode: Mode::Results,
            show_hidden: false,
            seq: 0,
            shown_seq: 0,
            toast: None,
            index: IndexState::default(),
            preedit: String::new(),
            content_search: true,
            rows_cfg: Rows::default(),
            max_height: 0.0,
            recent_on_open: false,
            empty_open: false,
            want_select: None,
            hovered_row: None,
            hover_ready: false,
            fallback_sel: None,
            file_rows: Vec::new(),
            peer_rows: Vec::new(),
            peer_seq: 0,
            preview: None,
        }
    }
}

impl Overlay {
    /// Opens with an optional prefilled query.
    pub fn show(&mut self, query: Option<&str>, reveal: Option<PathBuf>) -> Vec<Effect> {
        self.hover(None);
        self.visible = true;
        self.mode = Mode::Results;
        self.nav = false;
        self.anchor = None;
        self.sel = 0;
        self.scroll = 0;
        self.toast = None;
        self.preedit.clear();
        self.want_select = reveal;
        self.fallback_sel = None;
        self.rows.clear();
        self.file_rows.clear();
        self.peer_rows.clear();
        self.preview = None;
        self.info = ResultsInfo::default();
        self.empty_open = self.recent_on_open;
        match query {
            Some(q) => {
                self.input.set(q);
                self.input.select_all();
            }
            None => self.input.clear(),
        }
        if self.input.text.is_empty() && !self.empty_open {
            return vec![];
        }
        vec![self.search()]
    }

    pub fn hide(&mut self) {
        self.hover(None);
        self.visible = false;
        self.mode = Mode::Results;
        self.rows.clear();
        self.file_rows.clear();
        self.peer_rows.clear();
        self.preview = None;
        self.input.clear();
        self.empty_open = false;
        self.want_select = None;
        self.preedit.clear();
        self.toast = None;
    }

    fn search(&mut self) -> Effect {
        self.seq += 1;
        Effect::Search { seq: self.seq, text: self.input.text.clone(), hidden: self.show_hidden }
    }

    /// The query changed: search again (or collapse to the bar).
    fn requery(&mut self) -> Vec<Effect> {
        self.hover(None);
        self.fallback_sel = None;
        self.nav = false;
        self.anchor = None;
        self.sel = 0;
        self.scroll = 0;
        if self.input.text.trim().is_empty() && !self.empty_open {
            self.seq += 1;
            self.rows.clear();
            self.file_rows.clear();
            self.info = ResultsInfo::default();
            return vec![];
        }
        vec![self.search()]
    }

    /// Re-run the current query (the index changed, hidden toggled).
    pub fn refresh(&mut self) -> Vec<Effect> {
        if !self.visible || (self.input.text.trim().is_empty() && !self.empty_open) || !matches!(self.mode, Mode::Results) {
            return vec![];
        }
        vec![self.search()]
    }

    pub fn set_results(&mut self, seq: u64, rows: Vec<Row>, info: ResultsInfo) -> bool {
        if seq != self.seq {
            return false;
        }
        self.hover(None);
        // Keep the selection on the same item when results refresh in place.
        let keep = if self.shown_seq == seq || self.nav { self.rows.get(self.sel).map(|r| r.path.clone()) } else { None };
        if self.shown_seq != seq {
            self.fallback_sel = None;
        }
        self.shown_seq = seq;
        self.file_rows = rows;
        self.info = info;
        self.rows = self.compose();
        if let Some(want) = self.want_select.clone() {
            if let Some(i) = self.rows.iter().position(|r| r.path == want) {
                self.sel = i;
                self.nav = true;
                self.want_select = None;
            }
        } else if let Some(p) = keep {
            self.sel = self.rows.iter().position(|r| r.path == p).unwrap_or(0);
        }
        if self.sel >= self.rows.len() {
            self.sel = self.rows.len().saturating_sub(1);
        }
        self.anchor = self.anchor.filter(|a| *a < self.rows.len());
        self.ensure_visible();
        true
    }

    /// The list for the current query: file rows, with other apps' sections
    /// after them (or before them when an app's row matches exactly). With
    /// no other apps' rows it is exactly the file rows, as Find alone shows.
    fn compose(&self) -> Vec<Row> {
        let peers: &[Row] = if self.peer_seq == self.seq && self.shown_seq == self.seq { &self.peer_rows } else { &[] };
        if peers.is_empty() || self.info.content || self.info.empty_state {
            return self.file_rows.clone();
        }
        let lead = |r: &&Row| r.peer.as_ref().is_some_and(|p| p.lead);
        let mut out: Vec<Row> = peers.iter().filter(lead).cloned().collect();
        out.extend(self.file_rows.iter().cloned().map(|mut r| {
            r.section = Some(FILES);
            r
        }));
        out.extend(peers.iter().filter(|r| !lead(r)).cloned());
        out
    }

    /// Other apps' rows for query `seq` arrived (root search). Returns
    /// whether the list changed.
    pub fn set_peer_results(&mut self, seq: u64, rows: Vec<Row>) -> bool {
        if seq != self.seq || !matches!(self.mode, Mode::Results | Mode::Details { .. }) {
            return false;
        }
        if rows.is_empty() && self.peer_rows.is_empty() {
            self.peer_seq = seq;
            return false;
        }
        self.peer_seq = seq;
        self.peer_rows = rows;
        if self.shown_seq != seq {
            // Composed when the file results for this query arrive.
            return false;
        }
        self.hover(None);
        let keep = if self.nav { self.rows.get(self.sel).map(|r| r.path.clone()) } else { None };
        self.rows = self.compose();
        self.sel = keep.and_then(|p| self.rows.iter().position(|r| r.path == p)).unwrap_or(0);
        self.anchor = None;
        self.ensure_visible();
        true
    }

    /// The selected row when it is another app's (and nothing else is selected).
    pub fn selected_peer(&self) -> Option<&Row> {
        if self.anchor.is_some_and(|a| a != self.sel) {
            return None;
        }
        self.rows.get(self.sel).filter(|r| r.is_peer())
    }

    /// Look's or Find's facts for the row the preview pane shows.
    pub fn set_preview(&mut self, preview: Preview) -> bool {
        match &self.mode {
            Mode::Details { row } if row.path == preview.path => {
                self.preview = Some(preview);
                true
            }
            _ => false,
        }
    }

    /// Opens the preview pane on the selected row.
    fn open_preview(&mut self) -> Vec<Effect> {
        let Some(row) = self.rows.get(self.sel).filter(|r| !r.missing).cloned() else { return vec![] };
        self.anchor = None;
        self.preview = None;
        self.mode = Mode::Details { row: row.clone() };
        if row.is_peer() {
            vec![]
        } else {
            vec![Effect::WantPreview(row)]
        }
    }

    /// Runs a peer row's default action.
    fn run_peer_default(&mut self, row: Row) -> Vec<Effect> {
        let Some(p) = row.peer.clone() else { return vec![] };
        let Some(a) = p.item.default_action() else { return vec![] };
        vec![Effect::RunItem { row, app: p.app.clone(), action: a.id.clone() }]
    }

    /// Rows the window shows now (drives the window height).
    pub fn visible_rows(&self) -> usize {
        match &self.mode {
            Mode::Actions { items, .. } => self.fit(self.rows_cfg.viewport(items.len())),
            Mode::Details { .. } => self.fit(metrics::PREVIEW_ROWS),
            Mode::Alias { .. } => 1,
            _ => {
                let n = self.list_len();
                self.fit(self.rows_cfg.viewport(n))
            }
        }
    }

    /// At most the rows that keep the panel within `max_height` (FD-4); the
    /// rest scroll. At least one row.
    fn fit(&self, rows: usize) -> usize {
        if self.max_height <= 0.0 {
            return rows;
        }
        let chrome = metrics::BAR + 2.0 * metrics::LIST_PAD + metrics::FOOTER.max(metrics::TOAST) + self.sections() as f32 * metrics::SECTION;
        let room = ((self.max_height - chrome) / metrics::ROW).floor().max(1.0) as usize;
        rows.min(room)
    }

    /// The screen's usable height changed (shown on another monitor).
    pub fn set_max_height(&mut self, height: f32) {
        self.max_height = height;
        self.ensure_visible();
    }

    /// Rows in the list, including the "no matches" line.
    pub fn list_len(&self) -> usize {
        if self.rows.is_empty() && self.shows_list() {
            self.fallbacks().len().max(1)
        } else {
            self.rows.len()
        }
    }

    /// Whether the list area is shown at all (the bar alone at rest).
    pub fn shows_list(&self) -> bool {
        match self.mode {
            Mode::Results => !self.rows.is_empty() || (self.shown_seq == self.seq && (!self.input.text.trim().is_empty() || self.empty_open)),
            _ => true,
        }
    }

    /// Section labels the list reserves room for: one per section among the
    /// rows (the empty state's "Pinned" and "Recent").
    pub fn sections(&self) -> usize {
        if matches!(self.mode, Mode::Results) && self.rows.is_empty() && !self.fallbacks().is_empty() {
            return 1;
        }
        if matches!(self.mode, Mode::Actions { .. } | Mode::Details { .. } | Mode::Alias { .. }) || self.rows.first().is_none_or(|r| r.section.is_none()) {
            return 0;
        }
        1 + self.rows.windows(2).filter(|w| w[0].section != w[1].section).count()
    }

    /// The list area's height (without its padding).
    pub fn list_height(&self) -> f32 {
        let rows = if self.shows_list() { self.visible_rows() } else { 0 };
        if rows == 0 {
            return 0.0;
        }
        rows as f32 * metrics::ROW + self.sections() as f32 * metrics::SECTION
    }

    /// The strip under the list: a toast while one shows, else the hint bar
    /// whenever the list does. At rest the overlay is just the field.
    pub fn footer_height(&self) -> f32 {
        if self.toast.is_some() {
            metrics::TOAST
        } else if self.list_height() > 0.0 {
            metrics::FOOTER
        } else {
            0.0
        }
    }

    /// Panel height in logical pixels for the current state.
    pub fn height(&self) -> f32 {
        let list = self.list_height();
        let list = if list > 0.0 { list + metrics::LIST_PAD * 2.0 } else { 0.0 };
        metrics::BAR + list + self.footer_height()
    }

    /// The visible list, top to bottom, as (y from the list's top, entry).
    /// The first visible row's section label stays at the top while its
    /// section scrolls; the next section's label sits above its first row.
    pub fn layout(&self) -> Vec<(f32, Entry)> {
        let (len, scroll, rows) = match &self.mode {
            Mode::Actions { items, scroll, .. } => (items.len(), *scroll, false),
            Mode::Details { .. } | Mode::Alias { .. } => return Vec::new(),
            Mode::Results if self.rows.is_empty() => {
                let n = self.fallbacks().len();
                if n == 0 {
                    return Vec::new();
                }
                let mut out = vec![(0.0, Entry::Section(NO_MATCHES))];
                out.extend((0..n.min(self.visible_rows())).map(|i| (metrics::SECTION + i as f32 * metrics::ROW, Entry::Fallback(i))));
                return out;
            }
            // Results, and the row-level modes drawn over them (rename, trash).
            _ => (self.rows.len(), self.scroll, true),
        };
        let vis = self.visible_rows();
        let mut out = Vec::new();
        let mut y = 0.0;
        for i in scroll..(scroll + vis).min(len) {
            if rows {
                if let Some(label) = self.rows[i].section {
                    if i == scroll || self.rows[i - 1].section != Some(label) {
                        out.push((y, Entry::Section(label)));
                        y += metrics::SECTION;
                    }
                }
            }
            out.push((y, Entry::Row(i)));
            y += metrics::ROW;
        }
        out
    }

    /// The row (absolute index) at `y` logical pixels from the panel's top.
    pub fn row_at(&self, y: f64) -> Option<usize> {
        if !self.shows_list() {
            return None;
        }
        let y = (y - metrics::LIST_TOP as f64) as f32;
        self.layout().into_iter().find_map(|(top, e)| match e {
            Entry::Row(i) | Entry::Fallback(i) if y >= top && y < top + metrics::ROW => Some(i),
            _ => None,
        })
    }

    fn ensure_visible(&mut self) {
        let vis = self.visible_rows().max(1);
        if self.sel < self.scroll {
            self.scroll = self.sel;
        } else if self.sel >= self.scroll + vis {
            self.scroll = self.sel + 1 - vis;
        }
        let max_scroll = self.rows.len().saturating_sub(vis);
        self.scroll = self.scroll.min(max_scroll);
    }

    /// The rows an action applies to: the multi-selection, or the selected row.
    pub fn targets(&self) -> Vec<Row> {
        if self.rows.is_empty() {
            return Vec::new();
        }
        match self.anchor {
            Some(a) if a != self.sel => {
                let (lo, hi) = (a.min(self.sel), a.max(self.sel));
                self.rows[lo..=hi.min(self.rows.len() - 1)].iter().filter(|r| !r.missing && !r.is_peer()).cloned().collect()
            }
            _ => self.rows.get(self.sel).filter(|r| !r.missing && !r.is_peer()).cloned().into_iter().collect(),
        }
    }

    /// What dragging row `i` carries: the whole selection when `i` is in it,
    /// else just that row. Only result rows can be dragged.
    pub fn drag_rows(&self, i: usize) -> Vec<Row> {
        if !matches!(self.mode, Mode::Results) || i >= self.rows.len() || self.rows[i].missing || self.rows[i].is_peer() {
            return Vec::new();
        }
        if self.is_selected(i) {
            self.targets()
        } else {
            vec![self.rows[i].clone()]
        }
    }

    /// Whether pressing row `i` lands inside a multi-row selection.
    pub fn in_multi_selection(&self, i: usize) -> bool {
        matches!(self.mode, Mode::Results) && self.is_selected(i) && self.targets().len() > 1
    }

    pub fn is_selected(&self, i: usize) -> bool {
        match self.anchor {
            Some(a) => i >= a.min(self.sel) && i <= a.max(self.sel),
            None => i == self.sel,
        }
    }

    /// Where the highlight is: the list row, the fallback row and the action row. A key that changes this moved
    /// the highlight (Find's nav sound).
    pub fn cursor(&self) -> (usize, Option<usize>, Option<usize>, Option<usize>) {
        let action = match &self.mode {
            Mode::Actions { sel, .. } => Some(*sel),
            _ => None,
        };
        (self.sel, self.anchor, self.fallback_sel, action)
    }

    fn move_sel(&mut self, delta: isize, extend: bool) {
        if self.rows.is_empty() {
            return;
        }
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.sel);
            }
        } else {
            self.anchor = None;
        }
        let n = self.rows.len() as isize;
        let s = (self.sel as isize + delta).clamp(0, n - 1);
        self.sel = s as usize;
        self.nav = true;
        self.ensure_visible();
    }

    /// Shows a toast in the footer strip (STANDARD §5): "Copied" for 1.5 s,
    /// others for 5 s; errors stay until the next key or until closing.
    pub fn toast(&mut self, text: impl Into<String>, kind: ToastKind) {
        use arcade_link::design::motion;
        let ms = match kind {
            ToastKind::Copied => motion::COPIED_MS,
            ToastKind::Info => motion::TOAST_MS,
            // Far enough away that only a key or hiding clears it.
            ToastKind::Error => 24 * 3600 * 1000,
        };
        self.toast = Some(Toast { text: text.into(), kind, until: Instant::now() + Duration::from_millis(ms) });
    }

    /// Drops an expired toast; returns when the next one expires.
    pub fn tick(&mut self, now: Instant) -> Option<Instant> {
        if let Some(t) = &self.toast {
            if now >= t.until {
                self.toast = None;
            }
        }
        if self.hovered_row.is_some_and(|(_, until)| now >= until) {
            self.hover_ready = true;
        }
        self.feedback_deadline()
    }

    pub fn hover(&mut self, row: Option<usize>) -> bool {
        let row = row.filter(|index| matches!(self.mode, Mode::Results) && *index < self.rows.len());
        if row == self.hovered_row.map(|(index, _)| index) {
            return false;
        }
        self.hovered_row = row.map(|index| (index, Instant::now() + Duration::from_millis(arcade_link::design::motion::TOOLTIP_DELAY_MS)));
        self.hover_ready = false;
        true
    }

    pub fn tooltip_row(&self) -> Option<&Row> {
        self.hovered_row.filter(|_| self.hover_ready && self.visible && matches!(self.mode, Mode::Results)).and_then(|(index, _)| self.rows.get(index))
    }

    pub fn feedback_deadline(&self) -> Option<Instant> {
        let toast = self.toast.as_ref().filter(|t| t.kind != ToastKind::Error).map(|t| t.until);
        toast.into_iter().chain(self.hovered_row.filter(|_| !self.hover_ready).map(|(_, until)| until)).min()
    }

    /// Text an input method is composing; drawn at the caret until committed.
    pub fn ime_preedit(&mut self, text: &str) {
        self.preedit = text.to_string();
    }

    /// Text an input method committed: typed into the active field.
    pub fn ime_commit(&mut self, text: &str) -> Vec<Effect> {
        self.preedit.clear();
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        if text.is_empty() {
            return vec![];
        }
        match &mut self.mode {
            Mode::Results => {
                self.input.insert(&text);
                self.requery()
            }
            Mode::Rename { input, .. } => {
                input.insert(&text);
                vec![]
            }
            Mode::Actions { filter, .. } => {
                filter.insert(&text);
                self.filter_actions();
                vec![]
            }
            Mode::Alias { input, .. } => {
                input.insert(&text);
                vec![]
            }
            _ => vec![],
        }
    }

    /// Nothing matched a name query that content search could run on: Enter
    /// searches inside files instead (`/` + the query).
    pub fn offers_content_search(&self) -> bool {
        let text = self.input.text.trim();
        matches!(self.mode, Mode::Results)
            && self.content_search
            && self.rows.is_empty()
            && self.shown_seq == self.seq
            && !text.is_empty()
            && !self.info.content
            && !self.info.empty_state
            && self.info.note.is_none()
            && self.index == IndexState::default()
            && find_core::query::Query::parse_with(&format!("/{text}"), 0, &|_| 0).content.is_some()
    }

    /// Nothing matched a settled query: the list offers next moves instead.
    fn no_matches(&self) -> bool {
        matches!(self.mode, Mode::Results)
            && self.rows.is_empty()
            && self.shown_seq == self.seq
            && !fallback_text(&self.input.text).is_empty()
            && !self.info.empty_state
            && !self.info.streaming
            && self.info.note.is_none()
            && self.index == IndexState::default()
    }

    /// The fallback rows shown when nothing matches, in order: search inside
    /// files, then the service's (another app, the web).
    pub fn fallbacks(&self) -> Vec<Fallback> {
        if !self.no_matches() {
            return Vec::new();
        }
        let mut out = Vec::new();
        if self.offers_content_search() {
            out.push(Fallback::Contents);
        }
        out.extend(self.info.fallbacks.iter().cloned());
        out
    }

    /// The highlighted fallback row: the one the user moved to, else the
    /// first that isn't a web search (that one is never picked for them).
    pub fn selected_fallback(&self) -> Option<usize> {
        let list = self.fallbacks();
        match self.fallback_sel {
            Some(i) if i < list.len() => Some(i),
            _ => list.iter().position(|f| *f != Fallback::Web),
        }
    }

    /// Runs fallback row `i`.
    fn run_fallback(&mut self, i: usize) -> Vec<Effect> {
        let list = self.fallbacks();
        let Some(f) = list.get(i).cloned() else { return vec![] };
        let text = fallback_text(&self.input.text).to_string();
        match f {
            Fallback::Contents => {
                let text = format!("/{}", self.input.text.trim());
                self.input.set(&text);
                self.requery()
            }
            Fallback::Peer { ref action, .. } => {
                let title = f.title(&text);
                vec![Effect::PeerText { action: action.clone(), title, text }]
            }
            Fallback::Web => vec![Effect::WebSearch(text)],
        }
    }

    /// Restore copied file references as selected results without interpreting
    /// their absolute paths as a content-search query.
    pub fn paste_files(&mut self, rows: Vec<Row>) {
        let _ = self.show(None, None);
        self.seq += 1;
        self.shown_seq = self.seq;
        self.empty_open = false;
        self.info = ResultsInfo { matched: rows.len(), ..ResultsInfo::default() };
        self.peer_rows.clear();
        self.file_rows = rows.clone();
        self.rows = rows;
        self.nav = true;
        self.anchor = (self.rows.len() > 1).then(|| self.rows.len() - 1);
    }

    pub fn paste(&mut self, text: &str) -> Vec<Effect> {
        let line = text.lines().next().unwrap_or("").trim_end();
        match &mut self.mode {
            Mode::Results => {
                self.input.insert(line);
                self.requery()
            }
            Mode::Rename { input, .. } | Mode::Alias { input, .. } => {
                input.insert(line);
                vec![]
            }
            Mode::Actions { .. } => {
                if let Mode::Actions { filter, .. } = &mut self.mode {
                    filter.insert(line);
                }
                self.filter_actions();
                vec![]
            }
            _ => vec![],
        }
    }

    pub fn set_actions(&mut self, targets: Vec<Row>, items: Vec<ActionItem>) {
        if items.is_empty() || targets.is_empty() {
            return;
        }
        self.mode = Mode::Actions { all: items.clone(), items, sel: 0, scroll: 0, filter: TextInput::default(), targets };
    }

    fn filter_actions(&mut self) {
        if let Mode::Actions { items, all, sel, scroll, filter, .. } = &mut self.mode {
            let f = filter.text.to_lowercase();
            *items = all.iter().filter(|a| a.matches(&f)).cloned().collect();
            *sel = 0;
            *scroll = 0;
        }
    }

    /// Runs an action from the list (or a shortcut) on `targets`.
    pub fn run_action(&mut self, id: &ActionId, title: &str, targets: Vec<Row>, ctx: &dyn Context) -> Vec<Effect> {
        if targets.is_empty() {
            return vec![];
        }
        self.mode = Mode::Results;
        let first = targets[0].clone();
        // Another app's row: only its own actions and an alias apply.
        if first.is_peer() {
            return match id {
                ActionId::Item { app, action } => vec![Effect::RunItem { row: first, app: app.clone(), action: action.clone() }],
                ActionId::Alias => self.start_alias(first, ctx),
                _ => vec![],
            };
        }
        let targets: Vec<Row> = targets.into_iter().filter(|r| !r.is_peer()).collect();
        match id {
            ActionId::Preview => {
                if ctx.can_preview(&targets) {
                    vec![Effect::Preview(targets)]
                } else {
                    self.mode = Mode::Details { row: first };
                    vec![]
                }
            }
            ActionId::Open => vec![Effect::Open(targets)],
            ActionId::Reveal => vec![Effect::Reveal(first)],
            ActionId::CopyPath => vec![Effect::CopyPaths(targets)],
            ActionId::CopyFile => vec![Effect::CopyFiles(targets)],
            ActionId::Rename => {
                if let Some(i) = self.rows.iter().position(|r| r.path == first.path) {
                    let mut input = TextInput::with(&first.name);
                    let stem = if first.is_dir { first.name.len() } else { first.name.rfind('.').filter(|&i| i > 0).unwrap_or(first.name.len()) };
                    input.select_range(0, stem);
                    self.sel = i;
                    self.anchor = None;
                    self.mode = Mode::Rename { row: i, input };
                }
                vec![]
            }
            ActionId::Pin | ActionId::Unpin => vec![Effect::TogglePin(first)],
            ActionId::Trash => {
                self.mode = Mode::ConfirmTrash { targets };
                vec![]
            }
            ActionId::Details => {
                self.mode = Mode::Details { row: first };
                vec![]
            }
            ActionId::Peer(p) => vec![Effect::Peer { action: p.clone(), title: title.to_string(), targets }],
            ActionId::Item { .. } => vec![],
            ActionId::Alias => self.start_alias(first, ctx),
        }
    }

    /// Starts typing an alias for `row`, prefilled with its current one.
    fn start_alias(&mut self, row: Row, ctx: &dyn Context) -> Vec<Effect> {
        let mut input = TextInput::with(ctx.alias_of(&row.alias_key()).as_deref().unwrap_or(""));
        input.select_all();
        self.anchor = None;
        self.mode = Mode::Alias { row, input };
        vec![]
    }

    /// The selected rows to act on (files), or the selected other app's row.
    fn action_targets(&self) -> Vec<Row> {
        match self.selected_peer() {
            Some(p) => vec![p.clone()],
            None => self.targets(),
        }
    }

    /// Enter: preview in Look, or open with the default app when Look can't.
    fn primary(&mut self, ctx: &dyn Context) -> Vec<Effect> {
        if let Some(p) = self.selected_peer().cloned() {
            return self.run_peer_default(p);
        }
        let t = self.targets();
        if t.is_empty() {
            return vec![];
        }
        if ctx.can_preview(&t) {
            vec![Effect::Preview(t)]
        } else {
            vec![Effect::Open(t)]
        }
    }

    pub fn key(&mut self, ev: &KeyEvent, ctx: &dyn Context) -> Vec<Effect> {
        self.hover(None);
        if self.toast.as_ref().is_some_and(|t| t.kind == ToastKind::Error) {
            self.toast = None;
        }
        let primary = ev.primary();
        let shift = ev.mods.shift;
        match ev.key {
            Key::F1 => return vec![Effect::OpenGuide],
            Key::Char('q') if primary => return vec![Effect::Quit],
            Key::Char(',') if primary => return vec![Effect::OpenSettings],
            // Ctrl+K: the action panel for the selected row; again (or with
            // nothing to act on) back to the search field.
            Key::Char('k') if primary && !matches!(self.mode, Mode::ConfirmTrash { .. }) => {
                if matches!(self.mode, Mode::Results) && self.shown_seq == self.seq {
                    let t = self.action_targets();
                    if !t.is_empty() {
                        return vec![Effect::WantActions(t)];
                    }
                }
                self.mode = Mode::Results;
                self.nav = false;
                self.input.select_all();
                return vec![];
            }
            _ => {}
        }
        // Mode-specific handling first.
        let room = self.fit(usize::MAX);
        match &mut self.mode {
            Mode::Rename { row, input } => {
                match ev.key {
                    Key::Escape => self.mode = Mode::Results,
                    Key::Enter => {
                        let name = input.text.trim().to_string();
                        let r = self.rows.get(*row).cloned();
                        self.mode = Mode::Results;
                        if let Some(r) = r {
                            if !name.is_empty() && name != r.name {
                                return vec![Effect::Rename { row: r, new_name: name }];
                            }
                        }
                    }
                    _ => edit(input, ev),
                }
                if matches!(ev.key, Key::Char('v')) && primary {
                    return vec![Effect::Paste];
                }
                return vec![];
            }
            Mode::ConfirmTrash { targets } => {
                return match ev.key {
                    Key::Enter | Key::Delete => {
                        let t = std::mem::take(targets);
                        self.mode = Mode::Results;
                        vec![Effect::Trash(t)]
                    }
                    Key::Escape => {
                        self.mode = Mode::Results;
                        vec![]
                    }
                    _ => vec![],
                };
            }
            Mode::Details { row } => {
                let peer = row.is_peer();
                match ev.key {
                    Key::Escape | Key::Space | Key::Backspace | Key::Left => {
                        self.mode = Mode::Results;
                        self.preview = None;
                    }
                    Key::Enter => {
                        self.mode = Mode::Results;
                        self.preview = None;
                        if peer {
                            return self.primary(ctx);
                        }
                        // Enter in the pane opens the full preview (Look), or the file.
                        let t = self.targets();
                        return if ctx.can_preview(&t) { vec![Effect::Preview(t)] } else { vec![Effect::Open(t)] };
                    }
                    Key::Up | Key::Down => {
                        let before = self.sel;
                        self.move_sel(if ev.key == Key::Down { 1 } else { -1 }, false);
                        if self.sel != before {
                            return self.open_preview();
                        }
                    }
                    Key::Tab => {
                        let t = self.action_targets();
                        self.mode = Mode::Results;
                        self.preview = None;
                        if !t.is_empty() {
                            return vec![Effect::WantActions(t)];
                        }
                    }
                    _ => {}
                }
                return vec![];
            }
            Mode::Alias { row, input } => {
                match ev.key {
                    Key::Escape => self.mode = Mode::Results,
                    Key::Enter => {
                        // An empty alias removes the row's alias.
                        let alias = match input.text.trim() {
                            "" => String::new(),
                            t => match crate::root::Aliases::normalize(t) {
                                Ok(a) => a,
                                Err(e) => {
                                    self.toast(e, ToastKind::Error);
                                    return vec![];
                                }
                            },
                        };
                        let row = row.clone();
                        self.mode = Mode::Results;
                        let name = row.peer.as_ref().map(|p| p.item.title.clone()).unwrap_or_else(|| row.name.clone());
                        return vec![Effect::SetAlias { key: row.alias_key(), alias, name }];
                    }
                    Key::Char('v') if primary => return vec![Effect::Paste],
                    _ => edit(input, ev),
                }
                return vec![];
            }
            Mode::Actions { items, sel, scroll, filter, targets, .. } => {
                let vis = self.rows_cfg.viewport(items.len()).min(room).max(1);
                match ev.key {
                    Key::Escape | Key::Tab | Key::Left => self.mode = Mode::Results,
                    Key::Up => {
                        *sel = sel.saturating_sub(1);
                        if *sel < *scroll {
                            *scroll = *sel;
                        }
                    }
                    Key::Down => {
                        if *sel + 1 < items.len() {
                            *sel += 1;
                        }
                        if *sel >= *scroll + vis {
                            *scroll = *sel + 1 - vis;
                        }
                    }
                    Key::Enter => {
                        if let Some(item) = items.get(*sel).cloned() {
                            if item.disabled {
                                let why = item.detail.clone().unwrap_or_else(|| "This action isn't available now.".into());
                                self.toast(why, ToastKind::Error);
                                return vec![];
                            }
                            let t = targets.clone();
                            return self.run_action(&item.id, &item.title, t, ctx);
                        }
                    }
                    Key::Char('v') if primary => return vec![Effect::Paste],
                    _ => {
                        let before = filter.text.clone();
                        edit(filter, ev);
                        if filter.text != before {
                            self.filter_actions();
                        }
                    }
                }
                return vec![];
            }
            Mode::Results => {}
        }

        // Results mode.
        match ev.key {
            // One step back: the range, then the query (FD-7), then close.
            Key::Escape => {
                if self.anchor.is_some() {
                    self.anchor = None;
                    return vec![];
                }
                if !self.input.text.is_empty() {
                    self.input.clear();
                    return self.requery();
                }
                return vec![Effect::Hide];
            }
            Key::Down | Key::Up if self.rows.is_empty() && self.input.text.trim().is_empty() => {
                // Down on an empty query opens recent and pinned items.
                if !self.empty_open {
                    self.empty_open = true;
                    return vec![self.search()];
                }
                return vec![];
            }
            Key::Down | Key::Up if self.rows.is_empty() && !self.fallbacks().is_empty() => {
                let n = self.fallbacks().len();
                self.fallback_sel = Some(match (self.selected_fallback(), ev.key) {
                    (None, _) => 0,
                    (Some(i), Key::Down) => (i + 1).min(n - 1),
                    (Some(i), _) => i.saturating_sub(1),
                });
                return vec![];
            }
            Key::Down => self.move_sel(1, shift),
            Key::Up => self.move_sel(-1, shift),
            Key::Char('n') if ev.mods.ctrl && !shift => self.move_sel(1, false),
            Key::Char('p') if ev.mods.ctrl && !shift => self.move_sel(-1, false),
            Key::PageDown => {
                let v = self.visible_rows().max(1) as isize;
                self.move_sel(v, shift);
            }
            Key::PageUp => {
                let v = self.visible_rows().max(1) as isize;
                self.move_sel(-v, shift);
            }
            Key::Home if self.nav && !self.rows.is_empty() => {
                self.sel = 0;
                self.anchor = None;
                self.ensure_visible();
            }
            Key::End if self.nav && !self.rows.is_empty() => {
                self.sel = self.rows.len() - 1;
                self.anchor = None;
                self.ensure_visible();
            }
            Key::Enter if primary => {
                if let Some(r) = self.targets().into_iter().next() {
                    return vec![Effect::Reveal(r)];
                }
            }
            Key::Enter if shift => {
                let t = self.targets();
                if !t.is_empty() {
                    return vec![Effect::Open(t)];
                }
            }
            // Nothing matched: Enter runs the highlighted fallback (search
            // inside files first, as before).
            Key::Enter if !self.fallbacks().is_empty() => {
                return match self.selected_fallback() {
                    Some(i) => self.run_fallback(i),
                    None => vec![],
                };
            }
            Key::Enter => return self.primary(ctx),
            // Space (while moving through the list) or Right (with the caret
            // at the end of the query): the inline preview pane.
            Key::Space if self.nav && !self.rows.is_empty() && !primary => return self.open_preview(),
            Key::Right
                if !primary
                    && !shift
                    && !self.rows.is_empty()
                    && (self.nav || (self.input.cursor == self.input.text.len() && self.input.selected_text().is_none())) =>
            {
                return self.open_preview();
            }
            Key::Tab => {
                let t = self.action_targets();
                if !t.is_empty() {
                    return vec![Effect::WantActions(t)];
                }
            }
            Key::F2 => {
                let t = self.targets();
                if t.len() == 1 {
                    return self.run_action(&ActionId::Rename, "Rename", t, ctx);
                }
            }
            Key::Delete if (self.nav || primary) && !self.rows.is_empty() => {
                let t = self.targets();
                return self.run_action(&ActionId::Trash, "Move to Trash", t, ctx);
            }
            Key::Char('c') | Key::Char('C') if primary && shift => {
                let t = self.targets();
                if !t.is_empty() {
                    return vec![Effect::CopyFiles(t)];
                }
            }
            Key::Char('c') if primary => {
                if let Some(s) = self.input.selected_text() {
                    return vec![Effect::CopyText(s.to_string())];
                }
                let t = self.targets();
                if !t.is_empty() {
                    return vec![Effect::CopyPaths(t)];
                }
            }
            Key::Char('p') | Key::Char('P') if primary && shift => {
                if let Some(r) = self.targets().into_iter().next() {
                    return vec![Effect::TogglePin(r)];
                }
            }
            Key::Char('h') if primary => {
                // The field's "Hidden" badge shows the state.
                self.show_hidden = !self.show_hidden;
                return self.refresh();
            }
            Key::Char(',') if primary => return vec![Effect::OpenSettings],
            Key::Char('v') if primary => return vec![Effect::Paste],
            Key::Char('i') if primary && !self.rows.is_empty() => return self.open_preview(),
            Key::F5 => return self.refresh(),
            _ => {
                let before = self.input.text.clone();
                edit(&mut self.input, ev);
                if self.input.text != before {
                    return self.requery();
                }
                // Cursor keys go back to typing.
                if matches!(ev.key, Key::Left | Key::Right | Key::Home | Key::End) {
                    self.nav = false;
                }
            }
        }
        vec![]
    }

    /// A click on list row `i` (double-click runs the primary action).
    /// A click on row `i`; `extend` (Shift) extends the selection to it.
    pub fn click(&mut self, i: usize, double: bool, extend: bool, ctx: &dyn Context) -> Vec<Effect> {
        let fallbacks = if self.rows.is_empty() { self.fallbacks().len() } else { 0 };
        match &mut self.mode {
            Mode::Actions { items, sel, targets, .. } => {
                if i < items.len() {
                    *sel = i;
                    let item = items[i].clone();
                    if item.disabled {
                        let why = item.detail.clone().unwrap_or_else(|| "This action isn't available now.".into());
                        self.toast(why, ToastKind::Error);
                        return vec![];
                    }
                    let t = targets.clone();
                    return self.run_action(&item.id, &item.title, t, ctx);
                }
                vec![]
            }
            Mode::Results if i < fallbacks => {
                self.fallback_sel = Some(i);
                if double {
                    return self.run_fallback(i);
                }
                vec![]
            }
            Mode::Results if i < self.rows.len() => {
                if extend {
                    self.anchor.get_or_insert(self.sel);
                } else {
                    self.anchor = None;
                }
                self.sel = i;
                self.nav = true;
                if double && !extend {
                    self.anchor = None;
                    return self.primary(ctx);
                }
                vec![]
            }
            _ => vec![],
        }
    }

    pub fn scroll_by(&mut self, lines: isize) {
        let vis = self.visible_rows().max(1);
        match &mut self.mode {
            Mode::Actions { items, scroll, .. } => {
                let max = items.len().saturating_sub(vis) as isize;
                *scroll = (*scroll as isize + lines).clamp(0, max) as usize;
            }
            _ => {
                let max = self.rows.len().saturating_sub(vis) as isize;
                self.scroll = (self.scroll as isize + lines).clamp(0, max) as usize;
            }
        }
    }
}

/// Plain text editing keys for a field.
fn edit(t: &mut TextInput, ev: &KeyEvent) {
    let word = ev.primary() || ev.mods.alt;
    let shift = ev.mods.shift;
    match ev.key {
        Key::Backspace => t.backspace(word),
        Key::Delete => t.delete(word),
        Key::Left => t.left(word, shift),
        Key::Right => t.right(word, shift),
        Key::Home => t.home(shift),
        Key::End => t.end(shift),
        Key::Char('a') if ev.primary() => t.select_all(),
        Key::Char('w') if ev.mods.ctrl && !cfg!(target_os = "macos") => t.backspace(true),
        Key::Char('u') if ev.mods.ctrl && !cfg!(target_os = "macos") => {
            t.select_range(0, t.cursor);
            t.backspace(false);
        }
        _ if ev.primary() || ev.mods.logo => {}
        Key::Space => t.insert(" "),
        _ => {
            if let Some(s) = &ev.text {
                t.insert(s);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ctx(bool);
    impl Context for Ctx {
        fn can_preview(&self, _: &[Row]) -> bool {
            self.0
        }
    }

    fn row(name: &str) -> Row {
        Row {
            path: PathBuf::from(format!("/h/{name}")),
            name: name.into(),
            parent: "~".into(),
            size: Some(1),
            mtime: 0,
            is_dir: false,
            is_symlink: false,
            kind: Kind::of(name, false),
            highlights: vec![],
            pinned: false,
            section: None,
            missing: false,
            peer: None,
        }
    }

    fn typed(o: &mut Overlay, s: &str, ctx: &dyn Context) -> Vec<Effect> {
        let mut last = vec![];
        for c in s.chars() {
            last = o.key(&if c == ' ' { KeyEvent::new(Key::Space) } else { KeyEvent::ch(c) }, ctx);
        }
        last
    }

    #[test]
    fn pasted_files_keep_selection_and_reject_stale_search_results() {
        let mut o = Overlay { recent_on_open: true, ..Overlay::default() };
        o.show(Some("/old content search"), None);
        let old_seq = o.seq;
        o.paste_files(vec![row("café.txt"), row("日本.txt")]);
        assert!(o.input.text.is_empty());
        assert_eq!(o.targets().len(), 2);
        assert_eq!(o.targets()[1].name, "日本.txt");
        assert!(o.nav && !o.empty_open);
        assert!(o.refresh().is_empty(), "index notifications must not replace pasted files with recents");
        assert!(!o.set_results(old_seq, vec![], ResultsInfo::default()));
        assert_eq!(o.rows.len(), 2);
        o.paste_files(vec![row("one.txt")]);
        assert!(o.anchor.is_none());
        assert_eq!(o.targets().len(), 1);
    }

    #[test]
    fn full_name_tooltip_waits_for_hover_and_never_keeps_an_idle_timer() {
        let mut o = Overlay::default();
        o.show(Some("café"), None);
        o.set_results(o.seq, vec![row("café-日本-very-long-name.txt")], ResultsInfo::default());
        assert!(o.hover(Some(0)));
        let until = o.feedback_deadline().unwrap();
        assert!(o.tooltip_row().is_none());
        o.tick(until - Duration::from_millis(1));
        assert!(o.tooltip_row().is_none(), "do not show before the kit tooltip delay");
        o.tick(until);
        assert_eq!(o.tooltip_row().unwrap().name, "café-日本-very-long-name.txt");
        assert!(o.feedback_deadline().is_none(), "a visible tooltip does not poll");
        o.key(&KeyEvent::new(Key::Down), &Ctx(false));
        assert!(o.tooltip_row().is_none(), "keyboard navigation dismisses it");
        o.hover(Some(0));
        let until = o.feedback_deadline().unwrap();
        o.tick(until);
        o.hide();
        assert!(o.tooltip_row().is_none() && o.feedback_deadline().is_none());
    }

    fn results(o: &mut Overlay, n: usize) {
        let rows = (0..n).map(|i| row(&format!("f{i}.txt"))).collect();
        assert!(o.set_results(o.seq, rows, ResultsInfo::default()));
    }

    #[test]
    fn sections_label_pinned_and_recent_and_rows_map_to_clicks() {
        let mut o = Overlay::default();
        o.show(None, None);
        o.empty_open = true;
        let mut rows: Vec<Row> = (0..4).map(|i| row(&format!("f{i}.txt"))).collect();
        for (i, r) in rows.iter_mut().enumerate() {
            r.section = Some(if i < 1 { "Pinned" } else { "Recent" });
        }
        assert!(o.set_results(o.seq, rows, ResultsInfo { empty_state: true, ..Default::default() }));
        assert_eq!(o.sections(), 2);
        let layout = o.layout();
        assert_eq!(layout[0], (0.0, Entry::Section("Pinned")));
        assert_eq!(layout[1], (metrics::SECTION, Entry::Row(0)));
        assert_eq!(layout[2], (metrics::SECTION + metrics::ROW, Entry::Section("Recent")));
        assert_eq!(o.list_height(), 4.0 * metrics::ROW + 2.0 * metrics::SECTION);
        // A click on a label selects nothing; a click on a row selects it.
        let top = metrics::LIST_TOP as f64;
        assert_eq!(o.row_at(top + 4.0), None);
        assert_eq!(o.row_at(top + metrics::SECTION as f64 + 4.0), Some(0));
        assert_eq!(o.row_at(top + (2.0 * metrics::SECTION + metrics::ROW) as f64 + 4.0), Some(1));
        assert_eq!(o.height(), metrics::LIST_TOP + o.list_height() + metrics::LIST_PAD + metrics::FOOTER);
    }

    #[test]
    fn rename_and_trash_keep_the_rows_on_screen() {
        let mut o = Overlay::default();
        o.show(None, None);
        typed(&mut o, "f", &Ctx(true));
        results(&mut o, 3);
        o.key(&KeyEvent::new(Key::F2), &Ctx(true));
        assert!(matches!(o.mode, Mode::Rename { .. }));
        assert_eq!(o.layout().len(), 3, "the rows stay visible while renaming");
        o.key(&KeyEvent::new(Key::Escape), &Ctx(true));
        o.key(&KeyEvent::new(Key::Delete).with(Mods { ctrl: true, ..Mods::default() }), &Ctx(true));
        assert!(matches!(o.mode, Mode::ConfirmTrash { .. }));
        assert_eq!(o.layout().len(), 3, "and while confirming the trash");
    }

    fn box_fallback() -> Fallback {
        Fallback::Peer {
            action: PeerAction {
                app: "arcade.box".into(),
                action: "box.open".into(),
                version: 1,
                preset: None,
                options: serde_json::json!({}),
                interactive: true,
            },
            app_name: "Arcade Box".into(),
        }
    }

    #[test]
    fn no_matches_lists_next_moves_instead_of_a_dead_end() {
        let mut o = Overlay::default();
        o.show(None, None);
        typed(&mut o, "todo", &Ctx(false));
        let info = ResultsInfo { fallbacks: vec![box_fallback(), Fallback::Web], ..Default::default() };
        assert!(o.set_results(o.seq, vec![], info));
        assert_eq!(o.fallbacks(), vec![Fallback::Contents, box_fallback(), Fallback::Web]);
        assert_eq!(o.list_len(), 3);
        assert_eq!(o.sections(), 1);
        let layout = o.layout();
        assert_eq!(layout[0], (0.0, Entry::Section(NO_MATCHES)));
        assert_eq!(layout[1], (metrics::SECTION, Entry::Fallback(0)));
        assert_eq!(layout.len(), 4);
        assert_eq!(o.height(), metrics::BAR + 2.0 * metrics::LIST_PAD + metrics::SECTION + 3.0 * metrics::ROW + metrics::FOOTER);
        // The first is selected; arrows move; the web row is reached only by choosing it.
        assert_eq!(o.selected_fallback(), Some(0));
        o.key(&KeyEvent::new(Key::Down), &Ctx(false));
        assert_eq!(o.selected_fallback(), Some(1));
        let e = o.key(&KeyEvent::new(Key::Enter), &Ctx(false));
        assert!(
            matches!(&e[..], [Effect::PeerText { action, text, title }] if action.action == "box.open" && text == "todo" && title == "Run a Box tool on \u{201c}todo\u{201d}"),
            "{e:?}"
        );
        o.key(&KeyEvent::new(Key::Down), &Ctx(false));
        o.key(&KeyEvent::new(Key::Down), &Ctx(false));
        assert_eq!(o.selected_fallback(), Some(2), "stops at the last row");
        let e = o.key(&KeyEvent::new(Key::Enter), &Ctx(false));
        assert_eq!(e, vec![Effect::WebSearch("todo".into())]);
        o.key(&KeyEvent::new(Key::Up), &Ctx(false));
        o.key(&KeyEvent::new(Key::Up), &Ctx(false));
        o.key(&KeyEvent::new(Key::Up), &Ctx(false));
        assert_eq!(o.selected_fallback(), Some(0));
        // Typing again starts from the default row.
        typed(&mut o, "x", &Ctx(false));
        assert_eq!(o.fallback_sel, None);
        assert!(o.fallbacks().is_empty(), "nothing offered until the new query settles");
    }

    #[test]
    fn a_web_search_alone_is_never_picked_for_the_user() {
        let mut o = Overlay::default();
        o.content_search = false;
        o.show(None, None);
        typed(&mut o, "rust book", &Ctx(false));
        assert!(o.set_results(o.seq, vec![], ResultsInfo { fallbacks: vec![Fallback::Web], ..Default::default() }));
        assert_eq!(o.fallbacks(), vec![Fallback::Web]);
        assert_eq!(o.selected_fallback(), None);
        assert!(o.key(&KeyEvent::new(Key::Enter), &Ctx(false)).is_empty(), "Enter doesn't send the query out");
        o.key(&KeyEvent::new(Key::Down), &Ctx(false));
        assert_eq!(o.key(&KeyEvent::new(Key::Enter), &Ctx(false)), vec![Effect::WebSearch("rust book".into())]);
    }

    #[test]
    fn fallback_rows_answer_clicks_and_hide_while_busy() {
        let mut o = Overlay::default();
        o.show(None, None);
        typed(&mut o, "todo", &Ctx(false));
        // Not while the results are still coming.
        assert!(o.set_results(o.seq, vec![], ResultsInfo { streaming: true, fallbacks: vec![Fallback::Web], ..Default::default() }));
        assert!(o.fallbacks().is_empty());
        assert!(o.set_results(o.seq, vec![], ResultsInfo { fallbacks: vec![box_fallback()], ..Default::default() }));
        let y = (metrics::LIST_TOP + metrics::SECTION + metrics::ROW + 4.0) as f64;
        assert_eq!(o.row_at(y), Some(1));
        assert!(o.click(1, false, false, &Ctx(false)).is_empty(), "a single click selects");
        assert_eq!(o.selected_fallback(), Some(1));
        assert!(matches!(&o.click(1, true, false, &Ctx(false))[..], [Effect::PeerText { .. }]));
        assert!(o.drag_rows(1).is_empty(), "fallback rows can't be dragged");
        // A content search that found nothing keeps the query without its slash.
        o.input.set("/todo");
        assert!(o.set_results(o.seq, vec![], ResultsInfo { content: true, fallbacks: vec![box_fallback()], ..Default::default() }));
        assert_eq!(o.fallbacks(), vec![box_fallback()]);
        assert!(matches!(&o.key(&KeyEvent::new(Key::Enter), &Ctx(false))[..], [Effect::PeerText { text, .. }] if text == "todo"));
    }

    #[test]
    fn web_search_is_hidden_for_paths_tokens_and_passwords() {
        for ok in ["rust book", "invoice march", "what is a tarball", "résumé template", "C++ tutorial"] {
            assert!(web_safe(ok), "{ok}");
        }
        for private in [
            "~/Documents",
            "/etc/passwd",
            "C:\\Users\\me",
            "ext:pdf report",
            "me@example.com",
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "sk-proj-abcdefgh12345678",
            "AKIAIOSFODNN7EXAMPLE",
            "eyJhbGciOiJIUzI1NiJ9.e30",
            "3f786850e387550fdab836ed7e6dc881de23001b",
            "Tr0ub4dor&3",
            "hunter2Hunter",
            "4111 1111 1111 1111 x",
            "4111111111111111",
            ".env",
            "",
        ] {
            assert!(!web_safe(private), "{private}");
        }
        assert_eq!(fallback_text("  /todo list "), "todo list");
        assert_eq!(Fallback::Contents.title("/x"), "Search inside files for \u{201c}x\u{201d}");
    }

    #[test]
    fn enter_on_no_matches_searches_inside_files() {
        let mut o = Overlay::default();
        o.show(None, None);
        typed(&mut o, "todo", &Ctx(false));
        assert!(o.set_results(o.seq, vec![], ResultsInfo::default()));
        assert!(o.offers_content_search());
        let e = o.key(&KeyEvent::new(Key::Enter), &Ctx(false));
        assert_eq!(o.input.text, "/todo");
        assert!(matches!(&e[..], [Effect::Search { text, .. }] if text == "/todo"));
        // Not offered while the index is still being built, or when off.
        assert!(o.set_results(o.seq, vec![], ResultsInfo { content: true, ..Default::default() }));
        assert!(!o.offers_content_search(), "already a content search");
        o.input.set("todo");
        o.index.indexing = Some(10);
        assert!(!o.offers_content_search());
        o.index = IndexState::default();
        o.content_search = false;
        assert!(!o.offers_content_search());
    }

    #[test]
    fn input_methods_commit_into_the_field() {
        let mut o = Overlay::default();
        o.show(None, None);
        o.ime_preedit("にほん");
        assert_eq!(o.preedit, "にほん");
        assert!(o.input.text.is_empty(), "composing text isn't typed yet");
        let e = o.ime_commit("日本");
        assert!(o.preedit.is_empty());
        assert_eq!(o.input.text, "日本");
        assert!(matches!(&e[..], [Effect::Search { text, .. }] if text == "日本"));
        // Into the action filter and the rename field too.
        results(&mut o, 2);
        o.set_actions(o.targets(), vec![ActionItem::new(ActionId::Open, "Öffnen", Glyph::Open)]);
        o.ime_commit("Ö");
        assert!(matches!(&o.mode, Mode::Actions { filter, items, .. } if filter.text == "Ö" && items.len() == 1));
    }

    #[test]
    fn error_toasts_stay_until_a_key() {
        let mut o = Overlay::default();
        o.show(None, None);
        o.toast("Couldn't open it.", ToastKind::Error);
        assert_eq!(o.tick(Instant::now() + Duration::from_secs(60)), None, "no expiry is scheduled");
        assert!(o.toast.is_some());
        o.key(&KeyEvent::ch('a'), &Ctx(true));
        assert!(o.toast.is_none());
        o.toast("Copied", ToastKind::Copied);
        assert!(o.tick(Instant::now() + Duration::from_millis(1600)).is_none() && o.toast.is_none());
    }

    #[test]
    fn rest_is_just_the_bar() {
        let mut o = Overlay::default();
        assert!(o.show(None, None).is_empty());
        assert_eq!(o.height(), metrics::BAR);
        let e = typed(&mut o, "rep", &Ctx(true));
        assert_eq!(e, vec![Effect::Search { seq: 3, text: "rep".into(), hidden: false }]);
        // Until results arrive the bar stays alone.
        assert_eq!(o.height(), metrics::BAR);
        results(&mut o, 3);
        assert_eq!(o.visible_rows(), 3);
        assert!(o.height() > metrics::BAR);
    }

    #[test]
    fn rows_stretch_then_scroll() {
        let mut o = Overlay::default();
        o.show(None, None);
        typed(&mut o, "x", &Ctx(true));
        for (n, vis) in [(1, 1), (5, 5), (6, 6), (7, 7), (8, 5), (100, 5)] {
            results(&mut o, n);
            assert_eq!(o.visible_rows(), vis, "{n} results");
        }
        // Scrolling keeps the selection visible.
        for _ in 0..9 {
            o.key(&KeyEvent::new(Key::Down), &Ctx(true));
        }
        assert_eq!(o.sel, 9);
        assert_eq!(o.scroll, 5);
    }

    #[test]
    fn enter_previews_or_falls_back_to_open() {
        let mut o = Overlay::default();
        o.show(Some("f"), None);
        results(&mut o, 2);
        assert!(matches!(o.key(&KeyEvent::new(Key::Enter), &Ctx(true))[0], Effect::Preview(_)));
        assert!(matches!(o.key(&KeyEvent::new(Key::Enter), &Ctx(false))[0], Effect::Open(_)));
        let shift = Mods { shift: true, ..Mods::default() };
        assert!(matches!(o.key(&KeyEvent::new(Key::Enter).with(shift), &Ctx(true))[0], Effect::Open(_)));
        let ctrl = Mods { ctrl: true, logo: cfg!(target_os = "macos"), ..Mods::default() };
        assert!(matches!(o.key(&KeyEvent::new(Key::Enter).with(ctrl), &Ctx(true))[0], Effect::Reveal(_)));
    }

    #[test]
    fn space_types_until_navigating() {
        let mut o = Overlay::default();
        o.show(None, None);
        typed(&mut o, "a b", &Ctx(true));
        assert_eq!(o.input.text, "a b");
        results(&mut o, 3);
        o.key(&KeyEvent::new(Key::Down), &Ctx(true));
        // Space opens the inline preview pane (Find's facts, then Look's).
        let e = o.key(&KeyEvent::new(Key::Space), &Ctx(true));
        assert!(matches!(&e[0], Effect::WantPreview(r) if r.name == "f1.txt"));
        assert!(matches!(o.mode, Mode::Details { .. }));
        // Space again closes it; Enter in the pane opens Look's full preview.
        assert!(o.key(&KeyEvent::new(Key::Space), &Ctx(true)).is_empty());
        assert!(matches!(o.mode, Mode::Results));
        o.key(&KeyEvent::new(Key::Space), &Ctx(false));
        let e = o.key(&KeyEvent::new(Key::Enter), &Ctx(true));
        assert!(matches!(&e[0], Effect::Preview(r) if r[0].name == "f1.txt"));
        assert!(matches!(o.mode, Mode::Results));
        // Typing a letter returns to the query.
        let e = o.key(&KeyEvent::ch('z'), &Ctx(true));
        assert_eq!(o.input.text, "a bz");
        assert!(matches!(e[0], Effect::Search { .. }));
        assert!(!o.nav);
    }

    #[test]
    fn empty_query_down_shows_recent() {
        let mut o = Overlay::default();
        o.show(None, None);
        let e = o.key(&KeyEvent::new(Key::Down), &Ctx(true));
        assert!(matches!(&e[0], Effect::Search { text, .. } if text.is_empty()));
        assert!(o.empty_open);
    }

    #[test]
    fn multi_select_and_actions() {
        let mut o = Overlay::default();
        o.show(Some("f"), None);
        results(&mut o, 4);
        let shift = Mods { shift: true, ..Mods::default() };
        o.key(&KeyEvent::new(Key::Down).with(shift), &Ctx(true));
        o.key(&KeyEvent::new(Key::Down).with(shift), &Ctx(true));
        assert_eq!(o.targets().len(), 3);
        let e = o.key(&KeyEvent::new(Key::Tab), &Ctx(true));
        let Effect::WantActions(t) = &e[0] else { panic!() };
        assert_eq!(t.len(), 3);
        let items = vec![
            ActionItem::new(ActionId::CopyPath, "Copy path", Glyph::Copy),
            ActionItem { danger: true, ..ActionItem::new(ActionId::Trash, "Move to Trash", Glyph::Trash) },
            ActionItem { keywords: "Arcade Shelf".into(), ..ActionItem::new(ActionId::CopyFile, "Add to collection", Glyph::App(AppGlyph::Other)) },
        ];
        o.set_actions(t.clone(), items);
        typed(&mut o, "shel", &Ctx(true));
        if let Mode::Actions { items, .. } = &o.mode {
            assert_eq!(items.len(), 1, "the filter matches the app name");
        }
        for _ in 0..4 {
            o.key(&KeyEvent::new(Key::Backspace), &Ctx(true));
        }
        typed(&mut o, "tra", &Ctx(true));
        if let Mode::Actions { items, .. } = &o.mode {
            assert_eq!(items.len(), 1);
        } else {
            panic!()
        }
        o.key(&KeyEvent::new(Key::Enter), &Ctx(true));
        assert!(matches!(o.mode, Mode::ConfirmTrash { .. }));
        let e = o.key(&KeyEvent::new(Key::Enter), &Ctx(true));
        assert!(matches!(&e[0], Effect::Trash(t) if t.len() == 3));
    }

    #[test]
    fn trash_confirmation_survives_unrelated_keys() {
        let mut o = Overlay::default();
        let targets = vec![row("keep.txt"), row("other.txt")];
        o.mode = Mode::ConfirmTrash { targets: targets.clone() };
        for event in [
            KeyEvent::new(Key::Other).with(Mods { shift: true, ..Mods::default() }),
            KeyEvent::new(Key::Tab),
            KeyEvent::new(Key::Down),
            KeyEvent::new(Key::Left),
            KeyEvent::new(Key::PageDown),
            KeyEvent::new(Key::Space),
            KeyEvent::ch('x'),
            KeyEvent::ch('k').with(Mods { ctrl: true, ..Mods::default() }),
        ] {
            assert!(o.key(&event, &Ctx(true)).is_empty());
            assert!(matches!(&o.mode, Mode::ConfirmTrash { targets } if targets.len() == 2), "unrelated key dismissed confirmation: {event:?}");
        }
        let effects = o.key(&KeyEvent::new(Key::Enter), &Ctx(true));
        assert!(matches!(&effects[..], [Effect::Trash(rows)] if rows.iter().map(|r| &r.path).eq(targets.iter().map(|r| &r.path))));
        assert!(matches!(o.mode, Mode::Results));
    }

    #[test]
    fn trash_confirmation_cancels_only_on_escape_and_keeps_delete_confirmation() {
        let mut o = Overlay::default();
        o.mode = Mode::ConfirmTrash { targets: vec![row("keep.txt")] };
        assert!(o.key(&KeyEvent::new(Key::Escape), &Ctx(true)).is_empty());
        assert!(matches!(o.mode, Mode::Results));
        o.mode = Mode::ConfirmTrash { targets: vec![row("trash.txt")] };
        assert!(matches!(&o.key(&KeyEvent::new(Key::Delete), &Ctx(true))[..], [Effect::Trash(rows)] if rows[0].name == "trash.txt"));
    }

    #[test]
    fn rename_selects_stem() {
        let mut o = Overlay::default();
        o.show(Some("f"), None);
        results(&mut o, 2);
        o.key(&KeyEvent::new(Key::F2), &Ctx(true));
        let Mode::Rename { input, .. } = &o.mode else { panic!() };
        assert_eq!(input.selected_text(), Some("f0"));
        typed(&mut o, "new", &Ctx(true));
        let e = o.key(&KeyEvent::new(Key::Enter), &Ctx(true));
        assert!(matches!(&e[0], Effect::Rename { new_name, .. } if new_name == "new.txt"));
    }

    #[test]
    fn copy_prefers_text_selection() {
        let mut o = Overlay::default();
        o.show(Some("query"), None);
        results(&mut o, 1);
        let ctrl = Mods { ctrl: true, logo: cfg!(target_os = "macos"), ..Mods::default() };
        // show() selects the prefilled query.
        assert_eq!(o.key(&KeyEvent::ch('c').with(ctrl), &Ctx(true)), vec![Effect::CopyText("query".into())]);
        o.key(&KeyEvent::new(Key::End), &Ctx(true));
        assert!(matches!(o.key(&KeyEvent::ch('c').with(ctrl), &Ctx(true))[0], Effect::CopyPaths(_)));
        let cs = Mods { shift: true, ..ctrl };
        assert!(matches!(o.key(&KeyEvent::ch('C').with(cs), &Ctx(true))[0], Effect::CopyFiles(_)));
    }

    #[test]
    fn stale_results_are_ignored_and_reveal_selects() {
        let mut o = Overlay::default();
        o.show(Some("f"), Some(PathBuf::from("/h/f2.txt")));
        assert!(!o.set_results(o.seq + 5, vec![], ResultsInfo::default()));
        results(&mut o, 4);
        assert_eq!(o.sel, 2);
        assert!(o.nav);
    }

    /// FD-4: 20 visible rows must not push the panel off a 1080p screen.
    #[test]
    fn twenty_rows_fit_a_1080p_screen() {
        let mut o = Overlay { rows_cfg: Rows { visible: 20, stretch: 30 }, ..Overlay::default() };
        o.set_max_height(1080.0);
        o.show(Some("report"), None);
        results(&mut o, 200);
        assert!(o.height() <= 1080.0, "FD-4: the panel is {} px tall on a 1080 px screen", o.height());
        assert!(o.visible_rows() >= 1);
        // The rest scrolls: the last row is reachable and stays inside.
        o.key(&KeyEvent::new(Key::Down), &Ctx(true));
        o.key(&KeyEvent::new(Key::End), &Ctx(true));
        assert_eq!(o.sel, 199);
        assert!(o.scroll + o.visible_rows() > 199 && o.scroll <= 199);
        assert!(o.height() <= 1080.0);
        // A tiny screen still shows one row.
        o.set_max_height(100.0);
        assert_eq!(o.visible_rows(), 1);
        assert!(o.scroll + 1 > o.sel && o.scroll <= o.sel);
        // Room enough: the setting decides.
        o.set_max_height(4000.0);
        assert_eq!(o.visible_rows(), 20);
    }

    #[test]
    fn escape_on_the_empty_top_view_hides() {
        let mut o = Overlay::default();
        o.show(None, None);
        assert_eq!(o.key(&KeyEvent::new(Key::Escape), &Ctx(true)), vec![Effect::Hide]);
    }

    /// FD-7 / RD-FIND-1: the first Escape with text typed clears the text and
    /// keeps the popup; only the second one closes it.
    #[test]
    fn escape_ladder_clears_the_query_before_closing() {
        let mut o = Overlay::default();
        o.show(None, None);
        typed(&mut o, "abc", &Ctx(true));
        results(&mut o, 3);
        let first = o.key(&KeyEvent::new(Key::Escape), &Ctx(true));
        assert!(!first.contains(&Effect::Hide), "FD-7: the first Escape closed the popup with text typed");
        assert!(o.input.text.is_empty(), "FD-7: the first Escape left the text");
        assert!(o.rows.is_empty(), "the cleared query collapses the list");
        assert_eq!(o.key(&KeyEvent::new(Key::Escape), &Ctx(true)), vec![Effect::Hide]);
    }

    /// FD-7: the footer says what Escape really does.
    #[test]
    fn escape_hint_says_clear_while_text_is_typed() {
        let mut o = Overlay::default();
        o.show(None, None);
        typed(&mut o, "abc", &Ctx(true));
        results(&mut o, 3);
        let esc = |o: &Overlay| super::super::render::hints(o, true).into_iter().find(|(k, _)| *k == ["Esc"]).map(|(_, l)| l);
        assert_eq!(esc(&o), Some("Clear"), "FD-7: the hint is {:?} while Escape should clear", esc(&o));
        o.key(&KeyEvent::new(Key::Escape), &Ctx(true));
        o.empty_open = true;
        results(&mut o, 2);
        assert_eq!(esc(&o), Some("Close"));
    }

    /// Escape in a sub-view goes back one step, then the query clears, then
    /// the popup closes.
    #[test]
    fn escape_from_a_sub_view_returns_to_results_first() {
        let mut o = Overlay::default();
        o.show(None, None);
        typed(&mut o, "abc", &Ctx(true));
        results(&mut o, 3);
        let ctrl = Mods { ctrl: true, logo: cfg!(target_os = "macos"), ..Mods::default() };
        o.key(&KeyEvent::ch('i').with(ctrl), &Ctx(true));
        assert!(matches!(o.mode, Mode::Details { .. }));
        assert!(o.key(&KeyEvent::new(Key::Escape), &Ctx(true)).is_empty());
        assert!(matches!(o.mode, Mode::Results));
        assert_eq!(o.input.text, "abc");
    }
}
