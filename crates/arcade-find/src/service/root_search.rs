//! Root search (Link 1.4 search providers): other Arcade apps' rows under
//! Find's file results, the user's aliases, Find's own frecency for those
//! rows, and the facts of the inline preview pane.
//!
//! Everything here is optional: with Link off, "Show other apps in results"
//! off, or no app declaring a provider, Find shows exactly its file rows.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime};

use arcade_link::{Client, ErrorCode, LinkError, Locations};
use serde_json::{json, Value};

use super::{Service, UiMsg};
use crate::link;
use crate::root::{self, Provider, SearchItem};
use crate::ui::model::{section_label, PeerRow, Picture, Preview, Row, ToastKind};

/// Providers are re-read from the registry folder at most this often.
const PROVIDERS_TTL: Duration = Duration::from_secs(3);
/// Lines of a text file the preview pane shows before Look answers.
const PREVIEW_LINES: usize = 6;
const PREVIEW_READ: u64 = 8 * 1024;
/// Look answers the preview pane within this, or the pane keeps Find's facts.
const LOOK_BUDGET: Duration = Duration::from_millis(1500);
/// The largest thumbnail Find decodes (Look writes at most 1024 px).
const THUMB_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Root search's state: Find's learning (local, never synced) and caches.
#[derive(Default)]
pub(super) struct RootState {
    pub frecency: root::PeerFrecency,
    pub aliases: root::Aliases,
    providers: Option<(Instant, Vec<Provider>)>,
    /// app -> (modified, length, items) of its snapshot file.
    snapshots: HashMap<String, (SystemTime, u64, Arc<Vec<SearchItem>>)>,
}

impl RootState {
    pub fn load(data: &Path) -> RootState {
        RootState { frecency: root::PeerFrecency::load(&frecency_file(data)), aliases: root::Aliases::load(&aliases_file(data)), ..Default::default() }
    }

    /// Re-reads the learning files (Settings may have cleared them) and
    /// forgets the caches.
    pub fn reload(&mut self, data: &Path) {
        *self = RootState::load(data);
    }
}

pub(super) fn frecency_file(data: &Path) -> PathBuf {
    data.join("peer-frecency.json")
}

pub(super) fn aliases_file(data: &Path) -> PathBuf {
    data.join("aliases.json")
}

