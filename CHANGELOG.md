# Changelog

All notable changes are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and versions follow [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Arcade Control's results and actions show its own icon.

### Fixed

- **Searching inside one kind of file** (`/words ext:txt`) respects the rest of your settings: names you excluded and
  hidden files no longer appear because of the `ext:` filter.
- Settings › General has a line above Start at login, as between its other rows, when Find isn't installed.

## [1.3.0] - 2026-12-15

### Added

- **Sounds (Arcade Link 1.5).** Find plays short sounds when its window opens, as you move through the results, when
  a search stops matching anything (once, until something matches again), when a file opens, a path is copied or a
  file is shown in its folder, and when Esc closes the window. Typing and results updating stay silent. Settings ›
  General › Sounds has Sounds, Volume and Frequent sounds; each follows "Sounds for all Arcade apps" in Arcade Tools
  until you change it, and your system's volume and mute still apply. Uninstall removes Find's entries from the
  Windows Sound panel. Arcade Link is pinned to a commit until v1.5.0 is tagged.

## [1.2.0] - 2026-12-15

### Added

- **Other Arcade apps in your results.** When Arcade Link is on, apps that offer search rows (Control's apps, Box's
  tools, Clipboard's clips, Shelf's items) show under your files in their own sections, and an exact match of an
  app's row comes first. Apps that keep a list are matched at once; running apps that answer live get 120 ms and are
  otherwise left out, so typing never waits. Enter runs the row's main action in the app that owns it (starting it in
  the background when needed); Ctrl+K lists all of its actions, including those of other apps with the same thing.
  Turn it off in Settings › Connected apps › Show other apps in results.
- **Aliases.** Ctrl+K › Assign alias gives a file or another app's row a short word; typing that word puts it first.
- **Learns what you pick.** Other apps' rows you run rank higher (a 14-day half-life). It stays on this device;
  Settings › Connected apps › What Find learned › Forget clears it and your aliases.
- **Preview pane.** Space (or Right at the end of the query) opens a pane under the search with the file's facts and
  first lines, and Arcade Look's thumbnail, details and excerpt when Look is running. Enter opens Look's full
  preview; Space, Left or Esc closes the pane.
- **Troubleshooting menu.** The tray menu groups Restart Arcade Find and About Arcade Find under Troubleshooting.
- **What's new** at the top of Settings after an update, once per version; a new install skips it.
- `--status` and Link's `app.status` report `firstFrameMs` as `{last, p95, samples}` over the last 20 shows (PERF-3).
- **Find says when its shortcut is used (Link 1.4).** Pressing Find's shortcut, or a desktop or Hyprland binding that
  runs `arcade-find --toggle`, sends `shortcut.used` to apps that listen (Tools' first-run tour confirms the key with
  it). The manifest lists the event.
- **No dead ends.** When nothing matches, the list offers the next moves instead of "No matches": **Search inside
  files for “…”** (selected first, so Enter works as before), **Run a Box tool on “…”** when Arcade Box is installed
  (it opens Box with your text, through Arcade Link), and **Search the web for “…”**, which opens DuckDuckGo in your
  browser only when you pick it. The web row is never selected for you and isn't offered for queries that look like
  a path, a filter, an email address, a key or token, a long number or a password. Up and Down choose; a click
  selects and a double-click runs, as with results. Screen readers hear each one as a list option.
- **Open motion.** The search's content fades in and settles from 97 % to full size over 160 ms (Arcade's shared
  ease-out curve) when it opens. The window appears and takes your typing at once; the motion is drawn on top of
  normal frames. Closing stays instant, and moving the selection or typing is never animated. It follows the
  desktop's reduced-motion setting (Windows "Animation effects", macOS "Reduce motion", GNOME "Animations") and
  `ARCADE_REDUCED_MOTION=1`, and on Hyprland it is left to the compositor unless Hyprland's animations are off, so
  the panel never animates twice.
- `--status` reports `firstFrameMs`, the time from the last show request to its first frame on screen, and the
  fallback rows on show.

### Changed

- The overlay's open motion and its first-frame timing use Arcade Link's motion tokens, easing and PERF-3 statistics
  instead of Find's own copies (same values).
