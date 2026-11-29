# Arcade Find v1 progress

Detail for `qa-p1/Arcade-catalog` > `dev/v1/PROGRESS.md`. Newest first.

## 2026-11-29 - 1.1.0's skipped gates, run once

- 1.1.0 was released from `v1.1.0-rc.3` without its macOS dmg smoke (no GitHub Mac, twice) and the Tier 1/Tier 2
  desktop gates that wait on it (the owner's decision, 2026-11-23). With Macs available again, Gates ran once on
  `v1.1.0-rc.3` (previous: `v1.0.1`): [run 46238353723](https://github.com/qa-p1/Arcade-Find/actions/runs/46238353723).
  Every job passed: published files, Windows installer smoke, **macOS dmg smoke**, Linux conformance, N-1, delta,
  memory and performance budgets, Tier 2 smoke on mutter, kwin, x11 and sway, and **Tier 1 on Hyprland**. Nothing to
  fix; 1.1.0 stands.

## 2026-11-23 (cloud session) - 1.1.0 released

- Link 1.1.1 offers in the action list, `find.reveal`, `find.show` retitled, Link 1.1 file kinds, catalog names,
  Dependabot #23-#30 (taken or closed with the reason), in [#34](https://github.com/qa-p1/Arcade-Find/pull/34).
- The one unexplained main CI failure ("0.4.3 did not load the configured pins and history"): a temporary job ran the
  real 0.4.3 → current AppImage upgrade 20 times on one build
  ([run](https://github.com/qa-p1/Arcade-Find/actions/runs/45185260327/job/137734338994)); 0 of 20 failed. The job is
  removed again. `check-upgrade.py` now prints what the app reported (`--status`) when a wait times out, so a repeat
  says whether the overlay was hidden, empty or still loading.
- The real-peers end-to-end check caught that a per-app cap of five dropped Box 0.4's "More in Arcade Box…" (unranked,
  so last). An app's interactive `open` entry now stays past the cap, as before; unit test
  `five_per_app_and_the_way_to_the_rest`.
- `v1.1.0-rc.1` (18d0547) [Release](https://github.com/qa-p1/Arcade-Find/actions/runs/45205417463): the macOS check
  got no runner the first time (GitHub's "not acquired by Runner ... capacity constraints"; one re-run). On the
  re-run, the end-to-end job failed once in `tests/real-peers.py` with "Find did not become ready". For 25 s, Find
  never answered `--status`, and Look and Box didn't register either. The test kept nothing that says why, because
  the apps write stderr to their own logs in the isolated home. Not promoted.
- [#35](https://github.com/qa-p1/Arcade-Find/pull/35): on failure, real-peers now saves the last `--status` replies
  with their timing, each app's process and thread states, the registry folder and every app log. A temporary step
  ran the check 20 more times on one build
  ([run](https://github.com/qa-p1/Arcade-Find/actions/runs/45217108765/job/137842914909)): 0 of 20 failed. The step is removed
  again. A repeat now leaves the evidence.
- `v1.1.0-rc.2` (0ac717e) [Release](https://github.com/qa-p1/Arcade-Find/actions/runs/45221786732): real-peers
  passed. The end-to-end job failed once in `tests/wayland-lifecycle.py` ("Wayland resident did not start"): the same
  stall, with an empty resident log and no `events.log`. The CI runs on main for the same commits passed. Ruled out:
  no tag- or channel-dependent code, a short socket path, no long-held lock in the status handler, the same package
  versions. Not promoted.
- [#36](https://github.com/qa-p1/Arcade-Find/pull/36): the resident writes start-up milestones to `events.log`
  (`starting`, `lock taken`, `service started`, `answering commands`, and `another instance holds the lock`). Both
  tests keep that file, so a repeat says where start-up stopped. The cause is still open.
- `v1.1.0-rc.3` (b6e8210) [Release](https://github.com/qa-p1/Arcade-Find/actions/runs/45233654972): every job passed,
  end-to-end included. [Gates](https://github.com/qa-p1/Arcade-Find/actions/runs/45236725209) with
  `previous: v1.0.1`: published files, Linux conformance, budgets, N-1, the delta from 1.0.1 with signature and
  tampered chunk, and Windows installer smoke passed. The macOS dmg smoke never ran: both attempts got no GitHub Mac
  ("not acquired by Runner ... capacity constraints", 0 steps). The Tier 1/Tier 2 Linux desktop gates wait on that job,
  so they were skipped; the rc.3 Release run's own Hyprland desktop check had passed. The owner chose to release on
  these Linux and Windows results.
- [Promote](https://github.com/qa-p1/Arcade-Find/actions/runs/45251046808) made `v1.1.0` from rc.3. Verified: the
  AppImage, dmg, Windows installer and SHA256SUMS.txt are byte for byte rc.3's; `arcade-release.json` and
  `manifest.json` differ only in channel, tag and notes link, and `manifest.json.sig` is added. `v1.1.0` is the latest
  release and not a prerelease.

## 2026-11-22 (cloud session) - 1.0.1

- D20: System appearance follows the desktop without a portal (light on openbox, as Tools is); Link 1.0.15. The
  reported no-compositor box does not happen in Find on X11 (checked on the real-user desktop).

## 2026-11-17 (cloud session) - 1.0.0 promoted

`v1.0.0-rc.1` (08a90ca, Link 1.0.13) passed [Gates](https://github.com/qa-p1/Arcade-Find/actions/runs/44100470122)
12/12 on its published files, both desktop suites included (Tier 1 Hyprland 7/7; Tier 2 sway, KWin, Mutter, X11), and
[Promote](https://github.com/qa-p1/Arcade-Find/actions/runs/44102049971) made it
[1.0.0](https://github.com/qa-p1/Arcade-Find/releases/tag/v1.0.0), now the latest release. The AppImage, dmg, setup.exe
and SHA256SUMS have the same SHA-256 digests as rc.1; `manifest.json` and `arcade-release.json` differ only in the
channel (`test` to `stable`), the tag and the notes link, and `manifest.json.sig` is new. Delta from v0.5.4: not worth
it by Tools' rule, so the whole 10.9 MB file in one request, with the digest, tampered-chunk and signature checks.

Fixed on the way (#22): `scripts/notices.py` read `cargo metadata` with the Windows code page, which garbled non-ASCII
authors ("Döring") and failed `--check` on Windows; it now reads UTF-8. On Hyprland a result dragged out of the panel
never reached the drop window: the layer's exclusive keyboard hold kept the pointer in it, so the drag now switches the
panel to on-demand keyboard focus and takes the exclusive hold back when the drag ends. This was the first run of the
drag-out acceptance check (SPEC); sway's end-to-end drag already passed.

## 2026-11-17 (cloud session) - 1.0.0: conformance and release prep

D19: Link's conformance rules read against the repository; ID-3 (identity icons, synced from Link), REPO-1 (Keep a
Changelog), REPO-2 (Dependabot) and REL-1 (apt step timeouts) fixed. Version 1.0.0 with its changelog section. Tier 1
in CI now turns off the install offer (`ARCADE_NO_INSTALL_PROMPT=1`), as Lens's and Look's desktop tests do: a
downloaded AppImage offers to install itself on `--show`, and the test waited on that window.

## 2026-11-17 (cloud session) - round 5: security, licences, notices

- `SECURITY.md` (what Find reads, stores, starts and sends, each row with its test), `deny.toml` and a `cargo deny`
  job in CI (D18). The three advisories that had a fix were fixed by `cargo update`; the rest are accepted with a reason.
- `THIRD_PARTY_NOTICES.md` is generated by `scripts/notices.py` (it replaces `tools/third_party_notices.py`), with
  `--check` in `scripts/check.py` (so in CI's check job) and `--check-appimage` in the package job, which fails if the
  AppImage ever bundles a library (today it bundles none). It now carries the licence texts of egui's bundled fonts
  (Hack, Ubuntu, Noto Emoji, emoji-icon-font), the vendored Arcade Link pin read from `VENDORED.md` and checked against
  `Cargo.lock` (now v1.0.13), and the AppImage runtime.
- Fix: `index.bin` is written 0600. New tests: private runtime folder, the `rg` identity check, the index mode.

## 2026-11-15 (cloud session) - step 7: release gates

D17: `gates.yml` on Link `app-gates.yml@v1.0.9` for the published rc, with Find's Linux checks and the desktop
suites. `check-upgrade.py` now upgrades from any released Find (0.4.3 with its folder migration, 0.5.4 as the previous
stable release); CI runs both. CI also runs the Tier 1 Hyprland test (`tests/desktop/find_desktop.py`), which no
workflow ran before.

Tested locally, in Link's isolated runner (`tools/e2e.py run`) on the real published AppImages: `check-upgrade.py`
0.4.3 → 0.5.4 passes (folder migration checked), and 0.5.4 → 0.5.4 passes (the 0.5 data path; until the 1.0.0 bump CI's build
is 0.5.4 too, so the same version is allowed). The workflow files parse. The Tier 1 test runs first in this PR's
CI (it needs Hyprland).

## 2026-11-15 (cloud session) - step 4

Dead code (D15). Beyond `cargo machete` (no unused dependency) and `clippy -D warnings` (clean), every `pub` item of
both library crates was searched repository-wide with `git grep -w`, plus unreferenced files and feature flags.

- Removed: `link::apps::pitch`, `os::paste_text`, `theme::setting_name`, `Engine::request_save` (and `Work::save_now`),
  `Index::root_of`, `matcher::fuzzy_ascii`, `Query::has_path_terms`, `tools/release-notes.py`.
- Kept on purpose: test-only `fmt::datetime`, `matcher::score_name`, `persist::read_header`; the two measurement
  examples; vendored files. No feature flags to remove.

Tested locally:

- `cargo +1.88.0 fmt --all --check`: clean.
- `cargo +1.88.0 clippy --workspace --all-targets --locked -- -D warnings`: clean.
- `cargo +1.88.0 clippy --workspace --all-targets --target x86_64-pc-windows-gnu --locked -- -D warnings`: clean.
- `xvfb-run -a dbus-run-session -- cargo +1.88.0 test --workspace --locked`: all pass (89 + 12 + 5 + 3 + 5 + 57 + 1 tests).

macOS code compiles only in CI.

## 2026-11-14 (cloud session, branch `claude/sharp-cori-29w5eg`)

- Step 6 (6e2fc47): rc-only releases through Link `app-publish` (Inno), `promote.yml`, `nightly.yml`; the stage job
  keeps Find's own installer checks. CI saves Rust caches only on main pushes (f7d2b38).
- Step 2, untangle (in progress): module dependency graph scripted from `crate::` paths. Done: one `identity` module
  (D11: `dev.arcade.Find` was defined twice; installer and tray imported Settings for the tagline), one `session`
  module (D12: three Wayland checks, two Hyprland detections, two `hyprctl -j` runners). Kept on purpose: two cycles
  (D13). Left: the Settings window (1,810 lines) and `ui::model`; then the comments and tests extras.
- Tested: `cargo +1.88.0 clippy --workspace --all-targets -D warnings`, `cargo +1.88.0 test --workspace` (all pass).

## 2026-11-14 (Link v1.0.7)

- PR #18 CI fully green at e7d1403 (9 of 9 checks, incl. the headless sway + Xvfb end-to-end run, after its two
  scripts were moved to the new Escape ladder and focus rule: 7cece31, e7d1403).
- Find pins Arcade Link `v1.0.7` (Cargo, design kit via `scripts/sync-design.py`, the three runner clones in ci.yml,
  THIRD_PARTY_NOTICES). It lists `arcade-find` in `legacy_desktop_ids`, so 1.0.7's installer retires that entry.

## 2026-11-13 (step 3: fixes, PR #18)

Every FIND.md finding is fixed on `claude/tender-feynman-3vt7dg` ([PR #18](https://github.com/qa-p1/Arcade-Find/pull/18)),
each with a regression test; the step-1 lock markers are gone (no `KNOWN BUG` left).

| Finding | Commit | Test |
|---|---|---|
| FD-1, FD-5, FD-6 (CLI) | 1f65db6 | `tests/cli_search.rs` exit-code matrix, `json_failures_exit_nonzero`, `an_invalid_filter_next_to_a_valid_term_is_an_error`, `limit_zero_is_rejected`, `an_offline_limit_above_a_thousand_is_honoured` |
| FD-3 (newline names) | deb2785 | `content::tests::finds_files_whose_name_has_a_newline` (needs `rg`) |
| FD-7, FD-2, FD-4 (overlay) | bdd8ebd | `escape_ladder_clears_the_query_before_closing`, `escape_hint_says_clear_while_text_is_typed`, `focus_loss_never_closes_the_popup`, `twenty_rows_fit_a_1080p_screen` |
| FD-8 + memory FD1 | 51c69a0 | `watch::tests::a_rescan_clears_a_stale_watch_error`, `index::tests::shrink_to_fit_returns_spare_capacity` |
| FD-9, FD-10, RD-FIND-2/3/4 | cda00b4 | `the_hyprland_section_is_gated_on_hyprland`, `nested_roots_are_refused_and_parents_replace_children`, `drives_are_named_by_label_then_device`, `short_scans_show_milliseconds` |

Left for the next steps: move to Link >= 1.0.7 (fleet "One launcher per app"; also brings `runtime::trim` for W0 and
the unpacked runtime U1), untangle (step 2), dead code, memory budget measurement, CI targets, Round 5, release.
The FD-2 and FD-4 behaviour on a real compositor and drag and drop are for the desktop harness (`tests/desktop/`).

## 2026-11-10 (code-writing pass)

Step 0 (brief): done. See the commits below as they land.
