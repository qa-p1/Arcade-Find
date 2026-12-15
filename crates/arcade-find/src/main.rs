// A GUI app on Windows (no console window); a console launch re-attaches below.
#![cfg_attr(windows, windows_subsystem = "windows")]

//! `arcade-find`: the command line. Without arguments it opens the overlay
//! (starting the resident instance if needed); a second launch hands its
//! command to the running instance and exits.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use arcade_find::instance::{self, Command};
use arcade_find::service::{Service, UiMsg};
use arcade_find::{hotkey, installer, link, theme, VERSION};
use find_core::paths::AppPaths;
use find_core::Settings;

const HELP: &str = "Arcade Find: press a shortcut, type, and any file or folder shows up.

Usage: arcade-find [OPTION]

  (no option)          Open the search overlay
  --show [QUERY]       Open the overlay, optionally with a query
  --toggle             Open or close the overlay (bind this to a shortcut)
  --hide               Close the overlay
  --background         Start without showing anything (login)
  --settings           Open Settings
  --search QUERY       Print matching paths (--limit N, --hidden, --json)
  --status             Print the running instance's status as JSON
  --rescan             Rescan all indexed folders
  --restart            Restart the running instance
  --quit               Quit the running instance
  --version            Print the version
  --install            Install this copy for the current user (Linux/macOS; on
                       Windows use the per-user installer)
    --silent           Same installation defaults, without a dialog
    --no-launch        Install without starting the installed copy
    --keep-download    Keep the downloaded package in Downloads (by default
                       --silent removes it there; files elsewhere are kept)
    --channel C        Receipt channel (default: stable)
  --uninstall          Remove this installation via its receipt
    --silent           Uninstall without a confirmation dialog
    --remove-data      Also remove Find's settings, index, history and pins
  --repair             Repair integration (run from a moved copy to repoint it)
  --integration-status Print integration JSON without changing anything
  --arcade-manifest    Print the Arcade Link manifest
  --arcade-invoke      Serve one Arcade Link request from stdin

Exit status: 0 success, 1 failure (also with --json, which prints the error),
2 usage error, 3 from --status when Arcade Find isn't running.

Environment: ARCADE_FIND_HOME (isolated data root), ARCADE_FIND_PROFILE,
ARCADE_HOME (Arcade Link locations).";

#[derive(Debug, Default)]
struct Args {
    action: Option<String>,
    query: Option<String>,
    limit: Option<usize>,
    hidden: bool,
    json: bool,
    successor_of: Option<u32>,
    dir: Option<PathBuf>,
    silent: bool,
    no_launch: bool,
    keep_download: bool,
    remove_data: bool,
    channel: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = std::env::args().skip(1).peekable();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--silent" => a.silent = true,
            "--no-launch" => a.no_launch = true,
            "--keep-download" => a.keep_download = true,
            "--remove-data" => a.remove_data = true,
            "--channel" => a.channel = Some(it.next().filter(|c| !c.is_empty() && !c.starts_with('-')).ok_or("--channel needs a channel name")?),
            "--size" => a.limit = Some(it.next().and_then(|v| v.parse().ok()).ok_or("--size needs a number")?),
            "--limit" => a.limit = Some(it.next().and_then(|v| v.parse().ok()).filter(|n| *n > 0).ok_or("--limit needs a number of 1 or more")?),
            "--hidden" => a.hidden = true,
            "--json" => a.json = true,
            "--successor-of" => a.successor_of = Some(it.next().and_then(|v| v.parse().ok()).ok_or("--successor-of needs a process id")?),
            "--show" | "--search" => {
                a.action = Some(arg.clone());
                if it.peek().is_some_and(|n| !n.starts_with("--")) {
                    a.query = it.next();
                }
            }
            "--snapshot" | "--export-icon" => {
                a.action = Some(arg.clone());
                a.dir = it.next().map(PathBuf::from);
            }
            s if s.starts_with("--") => {
                if a.action.is_some() && arg != "--background" {
                    return Err(format!("only one action at a time ({s})"));
                }
                if a.action.is_none() || arg != "--background" {
                    a.action = Some(arg.clone());
                }
            }
            other => return Err(format!("unexpected argument \"{other}\" (see --help)")),
        }
    }
    if (a.no_launch || a.keep_download || a.channel.is_some()) && a.action.as_deref() != Some("--install") {
        return Err("--no-launch, --keep-download and --channel require --install".into());
    }
    if a.remove_data && a.action.as_deref() != Some("--uninstall") {
        return Err("--remove-data requires --uninstall".into());
    }
    if a.silent && !matches!(a.action.as_deref(), Some("--install" | "--uninstall")) {
        return Err("--silent requires --install or --uninstall".into());
    }
    Ok(a)
}

