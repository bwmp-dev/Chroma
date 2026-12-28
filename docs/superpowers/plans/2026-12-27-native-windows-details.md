# Chroma Native Detail Page (Windows) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Opening a clip or screenshot in Chroma Native shows a native page with playback, trimming, audio levels, annotation and sharing, matching what the current app can do.

**Architecture:** Move the rules both apps need out of the GPUI views into the shared crates, leaving the current app's behavior unchanged. Native gets one Direct3D surface component, used for video and for the annotation canvas. Page state follows phase 1's pattern: a pure `handle(Event) -> Vec<Work>`, with work done in the background.

**Tech Stack:** Rust, `windows-reactor =0.101.0`, `windows` 0.62 (Direct3D 11, DXGI), existing `media` player and exporter, `chroma-overlay` drawing and upload code.

**Spec:** `docs/superpowers/specs/2026-12-27-native-interfaces-design.md`

## Global Constraints

- The page must look like part of Windows 11: standard controls, type sizes, spacing and theme colors. Only the timeline and the drawing canvas are custom.
- The current app keeps its behavior. Neither app mentions the other.
- Never change an original file except through rename, delete, or an audio change the user asked for. Trims, exports and annotated images are new files.
- No commits. Tasks are recorded as tree snapshots, as in phase 1.
- `rules.md` from phase 1 applies: never touch the user's running recorder, real config, clips or registry; UI checks use an isolated copy with a changed pipe name.
- Uploading in tests uses a local fake server or a stub. Never upload to the real service.
- Every control has an accessible name and works from the keyboard. Every wait and failure is visible.

## Review Focus

- The clip is deleted or renamed elsewhere while open: the page says it is gone and returns to the library; it never acts on another file. (Task 3)
- The user leaves, or opens another clip, while a frame, mix or export is running: a late result never lands on the wrong clip. (Tasks 3 and 5)
- The graphics device is lost (driver update, sleep, remote desktop): the surface is rebuilt and playback can continue. (Task 2)
- The user leaves the page or closes the window with unsaved annotations or an export running: they are asked first. (Tasks 5 and 6)
- A file has no audio, one mixed track, or cannot be decoded: the page still opens with name, delete and Show in Explorer working. (Task 3)

---

### Task 1: Shared editing rules

**Files:** Create `crates/library/src/editing.rs` and `crates/overlay/src/annotate.rs`. Modify `crates/desktop/src/details.rs`, `details/{mixer,photo}.rs` and the crates' manifests and `lib.rs`.

**Interfaces — Produces:**
- `library::editing`: `MIN_TRIM: f64`, `Sources { game, mic }` with `of` and `keep_after_toggle`, `saved_audio_names(&Path) -> Option<Vec<String>>`, `filmstrip_times(f64, &[f64]) -> Vec<f64>`, `set_edge(range: (f64, f64), start: bool, seconds: f64, duration: f64) -> (f64, f64)`, `channels(&[String]) -> Vec<(usize, String)>`, `mix(&Path, &[(usize, u32)]) -> anyhow::Result<TempDir>`, `encode_for_sharing(source, path, start, end, audio, available) -> anyhow::Result<()>`.
- `chroma_overlay::annotate`: `Editor { selection, .. }` with `new(RgbaImage)`, `press(Point, f32)`, `motion(Point)`, `release()`, `undo()`, `redo()`, `can_undo()`, `can_redo()`, `has_marks()`, `preview() -> RgbaImage`, `render() -> RgbaImage`; `TOOLS` with each tool's label and key.

- [ ] Move the existing tests with their code. Add `typed_edges_keep_the_shortest_range`: with a 10 s clip and range `(2, 5)`, start `9` gives `(4.9, 5)`, end `0` gives `(2, 2.1)`, end `99` gives `(2, 10)`.
- [ ] Add `cancelled_drag_can_be_undone_without_losing_earlier_marks` for `Editor`.
- [ ] Move the code. The GPUI views keep only layout, entities and coordinate conversion.
- [ ] Run the full test suite, Clippy and WSL Clippy. Open a clip and a screenshot in an isolated copy of the current app, then trim, change a level and annotate. Results must match the version before the move.

### Task 2: Drawing surface

**Files:** Create `crates/native/src/windows/surface.rs`. Modify `crates/native/Cargo.toml`.

**Interfaces — Produces:** `Surface` component with input `{ image: Option<Rc<Bgra>>, name: String }`, where `Bgra { width: u32, height: u32, pixels: Vec<u8> }`; pure `fit(image: (u32, u32), area: (f64, f64)) -> Placement` with `Placement::to_image(x, y) -> Option<Point>`.

**This task decides whether the approach works. Do it before any page work. If video cannot play smoothly here, stop and report the measurements instead of continuing.**

- [ ] Write failing tests for `fit`: a 1920x1080 image in 800x800 is centered at 800x450; a point in the empty bands returns `None`; corners map to the first and last pixel; an empty area returns no placement.
- [ ] Create a composition swap chain (`CreateSwapChainForComposition`, BGRA, flip model, two buffers) and attach it with `ElementRef<SwapChainPanel>::request_set_swap_chain`. Upload each image to a texture and draw it scaled. `windows` 0.62 and the reactor use different `windows-core` versions, so pass the COM pointer with `into_raw` and `from_raw`, transferring exactly one reference.
- [ ] Follow size and scale from `observe_surface_metrics`. Rebuild when the binding token changes or on `DXGI_ERROR_DEVICE_REMOVED` or `DEVICE_RESET`. Clear the swap chain when the component goes away.
- [ ] In a temporary harness, play a generated 1080p60 clip through `media::player::Player`. Record frames shown, dropped frames, longest gap and memory over 30 seconds, and after 20 opens and closes. Target: at least 95% of 60 fps frames, and no memory growth across opens.

