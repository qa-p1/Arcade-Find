//! Optional content search through ripgrep (`rg`), when the user installed
//! it. Never bundled and never downloaded: Find looks in `PATH`, the usual
//! install folders and Arcade's shared `engines/bin`, checks that the program
//! really is ripgrep, and otherwise reports content search as unavailable.
//!
//! `rg` runs as an executable plus argument array (no shell), lists matching
//! files only (`--files-with-matches`), is bounded in results and time, and
//! is killed on cancel.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ripgrep {
    pub path: PathBuf,
    pub version: String,
}

fn exe_name() -> &'static str {
    if cfg!(windows) {
        "rg.exe"
    } else {
        "rg"
    }
}

fn candidates(extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    #[cfg(unix)]
    {
        let home = crate::paths::home_dir();
        dirs.extend([
            home.join(".cargo/bin"),
            home.join(".local/bin"),
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/opt/local/bin"),
        ]);
    }
    #[cfg(windows)]
    {
        let home = crate::paths::home_dir();
        dirs.push(home.join(".cargo\\bin"));
        dirs.push(home.join("scoop\\shims"));
        if let Some(l) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(l).join("Microsoft\\WinGet\\Links"));
        }
    }
    dirs.extend(extra.iter().cloned());
    dirs.into_iter().map(|d| d.join(exe_name())).collect()
}

/// Finds ripgrep and checks its identity (`rg --version` says "ripgrep N.N").
/// Blocking (runs a process): call it off the UI thread and cache the result.
pub fn detect(extra_dirs: &[PathBuf]) -> Option<Ripgrep> {
    for c in candidates(extra_dirs) {
        if !c.is_file() {
            continue;
        }
        if let Some(v) = identify(&c) {
            return Some(Ripgrep { path: c, version: v });
        }
    }
    None
}

fn identify(path: &Path) -> Option<String> {
    let mut child = arcade_link::process::command(path).arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    let first = out.lines().next()?.trim();
    let v = first.strip_prefix("ripgrep ")?;
    let version = v.split_whitespace().next()?.to_string();
    let major: u32 = version.split('.').next()?.parse().ok()?;
    // --files-with-matches and --glob have existed since 0.x; require a modern build.
    (major >= 11).then_some(version)
}

#[derive(Debug, Clone)]
pub struct ContentRequest {
    pub pattern: String,
    pub dirs: Vec<PathBuf>,
    pub exts: Vec<String>,
    pub exclude_names: Vec<String>,
    /// Folders left out, as they are from the name index. A searched folder
    /// inside one of them is searched (the user named it).
    pub exclude_paths: Vec<PathBuf>,
    pub hidden: bool,
    pub limit: usize,
    pub timeout: Duration,
}

