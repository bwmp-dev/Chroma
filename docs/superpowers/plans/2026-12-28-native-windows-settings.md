# Chroma Native Settings, Setup and Releases (Windows) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Chroma Native for Windows can be set up, configured and updated without the current app, and can be released.

**Architecture:** Move the settings rules, game list rules and updater out of the GPUI crate into `chroma-library`, leaving the current app's behavior unchanged. Native keeps its pattern: a pure `handle(Event) -> Vec<Work>`, with work done in the background. Releases get their own version, tag and workflow.

**Tech Stack:** Rust, `windows-reactor =0.101.0`, existing `chroma-overlay` upload code, WiX, Release Please, GitHub Actions.

**Spec:** `docs/superpowers/specs/2026-12-27-native-interfaces-design.md` (phase 3)

## Global Constraints

- Looks like Windows 11 Settings: full-width rows with icon, title, description and control on the right; related options in expanders; a readable centered column; system theme and accent. No Chroma red.
- Everything the current app's settings do is available. Wording is reused unless it names a control Native doesn't have.
- The current app's behavior, download, updates and releases do not change. Neither app mentions, launches or updates the other.
- The recorder protocol does not change.
- Every control has an accessible name and works from the keyboard. Every wait and failure is visible.
- Slow work never runs in `update` or `view`.
- `.superpowers/sdd/2026-12-27-native-windows-library/rules.md` applies: never touch the user's recorder, config, clips, credentials or registry. UI checks use an isolated copy with a changed pipe name, a stub account and no real upload address.
- Commit, push, tag and publish only when the owner asks. Each task ends with tests, Clippy and WSL Clippy passing, and a review of `git diff`.

## Decisions to confirm

1. **When a change takes effect.** Windows Settings applies changes at once. In Chroma, changing the monitor, quality, replay length or any audio option, including volume, restarts recording and empties the replay. So: shortcuts, folder, notifications and voice options apply at once. Options that empty the replay, and both cleanup limits, are collected, and a bar offers **Apply** and **Discard**.
2. **Version numbers.** Native starts at `0.1.0`, separate from the current app's number.

## Review Focus

- A cleanup limit typed as "30" passes through "3": nothing may be deleted until Apply is pressed. (Task 2)
- Settings changed elsewhere (tray, current app) while the page is open: an edit changes only its own fields and never restores old values. (Task 1)
- The recorder is not running, or stops halfway: settings load from the file, saving works, and the page says when changes take effect. (Tasks 1 and 2)
- Both apps are installed and the current app's recorder is running: updating Native must not stop it. (Task 8)
- A Native release is accidentally marked latest on GitHub: the current app must not offer it. (Task 9)

## Files

| Path | Responsibility |
|---|---|
| `crates/library/src/config.rs` | Load, edit and apply settings; choice lists; which field an error is about |
| `crates/library/src/game_list.rs` | Merge, filter and count games |
| `crates/library/src/update.rs`, `update.ps1`, `signing.ps1` | Updater for either app, moved from desktop |
| `crates/native/src/windows/settings/{mod,rows,capture,audio,voice,games,saving,sharing,system}.rs` | Settings state and one file per page |
| `crates/native/src/windows/{setup,source,hover,update}.rs` | First run, recording source, hover previews, updates |

---

### Task 1: Shared settings rules

**Files:** Create `crates/library/src/{config,game_list}.rs`. Modify `crates/desktop/src/settings.rs`, `settings/{audio,library}.rs`, `crates/library/src/lib.rs`.

**Interfaces — Produces** (`library::config`):
- `Field`: one variant per settings row, with `label() -> &'static str`; `field_for_error(&str) -> Option<Field>`
- `load() -> (Config, Option<String>)` and `apply(Config) -> Result<(Config, &'static str), String>`, moved unchanged
- `edit(change: impl FnOnce(&mut Config)) -> Result<(Config, &'static str), String>`: loads the newest settings, changes them, applies them. If they can't be read it returns the error and saves nothing.
- `clears_replay(old: &Config, new: &Config) -> bool`: the comparison in `Engine::set_config`, moved to `protocol::Config` so the recorder and the page share it
- `device_choices`, `monitor_choices`, `audio_choices`, `codec_hint`, returning plain titles and values
- `library::game_list`: `merge`, `visible(games, filter, query)`, `counts`, `Filter { All, Custom, Ignored }`

