//! Root search: other Arcade apps' rows in Find's search (Arcade Link search
//! providers, protocol 1), plus the aliases and per-item frecency that rank
//! them. Find only lists and routes: each app answers and runs its own rows.
//!
//! - A **live** provider (manifest `search.mode == "live"`) answers
//!   `search.query` while it runs; Find asks every running one in parallel and
//!   stops waiting after [`LIVE_BUDGET`]. A provider that isn't running is
//!   never started for a query.
//! - A **snapshot** provider writes `<registry>/../search/<app>.json`; Find
//!   matches it itself.
//!
//! Everything a provider sends is data: items are validated and clamped here,
//! never logged or stored. Only Find's own picks are remembered, as
//! `<app>/<id>` keys in a local frecency file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How long Find waits for live providers before it shows what it has.
pub const LIVE_BUDGET: Duration = Duration::from_millis(120);
/// Rows Find asks each live provider for.
pub const LIVE_LIMIT: usize = 8;
/// Rows each app's section shows at most.
pub const SECTION_MAX: usize = 5;
/// Snapshot limits (Link 1.4 search provider).
pub const SNAPSHOT_MAX_BYTES: u64 = 512 * 1024;
pub const SNAPSHOT_MAX_ITEMS: usize = 2000;

/// An action on a provider's item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemAction {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<String>,
}

/// One row a provider offers (Link 1.4 `SearchItem`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchItem {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(default)]
    pub actions: Vec<ItemAction>,
}

fn clean(s: &str, max: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max).collect::<String>().trim().to_string()
}

fn text(v: &Value, key: &str, max: usize) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(|s| clean(s, max)).filter(|s| !s.is_empty())
}

fn strings(v: &Value, key: &str, n: usize) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(|k| clean(k, 64)).filter(|k| !k.is_empty()).take(n).collect())
        .unwrap_or_default()
}

/// An absolute path on any platform (`/x`, `C:\x`, `\\server\x`).
fn absolute(p: &str) -> bool {
    let b = p.as_bytes();
    p.starts_with('/') || p.starts_with("\\\\") || (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
}

impl SearchItem {
    /// Reads one item the way Link 1.4 does (`spec/vectors/search.json`):
    /// `None` when it can't be shown or run (no id, title, kind or usable
    /// action); malformed optional fields read as absent; text is trimmed,
    /// clamped and stripped of control characters.
    pub fn parse(v: &Value) -> Option<SearchItem> {
        let id = v.get("id")?.as_str()?.trim().to_string();
        if id.is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
            return None;
        }
        let title = text(v, "title", 200)?;
        let kind = text(v, "kind", 32)?;
        let icon = v.get("icon").and_then(Value::as_str).filter(|p| {
            let ext = p.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
            p.len() <= 4096 && absolute(p) && !p.chars().any(char::is_control) && (ext == "png" || ext == "svg")
        });
        let score = v.get("score").and_then(Value::as_u64).filter(|s| *s <= 100).map(|s| s as f64);
        let actions: Vec<ItemAction> = v
            .get("actions")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|a| {
                        let id = a.get("id")?.as_str()?.trim().to_string();
                        if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
                            return None;
                        }
                        let title = text(a, "title", 80)?;
                        let effects = strings(a, "effects", 8);
                        Some(ItemAction { id, title, default: a.get("default").and_then(Value::as_bool).unwrap_or(false), effects })
                    })
                    .take(8)
                    .collect()
            })
            .unwrap_or_default();
        if actions.is_empty() {
            return None;
        }
        Some(SearchItem {
            id,
            title,
            subtitle: text(v, "subtitle", 200),
            kind,
            icon: icon.map(str::to_string),
            keywords: strings(v, "keywords", 16),
            aliases: strings(v, "aliases", 8),
            merge_key: text(v, "mergeKey", 512),
            score,
            actions,
        })
    }

    /// The action Enter runs: the `default` one, else the first.
    pub fn default_action(&self) -> Option<&ItemAction> {
        self.actions.iter().find(|a| a.default).or_else(|| self.actions.first())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Live,
    Snapshot,
}