/// Removes what root search learned (Settings › Connected apps). The service
/// re-reads the files when settings are saved.
pub fn forget_learning(data: &Path) -> std::io::Result<()> {
    for f in [frecency_file(data), aliases_file(data)] {
        match std::fs::remove_file(&f) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// A running live provider's answer, or nothing when it isn't running, is
/// slow or answers something malformed.
fn live_query(locations: &Locations, app: &str, query: &str) -> Vec<SearchItem> {
    let Ok(mut c) = Client::connect_with(locations, app, &link::me(), root::LIVE_BUDGET) else { return Vec::new() };
    let params = json!({ "query": query, "limit": root::LIVE_LIMIT, "context": { "source": crate::identity::ID } });
    c.call("search.query", params).map(|v| root::parse_live(&v)).unwrap_or_default()
}

/// A provider no longer has the item (Link 1.4 `not_found`; older Links
/// read the unknown code as `internal`).
/// The item is gone (Link 1.4 `not_found`). Link 1.1 has no such code, so it arrives as Internal: the reason says
/// so (Box: "Arcade Box has no such tool", reason `not_found`), or older providers put it in the message.
fn is_not_found(e: &LinkError) -> bool {
    e.reason.as_deref() == Some("not_found")
        || (e.code == ErrorCode::Internal && (e.message.starts_with("not_found") || e.message.to_ascii_lowercase().contains("not found")))
}

/// The rows for ranked sections: an exact alias or title leads (goes before
/// files), the rest follow under the app's section title.
pub(super) fn peer_rows(query: &str, sections: Vec<(Provider, Vec<root::Ranked>)>) -> Vec<Row> {
    let mut rows = Vec::new();
    for (provider, ranked) in sections {
        let label = section_label(&provider.title);
        for r in ranked {
            let lead = matches!(r.tier, root::Tier::Alias | root::Tier::TitleExact);
            let highlights = root::highlights(&r.item.title, query);
            let others = r.others.into_iter().map(|(p, i)| (p.app, p.app_name, i)).collect();
            let row = PeerRow {
                app: provider.app.clone(),
                app_name: provider.app_name.clone(),
                snapshot: provider.mode == root::Mode::Snapshot,
                lead,
                others,
                icon: None,
                item: r.item,
            };
            rows.push(row.row(label, highlights));
        }
    }
    rows
}

/// The first lines of a small text file, or nothing for binary files.
fn first_lines(path: &Path) -> Vec<String> {
    use std::io::Read;
    let Ok(f) = std::fs::File::open(path) else { return Vec::new() };
    let mut buf = Vec::new();
    if f.take(PREVIEW_READ).read_to_end(&mut buf).is_err() || buf.contains(&0) {
        return Vec::new();
    }
    // A cut multi-byte character at the end is fine; anything else isn't text.
    let text = match std::str::from_utf8(&buf) {
        Ok(t) => t,
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&buf[..e.valid_up_to()]).unwrap_or(""),
        Err(_) => return Vec::new(),
    };
    text.lines()
        .take(PREVIEW_LINES)
        .map(|l| {
            let l: String = l.chars().filter(|c| !c.is_control() || *c == '\t').collect();
            l.replace('\t', "    ").chars().take(200).collect()
        })
        .collect()
}

/// Look's `look.inspect` answer, shaped for the pane: title, facts, excerpt
/// and the thumbnail Look wrote to its cache.
pub(super) fn apply_inspect(p: &mut Preview, data: &Value) {
    p.title = data.get("title").and_then(Value::as_str).map(str::to_string).filter(|t| !t.trim().is_empty());
    p.details = data
        .get("details")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|d| Some((d.get("label")?.as_str()?.to_string(), d.get("value")?.as_str()?.to_string()))).take(8).collect())
        .unwrap_or_default();
    p.excerpt = data.get("excerpt").and_then(Value::as_str).map(|t| t.lines().take(PREVIEW_LINES).map(str::to_string).collect()).unwrap_or_default();
    p.thumb = data.get("thumbnail").and_then(|t| t.get("path")).and_then(Value::as_str).and_then(|path| {
        let path = Path::new(path);
        let meta = std::fs::metadata(path).ok()?;
        if !path.is_absolute() || !meta.is_file() || meta.len() > THUMB_MAX_BYTES {
            return None;
        }
        let pm = resvg::tiny_skia::Pixmap::decode_png(&std::fs::read(path).ok()?).ok()?;
        Some(Picture(Arc::new(pm)))
    });
}

impl Service {
    fn root_state(&self) -> std::sync::MutexGuard<'_, RootState> {
        self.root.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The apps that offer rows to root search now: Link on, the setting on,
    /// the app enabled for Find and declaring a provider.
    pub(super) fn search_providers(&self) -> Vec<Provider> {
        let s = self.settings();
        if !s.link.enabled || !s.link.search_apps {
            return Vec::new();
        }
        let Some(reg) = self.registry.get() else { return Vec::new() };
        if let Some((at, p)) = &self.root_state().providers {
            if at.elapsed() < PROVIDERS_TTL {
                return p.clone();
            }
        }
        let disabled = &s.link.disabled_peers;
        let installed: Vec<(String, String)> = reg.with(|r| {
            r.peers(crate::identity::ID).filter(|m| m.settings.link_enabled && !disabled.contains(&m.id)).map(|m| (m.id.clone(), m.name.clone())).collect()
        });
        let providers = root::providers(&self.locations.registry, &installed);
        self.root_state().providers = Some((Instant::now(), providers.clone()));
        providers
    }