- [ ] Move the existing tests with their code.
- [ ] Add `an_edit_keeps_changes_made_elsewhere`: the file has `fps = 30`, then another program sets `replay_seconds = 90`; editing `fps` to 60 leaves 90.
- [ ] Add `an_unreadable_file_is_not_replaced`: `edit` on a damaged config returns an error and the file's bytes stay the same.
- [ ] Add `only_recording_options_clear_the_replay`: changing `hotkey`, `clips_dir`, `voice_clip`, `notify_on_save` or `cleanup_max_gb` gives `false`; `system_volume`, `fps`, `replay_seconds` or `monitor` gives `true`.
- [ ] Move the code. In an isolated copy, change and apply one option in each section of the current app; the saved file must match what the version before the move writes.

### Task 2: Settings pages, capture, saving and startup

**Files:** Split `crates/native/src/windows/settings.rs` into `settings/{mod,rows,capture,saving,system}.rs`. Modify `shell.rs`, `keys.rs`, `dialogs.rs`.

**Interfaces — Consumes:** Task 1. **Produces:** `Section { Capture, Audio, Games, Saving, Sharing, Voice, Startup, SystemCheck }`; `Settings::handle(Event) -> Vec<Work>`; `Settings::has_pending() -> bool`; `rows::{row, expander, error}`; `Event::Edit(Field, Edit)`.

- The Settings page lists the sections, each opening its own page with a "Settings > Capture" breadcrumb. Back and Escape return to the list.
- Capture: monitor, resolution, frame rate, bitrate, codec with its hint. Saving: replay length, four shortcuts with Record, notifications, clips folder with Browse, both cleanup limits. Startup: start with Windows, screenshots only. System check: results and "Check again".

- [ ] Test `harmless_options_apply_at_once` and `recording_options_wait_for_apply`: toggling notifications returns `Work::Save`; changing `fps` returns nothing and `has_pending()` is true.
- [ ] Test `cleanup_waits_for_apply`: limits of 3 and then 30 return no work; Apply saves 30 once.
- [ ] Test `a_failed_save_keeps_the_edit_and_names_its_row`: "Bitrate must be between…" shows under Bitrate and the typed value stays.
- [ ] Test `an_older_reply_never_replaces_a_newer_edit`, and `leaving_with_pending_changes_asks_first` for Back, Escape, navigation and closing the window, using the existing leave dialog.
- [ ] Implement. Pressing keys while recording a shortcut must not trigger the app's own shortcuts; Escape cancels recording it.
- [ ] Isolated run without a recorder: every row by keyboard, one failed save, smallest window, light and dark.

### Task 3: Audio and voice

**Files:** Create `settings/{audio,voice}.rs`. Move `crates/desktop/src/{meter.rs,platform/meter.rs}` into `crates/library/src/`.

- Audio: system audio, source with Refresh, volumes with live levels and status text, Discord, microphone and device, separate tracks, five-second test with playback. Voice: on/off, device with level, phrases with lengths, last phrase heard.

- [ ] Test `levels_are_read_only_while_the_page_is_shown`: leaving Audio or Voice, or minimizing, stops the reads.
- [ ] Test `an_unplugged_device_stays_selected`, `discord_needs_a_separate_source` and `the_audio_test_waits_for_applied_changes`, matching the current app's rules.
- [ ] Implement. Isolated run with an unused microphone name; do not record the user's microphone.

### Task 4: Games

**Files:** Create `settings/games.rs`. Consumes `library::game_list`.

- Automatic detection, search, All/Custom/Ignored with counts, add from open apps, ignore, remove, custom quality per game. Installed games still show when the recorder is off, with the current app's message.

- [ ] Test `an_added_game_is_not_added_twice`, `ignoring_keeps_custom_quality` and `an_invalid_quality_opens_its_game`.
- [ ] Implement with recycled rows. Isolated run with 300 made-up games: typing in search stays responsive.

### Task 5: Upload account and history

**Files:** Create `settings/sharing.rs`. Consumes `chroma_overlay::upload::Account`.

- Connect with a key in a `PasswordBox`, import a `.sxcu`, check, forget, history by page, copy link, move to Trash after asking.

- [ ] Test `the_key_is_dropped_when_the_page_closes` and that `Debug` output of events and work never contains it.
- [ ] Test `trash_acts_on_the_confirmed_upload`: a history page that loads while the question is open does not change which upload is removed.
- [ ] Implement. Check every state against a local fake server with a stub credential. Never contact the real service.

### Task 6: First run and recording source

**Files:** Create `setup.rs` and `source.rs`. Modify `shell.rs`.

- Setup opens when no config file exists, and from Saving. Same three steps, options and checks as the current app. Nothing is saved before "Finish setup".
- While recording, a menu beside Save clip chooses Auto, the monitor, a listed game or another open window.

