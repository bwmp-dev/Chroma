# Native Chroma apps for Windows and GNOME

Approved in conversation on 27 December 2026, then changed the same day: the owner does not want an interface people swap to, but "a separate thing you can install like a separate release". This version replaces the in-app switch. Items marked **(my call)** were decided while writing this up.

## Intent

Offer a separate Chroma app built from the operating system's own controls, for people who want Chroma to look and behave like part of their desktop. The current app stays as it is.

## Goals

- Everything the current interface does, on Windows with WinUI 3 and on Linux with GTK 4 and libadwaita.
- Native Chroma is its own download with its own installer, Start menu entry and releases. Neither app mentions, bundles or switches to the other.
- It is complete by itself: window, recorder, screenshot overlay and command-line tool.
- Installing, updating or removing one never changes the other's program files. Both can be installed **(my call)**.
- The current app's download, updates and behavior do not change.
- Native follows the system's light or dark mode and accent color, not Chroma's red, and uses native menus, dialogs and keyboard behavior.
- Both use the same clips, favorites and settings, so people can move over without setup. Only one recorder runs at a time, as today **(my call)**.

## Non-goals and anti-goals

- No KDE interface. No switch between the apps. No replacement or redesign of the current app. No change to the screenshot selection overlay.
- Must not become two diverging copies of the same file, recorder or library rules.

## Visual target

The owner asked on 27 December 2026 for the native interface to look like a native application such as Windows Settings.

- **Windows, following Windows 11 Settings:** Mica window background with content extending into the title bar; left navigation pane with search at its top and Segoe Fluent icons; large page title; content in a readable centered column on settings pages; options as full-width rows with icon, title, description and the control on the right; related options in expanders; standard WinUI type sizes, spacing, corner radii and theme colors.
- **GNOME, following GNOME Settings (my reading of the same request):** sidebar, header bars and boxed lists from libadwaita.
- The library uses the same frame, with a thumbnail grid using the full width.
- No Chroma branding colors, custom-drawn controls or decorative cards.

## What people see

- **Windows library:** navigation pane with search at the top, Library, Clips, Screenshots and Favorites, and Settings at the bottom; thumbnails grouped by day.
- **GNOME library:** sidebar with the same destinations, header bar with search and menu, thumbnails grouped by day.
- **Detail page:** playback, trimming, audio mixing, photo editing, sharing. Only the timeline and drawing canvas are custom.
- **Settings:** today's options, arranged like each system's settings pages.

## Approaches

| Approach | Trade-off |
|---|---|
| **WinUI 3 and GTK 4/libadwaita (chosen)** | Real system controls on both. Two new interfaces to maintain, so features can need building three times. |
| Qt/Kirigami for Linux | Right on Plasma, but harder to connect to Rust. Not chosen: GNOME picked. |
| One toolkit imitating both systems | One codebase, but not native controls, which is the point. |

For WinUI, use Microsoft's Rust library `windows-reactor` rather than C# **(my call)**: it calls Chroma's Rust code directly, with no .NET runtime or interop layer. It is a preview, so its version is pinned exactly. Its self-contained sample was built locally with Rust 1.100.1. The output directory, including the app and all language folders, was 65 MB. It includes an API for attaching a video swap chain, not yet tried with Chroma's player.

## Structure (my calls)

- One repository. A long-lived git branch would make every shared fix a merge, so the apps are separate packages and releases built from the same code.
- The app is named **Chroma Native** and installs to its own folder with its own installer identity. Its window program ships as `chroma.exe` in that folder, so the bundled recorder's tray menu opens it without changes.
- Native releases use `native-v` tags and are never marked latest, because the current app's updater reads the repository's latest release.
- A shared `chroma-library` crate holds file actions, library grouping, thumbnails and recorder status and commands. It has no UI dependency.
- One `chroma-native` program, WinUI on Windows and libadwaita on Linux.
- The WinUI runtime ships with Chroma. English resources only, matching the app.

## Delivery

Each phase gets its own plan:

1. Shared code, native Windows window and library, separate installer.
2. Windows detail page: playback, trim, mixer, photo editor, sharing.
3. Windows settings, first-run setup, recording source, hover previews, its own updates and release workflow.
4. GNOME app and its packaging.

On 27 December 2026 the owner asked for the GNOME library window next, so phase 4 starts with it before phase 2. The rest of the GNOME app and its packaging follow later.

Phase 1 and 2 builds are for testing. Nothing is published before phase 3, because until then the app cannot change most settings by itself.

## Left to the builder

Exact spacing, icon choice from the system icon set, and widget choice where the system offers equivalents.
