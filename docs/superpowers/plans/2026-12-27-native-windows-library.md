# Native Windows Library Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build a separately installed WinUI 3 Chroma app that can browse and manage the library, take screenshots and save clips.

**Architecture:** Move UI-free code from `crates/desktop` into `crates/library`. `crates/native` is a separate app that renders the shared state with WinUI 3.

**Tech Stack:** Rust 1.100.1, windows-reactor 0.101.0, WiX 5.0.2, existing workspace crates.

**Spec:** `docs/superpowers/specs/2026-12-27-native-interfaces-design.md` (phase 1)

## Global Constraints

- Work in `D:\Coding\bwmp-dev\Chroma`. Do not commit, branch or push unless the user asks. End each task by reviewing `git diff`.
- Pin `windows-reactor = "=0.101.0"` and `windows-reactor-setup = "=0.101.0"`.
- `chroma-library` must not depend on GPUI or windows-reactor.
- The current app's behavior, appearance, installer, updater and release workflow stay unchanged. Neither app mentions, launches or switches to the other.
- The separate app is named `Chroma Native`.
- Native uses system theme and accent. Do not set Chroma's red.
- Native must look like Windows 11 Settings: Mica, content extended into the title bar, left `NavigationView` with search at the top of the pane, Segoe Fluent icons, large page titles, and WinUI theme brushes, type sizes, spacing and corner radii. No hardcoded colors.
- Do not change the recorder protocol or overlay.
- Slow work (disk, decoding, recorder requests) never runs in `update` or `view`; use `spawn_background`.

## Review Focus

- Chroma and Chroma Native are both installed: each opens, updates and uninstalls without touching the other's files (Task 7).
- Chroma Native is the only one installed: its recorder starts and the tray opens the native window (Task 7).
- The clips folder is missing or empty: an explanation is shown, not a blank page (Tasks 2 and 5).
- A clip is deleted or renamed by another program while its menu is open: an error is shown and the list refreshes (Task 6).
- A native release appears on GitHub: the current app's updater must not see it as its own update (Task 7; publishing itself is phase 3).

## Files

| Path | Responsibility |
|---|---|
| `crates/library/src/clips.rs`, `platform/{windows,linux}.rs` | Moved from desktop: file actions and OS helpers |
| `crates/library/src/browse.rs` | Filtering, day groups, grid rows |
| `crates/library/src/thumbnail.rs` | Clip and photo thumbnails |
| `crates/library/src/recorder.rs` | Recorder status and commands |
| `crates/native/src/main.rs`, `windows/{shell,library,card,settings}.rs` | WinUI program |

---

### Task 1: Extract the shared library crate

**Files:** Create `crates/library/{Cargo.toml,src/lib.rs}`. Move `crates/desktop/src/clips.rs` and `platform/{windows,linux}.rs` into `crates/library/src/`. Create `src/recorder.rs`, `src/thumbnail.rs`. Modify workspace `Cargo.toml`, `crates/desktop/{Cargo.toml,src/main.rs,src/app.rs,src/preview.rs,src/details/photo.rs}`. Leave `platform/meter.rs` in desktop.

**Interfaces — Produces** (package `chroma-library`, workspace alias `library`):
- `library::clips::*` and `library::platform::*` with their existing names; `format_size` becomes `pub`
- `library::recorder::{RecorderState, query_status() -> RecorderState}`, moved unchanged from `app.rs`
- `library::thumbnail::Thumbnail { frame: Option<media::frame::Frame>, duration: Option<f64> }`
- `library::thumbnail::load(clip: &Clip, width: u32) -> Thumbnail`
- `library::thumbnail::decode_photo(path: &Path) -> anyhow::Result<image::RgbaImage>`, keeping the 256 MiB and 32768 px limits
- `library::thumbnail::png(frame: &Frame) -> anyhow::Result<Vec<u8>>`

- [ ] Run `cargo test --workspace --locked`; record the baseline result and count.
- [ ] Write failing tests in `thumbnail.rs`:
  - `photo_thumbnail_keeps_aspect_and_bgra_order`: a red 800×400 PNG loaded at 400 gives 400×200, first pixel `[0, 0, 255, 255]`, duration `None`.
  - `unreadable_file_has_no_frame`: a text file named `bad.png` gives `frame.is_none()` without panicking.
  - `png_round_trips_colors`: a 1×1 BGRA `[1, 2, 3, 255]` frame decodes to RGBA `[3, 2, 1, 255]`.
- [ ] Run `cargo test -p chroma-library thumbnail`; expect failure for missing functions.
- [ ] Move the files and implement the interfaces. In desktop's `main.rs`, `use library::{clips, platform};` keeps existing `crate::clips` and `crate::platform` paths valid. Move only the dependencies and `windows` features each side uses. Make `load` replace the thumbnail decoding inside `load_next_thumbnail`.
- [ ] In the Linux AppImage test, change the child test filter if the module path changed; it re-runs itself by name.
- [ ] Run `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`; expect the baseline tests plus three, no warnings.
- [ ] Review `git diff`: moved code should differ only in visibility and imports.

### Task 2: Share library browsing rules

