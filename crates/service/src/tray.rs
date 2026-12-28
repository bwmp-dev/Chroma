use crate::engine::Engine;
use crate::util::log;
use anyhow::Result;
use protocol::{Mode, Screenshot};
use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
pub struct Tray {
    icon: TrayIcon,
    pub save: MenuItem,
    shots: Vec<(MenuItem, Screenshot)>,
    pub open: MenuItem,
    pub quit: MenuItem,
}

impl Tray {
    pub fn new(modes: &[Mode]) -> Result<Self> {
        let save = MenuItem::new("Save clip", true, None);
        let open = MenuItem::new("Open Chroma", true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::new();
        menu.append_items(&[&open, &save])?;
        let mut shots = Vec::new();
        for (title, mode, save) in [
            ("Capture region", Mode::Region, false),
            ("Select window or control", Mode::Controls, false),
            ("Capture active window", Mode::Active, false),
            ("Save screenshot as PNG…", Mode::Region, true),
        ] {
            if modes.contains(&mode) {
                let item = MenuItem::new(title, true, None);
                menu.append(&item)?;
                shots.push((item, Screenshot { mode, save }));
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

    pub fn update(&self, engine: &Engine) {
        let status = engine.status();
        let config = engine.config();
        self.save.set_enabled(!config.screenshots_only);
        let tooltip = match status.error {
            _ if config.screenshots_only => "Chroma: Screenshots only".into(),
            Some(error) => format!("Chroma: {error}"),
            None => format!(
                "Chroma: last {}s ready ({})",
                config.replay_seconds, config.hotkey
            ),
        };
        // Windows caps tray tooltips at 127 characters.
        let tooltip: String = tooltip.chars().take(127).collect();
        if let Err(e) = self.icon.set_tooltip(Some(tooltip)) {
            log(&format!("tray: setting tooltip failed: {e}"));
        }
    }
}

/// A red record dot, drawn at runtime so the binary needs no image assets.
fn tray_icon_image() -> Result<Icon> {
    const SIZE: u32 = 32;
    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    let center = (SIZE as f32 - 1.0) / 2.0;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let distance = ((x as f32 - center).powi(2) + (y as f32 - center).powi(2)).sqrt();
            let alpha = (11.5 - distance).clamp(0.0, 1.0);
            rgba.extend_from_slice(&[230, 57, 70, (alpha * 255.0) as u8]);
        }
    }
    Ok(Icon::from_rgba(rgba, SIZE, SIZE)?)
}