- **Picking a shortcut works like the other Arcade apps (Link 1.4).** The recorder hears any chord, including one
  another program holds, and says who has it: another Arcade app (**Take it from <App>**), Windows or macOS
  (**Use anyway** where the system still hands it out) or a program holding it right now (**Choose another**).
  Another app's "Take it from Find" clears Find's shortcut, and it stays cleared after a restart instead of coming
  back as Ctrl+Alt+F.
- Result rows are 56 px with 15 px names and 14 px folders, dates and sizes; action rows and the details pane use the
  same sizes, so overlay text is never under 14 px.
- New installs on macOS open Find with Option+Command+F (the Arcade macOS shortcut family). Existing settings keep
  their shortcut.
- Result rows show their folder at body size (13 px, was 12 px) so the second line reads at arm's length.

### Fixed

- Settings › Shortcuts updates the line under Open Arcade Find right after you record a key; it used to keep
  saying "No shortcut" next to the new key until you changed page.

## [1.1.2] - 2026-12-11

### Fixed
- **Windows: `--restart` IPC channel reliability.** Windows Named Pipe names now include the resident process ID, eliminating the `Access is denied (os error 5)` collision during `--restart` that could leave the restarted resident deaf to `--status`, `--show`, `--toggle`, and `--quit`.
- **Settings window lifecycle and overlay stacking.** Opening Settings now hides the search overlay, and quitting Find (`--quit` or tray Quit) cleanly closes any open Settings window instead of leaving it orphaned.
- **Windows: local file index storage.** The machine-local `index.bin` file now lives under `%LOCALAPPDATA%\Arcade\Find\` instead of Roaming `%APPDATA%` (migrating an existing index automatically on first run).
- **Windows: Welcome height, `--help` wording, and rename validation.** First-run Settings opens tall enough to fit all three Welcome steps cleanly at 125% DPI, `--help` reflects the Windows per-user installer, and rename validation now rejects Windows reserved device names (`CON`, `NUL`, `COM1`..`9`, `LPT1`..`9`) and trailing dots/spaces up front.

## [1.1.1] - 2026-12-01

### Fixed
- On Windows, the programs Find starts (Explorer for Show in folder, ripgrep for content search, the uninstaller,
  PowerShell and its own helper windows) no longer flash a console window, and a long content search no longer
  leaves one open. Every program Find starts now goes through Arcade Link's starter, and a build check rejects any
  that doesn't.

### Changed
- Arcade Link 1.1.4 (from 1.1.1).

## [1.1.0] - 2026-11-23

### Added
- **Reveal in Find** in Arcade's file manager menus (files and folders) opens Find on that item, selected. Selected
  text in the browser extension and the command palette offer **Search my files for this** (the former "Search in
  Find", which Shelf still uses for its items).

### Changed
- The action list (Tab) takes its other-app entries from Arcade Link's shared answer for the selection instead of
  rules built into Find: the same actions, order and names as Arcade's entries in your file manager's menu (best
  matches first, at most five per app). Actions the catalog renames, and actions you pinned or hid in another app's
  menu, follow along. Folders get what a folder menu offers; a mix of files and folders gets what both take.
- Arcade Box 1.0 lists each saved pipeline as its own action, so Find no longer asks Box for its pipelines.
- Files of the kinds Arcade Link 1.1 names exactly reach the apps made for them: SVG drawings, CSV, JSON, HTML,
  Markdown, e-books and subtitles. `find.search` results carry those types too.
- Connected apps lists the apps from the shared catalog Arcade Tools keeps, with its names and download pages.
- Arcade Link 1.1.1 (from 1.0.15); cosmic-text 0.17; serde_json 1.0.154, interprocess 2.4.9, arboard 3.7, trash
  5.4, notify 8.2.2 and other patch updates; GitHub Actions checkout 7, upload-artifact 7 and download-artifact 8.

## [1.0.1] - 2026-11-22

### Changed
- Built against Arcade Link 1.0.15.

### Fixed
- With Appearance set to System, Find was dark on Linux desktops without the XDG desktop portal (openbox, i3 and
  other X11 sessions) even when the desktop was light, so it didn't match Arcade Tools and other GTK apps next to it.
  When the portal gives no answer, Find now reads the desktop's setting as GTK does (GNOME's `color-scheme`, then the
  GTK theme's name) and is light unless the desktop asks for dark. At startup it waits a moment for that answer, so a
  light desktop no longer sees a dark search flash first.

## [1.0.0] - 2026-11-17

### Added
- A security policy (`SECURITY.md`): what Find reads, stores, starts and sends, each with the test that covers it.
- Third-party notices generated from the build, shipped beside the program and shown from Settings.

### Changed
- In the background, Find runs from an unpacked copy of its AppImage, so the AppImage's mount and its runtime process
  no longer stay running alongside it.
- Built against Arcade Link 1.0.13.

### Fixed
- Escape steps back: the first press clears the search text, the next closes the search. The footer says which (FD-7).
- On Hyprland, a result dragged out of the search panel reaches the window it is dropped on. The panel kept its
  exclusive hold on the keyboard during the drag, and Hyprland then keeps the pointer inside the panel.
- The search stays open when another window takes focus, on X11 and Wayland; Escape, a choice or the shortcut close it (FD-2).
- The search fits the screen whatever row count is set; the rest of the list scrolls (FD-4).
- Content search finds files whose names contain a line break (FD-3).
- `--search` is safe for scripts: a failure exits 1 also with `--json`, a malformed filter is an error even next to valid terms, `--limit 0` is a usage error (exit 2), and limits above 1000 are honoured while Find runs (FD-1, FD-5, FD-6).
- Settings: the Hyprland key-binding section shows only on Hyprland; a folder inside an indexed one is refused, a parent replaces the folders inside it, and indexing a whole disk asks first; other drives show their label; scans under a second show milliseconds; the Start at login text is accurate on Hyprland (FD-9, FD-10, RD-FIND-2/3/4).
- After a rescan, a stale "Some folders can't be watched" message clears, and memory from a removed large folder is returned (FD-8).
- Restarting Find could hang where the desktop portal does not answer (seen on headless desktops): the restarted copy
  inherited paths into the AppImage mount the old one had just released (Arcade Link 1.0.13).

### Security
- The search index (`index.bin`), which lists every file name under the indexed folders, is readable only by you; it
  was readable by other users of the computer.

## [0.5.4] - 2026-11-06

### Fixed
- Sanitize inherited AppImage paths when restarting Find, starting it from Settings, or opening another Arcade app, preventing the old image's libraries from leaking into the new launcher.
- Keep Move to Trash confirmation open when modifiers, Tab, arrows, text or the search-focus shortcut are pressed. Enter/Delete confirm the same pending targets, and Escape cancels explicitly.

### Added
- Add model regressions for unrelated keys followed by Enter, explicit cancellation and Delete confirmation. These tests inspect effects without performing file operations.

## [0.5.3] - 2026-11-01

### Fixed
- The fix in 0.5.2 (the first search request after Find starts is no longer lost), released. 0.5.2 was tagged but not released: its end-to-end run tripped over a test that didn't wait for the previous Arcade Shelf to exit. That test is fixed and also recognises Arcade Shelf 0.4's window. Find itself is unchanged since 0.5.2.

## [0.5.2] - 2026-11-01

### Fixed
- Fixed: the first search request after Find starts (the shortcut, **Open** in Arcade Tools, or `arcade-find --show`) could do nothing when it arrived while the window system was still starting. Requests that arrive early now wait and open search as soon as it is ready.
- Includes everything in 0.5.1, which was tagged but not released.

## [0.5.1] - 2026-11-01

### Changed
- Built against Arcade Link 0.4.14. Settings pages scroll across the whole window, so the scroll bar sits at the window edge instead of on the cards' right border. The install prompt's second button reads **Just run it** from the shared copy (Find no longer rewrites it locally).
- README and user-guide screenshots show the 0.5 look: the search overlay with results and Settings' General page, in light and dark (`scripts/docs-screenshots.py` retakes them).

## [0.5.0] - 2026-10-31

### Added
- Composed input is supported through winit IME and Wayland text-input-v3.
- Native screen-reader search and result announcements, full-name tooltips, Quit in About and a one-time background reminder. Settings waits for resident commands before it exits.

### Changed
- New lime accent, Inter and the shared Arcade kit across search, Settings and the install prompt.
- Settings uses the standard page order, fixed headings, readable folder rows, a single helper window and ordered saves that finish before close.
- Standard application identifiers and verified migration of existing folders, desktop and login entries. Existing shortcuts and preferences stay.
- Monochrome tray glyph, left-click search, standard menu wording and shared Copied feedback.
- Welcome and notification preferences, standard keyboard commands, per-monitor window geometry and pair-specific Connected apps copy.
- Shared developer entry points, pinned Rust, lowercase developer docs and manual release preparation.
- Updating from 0.4.x replaces the old `arcade-find` launcher and login entry instead of leaving a second menu entry and a second login item (Arcade Link 0.4.12). File details use the kit's exact timestamp format. Equivalent keys share one row in Settings' key list.

### Fixed
- Fixed Settings file-watch feedback, concurrent saves and the Wayland fallback's actual Show/Hide lifecycle without leaking drag workers.
- File-list paste restores copied file references and preserves multi-selection; shortcut recording checks the running Hyprland bindings as well as Arcade's registry.

## [0.4.3] - 2026-10-19

### Fixed
- A helper an app starts from its own image (such as a settings window) keeps
  working after the app quits: the previous release stopped passing the AppImage
  runtime's keep-alive pipe to every program, its own helpers included, so
  quitting could unmount the image under them. Now only programs from another
  image (the installed copy, other Arcade apps, a restart through the AppImage
  file) drop it, so installing from Downloads still leaves nothing behind.
- Restarting no longer keeps the previous image mounted.

## [0.4.2] - 2026-10-19

### Fixed
- Installing or updating from your Downloads folder no longer leaves the
  downloaded AppImage mounted and its runtime running. The previous release
  stopped passing on the handle on the AppImage's mount, but the runtime also
  waits on a pipe the app inherits, and the installed copy still inherited that;
  now no inherited handle is passed on.

## [0.4.1] - 2026-10-18

### Fixed
- Updating or installing from your Downloads folder, restarting into the
  background and starting other Arcade apps no longer leave the old AppImage
  mounted and its runtime (about 20 MB) running. A program the app started
  inherited an open handle on its AppImage mount and kept it busy.

## [0.4.0] - 2026-10-18

### Fixed
- Changing Find's shortcut over Arcade Link (for example from Tools) takes effect
  right away; before, the new chord did nothing until Find was restarted.
- Date filters stay correct across daylight-saving changes, and content search
  keeps to the folders you chose.

### Changed
- Installer: updating replaces the running copy, uninstalling right after start
  works, and the install prompt matches the other Arcade apps (centred, Install
  on the right, closing it installs nothing, Start at login ticked). Upgrading
  from a copy installed before the shared installer names that copy and takes
  over its menu and login entries.
- Built against Arcade Link commit `2fc7c91`.

## [0.3.1] - 2026-10-16

### Fixed
- On X11, restoring a Tools backup (or saving Settings) with the global
  shortcut Find already holds no longer fails with "Ctrl+Alt+F is already
  used by another application". Find keeps its existing registration instead
  of grabbing the same key again from a new hotkey manager while the old one
  is still releasing it. Found by the Arcade Link real-fleet backup check.

## [0.3.0] - 2026-10-14

### Added
- Arcade Tools can open Settings, restart Find (with busy/force handling),
  rescan from its hosted menu, change the global shortcut live, and export
  or import portable settings. Imports validate and back up settings/pins;
  the index, history and local integration preferences are excluded.
- Live tray hosting with a bounded startup gate and immediate hand-back
  after Tools exits or crashes; Link off keeps Find’s own icon.
- A shared first-run AppImage installer, receipt, launcher/actions, hicolor
  icons, terminal command and optional login integration. Added --install,
  --uninstall, --repair and read-only --integration-status. Restarts and
  re-execution use the stable AppImage path. No shell profiles are edited.
- Per-user Inno installer with optional shortcuts/startup, PATH shim and
  receipts; macOS move-to-Applications, quarantine-preserving copy and CLI
  offer. Native Windows/macOS execution is not verified on a real desktop.
- Manifest menu, docs, logs and install metadata; small rotating event logs.
- Checksum-pinned shared packaging/release/shortcut tools, generated shortcut
  docs, local doc-link checks and isolated tests on the Rust 1.88 CI matrix.

## [0.2.1] - 2026-10-10

### Fixed
- Dragging out works on GNOME Wayland (and any Wayland session without
  layer shell, where Find uses its winit window): Find runs a second client
  on winit's own Wayland connection, with its own pointer for the press
  serial, and drags a `wl_data_source` from the window, with the drag image.
- The winit window no longer hides when focus drops and returns within
  150 ms (a keyboard device change, a grab); it still hides when another
  window keeps focus. Same rule as the layer-shell overlay.

### Added
- `scripts/e2e-linux.sh` adds a `wayland-winit` session (headless Sway,
  `ARCADE_FIND_BACKEND=winit`, the window floating as on GNOME): a result
  dragged onto the real Shelf lands by reference. Waits for Shelf's start
  and stop and for `--quit` poll instead of sleeping.

## [0.2.0] - 2026-10-10

### Added
- Drag results out of the overlay: one row, or the whole multi-selection
  when the drag starts inside it, into file managers, editors or Arcade
  Shelf. Wayland (layer shell) and X11 show a drag image with the first
  name and "+N"; Windows uses the shell's drag loop (Explorer's image and
  cursors); macOS an AppKit dragging session with Finder icons. Copy or
  link only.
- Shift+click extends the selection with the mouse.
- `examples/e2e-pointer` (a virtual pointer for headless compositors) and
  drag checks in `scripts/e2e-linux.sh`: with the real Shelf, two results
  dragged onto its window land there by reference, on Wayland and X11.

## [0.1.0] - 2026-10-10

First version.

### Added
- Search overlay on a global shortcut (Ctrl+Alt+F): a compact bar at the
  screen center that grows with results; every keystroke searches.
- Enter previews in Arcade Look (default app without Look); Shift+Enter
  opens; Ctrl+Enter shows in the folder; Space previews from the list.
- Actions: open, show in folder, copy path, copy file, rename (never
  overwrites), move to Trash (never deletes permanently), pin, details, plus
  other Arcade apps' actions for the selection (Tab).
- Query language: words (fuzzy), "phrases", path words, wildcards, `ext:`,
  `dir:`/`file:`, `in:`, `size:`, `modified:`, `hidden:`, and `/text` content
  search with ripgrep when installed.
- Index of names and metadata, saved to disk (warm start in tens of
  milliseconds), first crawl in the background with progress, live updates
  (inotify, FSEvents, ReadDirectoryChangesW) and reconciling rescans; honest
  degradation when the inotify watch limit is reached.
- Ranking by match quality, recency, depth and local frecency; recent and
  pinned items on an empty query.
- Hidden files toggle (Ctrl+H); default excludes; opt-in extra drives;
  network mounts skipped; symlinks never followed.
- Light, dark and system themes; Wayland layer shell (Hyprland first), X11,
  Windows and macOS windows.
- Settings: General, Locations, Shortcut (clash warnings, Hyprland runtime
  binding), Index (status, watch health), Connected apps, About.
- Arcade Link: `find.search` "Find matching files" (also one-shot) and
  `find.show` "Search in Find"; peers' actions offered generically.
- Works with Arcade Shelf both ways: "Add to Shelf" for a selection (a
  stopped Shelf starts in the background), and Shelf's "Search in Find".
  Connected apps lists Shelf with a Get button before it's installed.
- Start at login: after the first run the login entry is the truth, so
  Arcade Tools and Find's Settings can both switch it.
- Tray menu, start at login (installed copies only), single instance,
  standard command line.

[Unreleased]: https://github.com/qa-p1/Arcade-Find/compare/v1.0.1...HEAD
[1.0.1]: https://github.com/qa-p1/Arcade-Find/compare/v1.0.0...v1.0.1
[1.0.0]: https://github.com/qa-p1/Arcade-Find/compare/v0.5.4...v1.0.0
[0.5.4]: https://github.com/qa-p1/Arcade-Find/compare/v0.5.3...v0.5.4
[0.5.3]: https://github.com/qa-p1/Arcade-Find/compare/v0.5.2...v0.5.3
[0.5.2]: https://github.com/qa-p1/Arcade-Find/compare/v0.5.1...v0.5.2
[0.5.1]: https://github.com/qa-p1/Arcade-Find/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/qa-p1/Arcade-Find/compare/v0.4.3...v0.5.0
[0.4.3]: https://github.com/qa-p1/Arcade-Find/compare/v0.4.2...v0.4.3
[0.4.2]: https://github.com/qa-p1/Arcade-Find/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/qa-p1/Arcade-Find/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/qa-p1/Arcade-Find/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/qa-p1/Arcade-Find/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/qa-p1/Arcade-Find/compare/v0.2.1...v0.3.0
[0.2.1]: https://github.com/qa-p1/Arcade-Find/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/qa-p1/Arcade-Find/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/qa-p1/Arcade-Find/releases/tag/v0.1.0