- [ ] Test `cancelling_setup_saves_nothing`, `setup_does_not_open_when_settings_exist` and `a_replay_length_outside_5_to_600_stays_on_its_step`.
- [ ] Test `a_refused_source_returns_to_the_previous_one` with an error shown.
- [ ] Implement. Isolated first run with an empty APPDATA; the source menu against a fake recorder on the test pipe.

### Task 7: Hover previews

**Files:** Create `hover.rs`; modify `card.rs`. Move the decoding loop of `crates/desktop/src/hover.rs` to `crates/library/src/preview.rs` as `play(path, duration, stop, frame: impl FnMut(f32, Frame) -> bool)`.

- Silent playback after 300 ms, at up to 30 frames per second, with a progress line, drawn by the existing `surface.rs`. Off when Windows animations are off.

- [ ] Test `only_one_preview_runs`, `a_late_frame_never_lands_on_another_card` and `opening_or_scrolling_stops_the_preview`.
- [ ] Implement. Isolated release run: move over 50 cards; threads, handles and video memory return to where they started.

### Task 8: Updates

**Files:** Move `crates/desktop/src/{update.rs,update.ps1,signing.ps1}` to `crates/library/src/`. Create `crates/native/src/windows/update.rs`. Modify `settings/system.rs`, `scripts/test-signing.ps1`, and every path that names the moved files.

**Interfaces — Produces:** `update::Product { name, folder, registry_key, upgrade_code, package_prefix, tag_prefix, current }` with constants `CHROMA` and `CHROMA_NATIVE`; `check(&Product)`, `prepare(&Product, Release)`, `Ready::install`.

- The current app keeps reading `releases/latest`. Native reads the release list and takes the highest stable `native-v` version. Its installer must have upgrade code `{3550B9B2-74D2-44FC-A89D-BBB01F176D91}`, product name `Chroma Native` and the same publisher as the installed app.

- [ ] Test `native_ignores_other_tags`: `v9.0.0`, `native-v0.2.0-beta.1`, a draft `native-v0.4.0` and `native-v0.3.0` give `0.3.0`.
- [ ] Test `the_current_app_never_offers_a_native_release`: a latest release tagged `native-v9.0.0` offers nothing to install.
- [ ] Test the script with each product's folder and key: only a recorder in the same folder is reported, and an installer of the other product is refused.
- [ ] Implement: check at start and every 12 hours, "Check for updates" and "Update and restart" under Startup & updates. Updating waits while there are pending changes, unsaved marks or a running export.
- [ ] Not possible here: a real update between two signed versions. Record it as an owner check for the first release.

### Task 9: Releases

**Files:** Modify `crates/native/Cargo.toml` (own version `0.1.0`), `release-please-config.json`, `.release-please-manifest.json`, `.github/workflows/release-please.yml`, `installer/build-native.ps1`. Create `installer/package-native.ps1`, `.github/workflows/publish-native.yml`, `crates/native/CHANGELOG.md`. Modify `crates/service/src/tray.rs`.

- A second Release Please package at `crates/native`, with tag `native-v<version>`, its own changelog and pull request. The current app's package excludes `crates/native`.
- The current workflow requires every workspace package to have the current app's version, and its `Cargo.lock` rule changes every local package. Both must leave out `chroma-native`, or its first separate version breaks the current app's release.
- Native builds, signs and attaches its MSI, ZIP and checksums to a draft, like the current app. `publish-native.yml` is started by hand and publishes one named `native-v` draft with `make_latest=false`; it refuses other tags.
- The recorder's tray icon is decoded as PNG only. Guessing the format pulls every image decoder into the current app's recorder, which grew from 1.95 to 3.76 MB.
- Known limit: Release Please only counts commits that touch `crates/native`. A fix in shared code needs a Native commit to start a release.

- [ ] Run Release Please in dry-run mode on a local copy of the history: a Native change proposes only `native-v0.1.0`; a change to the current app proposes only its own next version.
- [ ] Run the version check with Native at `0.1.0` and the rest at `0.1.4`: it passes. With one other crate changed, it fails.
- [ ] Build both installers. The current app's file list, registry entries and upgrade code match those before this task, and its recorder is below 2.5 MB.
- [ ] Do not push, tag or run the workflows. The first real run is the owner's decision.

### Task 10: Whole-app check

- [ ] Tests including the skipped media ones, Clippy, WSL tests and Clippy, both installers.
- [ ] Compare every option in the current app's settings with Native's and list anything missing.
- [ ] Isolated release run: first run to a saved setting, all sections by keyboard only, smallest window, light and dark.
- [ ] Record what was not checked, then update the Chroma knowledge page.
