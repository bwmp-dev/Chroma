use crate::engine::Engine;
use crate::util::log;
use anyhow::Result;
use image::{DynamicImage, codecs::png::PngDecoder};
use protocol::{Mode, Screenshot};
use std::io::Cursor;
use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

const START_RECORDING: &str = "Start recording";

pub struct Tray {
    icon: TrayIcon,
    pub save: MenuItem,
    pub record: MenuItem,
    /// The last status shown, as every change makes the system redraw.
    shown: Option<(String, String)>,
    shots: Vec<(MenuItem, Screenshot)>,
    pub open: MenuItem,
    pub quit: MenuItem,
}

impl Tray {
    pub fn new(modes: &[Mode]) -> Result<Self> {
        let save = MenuItem::new("Save clip", true, None);
        let record = MenuItem::new(START_RECORDING, true, None);
        let open = MenuItem::new("Open Chroma", true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::new();
        menu.append_items(&[&open, &save, &record])?;
        let mut shots = Vec::new();
        for (title, mode, save, delay_seconds) in [
            ("Capture region", Mode::Region, false, 0),
            ("Capture region in 5 seconds", Mode::Region, false, 5),
            ("Capture last region", Mode::LastRegion, false, 0),
            ("Capture full screen", Mode::FullScreen, false, 0),
            ("Select window or control", Mode::Controls, false, 0),
            ("Capture active window", Mode::Active, false, 0),
            ("Save screenshot as PNG…", Mode::Region, true, 0),
        ] {
            if modes.contains(&mode) {
                let item = MenuItem::new(title, true, None);
                menu.append(&item)?;
                shots.push((
                    item,
                    Screenshot {
                        mode,
                        save,
                        delay_seconds,
                    },
                ));
            }
        }
        menu.append_items(&[&PredefinedMenuItem::separator(), &quit])?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_icon(tray_icon_image()?)
            .with_tooltip("Chroma")
            .build()?;
        Ok(Self {
            icon,
            shots,
            save,
            record,
            shown: None,
            open,
            quit,
        })
    }

    pub fn screenshot(&self, id: &tray_icon::menu::MenuId) -> Option<Screenshot> {
        self.shots
            .iter()
            .find(|(item, _)| item.id() == id)
            .map(|(_, shot)| *shot)
    }

    pub fn update(&mut self, engine: &Engine) {
        let status = engine.status();
        let config = engine.config();
        self.save.set_enabled(!config.screenshots_only);
        self.record.set_enabled(!config.screenshots_only);
        let recorded = status
            .file_recording
            .map(|recording| elapsed(recording.seconds));
        let action = recorded.as_ref().map_or_else(
            || START_RECORDING.to_owned(),
            |time| format!("Stop recording ({time})"),
        );
        let tooltip = match (status.error, recorded) {
            _ if config.screenshots_only => "Chroma: Screenshots only".into(),
            (Some(error), _) => format!("Chroma: {error}"),
            (None, Some(time)) => format!("Chroma: recording to a file, {time}"),
            (None, None) => format!(
                "Chroma: last {}s ready ({})",
                config.replay_seconds, config.hotkey
            ),
        };
        // Windows caps tray tooltips at 127 characters.
        let tooltip: String = tooltip.chars().take(127).collect();
        let shown = Some((action, tooltip));
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        let Some((action, tooltip)) = &self.shown else {
            return;
        };
        self.record.set_text(action);
        if let Err(e) = self.icon.set_tooltip(Some(tooltip)) {
            log(&format!("tray: setting tooltip failed: {e}"));
        }
    }
}

/// `m:ss`, or `h:mm:ss` from an hour on.
fn elapsed(seconds: f32) -> String {
    let total = seconds as u64;
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn tray_icon_image() -> Result<Icon> {
    let icon = include_bytes!("../../../assets/chroma-small.png");
    // Naming the decoder keeps the formats other crates enable in `image` out of the recorder.
    let pixels = DynamicImage::from_decoder(PngDecoder::new(Cursor::new(icon))?)?.into_rgba8();
    let (width, height) = pixels.dimensions();
    Ok(Icon::from_rgba(pixels.into_raw(), width, height)?)
}