impl ContentRequest {
    /// The content search a query asks for: its own `hidden:` overrides the
    /// window's hidden-files toggle, `in:` replaces the indexed roots, and
    /// the folders excluded in Settings stay excluded.
    pub fn for_query(q: &crate::Query, settings: &crate::Settings, show_hidden: bool, limit: usize, timeout: Duration) -> ContentRequest {
        let dirs = if q.within.is_empty() { settings.root_paths() } else { q.within.clone() };
        let exclude_paths = settings
            .exclude_paths
            .iter()
            .map(|p| crate::settings::normalize(&crate::paths::expand_tilde(p)))
            .filter(|p| p.is_absolute() && !dirs.iter().any(|d| d.starts_with(p)))
            .collect();
        ContentRequest {
            pattern: q.content.clone().unwrap_or_default(),
            dirs,
            exts: q.exts.clone(),
            exclude_names: settings.exclude_names.clone(),
            exclude_paths,
            hidden: q.hidden.unwrap_or(show_hidden),
            limit,
            timeout,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentEnd {
    Done,
    Limit,
    Timeout,
    Cancelled,
    Failed(String),
}

/// The arguments for `rg` (no shell; the pattern is passed after `--`).
/// Paths end with NUL, so a name with a newline in it stays whole (FD-3).
pub fn args(req: &ContentRequest) -> Vec<String> {
    let mut a: Vec<String> =
        ["--files-with-matches", "--null", "--no-messages", "--smart-case", "--fixed-strings", "--max-filesize", "64M", "--no-config", "--no-ignore-vcs"]
            .iter()
            .map(|s| s.to_string())
            .collect();
    if req.hidden {
        a.push("--hidden".into());
    }
    // The last matching glob wins, so the exclusions come after the kinds of file.
    for e in &req.exts {
        a.push("--glob".into());
        a.push(format!("*.{e}"));
    }
    // A file a glob asks for is searched even when it's hidden, unless a later glob says otherwise.
    if !req.exts.is_empty() && !req.hidden {
        a.push("--glob".into());
        a.push("!.*".into());
    }
    for n in &req.exclude_names {
        a.push("--glob".into());
        a.push(format!("!{n}"));
    }
    a.push("--".into());
    a.push(req.pattern.clone());
    for d in &req.dirs {
        a.push(d.display().to_string());
    }
    a
}

/// Runs a content search, calling `on_file` for each matching file as it
/// arrives. Blocking; returns how it ended.
pub fn run(rg: &Ripgrep, req: &ContentRequest, cancel: &AtomicBool, mut on_file: impl FnMut(PathBuf)) -> ContentEnd {
    if req.pattern.is_empty() || req.dirs.is_empty() {
        return ContentEnd::Done;
    }
    let mut child = match arcade_link::process::command(&rg.path).args(args(req)).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() {
        Ok(c) => c,
        Err(e) => return ContentEnd::Failed(e.to_string()),
    };
    let Some(stdout) = child.stdout.take() else { return ContentEnd::Failed("no output".into()) };
    let (tx, rx) = mpsc::channel::<Option<PathBuf>>();
    std::thread::spawn(move || {
        let mut r = BufReader::new(stdout);
        let mut line = Vec::new();
        loop {
            line.clear();
            match r.read_until(0, &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if line.last() == Some(&0) {
                        line.pop();
                    }
                    if line.is_empty() || line.len() > 8192 {
                        continue;
                    }
                    // SAFETY: rg prints paths as the OS gave them.
                    let p = PathBuf::from(unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(&line) });
                    if tx.send(Some(p)).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = tx.send(None);
    });
    let deadline = Instant::now() + req.timeout;
    let mut count = 0;
    let end = loop {
        if cancel.load(Ordering::Relaxed) {
            break ContentEnd::Cancelled;
        }
        let now = Instant::now();
        if now >= deadline {
            break ContentEnd::Timeout;
        }
        // Wakes at most every 50 ms while a search runs (to see cancel), never when idle.
        match rx.recv_timeout((deadline - now).min(Duration::from_millis(50))) {
            Ok(Some(p)) => {
                if req.exclude_paths.iter().any(|x| p.starts_with(x)) {
                    continue;
                }
                on_file(p);
                count += 1;
                if count >= req.limit {
                    break ContentEnd::Limit;
                }
            }
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => break ContentEnd::Done,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_safe_arguments() {
        let req = ContentRequest {
            pattern: "--danger; rm -rf".into(),
            dirs: vec![PathBuf::from("/a b")],
            exts: vec!["rs".into()],
            exclude_names: vec![".git".into()],
            exclude_paths: vec![],
            hidden: false,
            limit: 10,
            timeout: Duration::from_secs(1),
        };
        let a = args(&req);
        let dash = a.iter().position(|x| x == "--").unwrap();
        assert_eq!(a[dash + 1], "--danger; rm -rf");
        assert_eq!(a[dash + 2], "/a b");
        assert!(a.contains(&"!.git".to_string()));
        assert!(a.contains(&"*.rs".to_string()));
        assert!(!a.contains(&"--hidden".to_string()));
        assert!(a[..dash].contains(&"--null".to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn a_program_named_rg_that_is_not_ripgrep_is_not_used() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_dir("content-fake-rg");
        let fake = dir.join("rg");
        std::fs::write(&fake, "#!/bin/sh\necho 'not ripgrep 14.1.0'\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(identify(&fake), None);
        std::fs::write(&fake, "#!/bin/sh\necho 'ripgrep 14.1.0'\n").unwrap();
        assert_eq!(identify(&fake).as_deref(), Some("14.1.0"));
        std::fs::write(&fake, "#!/bin/sh\necho 'ripgrep 0.10.0'\n").unwrap();
        assert_eq!(identify(&fake), None, "ripgrep older than 11 is refused");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn runs_when_installed() {
        let Some(rg) = detect(&[]) else { return };
        let dir = crate::test_dir("content");
        std::fs::write(dir.join("a.txt"), "hello needle world").unwrap();
        std::fs::write(dir.join("b.txt"), "nothing here").unwrap();
        let req = ContentRequest {
            pattern: "needle".into(),
            dirs: vec![dir.clone()],
            exts: vec![],
            exclude_names: vec![],
            exclude_paths: vec![],
            hidden: false,
            limit: 10,
            timeout: Duration::from_secs(10),
        };
        let mut found = Vec::new();
        let end = run(&rg, &req, &AtomicBool::new(false), |p| found.push(p));
        assert_eq!(end, ContentEnd::Done);
        assert_eq!(found, vec![dir.join("a.txt")]);
        let cancelled = run(&rg, &req, &AtomicBool::new(true), |_| {});
        assert_eq!(cancelled, ContentEnd::Cancelled);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn honors_hidden_overrides_and_excluded_folders() {
        let Some(rg) = detect(&[]) else { return };
        let dir = crate::test_dir("content-scope");
        std::fs::create_dir_all(dir.join("skip")).unwrap();
        std::fs::write(dir.join(".secret.txt"), "needle").unwrap();
        std::fs::write(dir.join("shown.txt"), "needle").unwrap();
        std::fs::write(dir.join("never.txt"), "needle").unwrap();
        std::fs::write(dir.join("skip/inside.txt"), "needle").unwrap();
        let settings = crate::Settings {
            roots: vec![dir.display().to_string()],
            exclude_names: vec!["never.txt".into()],
            exclude_paths: vec![dir.join("skip").display().to_string()],
            ..Default::default()
        };
        let found = |query: &str, toggle: bool| {
            let q = crate::Query::parse_at(query, 0, 0);
            let req = ContentRequest::for_query(&q, &settings, toggle, 10, Duration::from_secs(10));
            let mut found = Vec::new();
            run(&rg, &req, &AtomicBool::new(false), |p| found.push(p.file_name().unwrap().to_string_lossy().into_owned()));
            found.sort();
            found
        };
        assert_eq!(found("/needle hidden:yes", false), [".secret.txt", "shown.txt"]);
        assert_eq!(found("/needle hidden:no", true), ["shown.txt"]);
        assert_eq!(found("/needle", false), ["shown.txt"]);
        assert_eq!(found("/needle ext:txt", false), ["shown.txt"], "asking for a kind of file doesn't bring an excluded name back");
        assert_eq!(found("/needle ext:txt hidden:yes", false), [".secret.txt", "shown.txt"]);
        // A folder that is itself hidden is searched when it's named.
        std::fs::create_dir_all(dir.join(".config")).unwrap();
        std::fs::write(dir.join(".config/app.txt"), "needle").unwrap();
        assert_eq!(found(&format!("/needle ext:txt in:{}", dir.join(".config").display()), false), ["app.txt"]);
        // Naming the excluded folder searches it.
        assert_eq!(found(&format!("/needle in:{}", dir.join("skip").display()), false), ["inside.txt"]);
        std::fs::remove_dir_all(dir).ok();
    }

    /// FD-3: with one path per line, a name with a newline in it arrived as
    /// two bogus paths.
    #[cfg(unix)]
    #[test]
    fn finds_files_whose_name_has_a_newline() {
        let Some(rg) = detect(&[]) else { return };
        let dir = crate::test_dir("content-newline");
        let odd = dir.join("line\nbreak.txt");
        std::fs::write(&odd, "NEWLINE_NEEDLE").unwrap();
        std::fs::write(dir.join("plain.txt"), "NEWLINE_NEEDLE").unwrap();
        let req = ContentRequest {
            pattern: "NEWLINE_NEEDLE".into(),
            dirs: vec![dir.clone()],
            exts: vec![],
            exclude_names: vec![],
            exclude_paths: vec![],
            hidden: false,
            limit: 10,
            timeout: Duration::from_secs(10),
        };
        let mut found = Vec::new();
        run(&rg, &req, &AtomicBool::new(false), |p| found.push(p));
        found.sort();
        std::fs::remove_dir_all(&dir).ok();
        assert!(found.contains(&odd), "FD-3: the file with a newline in its name was not reported: {found:?}");
        assert_eq!(found.len(), 2, "{found:?}");
    }

    #[test]
    fn cancel_still_works() {
        let Some(rg) = detect(&[]) else { return };
        let dir = crate::test_dir("content-cancel");
        let req = ContentRequest {
            pattern: "x".into(),
            dirs: vec![dir.clone()],
            exts: vec![],
            exclude_names: vec![],
            exclude_paths: vec![],
            hidden: false,
            limit: 10,
            timeout: Duration::from_secs(10),
        };
        let cancelled = run(&rg, &req, &AtomicBool::new(true), |_| {});
        assert_eq!(cancelled, ContentEnd::Cancelled);
        std::fs::remove_dir_all(dir).ok();
    }
}