    /// A snapshot provider's items, re-read only when its file changed.
    fn snapshot_items(&self, app: &str) -> Option<Arc<Vec<SearchItem>>> {
        let path = root::snapshot_path(&self.locations.registry, app);
        let meta = std::fs::metadata(&path).ok()?;
        let stamp = (meta.modified().ok()?, meta.len());
        if let Some((m, l, items)) = self.root_state().snapshots.get(app) {
            if (*m, *l) == stamp {
                return Some(items.clone());
            }
        }
        let items = Arc::new(root::read_snapshot(&path, app)?);
        self.root_state().snapshots.insert(app.to_string(), (stamp.0, stamp.1, items.clone()));
        Some(items)
    }

    /// Ranks what was found and sends the rows when `seq` is still the query.
    fn send_peer_rows(&self, seq: u64, query: &str, found: Vec<(Provider, SearchItem, bool)>) {
        let now = find_core::now_secs();
        let sections = {
            let st = self.root_state();
            root::rank(query, found, &|k| st.aliases.is(query, &format!("peer:{k}")), &|k| st.frecency.score(k, now))
        };
        if self.search.latest.load(Ordering::SeqCst) == seq {
            self.send(UiMsg::PeerResults { seq, rows: peer_rows(query, sections) });
        }
    }

