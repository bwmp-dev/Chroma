# Chroma Native GNOME Library Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `chroma-native` on Linux opens a GNOME window with the same library, clip actions, recorder commands and two settings as the Windows window has today.

**Architecture:** The toolkit-neutral part of the Windows library state moves to the shared crate, so both windows follow the same scan, favorite, rename and delete rules. The GNOME window is GTK 4 and libadwaita used directly from Rust. Slow work runs with `gio::spawn_blocking`, and results return to the main thread.

**Tech Stack:** Rust 1.100.1, `gtk4` 0.11 (feature `v4_14`), `libadwaita` 0.9 (feature `v1_5`), system GTK 4.14 and libadwaita 1.5.

**Spec:** `docs/superpowers/specs/2026-12-27-native-interfaces-design.md`. On 27 December 2026 the owner moved the GNOME library ahead of the Windows detail page.

## Global Constraints

- Follow GNOME Settings: libadwaita sidebar, header bars, boxed lists, standard spacing and icons, system light or dark mode and accent color. No custom colors, no Chroma branding colors, no emoji icons.
- Must build and run with GTK 4.14 and libadwaita 1.5.0. No newer API.
- Windows behavior, look and package do not change. The current app does not change.
- GTK dependencies are Linux-only. Shared crates gain no UI dependency.
- App name `Chroma Native`, application ID `dev.bwmp.ChromaNative`, startup entry name `Chroma Native`.
- The interface thread never reads files or waits for the recorder.
- No commits; tasks are recorded as tree snapshots.
- No packaging, detail page, or further settings in this plan. `Open` uses the default app.

## Review Focus

- A file is renamed or deleted elsewhere while its menu or dialog is open: the action refuses or acts on that same file, never a neighbor. (Task 3)
- The recorder is stuck or absent: the window opens, the library loads from the saved config, and refreshes continue. (Tasks 1 and 2)
- Titles with `&`, `<`, non-Latin text or invalid UTF-8 file names show as text, never as markup or a crash. (Task 3)
- The window is narrowed to phone width: the sidebar collapses, and every command stays reachable. (Task 2)
- 1,000 or more clips: scrolling stays smooth and memory bounded. (Task 3)

---

### Task 1: Shared library session

**Files:** Create `crates/library/src/session.rs`. Modify `crates/library/src/lib.rs`, `crates/native/src/windows/{library,shell,dialogs}.rs`.

**Interfaces — Produces:** `session::Session` holding config, scans, contents, favorites with queued changes, rename and delete ordering, games, filter, query and the shown groups; `session::{Event, Work, Scan, ClipAction, existing}`; `Session::handle(Event) -> Vec<Work>`; accessors for what a window needs to draw. `Work` covers `ReadConfig, ReadSavedConfig, Wait, ShowFolder, Scan, SaveFavorite, Open, Copy, Reveal, Rename, Delete, Notify`. `session::run(Work) -> Option<Event>` performs the blocking kinds, so both windows call the same code. A way to learn that the shown clips changed, that a clip was renamed (old, new) or removed, so a window can keep its own selection, thumbnails and scroll position.

- [ ] Move the state and its existing tests. Columns, rows, viewport, thumbnails, focus, scrolling and everything using a `windows_reactor` type stay in the Windows module.
- [ ] Add tests for any rule that was only covered through Windows types. Test count must not fall.
- [ ] Run all tests, Clippy on Windows and WSL. Do one short isolated Windows run: open, search, favorite, rename, delete, game filter.

### Task 2: GNOME window

**Files:** Create `crates/native/src/gnome/{mod,window,recorder,settings}.rs`. Modify `crates/native/Cargo.toml`, `src/main.rs`.

**Interfaces — Consumes:** `library::recorder`, `platform::{autostart_enabled, set_autostart}`, `Session`. **Produces:** a window with a content area per page and `show_toast(&str)`, `show_error(key, &str)`.

- [ ] `adw::Application`, single instance; a second launch raises the window. Default size 1100 by 720, minimum 360 by 400.
- [ ] `AdwNavigationSplitView` that collapses below 600sp. Sidebar like GNOME Settings: search button in its header bar opening a search entry, then Library, Clips, Screenshots, Favorites, and Settings apart at the end, with symbolic icons.
- [ ] Content header bar: page title, `Start Recorder` or `Save Clip`, a screenshot menu with only supported modes, and a main menu with Keyboard Shortcuts and About. On Settings the recorder commands are hidden. Query status once a second, never overlapping. When narrow, commands move to a bottom bar.
- [ ] Results use toasts. Failures use an `AdwBanner` that stays until dismissed or the same action succeeds.
- [ ] Settings: `AdwPreferencesPage` with `Start at Login` as a switch row and `Clips Folder` as an action row with its path and an open button. GNOME header capitalization for labels.
- [ ] Test state rules without a display. Capture the window under Xvfb in light and dark, wide and narrow, normal and high contrast, and compare with GNOME Settings' layout.

### Task 3: GNOME library and actions

**Files:** Create `crates/native/src/gnome/{library,card,dialogs}.rs`. Modify `window.rs`.

**Interfaces — Consumes:** `Session`, `browse::{rows, columns, step}`, `thumbnail::load`.

- [ ] Show days as headings over rows of cards in a virtualized `GtkListView`, using `browse::rows`. Cards use libadwaita's `card` style: picture, title, size, duration for clips, and a favorite toggle. Keep the scroll position and focus across refreshes; update changed rows only, not the whole model.
- [ ] Load one 400 px thumbnail at a time, nearest to the visible part first. Hold at most 600.
- [ ] `AdwStatusPage` for loading, no clips with the configured shortcut, no search results, missing folder with its path, and failure with its reason. Offer a game filter in the header bar when there is more than one game.
- [ ] Double-click or Enter opens. Right-click, Menu and Shift+F10 open a menu: Open, Copy, Show in Files, Rename…, Move to Trash. The menu keeps the path of the clip it was opened for.
- [ ] Rename and delete use `AdwAlertDialog`. Rename preselects the title and stays open with the reason after an error. Delete asks `Move "{title}" to the Trash?` with Cancel as default.
- [ ] Keys as on Windows: arrows, Enter, Delete, F2, Ctrl+C, Ctrl+F, Ctrl+comma, plus Ctrl+Q and Ctrl+?. None act while typing in search or a dialog. Focus returns to the card, or its neighbor after a delete.
- [ ] Test under Xvfb with real pointer and key input on disposable files in an isolated HOME: every action by mouse and keyboard, outside deletion before rename, 1,000 images, corrupt files, awkward names. Capture light, dark and narrow views.