**Files:** Create `crates/library/src/browse.rs`. Modify `crates/desktop/src/app.rs`.

**Interfaces — Produces:**
```rust
pub enum Filter { All, Clips, Screenshots, Favorites, Game(String) } // Clone, PartialEq, Eq, Debug
pub enum Library { Loading, Ready(Vec<Clip>), MissingFolder, Failed(String) }
pub struct Group { pub label: String, pub clips: Vec<Clip> }
pub enum Row { Heading(String), Clips(Vec<Clip>) }
pub fn games(clips: &[Clip]) -> Vec<String>;
pub fn groups(clips: &[Clip], query: &str, filter: &Filter, favorites: &HashSet<String>, today: NaiveDate) -> Vec<Group>;
pub fn rows(groups: Vec<Group>, columns: usize) -> Vec<Row>;
pub fn columns(width: f64, min_card: f64, gap: f64) -> usize; // at least 1
pub fn load(dir: &Path) -> (Library, HashSet<String>);
```

- [ ] Write failing tests:
  - `groups_filter_and_search_together`: with a favorite clip, a normal clip and a PNG over two days, Favorites returns one group; Screenshots returns only the PNG; a query matching nothing returns `[]`.
  - `rows_split_each_day`: groups of 3 and 1 with 2 columns give heading, 2, 1, heading, 1.
  - `columns_never_reach_zero`: `columns(0., 200., 16.) == 1`, `columns(416., 200., 16.) == 2`.
  - `missing_folder_is_not_empty_library`: a missing directory gives `MissingFolder`; an empty one gives `Ready([])`.
- [ ] Run `cargo test -p chroma-library browse`; expect failure.
- [ ] Implement by moving the logic from `ChromaApp::groups`, `render_filters`, `refresh_library` and `apply_scan`. Unreadable favorites still show as none.
- [ ] Make the current interface call these functions and delete its copies.
- [ ] Run the workspace tests and Clippy; expect success. Open `chroma` and check filter, search and arrow-key movement still work.

### Task 3: Remove the interface switch

Superseded design. Remove `library::interface`, the Interface row, `--interface`, the handover and fallback from the current app. Keep `browse::columns` and `browse::is_favorite` reuse.

- [ ] Restore `crates/desktop/src/{main,settings,details}.rs` and `settings/updates.rs` to how Task 2 left them. In `app.rs` keep only shared-code reuse.
- [ ] Delete `crates/library/src/interface.rs`. Run workspace tests and Clippy; expect success and no `interface` reference in `crates/`.

### Task 4: WinUI shell and settings

**Files:** Create `crates/native/{Cargo.toml,build.rs,app.rc,src/main.rs,src/windows/{shell,settings}.rs}`. Modify workspace `Cargo.toml`.

**Interfaces — Consumes:** `library::recorder`, `library::platform`. **Produces:** package and binary `chroma-native`; `Shell` component; `Page { Library(Filter), Settings }`.

- [ ] Create the crate. Windows-only dependencies are the pinned reactor crates; `build.rs` calls `windows_reactor_setup::as_self_contained()` and embeds the existing icon with `embed-resource`, without a second application manifest. On other systems `main` prints `The native interface is not available on this system.` to stderr and exits 1; phase 4 replaces it.
- [ ] Add a test `navigation_keys_map_to_pages` for `Page::from_key(&str) -> Option<Page>`: `library`, `clips`, `screenshots`, `favorites`, `settings`, and an unknown key gives `None`. Run it; expect failure, then implement.
- [ ] Build `Shell` with a Mica backdrop, `TitleBar`, and a left `NavigationView` with an `AutoSuggestBox` at the top of the pane. Library, Clips, Screenshots and Favorites are main items; Settings is at the bottom. The pane collapses at narrow widths as Windows Settings does. Each page starts with a large title. Use minimum client size 760×460, initial 1200×760. Do not set a theme.
- [ ] Poll `query_status` each second in the background, never overlapping requests. The command area shows `Start recorder` when it is not running, otherwise `Save clip` (when replay is available) and a `Screenshot` menu with only the modes in `capabilities.screenshot_modes`. Results and errors use `InfoBar`.
- [ ] Add `setting_row(icon, title, description, control) -> View` in `settings.rs`: a full-width themed row like Windows Settings, with icon at left, title over secondary description, control at right. Center the settings column with a 1000 px maximum width. Compare a window capture with the real Windows Settings app and correct differences in spacing, type and surface.
- [ ] Settings uses `setting_row` for two working rows: `Start with Windows` with a switch (`platform::{autostart_enabled, set_autostart}`, existing description text), and `Clips folder` showing its path with an `Open folder` button. Loading and failures are shown; no text about missing settings.
- [ ] Run `cargo test -p chroma-native`, Clippy and `cargo run -p chroma-native`. Check light, dark, high contrast, 200% scale, and keyboard-only navigation.

### Task 5: Native library grid

**Files:** Create `crates/native/src/windows/{library,card}.rs`. Modify `shell.rs`.