/// Settings for read-only uses (no recovery rename, no writes).
fn settings_readonly(p: &AppPaths) -> Settings {
    std::fs::read(p.settings_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Prints a line; a closed pipe (`| head`) is not an error.
fn out(s: impl std::fmt::Display) {
    use std::io::Write;
    let _ = writeln!(std::io::stdout().lock(), "{s}");
}

fn print_search(v: &serde_json::Value, json: bool) -> ExitCode {
    let ok = v["ok"] == true;
    if json {
        out(serde_json::to_string_pretty(v).unwrap_or_default());
        return if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    if !ok {
        eprintln!("arcade-find: {}", v["error"].as_str().unwrap_or("search failed"));
        return ExitCode::FAILURE;
    }
    for r in v["results"].as_array().into_iter().flatten() {
        out(r["path"].as_str().unwrap_or_default());
    }
    ExitCode::SUCCESS
}

/// `--search` without a running instance: the saved index, read-only.
fn search_offline(p: &AppPaths, query: &str, limit: usize, hidden: bool) -> serde_json::Value {
    use serde_json::json;
    let q = match arcade_find::service::cli_query(query) {
        Ok(q) => q,
        Err(e) => return json!({"ok": false, "error": e}),
    };
    let Ok((index, _)) = find_core::persist::load(&p.index_file()) else {
        return json!({"ok": false, "error": "Arcade Find hasn't indexed your files yet. Run arcade-find once to start indexing."});
    };
    let engine = find_core::Engine::offline(index, settings_readonly(p));
    let mut v = arcade_find::service::cli_search(&engine, &q, limit, hidden);
    v["offline"] = json!(true);
    v
}

/// Packaging: `--export-icon FILE` writes the app icon (`.svg`, `.ico`, or
/// `.png` at `--size N`, default 256).
fn export_icon(path: &std::path::Path, size: u32) -> ExitCode {
    use arcade_find::ui::icons;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("png").to_ascii_lowercase();
    let bytes = match ext.as_str() {
        "svg" => icons::app_icon_svg().into_bytes(),
        "ico" => icons::app_icon_ico().to_vec(),
        "icns" => include_bytes!("../../../assets/app-icon/arcade-find.icns").to_vec(),
        _ => icons::app_icon_png(size),
    };
    match std::fs::write(path, bytes) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("arcade-find: {e}");
            ExitCode::FAILURE
        }
    }
}

/// With the Windows GUI subsystem, print to the console we were started from.
fn attach_console() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        // SAFETY: plain Win32 call; failure (no parent console) is fine.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}

fn main() -> ExitCode {
    arcade_link::childenv::on_startup();
    arcade_find::os::init_app_identity();
    attach_console();
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("arcade-find: {e}");
            return ExitCode::from(2);
        }
    };
    let paths = AppPaths::discover();
    let action = args.action.clone().unwrap_or_default();
    let original_args: Vec<String> = std::env::args().skip(1).collect();
    if !matches!(
        action.as_str(),
        "--help"
            | "-h"
            | "--version"
            | "--arcade-manifest"
            | "--status"
            | "--search"
            | "--integration-status"
            | "--snapshot"
            | "--export-icon"
            | "--install-dialog"
    ) {
        if let Err(error) = paths.migrate() {
            eprintln!("arcade-find: {error}");
            return ExitCode::FAILURE;
        }
        if let Err(error) = arcade_link::logs::capture_stderr(&paths.log_dir(), arcade_find::identity::CLI_NAME) {
            eprintln!("arcade-find: Couldn't open the log. {error}");
        }
    }
    match action.as_str() {
        "--help" | "-h" => {
            out(HELP);
            return ExitCode::SUCCESS;
        }
        "--version" => {
            out(format!("arcade-find {VERSION}"));
            return ExitCode::SUCCESS;
        }
        "--arcade-manifest" => {
            out(link::document(&settings_readonly(&paths), &paths).to_json());
            return ExitCode::SUCCESS;
        }
        "--arcade-invoke" => return ExitCode::from(link::serve_oneshot(paths) as u8),
        "--settings-window" => return arcade_find::settings_ui::run(paths),
        "--install-dialog" => {
            return match arcade_find::installer_ui::serve_dialog() {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("arcade-find: install dialog: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        "--snapshot" => return arcade_find::snapshot::run(args.dir.unwrap_or_else(|| PathBuf::from("snapshots"))),
        "--export-icon" => return export_icon(&args.dir.unwrap_or_else(|| PathBuf::from("arcade-find.png")), args.limit.unwrap_or(256) as u32),
        "--install" | "--uninstall" | "--repair" | "--integration-status" => return integration_command(&paths, &args, &original_args),
        _ => {}
    }

    match installer::automatic_prompt(&paths, &original_args) {
        Ok(Some((environment, runtime, detection, state))) => {
            let options = installer::Options::defaults(&environment, &paths);
            match arcade_find::installer_ui::run_install(environment, runtime, paths.clone(), detection, state, options) {
                Ok(arcade_find::installer_ui::Outcome::Launch(path)) => {
                    if let Err(e) = arcade_link::install::reexec(&path, &original_args.iter().map(std::ffi::OsString::from).collect::<Vec<_>>()) {
                        eprintln!("arcade-find: relaunch: {e}");
                        return ExitCode::FAILURE;
                    }
                    return ExitCode::SUCCESS;
                }
                Ok(arcade_find::installer_ui::Outcome::Exit) => return ExitCode::SUCCESS,
                Ok(arcade_find::installer_ui::Outcome::Continue) => {}
                Err(e) => {
                    eprintln!("arcade-find: install dialog: {e}");
                    return ExitCode::FAILURE;
                }
            }
        }
        Ok(None) => {}
        Err(e) => eprintln!("arcade-find: install detection: {e}"),
    }

    // Commands for the running instance.
    let cmd = match action.as_str() {
        "" => Some(Command::Show { query: None, reveal: None }),
        "--show" => Some(Command::Show { query: args.query.clone(), reveal: None }),
        "--toggle" => Some(Command::Toggle),
        "--hide" => Some(Command::Hide),
        "--settings" => Some(Command::Settings),
        "--quit" => Some(Command::Quit),
        "--restart" => Some(Command::Restart),
        "--status" => Some(Command::Status),
        "--rescan" => Some(Command::Rescan),
        "--reload" => Some(Command::Reload),
        "--search" => Some(Command::Search { query: args.query.clone().unwrap_or_default(), limit: args.limit, hidden: Some(args.hidden) }),
        "--background" => None,
        other => {
            eprintln!("arcade-find: unknown option {other} (see --help)");
            return ExitCode::from(2);
        }
    };
    if args.successor_of.is_none() {
        if let Some(c) = &cmd {
            if let Ok(reply) = instance::send(&paths, c, Duration::from_secs(10)) {
                return match c {
                    Command::Search { .. } => print_search(&reply, args.json),
                    Command::Status => {
                        out(serde_json::to_string(&reply).unwrap_or_default());
                        ExitCode::SUCCESS
                    }
                    _ if reply["ok"] == true => ExitCode::SUCCESS,
                    _ => {
                        eprintln!("arcade-find: {}", reply["error"].as_str().unwrap_or("the running instance refused the command"));
                        ExitCode::FAILURE
                    }
                };
            }
        } else if instance::running(&paths) {
            return ExitCode::SUCCESS;
        }
    }

    // Nothing is running.
    let initial = match &cmd {
        Some(Command::Search { query, limit, hidden }) => {
            return print_search(&search_offline(&paths, query, limit.unwrap_or(20), hidden.unwrap_or(false)), args.json);
        }
        Some(Command::Status) => {
            out(serde_json::json!({ "ok": false, "running": false, "version": VERSION, "link": {"listening": false} }));
            return ExitCode::from(3);
        }
        Some(Command::Quit | Command::Hide | Command::Rescan | Command::Reload) => {
            eprintln!("arcade-find: Arcade Find isn't running.");
            return ExitCode::FAILURE;
        }
        Some(Command::Show { query, reveal }) => Some(UiMsg::Show { query: query.clone(), reveal: reveal.clone() }),
        Some(Command::Toggle) => Some(UiMsg::Show { query: None, reveal: None }),
        _ => None,
    };
    // The resident runs from the unpacked copy of the AppImage, so no FUSE helper stays resident (Link RT-7,
    // AUDIT/memory.md U1); this process exits at once and the copy takes the same command line.
    if let Some(code) = arcade_link::runtime::relaunch_unpacked(arcade_find::identity::ID, VERSION, false) {
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }
    let open_settings = matches!(cmd, Some(Command::Settings));
    let background = initial.is_none();
    run_resident(paths, background, initial, open_settings, args.successor_of)
}

fn integration_command(paths: &AppPaths, args: &Args, original_args: &[String]) -> ExitCode {
    let result = (|| -> Result<(), String> {
        let environment = arcade_link::install::Environment::discover().map_err(|e| e.to_string())?;
        let runtime = arcade_link::install::Runtime::discover().map_err(|e| e.to_string())?;
        match args.action.as_deref().unwrap_or_default() {
            "--integration-status" => {
                let status = arcade_link::install::integration_status(&environment, arcade_find::identity::ID, &std::env::var("SHELL").unwrap_or_default())
                    .map_err(|e| e.to_string())?;
                out(serde_json::to_string_pretty(&status).map_err(|e| e.to_string())?);
            }
            "--repair" => {
                let receipt = installer::repair(&environment, &runtime).map_err(|e| e.to_string())?;
                out(serde_json::to_string_pretty(&receipt).map_err(|e| e.to_string())?);
            }
            "--uninstall" => {
                if args.silent {
                    let removed = installer::uninstall(&environment, paths, true, args.remove_data).map_err(|e| e.to_string())?;
                    out(serde_json::json!({"uninstalled": removed}));
                } else {
                    arcade_find::installer_ui::run_uninstall(environment, paths.clone(), args.remove_data)?;
                }
            }
            "--install" => {
                let mut options = installer::Options::defaults(&environment, paths);
                if let Some(channel) = &args.channel {
                    options.channel = channel.clone();
                }
                if args.keep_download {
                    options.remove_download = false;
                }
                let launch = if args.silent {
                    let receipt = installer::install_copy(&environment, &runtime, paths, &options).map_err(|e| e.to_string())?;
                    let status = arcade_link::install::integration_status(&environment, arcade_find::identity::ID, &std::env::var("SHELL").unwrap_or_default())
                        .map_err(|e| e.to_string())?;
                    if let Some(hint) = status.path_hint {
                        eprintln!("arcade-find: {hint}");
                    }
                    out(serde_json::to_string_pretty(&receipt).map_err(|e| e.to_string())?);
                    Some(installer::launch_path(&receipt))
                } else {
                    let detection = arcade_link::install::detect(&environment, arcade_find::identity::ID, &runtime).map_err(|e| e.to_string())?;
                    if detection.state == arcade_link::install::State::DevBuild {
                        return Err("Development builds cannot be installed".into());
                    }
                    let state = installer::dialog_state(&detection, VERSION).unwrap_or(installer::DialogState::Install);
                    match arcade_find::installer_ui::run_install(environment, runtime, paths.clone(), detection, state, options)? {
                        arcade_find::installer_ui::Outcome::Launch(path) => Some(path),
                        _ => None,
                    }
                };
                if !args.no_launch {
                    if let Some(path) = launch {
                        // The installed copy replaces an older one still running.
                        installer::stop_running_copy(paths);
                        arcade_link::install::reexec(&path, &installer::launch_args(original_args)).map_err(|e| e.to_string())?;
                    }
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("arcade-find: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_resident(paths: AppPaths, background: bool, initial: Option<UiMsg>, open_settings: bool, successor_of: Option<u32>) -> ExitCode {
    // Start-up milestones in events.log: a start that never answers says where it stopped.
    let _ = arcade_find::diagnostics::event(&paths, "resident: starting");
    let lock = match successor_of {
        Some(_) => instance::acquire_waiting(&paths, Duration::from_secs(15)),
        None => instance::acquire(&paths),
    };
    let lock = match lock {
        Ok(Some(l)) => l,
        Ok(None) => {
            // Another instance won the race: hand it our command.
            let _ = arcade_find::diagnostics::event(&paths, "resident: another instance holds the lock");
            if let Some(UiMsg::Show { query, reveal }) = initial {
                let _ = instance::send(&paths, &Command::Show { query, reveal }, Duration::from_secs(5));
            }
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("arcade-find: can't start: {e}");
            return ExitCode::FAILURE;
        }
    };

    let _ = arcade_find::diagnostics::event(&paths, "resident: lock taken");
    let svc = Service::start(paths.clone(), background);
    let _ = arcade_find::diagnostics::event(&paths, "resident: service started");
    // Startup touches far more pages than the resident keeps (memory item W0).
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(5));
        arcade_link::runtime::trim();
    });
    let handler_svc = Arc::downgrade(&svc);
    if let Err(e) = instance::serve(
        &paths,
        &lock,
        Arc::new(move |c| match handler_svc.upgrade() {
            Some(s) => s.command(c),
            None => serde_json::json!({ "ok": false, "error": "shutting down" }),
        }),
    ) {
        eprintln!("arcade-find: command channel unavailable: {e}");
    } else {
        let _ = arcade_find::diagnostics::event(&paths, "resident: answering commands");
    }

    // Light/dark: read once off the UI thread, then follow changes.
    {
        let weak = Arc::downgrade(&svc);
        std::thread::spawn(move || {
            theme::refresh_system_theme();
            if let Some(s) = weak.upgrade() {
                s.send(UiMsg::Theme);
            }
            // Reduced motion, and whether the compositor animates the overlay itself.
            arcade_find::ui::motion::refresh();
            theme::watch_system_theme(move || {
                theme::refresh_system_theme();
                if let Some(s) = weak.upgrade() {
                    s.send(UiMsg::Theme);
                }
            });
        });
    }

    let state = hotkey::apply(&svc);
    if let hotkey::State::Failed(e) = &state {
        eprintln!("arcade-find: shortcut: {e}");
    }
    if open_settings {
        svc.open_settings();
    }

    let result = run_ui(&svc, initial);
    hotkey::release();
    svc.shutdown();
    drop(lock);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("arcade-find: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
fn run_ui(svc: &Arc<Service>, initial: Option<UiMsg>) -> Result<(), String> {
    if let Err(e) = arcade_find::tray::start(svc) {
        eprintln!("arcade-find: tray: {e}");
    }
    if std::env::var_os("ARCADE_FIND_BACKEND").is_none_or(|b| b == "wayland") && arcade_find::ui::wayland::available() {
        return arcade_find::ui::wayland::run(svc.clone(), initial);
    }
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return headless(svc);
    }
    arcade_find::ui::desktop::run(svc.clone(), initial, None)
}

/// No display (a server, a test, or login before the session is up): keep
/// indexing and answering the command line and Arcade Link until quit.
#[cfg(target_os = "linux")]
fn headless(svc: &Arc<Service>) -> Result<(), String> {
    eprintln!("arcade-find: no display; running without the overlay");
    let (tx, rx) = std::sync::mpsc::channel::<UiMsg>();
    let tx = std::sync::Mutex::new(tx);
    svc.attach_ui(Arc::new(move |m| {
        if let Ok(t) = tx.lock() {
            let _ = t.send(m);
        }
    }));
    for m in rx {
        match m {
            UiMsg::Quit => break,
            UiMsg::Show { .. } | UiMsg::Toggle => eprintln!("arcade-find: no display to show the overlay on"),
            UiMsg::Shortcut { reply, .. } => {
                let _ = reply.send(hotkey::State::Failed("No display is available to register a native shortcut".into()));
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn run_ui(svc: &Arc<Service>, initial: Option<UiMsg>) -> Result<(), String> {
    let tray_svc = svc.clone();
    let on_start: Box<dyn FnOnce()> = Box::new(move || {
        if let Err(e) = arcade_find::tray::start(&tray_svc) {
            eprintln!("arcade-find: tray: {e}");
        }
    });
    arcade_find::ui::desktop::run(svc.clone(), initial, Some(on_start))
}