/// An app that declares a search provider in its manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct Provider {
    pub app: String,
    pub app_name: String,
    /// The section title ("Apps", "Tools").
    pub title: String,
    pub mode: Mode,
}

/// The `search` field of a raw manifest, when it declares a provider.
pub fn provider_of(manifest: &Value, app_name: &str) -> Option<Provider> {
    let app = manifest.get("id")?.as_str()?.to_string();
    let search = manifest.get("search")?;
    let mode = match search.get("mode")?.as_str()? {
        "live" => Mode::Live,
        "snapshot" => Mode::Snapshot,
        _ => return None,
    };
    let title = search.get("title").and_then(Value::as_str).map(|t| clean(t, 40)).filter(|t| !t.is_empty()).unwrap_or_else(|| clean(app_name, 40));
    Some(Provider { app, app_name: app_name.to_string(), title, mode })
}

/// Reads the providers from the registry folder's manifests, for the apps in
/// `installed` (id, name) only (their executables exist and Link is on).
pub fn providers(registry: &Path, installed: &[(String, String)]) -> Vec<Provider> {
    let mut out = Vec::new();
    for (id, name) in installed {
        let path = registry.join(format!("{id}.json"));
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.len() > 1024 * 1024 {
            continue;
        }
        let Some(v) = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { continue };
        if v.get("id").and_then(Value::as_str) != Some(id.as_str()) {
            continue;
        }
        if let Some(p) = provider_of(&v, name) {
            out.push(p);
        }
    }
    out
}

/// Where a snapshot provider keeps its items.
pub fn snapshot_path(registry: &Path, app: &str) -> PathBuf {
    registry.parent().unwrap_or(registry).join("search").join(format!("{app}.json"))
}

/// A snapshot file's items, validated. `None` when it is missing, too big,
/// for another app, before schema 1 or without an items array.
pub fn read_snapshot(path: &Path, app: &str) -> Option<Vec<SearchItem>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > SNAPSHOT_MAX_BYTES {
        return None;
    }
    let v: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    // Schema 1 and later (fields a later schema adds are ignored).
    if v.get("schema").and_then(Value::as_u64).unwrap_or(0) < 1 || v.get("app").and_then(Value::as_str) != Some(app) {
        return None;
    }
    let items = v.get("items")?.as_array()?;
    Some(items.iter().take(SNAPSHOT_MAX_ITEMS).filter_map(SearchItem::parse).collect())
}

/// A live provider's `search.query` answer, validated.
pub fn parse_live(answer: &Value) -> Vec<SearchItem> {
    answer.get("items").and_then(Value::as_array).map(|a| a.iter().take(20).filter_map(SearchItem::parse).collect()).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Ranking (Link 1.4 "Learn the user"): exact alias, then title (exact,
// prefix, word prefix), then keywords; frecency, then the provider's score,
// order items within a tier.

/// How well an item matches; lower is better (Link 1.4 `rank.json` tiers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// The query is one of the item's aliases (the provider's or the user's).
    Alias,
    /// The title is the query.
    TitleExact,
    /// The title starts with the query.
    TitlePrefix,
    /// A later word of the title starts with the query.
    WordPrefix,
    /// A keyword or an alias starts with the query.
    Keyword,
    /// The title contains the query.
    Contains,
    /// A live provider's own match that none of the above explains.
    Provider,
}

/// Trimmed, lower case, runs of white space as one space.
pub fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty())
}

/// `query` starts at a word boundary of `text` other than its start.
fn word_prefix(text: &str, query: &str) -> bool {
    text.char_indices()
        .any(|(i, c)| i > 0 && c.is_alphanumeric() && !text[..i].chars().next_back().is_some_and(char::is_alphanumeric) && text[i..].starts_with(query))
}

