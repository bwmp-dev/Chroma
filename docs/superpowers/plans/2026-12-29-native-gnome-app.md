# Chroma Native for GNOME: Remaining Features and Packaging Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give Chroma Native on Linux the clip page, settings, setup, source choice, hover previews, packages, update checks and release jobs that the Windows version has.

**Architecture:** The Windows state machines (`Event` in, `Work` out) move to `crates/native/src/shared`, with their tests, and drive both windows. Each platform keeps only its views, dialogs and timers. The GNOME settings are described as plain rows, and one renderer updates the matching widgets in place so that typing and focus survive.

**Tech Stack:** Rust 2024, `gtk4` 0.11 (`v4_14`), `libadwaita` 0.9 (`v1_5`), GStreamer through `media`, `dpkg-deb`, GitHub Actions.

**Spec:** `docs/superpowers/specs/2026-12-27-native-interfaces-design.md`

## Global Constraints

- Build and run with GTK 4.14 and libadwaita 1.5.0; use no newer API.
- GTK dependencies stay Linux-only. The shared crates gain no UI dependency.
- App name `Chroma Native`, ID `dev.bwmp.ChromaNative`, autostart name `Chroma Native`.
- Follow GNOME Settings: sidebar, header bars, boxed lists, system light/dark and accent colors, header capitalization. No Chroma brand colors.
- The interface thread never reads files, contacts a service or waits for the recorder.
- Behavior, look and package of Chroma Native for Windows and of the current app do not change.
- Neither app mentions, starts or updates the other.
- Release assets are named `Chroma-Native-<version>-<platform>`. Native drafts are published only through `publish-native.yml`, never as latest.

## Review Focus

- A result for a clip that is no longer open must not change the page of the one that is.
- Typing in a settings box must not lose the focus, the cursor or characters when a reply arrives.
- Closing the window or changing pages with unsaved marks, a running export or pending settings asks first.
- A missing `ffmpeg`, Secret Service or clipboard helper gives a readable error, and nothing hangs.
- The package installs beside the current app without a shared file.

---

### Task 1: Shared state

**Files:** create `crates/native/src/shared/{mod,image,details,annotate,mixer,share,timeline,hover,source}.rs` and `shared/settings/{mod,audio,capture,games,saving,setup,sharing,update,voice}.rs`; reduce the same files under `windows/` to views.

**Interfaces:** Produces `shared::details::{Details, Event, Work, Loaded}`, `shared::settings::{Settings, Event, Work, Form, Section}`, `annotate::run(output, picture, clip, choose)`, `settings::run(work, app, choose)` where `choose: impl FnOnce(Choose) -> Option<PathBuf>`, and `image::Thumbnail` (a decoded picture each toolkit can draw).

- [x] Move the code and its tests; the views read the state's fields.
- [x] `ElementRef`s move from the state to the Windows views.
- [x] `library::{audio_test, update}`, `platform::copy_text` and `platform::copy_image` work on Linux; `update::check` there offers only the release page.
- [x] The same tests pass on Windows and now also on Linux. Clippy passes on both.

### Task 2: Clip page with playback

**Files:** create `gnome/details.rs`, `gnome/picture.rs`; modify `gnome/window.rs`, `gnome/keys.rs`.

- [x] Opening a card shows the page in the content pane with a Back button; `Open in Default App` stays in the menu.
- [x] Picture, play/pause, position, time, details, Favorite, Copy, Rename, Reveal, Delete; Space, Left/Right, F2, Delete, Ctrl+C and Escape.
- [x] Rename and Delete release the file first.

### Task 3: Trimming

**Files:** create `gnome/timeline.rs`.

- [x] A filmstrip widget with two draggable handles that are also reachable by keyboard and named for assistive technology, start and end times to type, Cancel and Save Copy.

### Task 4: Audio levels and sharing

**Files:** create `gnome/mixer.rs`, `gnome/share.rs`; Linux keyring in `overlay/src/upload/credentials`.

- [x] A popover with a level and mute button for each track; Discord copies, uploads, progress and Cancel.
- [x] A twink.forsale key is kept in the Secret Service, never in a file.

### Task 5: Annotation

**Files:** create `gnome/annotate.rs`.

- [x] Every tool of `TOOLS`, colors, text entry, undo and redo, Save Copy, Save As, Copy and Upload with marks.

### Task 6: Settings

**Files:** create `gnome/settings/{mod,rows,...}.rs`; replace `gnome/settings.rs`.

- [x] Eight sections as subpages, changes that apply at once or wait for Apply, errors beside their rows, live audio levels, shortcut recording, games with icons, upload history, system check.
- [x] Test: updating a section with the same rows keeps the widgets.

### Task 7: Setup, source and hover previews

- [x] The three setup steps open when there is no config file. Source menu in the header. Previews respect `gtk-enable-animations`.

### Task 8: Packages, updates and release jobs

**Files:** create `installer/linux/{package.sh,dev.bwmp.ChromaNative.desktop,dev.bwmp.ChromaNative.metainfo.xml}`; modify both workflows.

- [x] A `.deb` for Ubuntu 24.04 and newer that installs under `/usr/lib/chroma-native`, and a `.tar.gz` of the same files.
- [x] Release Please builds and attaches them with a checksum file; `publish-native.yml` checks both platforms.

### Task 9: Whole-app check

- [x] All tests, Clippy and formatting on both systems, screenshots of each page in light, dark, narrow and high contrast, one independent review, and the BookStack handoff page.