    /// Other apps' rows for the query `seq`: snapshot apps at once, then the
    /// running live apps that answer within 120 ms. Never starts an app.
    pub(super) fn query_peers(self: &Arc<Self>, seq: u64, text: String) {
        let providers = self.search_providers();
        let query = text.trim().to_string();
        if providers.is_empty() || query.is_empty() || query.chars().count() > 200 {
            return;
        }
        let me = self.clone();
        let _ = std::thread::Builder::new().name("find-root".into()).spawn(move || {
            let q = root::norm(&query);
            let mut found: Vec<(Provider, SearchItem, bool)> = Vec::new();
            let (tx, rx) = mpsc::channel::<(Provider, Vec<SearchItem>)>();
            let mut waiting = 0;
            for p in &providers {
                match p.mode {
                    root::Mode::Snapshot => {
                        let Some(items) = me.snapshot_items(&p.app) else { continue };
                        let st = me.root_state();
                        for i in items.iter() {
                            let key = format!("peer:{}", root::item_key(&p.app, &i.id));
                            if root::tier(i, &q, st.aliases.is(&query, &key)).is_some() {
                                found.push((p.clone(), i.clone(), false));
                            }
                        }
                    }
                    root::Mode::Live => {
                        let (tx, p, loc, query) = (tx.clone(), p.clone(), me.locations.clone(), query.clone());
                        waiting += 1;
                        let spawned = std::thread::Builder::new().name("find-root-live".into()).spawn(move || {
                            let items = live_query(&loc, &p.app, &query);
                            let _ = tx.send((p, items));
                        });
                        if spawned.is_err() {
                            waiting -= 1;
                        }
                    }
                }
            }
            drop(tx);
            if waiting > 0 && !found.is_empty() {
                // Snapshot rows don't wait for slower apps.
                me.send_peer_rows(seq, &query, found.clone());
            }
            let deadline = Instant::now() + root::LIVE_BUDGET;
            while waiting > 0 {
                match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok((p, items)) => {
                        waiting -= 1;
                        found.extend(items.into_iter().map(|i| (p.clone(), i, true)));
                    }
                    Err(_) => break,
                }
            }
            me.send_peer_rows(seq, &query, found);
        });
    }

    /// The file row the query is an alias of, when it still exists.
    pub(super) fn alias_file(&self, query: &str) -> Option<PathBuf> {
        let st = self.root_state();
        let target = st.aliases.target(query)?;
        let path = PathBuf::from(target.strip_prefix("file:")?);
        path.symlink_metadata().is_ok().then_some(path)
    }

    /// The user's alias for a row key (prefills the alias field).
    pub(super) fn alias_for(&self, key: &str) -> Option<String> {
        self.root_state().aliases.of(key).into_iter().next()
    }

    /// Saves `alias` for `key`; an empty alias removes the row's alias.
    pub(super) fn set_alias(&self, key: &str, alias: &str, name: &str) {
        let result = {
            let mut st = self.root_state();
            st.aliases.forget(key);
            let r = if alias.is_empty() { Ok(String::new()) } else { st.aliases.set(alias, key).map_err(str::to_string) };
            r.and_then(|a| {
                st.aliases
                    .save(&aliases_file(&self.paths.data))
                    .map(|()| a)
                    .map_err(|_| "Couldn't save the alias. Check that Find's data folder is writable.".to_string())
            })
        };
        match result {
            Ok(a) if a.is_empty() => self.toast(format!("Removed the alias for {name}"), ToastKind::Info),
            Ok(a) => self.toast(format!("Type \u{201c}{a}\u{201d} to find {name} first"), ToastKind::Info),
            Err(e) => self.toast(e, ToastKind::Error),
        }
    }

    pub(super) fn rename_alias_file(&self, from: &Path, to: &Path) {
        let mut st = self.root_state();
        if st.aliases.of(&root::file_key(from)).is_empty() {
            return;
        }
        st.aliases.rename_file(from, to);
        let _ = st.aliases.save(&aliases_file(&self.paths.data));
    }

    /// Runs a peer row's action in the app that owns it (`search.run`). A
    /// snapshot app that isn't running is started in the background first.
    pub(super) fn run_item(self: &Arc<Self>, row: Row, app: String, action: String) {
        let Some(p) = row.peer.clone() else { return };
        let item = if app == p.app { Some(p.item.id.clone()) } else { p.others.iter().find(|(a, _, _)| *a == app).map(|(_, _, i)| i.id.clone()) };
        let Some(item) = item else { return };
        let Some(m) = self.registry.get().and_then(|r| r.with(|r| r.get(&app).cloned())) else {
            let name = link::apps::name(&self.locations, &app);
            return self.toast(format!("{name} isn't installed."), ToastKind::Error);
        };
        if self.peer_busy.swap(true, Ordering::SeqCst) {
            return self.toast("Another action is still running", ToastKind::Info);
        }
        let params = json!({ "item": item, "action": action,
                             "context": { "source": crate::identity::ID, "interactive": true, "reason": "user-pick" } });
        let me = link::me();
        let result = Client::connect_with(&self.locations, &app, &me, Duration::from_millis(500))
            .or_else(|_| {
                self.toast(format!("Starting {}…", m.name), ToastKind::Info);
                arcade_link::client::launch_and_connect(&self.locations, &m, &me)
            })
            .and_then(|mut c| {
                c.set_timeout(Duration::from_secs(30))?;
                c.call("search.run", params)
            });
        self.peer_busy.store(false, Ordering::SeqCst);
        match result {
            Ok(v) => {
                let now = find_core::now_secs();
                {
                    let mut st = self.root_state();
                    st.frecency.record(&root::item_key(&p.app, &p.item.id), now);
                    let _ = st.frecency.save(&frecency_file(&self.paths.data));
                }
                self.note_activity(format!("Ran \u{201c}{}\u{201d} in {}", p.item.title, m.name));
                if let Some(msg) = v.get("message").and_then(Value::as_str).filter(|m| !m.trim().is_empty()) {
                    self.toast(msg.to_string(), ToastKind::Info);
                }
            }
            Err(e) if is_not_found(&e) => {
                self.root_state().snapshots.remove(&app);
                self.toast(format!("{} no longer has \u{201c}{}\u{201d}.", m.name, p.item.title), ToastKind::Error);
                self.send(UiMsg::Refresh);
            }
            Err(e) => self.toast(e.user_message(&m.name), ToastKind::Error),
        }
    }

    /// The preview pane's facts for a file: Find's own at once (the first
    /// lines of a text file), then Look's title, facts, excerpt and
    /// thumbnail when Look is installed and answers.
    pub(super) fn fill_preview(self: &Arc<Self>, row: Row) {
        let mut p = Preview { path: row.path.clone(), ..Default::default() };
        if !row.is_dir {
            p.lines = first_lines(&row.path);
        }
        let look = (self.link_on() && !self.disabled_peers().iter().any(|d| d == link::LOOK))
            .then(|| self.registry.get().and_then(|r| r.with(|r| r.get(link::LOOK).cloned())))
            .flatten()
            .and_then(|m| m.action("look.inspect").cloned().map(|a| (m, a)));
        p.looking = look.is_some();
        self.send(UiMsg::Preview(p.clone()));
        let Some((m, action)) = look else { return };
        let sel = super::selection_of(std::slice::from_ref(&row));
        if sel.inputs.is_empty() {
            p.looking = false;
            return self.send(UiMsg::Preview(p));
        }
        let req = link::request(&action, sel.inputs, json!({ "thumbnail": { "maxSize": 256 } }));
        let (tx, rx) = mpsc::channel();
        let locations = self.locations.clone();
        let _ = std::thread::Builder::new().name("find-inspect".into()).spawn(move || {
            // Never starts Look for a preview: only a running Look answers.
            let r = Client::connect_with(&locations, &m.id, &link::me(), Duration::from_millis(300)).and_then(|mut c| {
                c.set_timeout(LOOK_BUDGET)?;
                c.invoke(&req, &mut |_| {}, None)
            });
            let _ = tx.send(r);
        });
        if let Ok(Ok(r)) = rx.recv_timeout(LOOK_BUDGET) {
            if let Some(data) = r.outputs.first().and_then(|c| c.data.as_ref()) {
                apply_inspect(&mut p, data);
            }
        }
        p.looking = false;
        self.send(UiMsg::Preview(p));
    }

    /// Re-reads what root search learned (after Settings saved).
    pub(super) fn reload_root(&self) {
        self.root_state().reload(&self.paths.data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(app: &str, title: &str) -> Provider {
        Provider { app: app.into(), app_name: title.into(), title: title.into(), mode: root::Mode::Snapshot }
    }

    fn item(id: &str, title: &str) -> SearchItem {
        SearchItem::parse(&json!({"id": id, "title": title, "kind": "app", "actions": [{"id": "open", "title": "Open", "default": true}]})).unwrap()
    }

    #[test]
    fn exact_titles_lead_and_sections_keep_the_app_title() {
        let found = vec![
            (provider("arcade.control", "Apps"), item("firefox", "Firefox"), false),
            (provider("arcade.box", "Tools"), item("fx", "Firefox profile tool"), false),
        ];
        let sections = root::rank("firefox", found, &|_| false, &|_| 0.0);
        let rows = peer_rows("firefox", sections);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].section, Some("Apps"));
        assert!(rows[0].peer.as_ref().unwrap().lead);
        assert!(!rows[1].peer.as_ref().unwrap().lead);
        assert_eq!(rows[1].section, Some("Tools"));
        assert!(!rows[0].highlights.is_empty());
    }

    #[test]
    fn first_lines_reads_text_and_skips_binary() {
        let dir = std::env::temp_dir().join(format!("find-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let t = dir.join("a.txt");
        std::fs::write(&t, "one\n\ttwo\u{7}\nthree\n").unwrap();
        assert_eq!(first_lines(&t), vec!["one", "    two", "three"]);
        let b = dir.join("b.bin");
        std::fs::write(&b, [0u8, 1, 2, 3]).unwrap();
        assert!(first_lines(&b).is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn inspect_answers_fill_the_pane_and_bad_thumbnails_are_ignored() {
        let mut p = Preview::default();
        apply_inspect(
            &mut p,
            &json!({"title": "Report", "details": [{"label": "Type", "value": "PDF"}, {"label": 3}], "excerpt": "a\nb",
                    "thumbnail": {"path": "relative.png"}}),
        );
        assert_eq!(p.title.as_deref(), Some("Report"));
        assert_eq!(p.details, vec![("Type".to_string(), "PDF".to_string())]);
        assert_eq!(p.excerpt, vec!["a", "b"]);
        assert!(p.thumb.is_none());
    }

    #[test]
    fn not_found_is_read_from_older_and_newer_links() {
        assert!(is_not_found(&LinkError::internal("not_found: no such item")));
        assert!(is_not_found(&LinkError::internal("Item not found")));
        assert!(!is_not_found(&LinkError::unavailable("busy")));
        let mut boxed = LinkError::internal("Arcade Box has no such tool");
        boxed.reason = Some("not_found".into());
        assert!(is_not_found(&boxed), "Box names the reason, not the message");
    }
}