/// The tier of `item` for `query` (already [`norm`]alized), with
/// `user_alias` true when the user gave this item the query as an alias.
pub fn tier(item: &SearchItem, query: &str, user_alias: bool) -> Option<Tier> {
    if query.is_empty() {
        return None;
    }
    if user_alias || item.aliases.iter().any(|a| norm(a) == query) {
        return Some(Tier::Alias);
    }
    let title = norm(&item.title);
    if title == query {
        return Some(Tier::TitleExact);
    }
    if title.starts_with(query) {
        return Some(Tier::TitlePrefix);
    }
    if word_prefix(&title, query) {
        return Some(Tier::WordPrefix);
    }
    if item.keywords.iter().chain(&item.aliases).any(|k| norm(k).starts_with(query)) {
        return Some(Tier::Keyword);
    }
    if title.contains(query) {
        return Some(Tier::Contains);
    }
    None
}

/// Byte ranges of `title` to highlight for `query`: the matched prefix of
/// each word (titles whose lower case changes byte lengths get none).
pub fn highlights(title: &str, query: &str) -> Vec<(usize, usize)> {
    let lower = title.to_lowercase();
    if lower.len() != title.len() {
        return Vec::new();
    }
    let mut out: Vec<(usize, usize)> = Vec::new();
    for q in words(query) {
        let mut start = None;
        for (i, c) in lower.char_indices() {
            let boundary = i == 0 || !lower[..i].chars().next_back().is_some_and(char::is_alphanumeric);
            if c.is_alphanumeric() && boundary && lower[i..].starts_with(q) {
                start = Some(i);
                break;
            }
        }
        if let Some(s) = start {
            out.push((s, s + q.len()));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// One provider row, ranked.
#[derive(Debug, Clone, PartialEq)]
pub struct Ranked {
    pub provider: Provider,
    pub item: SearchItem,
    pub tier: Tier,
    /// Find's own frecency for `<app>/<id>` ([`PeerFrecency`]).
    pub frecency: f64,
    /// Other apps' copies of the same thing (same `mergeKey`): their actions
    /// go to the action panel.
    pub others: Vec<(Provider, SearchItem)>,
}

impl Ranked {
    /// The local frecency and alias key.
    pub fn key(&self) -> String {
        item_key(&self.provider.app, &self.item.id)
    }
}

/// `<app>/<id>`, the key Find keeps frecency and aliases under for a peer row.
pub fn item_key(app: &str, id: &str) -> String {
    format!("{app}/{id}")
}

fn better(a: &Ranked, b: &Ranked) -> std::cmp::Ordering {
    a.tier
        .cmp(&b.tier)
        .then(b.frecency.total_cmp(&a.frecency))
        .then(b.item.score.unwrap_or(0.0).total_cmp(&a.item.score.unwrap_or(0.0)))
        .then_with(|| norm(&a.item.title).cmp(&norm(&b.item.title)))
}

/// Ranks, merges and groups the rows: one entry per provider section (in the
/// order of each section's best row), each with at most [`SECTION_MAX`] rows.
///
/// `live` marks the items a live provider returned for this query (kept even
/// when Find's own matcher wouldn't match them); snapshot items must match.
/// Items with the same `mergeKey` become one row owned by the higher score.
pub fn rank(
    query: &str,
    found: Vec<(Provider, SearchItem, bool)>,
    user_alias: &dyn Fn(&str) -> bool,
    frecency: &dyn Fn(&str) -> f64,
) -> Vec<(Provider, Vec<Ranked>)> {
    let q = norm(query);
    let mut all: Vec<Ranked> = Vec::new();
    for (provider, item, live) in found {
        let key = item_key(&provider.app, &item.id);
        let t = match tier(&item, &q, user_alias(&key)) {
            Some(t) => t,
            None if live => Tier::Provider,
            None => continue,
        };
        all.push(Ranked { frecency: frecency(&key), provider, item, tier: t, others: Vec::new() });
    }
    // Merge by mergeKey: the higher score owns the row.
    let mut merged: Vec<Ranked> = Vec::new();
    for r in all {
        let Some(mk) = r.item.merge_key.clone() else {
            merged.push(r);
            continue;
        };
        match merged.iter_mut().find(|m| m.item.merge_key.as_deref() == Some(mk.as_str()) && m.provider.app != r.provider.app) {
            Some(m) => {
                // A tie keeps the earlier row; a missing score counts 0.
                let r_wins = r.item.score.unwrap_or(0.0) > m.item.score.unwrap_or(0.0);
                if r_wins {
                    let mut owner = r;
                    let old = std::mem::replace(m, owner.clone());
                    owner.others.push((old.provider, old.item));
                    owner.others.extend(old.others);
                    owner.tier = owner.tier.min(old.tier);
                    owner.frecency = owner.frecency.max(old.frecency);
                    *m = owner;
                } else {
                    m.tier = m.tier.min(r.tier);
                    m.frecency = m.frecency.max(r.frecency);
                    m.others.push((r.provider, r.item));
                }
            }
            None => merged.push(r),
        }
    }
    merged.sort_by(better);
    let mut sections: Vec<(Provider, Vec<Ranked>)> = Vec::new();
    for r in merged {
        match sections.iter_mut().find(|(p, _)| p.app == r.provider.app) {
            Some((_, rows)) => {
                if rows.len() < SECTION_MAX {
                    rows.push(r);
                }
            }
            None => sections.push((r.provider.clone(), vec![r])),
        }
    }
    sections
}

// ---------------------------------------------------------------------------
// Frecency for other apps' rows (Link 1.4 "Learn the user"): each pick adds
// 1, decayed with a 14-day half-life, capped at 100; at most 512 rows kept.
// Local, per profile, never synced; cleared with Find's history.

pub const HALF_LIFE_SECS: f64 = 14.0 * 86_400.0;
pub const FRECENCY_MAX: f64 = 100.0;
pub const FRECENCY_ENTRIES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Use {
    /// The score at `at` (seconds since the epoch).
    score: f64,
    at: i64,
}

fn decayed(u: &Use, now: i64) -> f64 {
    // A clock that went back counts as no age.
    let age = (now - u.at).max(0) as f64;
    u.score * 0.5f64.powf(age / HALF_LIFE_SECS)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PeerFrecency {
    #[serde(default)]
    schema: u32,
    #[serde(default)]
    items: HashMap<String, Use>,
}

impl PeerFrecency {
    pub fn load(path: &Path) -> PeerFrecency {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let f = PeerFrecency { schema: 1, items: self.items.clone() };
        find_core::paths::write_atomic(path, &serde_json::to_vec(&f).map_err(std::io::Error::other)?)
    }

    /// The user picked `key` (`<app>/<id>`) at `now`.
    pub fn record(&mut self, key: &str, now: i64) {
        let score = self.items.get(key).map_or(0.0, |u| decayed(u, now));
        self.items.insert(key.to_string(), Use { score: (score + 1.0).min(FRECENCY_MAX), at: now.max(self.items.get(key).map_or(now, |u| u.at)) });
        if self.items.len() > FRECENCY_ENTRIES {
            if let Some(k) = self.items.iter().min_by(|a, b| decayed(a.1, now).total_cmp(&decayed(b.1, now))).map(|(k, _)| k.clone()) {
                self.items.remove(&k);
            }
        }
    }

    pub fn score(&self, key: &str, now: i64) -> f64 {
        self.items.get(key).map_or(0.0, |u| decayed(u, now))
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Aliases (local, matched first)

/// What an alias points at.
pub fn file_key(path: &Path) -> String {
    format!("file:{}", path.to_string_lossy())
}

pub fn peer_key(app: &str, id: &str) -> String {
    format!("peer:{}", item_key(app, id))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Aliases {
    #[serde(default)]
    schema: u32,
    /// alias (lower case) -> target key (`file:<path>` or `peer:<app>/<id>`).
    #[serde(default)]
    items: HashMap<String, String>,
}

/// Aliases are short words: at most 32 characters, no spaces at either end.
pub const ALIAS_MAX: usize = 32;
const ALIASES_MAX: usize = 500;

impl Aliases {
    pub fn load(path: &Path) -> Aliases {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let f = Aliases { schema: 1, items: self.items.clone() };
        find_core::paths::write_atomic(path, &serde_json::to_vec_pretty(&f).map_err(std::io::Error::other)?)
    }

    /// The alias as stored, or why it can't be one.
    pub fn normalize(alias: &str) -> Result<String, &'static str> {
        let a = norm(alias);
        if a.is_empty() {
            return Err("Type an alias first.");
        }
        if a.chars().count() > ALIAS_MAX || a.chars().any(char::is_control) {
            return Err("Use a short word or two as the alias.");
        }
        Ok(a)
    }

    /// Points `alias` at `key` (replacing what it pointed at before).
    pub fn set(&mut self, alias: &str, key: &str) -> Result<String, &'static str> {
        let a = Aliases::normalize(alias)?;
        if !self.items.contains_key(&a) && self.items.len() >= ALIASES_MAX {
            return Err("You have too many aliases. Clear some in Settings first.");
        }
        self.items.insert(a.clone(), key.to_string());
        Ok(a)
    }

    /// The target of `query` when it is exactly an alias.
    pub fn target(&self, query: &str) -> Option<&str> {
        self.items.get(&norm(query)).map(String::as_str)
    }

    /// Whether `query` is an alias of `key`.
    pub fn is(&self, query: &str, key: &str) -> bool {
        self.target(query) == Some(key)
    }

    /// The aliases pointing at `key`.
    pub fn of(&self, key: &str) -> Vec<String> {
        let mut v: Vec<String> = self.items.iter().filter(|(_, k)| *k == key).map(|(a, _)| a.clone()).collect();
        v.sort();
        v
    }

    pub fn rename_file(&mut self, from: &Path, to: &Path) {
        let (f, t) = (file_key(from), file_key(to));
        for k in self.items.values_mut() {
            if *k == f {
                k.clone_from(&t);
            }
        }
    }

    pub fn forget(&mut self, key: &str) {
        self.items.retain(|_, k| k != key);
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(id: &str, title: &str) -> SearchItem {
        SearchItem {
            id: id.into(),
            title: title.into(),
            subtitle: None,
            kind: "app".into(),
            icon: None,
            keywords: vec![],
            aliases: vec![],
            merge_key: None,
            score: None,
            actions: vec![ItemAction { id: "open".into(), title: "Open".into(), default: true, effects: vec![] }],
        }
    }

    fn prov(app: &str, title: &str, mode: Mode) -> Provider {
        Provider { app: app.into(), app_name: app.into(), title: title.into(), mode }
    }

    #[test]
    fn items_are_validated_and_clamped() {
        let v = json!({"id": "x", "title": "  Fire\u{7}fox  ", "kind": "app", "icon": "relative.png", "score": 400,
                       "keywords": ["", "browser"], "actions": [{"id": "open", "title": "Open"}]});
        let s = SearchItem::parse(&v).unwrap();
        assert_eq!(s.title, "Firefox");
        assert_eq!(s.icon, None);
        assert_eq!(s.score, None);
        assert_eq!(s.keywords, vec!["browser".to_string()]);
        assert!(SearchItem::parse(&json!({"id": "a", "title": "A", "kind": "app", "actions": []})).is_none(), "an item that can't run isn't shown");
    }

    /// Link 1.4's shared vectors (copied from Arcade-Link `spec/vectors/`).
    const SEARCH: &str = include_str!("../tests/vectors/search.json");
    const RANK: &str = include_str!("../tests/vectors/rank.json");

    #[test]
    fn link_search_item_vectors() {
        let v: Value = serde_json::from_str(SEARCH).unwrap();
        for case in v["items"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let got = SearchItem::parse(&case["item"]);
            match case["expect"].is_null() {
                true => assert!(got.is_none(), "{name}: should be dropped"),
                false => {
                    let got = got.unwrap_or_else(|| panic!("{name}: dropped"));
                    let want: SearchItem = serde_json::from_value(case["expect"].clone()).unwrap();
                    assert_eq!(got, want, "{name}");
                    assert_eq!(got.default_action().map(|a| a.id.as_str()), case["defaultAction"].as_str(), "{name}");
                }
            }
        }
    }

    #[test]
    fn link_snapshot_vectors() {
        let v: Value = serde_json::from_str(SEARCH).unwrap();
        let dir = std::env::temp_dir().join(format!("find-snapvec-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for case in v["snapshots"].as_array().unwrap() {
            let path = dir.join(case["file"].as_str().unwrap());
            std::fs::write(&path, case["document"].to_string()).unwrap();
            let got = read_snapshot(&path, "arcade.control").map(|i| i.into_iter().map(|i| i.id).collect::<Vec<_>>());
            let want = case["expectItems"].as_array().map(|a| a.iter().map(|i| i.as_str().unwrap().to_string()).collect::<Vec<_>>());
            assert_eq!(got, want, "{}", case["name"]);
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn link_merge_vectors() {
        let v: Value = serde_json::from_str(SEARCH).unwrap();
        for case in v["merge"].as_array().unwrap() {
            let found: Vec<_> = case["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| (prov(r["app"].as_str().unwrap(), "S", Mode::Live), SearchItem::parse(&r["item"]).unwrap(), true))
                .collect();
            let rows: Vec<Ranked> = rank("", found, &|_| false, &|_| 0.0).into_iter().flat_map(|(_, r)| r).collect();
            let want = case["expect"].as_array().unwrap();
            assert_eq!(rows.len(), want.len(), "{}", case["name"]);
            for w in want {
                let r = rows
                    .iter()
                    .find(|r| r.item.id == w["id"].as_str().unwrap() && r.provider.app == w["app"].as_str().unwrap())
                    .unwrap_or_else(|| panic!("{}: {}", case["name"], w["id"]));
                assert_eq!(r.provider.app, w["app"].as_str().unwrap());
                let others: Vec<(String, String, String)> =
                    r.others.iter().flat_map(|(p, i)| i.actions.iter().map(|a| (p.app.clone(), i.id.clone(), a.id.clone()))).collect();
                let want_others: Vec<(String, String, String)> = w["others"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|o| (o["app"].as_str().unwrap().into(), o["item"].as_str().unwrap().into(), o["action"].as_str().unwrap().into()))
                    .collect();
                assert_eq!(others, want_others, "{}", case["name"]);
            }
        }
    }

    #[test]
    fn link_rank_vectors() {
        let v: Value = serde_json::from_str(RANK).unwrap();
        for case in v["normalize"].as_array().unwrap() {
            assert_eq!(norm(case["in"].as_str().unwrap()), case["out"].as_str().unwrap());
        }
        let cand = |c: &Value, id: &str| {
            let mut c = c.clone();
            let o = c.as_object_mut().unwrap();
            o.insert("id".into(), json!(id));
            o.insert("kind".into(), json!("app"));
            o.insert("actions".into(), json!([{"id": "open", "title": "Open"}]));
            SearchItem::parse(&c).unwrap()
        };
        for case in v["tiers"].as_array().unwrap() {
            let q = norm(case["query"].as_str().unwrap());
            let got = tier(&cand(&case["candidate"], "x"), &q, false);
            let want = match case["tier"].as_str() {
                None => None,
                Some("all") => {
                    assert!(q.is_empty());
                    continue;
                }
                Some("alias") => Some(Tier::Alias),
                Some("title") => Some(Tier::TitleExact),
                Some("prefix") => Some(Tier::TitlePrefix),
                Some("word") => Some(Tier::WordPrefix),
                Some("keyword") => Some(Tier::Keyword),
                Some("contains") => Some(Tier::Contains),
                Some(t) => panic!("unknown tier {t}"),
            };
            assert_eq!(got, want, "{} vs {}", case["query"], case["candidate"]);
        }
        for case in v["order"].as_array().unwrap() {
            let mut fre = HashMap::new();
            let found: Vec<_> = case["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| {
                    let id = c["id"].as_str().unwrap();
                    fre.insert(item_key("a", id), c["frecency"].as_f64().unwrap_or(0.0));
                    (prov("a", "S", Mode::Snapshot), cand(c, id), false)
                })
                .collect();
            let q = case["query"].as_str().unwrap();
            let ids: Vec<String> = if norm(q).is_empty() {
                let mut all = found.into_iter().map(|(p, i, _)| (fre[&item_key(&p.app, &i.id)], i)).collect::<Vec<_>>();
                all.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.score.unwrap_or(0.0).total_cmp(&a.1.score.unwrap_or(0.0))));
                all.into_iter().map(|(_, i)| i.id).collect()
            } else {
                let mut rows: Vec<Ranked> = Vec::new();
                for (p, i, l) in found {
                    rows.extend(rank(q, vec![(p, i, l)], &|_| false, &|k| fre[k]).into_iter().flat_map(|(_, r)| r));
                }
                rows.sort_by(better);
                rows.into_iter().map(|r| r.item.id).collect()
            };
            assert_eq!(ids, case["expect"].as_array().unwrap().iter().map(|i| i.as_str().unwrap().to_string()).collect::<Vec<_>>(), "{}", case["name"]);
        }
        for case in v["frecency"]["cases"].as_array().unwrap() {
            let mut f = PeerFrecency::default();
            for u in case["uses"].as_array().unwrap() {
                f.record("a/x", u.as_i64().unwrap());
            }
            let got = f.score("a/x", case["at"].as_i64().unwrap());
            assert!((got - case["value"].as_f64().unwrap()).abs() < 1e-9, "{}: {got}", case["name"]);
        }
    }

    #[test]
    fn manifest_search_field_declares_a_provider() {
        let live = json!({"id": "arcade.control", "search": {"mode": "live", "title": "Apps", "kinds": ["app"]}});
        assert_eq!(
            provider_of(&live, "Arcade Control"),
            Some(prov("arcade.control", "Apps", Mode::Live)).map(|mut p| {
                p.app_name = "Arcade Control".into();
                p
            })
        );
        let snap = json!({"id": "arcade.box", "search": {"mode": "snapshot"}});
        assert_eq!(provider_of(&snap, "Arcade Box").unwrap().title, "Arcade Box");
        assert_eq!(provider_of(&snap, "Arcade Box").unwrap().mode, Mode::Snapshot);
        assert!(provider_of(&json!({"id": "a", "search": {"mode": "push"}}), "A").is_none());
        assert!(provider_of(&json!({"id": "a"}), "A").is_none());
    }

    #[test]
    fn snapshots_are_bounded_and_belong_to_their_app() {
        let dir = std::env::temp_dir().join(format!("find-root-{}", std::process::id()));
        let registry = dir.join("apps");
        std::fs::create_dir_all(dir.join("search")).unwrap();
        let path = snapshot_path(&registry, "arcade.box");
        assert_eq!(path, dir.join("search/arcade.box.json"));
        std::fs::write(&path, json!({"schema": 1, "app": "arcade.box", "items": [item("t", "Resize images"), {"id": "bad"}]}).to_string()).unwrap();
        assert_eq!(read_snapshot(&path, "arcade.box").unwrap().len(), 1);
        assert!(read_snapshot(&path, "arcade.control").is_none(), "another app's snapshot");
        std::fs::write(&path, vec![b' '; SNAPSHOT_MAX_BYTES as usize + 1]).unwrap();
        assert!(read_snapshot(&path, "arcade.box").is_none());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn ranking_follows_alias_title_keywords_then_frecency() {
        let q = "fire";
        let mut kw = item("k", "Web browser");
        kw.keywords = vec!["firefox".into()];
        let mut word = item("w", "Camp fire sounds");
        word.score = Some(90.0);
        let found = vec![
            (prov("a", "Apps", Mode::Snapshot), kw, false),
            (prov("a", "Apps", Mode::Snapshot), word, false),
            (prov("a", "Apps", Mode::Snapshot), item("p", "Firefox"), false),
            (prov("a", "Apps", Mode::Snapshot), item("e", "Fire"), false),
            (prov("a", "Apps", Mode::Snapshot), item("z", "Unrelated"), false),
            (prov("b", "Tools", Mode::Snapshot), item("x", "Export"), false),
        ];
        let sections = rank(q, found.clone(), &|_| false, &|_| 0.0);
        assert_eq!(sections.len(), 1, "snapshot rows must match");
        let ids: Vec<&str> = sections[0].1.iter().map(|r| r.item.id.as_str()).collect();
        assert_eq!(ids, ["e", "p", "w", "k"]);
        // The user's alias wins over an exact title.
        let s = rank("ex", found.clone(), &|k| k == "b/x", &|_| 0.0);
        assert_eq!(s[0].1[0].tier, Tier::Alias);
        // Frecency orders within a tier.
        let found = vec![(prov("a", "Apps", Mode::Snapshot), item("1", "Fire one"), false), (prov("a", "Apps", Mode::Snapshot), item("2", "Fire two"), false)];
        let s = rank("fire", found, &|_| false, &|k| if k == "a/2" { 100.0 } else { 0.0 });
        assert_eq!(s[0].1[0].item.id, "2");
    }

    #[test]
    fn live_rows_are_kept_and_duplicates_merge() {
        let mut a = item("ff", "Firefox");
        a.merge_key = Some("app:org.mozilla.firefox".into());
        a.score = Some(40.0);
        let mut b = item("firefox.desktop", "Firefox Web Browser");
        b.merge_key = Some("app:org.mozilla.firefox".into());
        b.score = Some(80.0);
        let mut fuzzy = item("fz", "Thunderbird");
        fuzzy.score = Some(10.0);
        let found = vec![
            (prov("arcade.wheel", "Wheel", Mode::Live), a, true),
            (prov("arcade.control", "Apps", Mode::Live), b, true),
            (prov("arcade.control", "Apps", Mode::Live), fuzzy, true),
        ];
        let s = rank("firef", found, &|_| false, &|_| 0.0);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].0.app, "arcade.control");
        let rows = &s[0].1;
        assert_eq!(rows[0].item.id, "firefox.desktop", "the higher score owns the merged row");
        assert_eq!(rows[0].others.len(), 1);
        assert_eq!(rows[0].others[0].0.app, "arcade.wheel");
        assert_eq!(rows[1].tier, Tier::Provider, "a live provider's own match is kept, last");
    }

    #[test]
    fn sections_are_capped() {
        let found: Vec<_> = (0..12).map(|i| (prov("a", "Apps", Mode::Snapshot), item(&i.to_string(), &format!("Note {i}")), false)).collect();
        assert_eq!(rank("note", found, &|_| false, &|_| 0.0)[0].1.len(), SECTION_MAX);
    }

    #[test]
    fn highlights_mark_word_prefixes() {
        assert_eq!(highlights("Camp Fire", "fi"), vec![(5, 7)]);
        assert_eq!(highlights("Firefox", "fire"), vec![(0, 4)]);
        assert!(highlights("İstanbul", "is").is_empty());
    }

    #[test]
    fn aliases_point_at_one_target_and_persist() {
        let dir = std::env::temp_dir().join(format!("find-alias-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut a = Aliases::default();
        assert_eq!(a.set(" FF ", "peer:arcade.control/firefox"), Ok("ff".to_string()));
        assert!(a.is("ff", "peer:arcade.control/firefox"));
        assert!(a.set("  ", "x").is_err());
        assert!(a.set(&"x".repeat(40), "x").is_err());
        let from = Path::new("/h/a.txt");
        a.set("notes", &file_key(from)).unwrap();
        a.rename_file(from, Path::new("/h/b.txt"));
        assert_eq!(a.target("Notes"), Some(file_key(Path::new("/h/b.txt")).as_str()));
        a.save(&dir.join("aliases.json")).unwrap();
        let b = Aliases::load(&dir.join("aliases.json"));
        assert_eq!(b.of(&file_key(Path::new("/h/b.txt"))), vec!["notes".to_string()]);
        let mut c = b.clone();
        c.clear();
        assert!(c.is_empty());
        std::fs::remove_dir_all(dir).ok();
    }
}