### Task 3: Page and playback

**Files:** Create `crates/native/src/windows/details.rs`. Modify `shell.rs` and `library.rs`.

**Interfaces — Consumes:** `Surface`, `media::{trim::probe, frame::frame_at, player::Player}`. **Produces:** `Page::Details(PathBuf)`; `Details::handle(Event) -> Vec<Work>`; every `Work` result carries the clip's path and a generation number.

- [ ] Write failing tests: `late_result_for_another_clip_is_ignored`, `missing_file_closes_the_page`, `seeking_pauses_at_the_new_time`, `unreadable_clip_keeps_file_actions`.
- [ ] Double-click, Enter and Open in the menu show the page inside the same navigation frame. The menu gains `Open in default app`. The title bar's back button, Escape and Alt+Left return to the same scroll position, with the card focused.
- [ ] Layout: title with date and size; the picture filling the free space; under it play or pause, position slider and `0:12 / 1:30`; a `CommandBar` with Favorite, Copy, Share, Edit, and Rename, Show in Explorer and Delete in its overflow. Screenshots have no player row.
- [ ] Space plays and pauses, Left and Right seek 5 seconds, and shortcuts do nothing while a text field has focus. Drop the player before rename, delete or any audio change, because it holds the file open.
- [ ] Reuse phase 1's rename and delete dialogs. Follow the renamed file; return to the library after deleting.
- [ ] Run tests and Clippy. In an isolated copy, check a clip with separate tracks, one without audio, a corrupt MP4, a large PNG, and deleting the file from outside while it plays.

### Task 4: Trimming

**Files:** Create `crates/native/src/windows/timeline.rs`. Modify `details.rs`.

**Interfaces — Consumes:** `editing::{set_edge, filmstrip_times, MIN_TRIM}`, `media::trim::trim`. **Produces:** `Timeline` component with input `{ duration, range, position, frames, on_change: Callback<TimelineChange> }`, `TimelineChange { Start(f64), End(f64), Position(f64) }`.

- [ ] Write failing tests for a pure `nearest_handle(x, range, position, width)` and for `playback_stays_inside_the_range`.
- [ ] `Edit` opens a row below the picture with the frame strip, two handles, Start and End text boxes, the selected length, `Cancel` and an accent `Save copy`. Dragging shows the frame at the handle and captures the pointer.
- [ ] Handles are focusable sliders to assistive technology. Arrow keys move them 0.1 s, or 1 s with Shift. Unreadable typed times return to the last value.
- [ ] Saving creates `<name> trim.mp4` through `clips::sibling_path`, shows a bar with `Open`, and leaves the original unchanged. Compare its hash before and after.

### Task 5: Audio levels and sharing

**Files:** Create `crates/native/src/windows/{mixer,share}.rs`. Modify `details.rs`.

**Interfaces — Consumes:** `editing::{channels, mix, Sources, encode_for_sharing}`, `media::{trim::set_audio, export::export}`, `chroma_overlay::upload::Account`. **Produces:** `Exporting { target, progress: f32 }` in the page state.

- [ ] Write failing tests: `newer_level_change_replaces_an_older_mix`, `reset_uses_the_original_audio`, `sharing_waits_for_the_mix`, `leaving_during_an_export_asks_first`.
- [ ] A volume button opens a `Flyout` with one row per track: mute, name, slider from 0 to 200, percentage, and `Reset`. Wait 260 ms after the last change before mixing, then resume at the same position.
- [ ] Show the choice to leave game or microphone audio out of the file only where the current app does, with the same meaning.
- [ ] Share offers the current app's Discord size limits and `Upload to twink.forsale`. Show a progress bar in the page. Explain a missing upload account in plain words, without offering setup, which is phase 3. On success copy the file or link and say so.
- [ ] Test sharing with a stub. Check that a Discord copy is under its limit on a generated two-minute clip.

### Task 6: Annotating screenshots

**Files:** Create `crates/native/src/windows/annotate.rs`. Modify `details.rs`.

**Interfaces — Consumes:** `chroma_overlay::annotate::{Editor, TOOLS}`, `Surface`, `Placement::to_image`.

- [ ] Write failing tests: `press_outside_the_image_does_nothing`, `leaving_with_marks_asks_first`, `save_never_overwrites`.
- [ ] `Edit` on a screenshot shows a `CommandBar` of toggle buttons with labels in tooltips and today's keys (V, P, A, R, H, T, B), a color flyout with the existing colors, Undo, Redo, `Cancel` and an accent `Save copy`. Use Segoe Fluent icons.
- [ ] Draw on the scaled preview but keep marks in original pixels. Text is typed into a real text box over the canvas, so input methods and dead keys work.
- [ ] Copy, Save copy, Save as and Upload render at full size in the background. Save as uses the Windows file dialog.
- [ ] Compare the saved PNG with the current app's for the same marks: pixel for pixel equal. Confirm a redacted area is fully opaque.

### Task 7: Whole-page check

- [ ] Run tests, Clippy and WSL Clippy. Build both installers and compare the current app's package contents with phase 1's.
- [ ] In an isolated release copy: 10 clips opened in a row, a 30-minute clip, resizing during playback, minimizing and restoring, light and dark mode. Record what was not checked.
- [ ] Update the Chroma knowledge page. Then write the phase 3 plan: all settings, first-run setup, recording source, upload account, hover previews, native updates and releases (`native-v` tags, never marked latest, separate version and changelog paths).