**Interfaces — Consumes:** `browse::{load, groups, rows, columns, games}`, `thumbnail::{load, png}`. **Produces:** `Card` component with input `{ clip: Rc<Clip>, image: Option<EncodedImage>, duration: Option<f64>, favorite: bool, selected: bool, on_action: Callback<CardAction> }`.

- [ ] Write failing tests for `ThumbnailCache` in `library.rs`: `changed_file_is_loaded_again` (same path, new modified time), `removed_file_is_forgotten`, `next_is_newest_missing`.
- [ ] Implement the cache and grid. Rescan every 2 seconds and when `Status::last_clip` changes. Load one 400 px thumbnail at a time. Feed `browse::rows` to `ItemsRepeater` with `VirtualSource`, bumping its revision when rows, selection, favorites or thumbnails change. Key each clip row by its first path and each heading by its label.
- [ ] Use the standard card surface, stroke and corner radius from WinUI theme resources, with standard hover, pressed, selected and focus states. Day headings use the system's section-heading type size. Cards show the thumbnail, `display_title`, size, duration for clips, and a favorite button. Give each card an accessible name of title plus `clip` or `screenshot`. Offer a game filter beside the page heading.
- [ ] Show distinct states: loading; `No clips yet` with the configured shortcut; `No results` for a search; missing folder with its path; failure with its reason.
- [ ] Run tests. In a disposable folder with 1,000 small PNGs, check scrolling, resizing from 760 px to wide, a corrupt PNG and an empty folder. Point Chroma at it with a temporary `APPDATA`, not the user's config.

### Task 6: Native library actions

**Files:** Modify `crates/native/src/windows/{shell,library,card}.rs`.

**Interfaces — Consumes:** `clips::{rename, move_to_recycle_bin, copy_to_clipboard, show_in_explorer, open_with_default_app, set_favorite}`. **Produces:** `CardAction { Select, Open, Favorite, Copy, Reveal, Rename, Delete }`.

- [ ] Write a failing test `failed_action_keeps_a_message_and_rescans` for a pure `finish_action(result: io::Result<()>) -> (Option<String>, bool)`: failure returns its text and `true`; success returns `None` and `true`. Implement it and use it for every file action.
- [ ] Add the context menu: Open, Copy, Show in Explorer, Rename, Delete. Open uses the default app in this phase. Rename uses a `ContentDialog` with the current title and keeps the dialog and text open on error. Delete asks `Move "{title}" to the Recycle Bin?`, with Cancel as default.
- [ ] Match current shortcuts: arrows, Enter, Delete, F2, Ctrl+C, Ctrl+F, Ctrl+comma. Library shortcuts must not fire while typing in search or a dialog. Restore focus to the card when a dialog closes.
- [ ] Run tests. On disposable files check every action by mouse and keyboard, then delete a file externally before pressing Rename; expect an error and a refreshed list.

### Task 7: Separate installer

**Files:** Create `installer/ChromaNative.wxs`, `installer/build-native.ps1`, `installer/runtime.ps1`. Modify the shared signing part of `installer/build.ps1` only if it can be reused without changing its output. In `release-please.yml` change only the build command. Leave `Chroma.wxs`, `package.ps1` and the updater unchanged.

- [ ] Create `runtime.ps1 -BuildDir <dir> -Destination <dir>`. It copies root `*.dll` and `*.pri`, `Microsoft.UI.Xaml\`, and `en-us\`. Build Native with `--target-dir target\native` so unrelated DLLs are never collected. Fail if `Microsoft.ui.xaml.dll`, `Microsoft.WindowsAppRuntime.dll` or `Microsoft.UI.Xaml\Assets` is missing.
- [ ] Create `ChromaNative.wxs`: per-user, product and Start menu name `Chroma Native`, its own new UpgradeCode and component GUIDs, folder `%LOCALAPPDATA%\Programs\Chroma Native`, registry key `Software\Chroma Native\Installer`. It contains `chroma.exe` (built as `chroma-native.exe`), `chroma-service.exe`, `chroma-overlay.exe`, `chroma-ctl.exe`, `chroma.png` and the runtime. Share no component GUID or registry key with `Chroma.wxs`.
- [ ] Create `build-native.ps1`, producing `Chroma-Native-<version>-windows-x64.{msi,zip,sha256}` in `target`, with the same optional signing parameters as `build.ps1`. Sign only Chroma's own programs; Microsoft already signs its DLLs.
- [ ] The current build must not need WinUI: use `--exclude chroma-native` in `build.ps1` and in the `cargo build` line of `release-please.yml`, so a native build failure cannot block a Chroma release. Check that the payload list and names of the current packages are unchanged.
- [ ] Build both. Compare the two MSI databases: different UpgradeCode and ProductName, no shared component GUIDs, no `chroma-native` or WinUI file in the current one.
- [ ] Extract the native ZIP to a new folder. Check it holds everything the spec lists and that `chroma.exe` opens the native window, using the isolated build for any run.
- [ ] Installing, side-by-side use, tray opening and uninstall need a clean Windows account or VM. Report them as not run if none is available. Do not install on the user's account.
- [ ] Update the BookStack Chroma pages with results and limits. Then write the phase 2 plan. Record for phase 3: `native-v` tags, never marked latest.
