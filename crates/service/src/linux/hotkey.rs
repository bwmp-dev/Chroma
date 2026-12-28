use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::Event;
use anyhow::Result;
use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
use futures_lite::StreamExt;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use protocol::Mode;

pub(super) fn parse(text: &str) -> Result<HotKey> {
    let key = protocol::canonical_hotkey(text).map_err(anyhow::Error::msg)?;
    Ok(key.replace("Win+", "Super+").parse()?)
}

pub struct Registration {
    native: Option<(GlobalHotKeyManager, Option<HotKey>)>,
    shots: Vec<(HotKey, Mode)>,
    worker: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    events: mpsc::Sender<Event>,
}

impl Registration {
    pub fn start(config: &protocol::Config, events: mpsc::Sender<Event>, modes: &[Mode]) -> Self {
        let mut registration = Self {
            native: None,
            shots: Vec::new(),
            worker: None,
            stop: Arc::new(AtomicBool::new(false)),
            events,
        };
        if !crate::target::wayland() {
            let result = (|| -> Result<_> {
                let manager = GlobalHotKeyManager::new()?;
                let hotkey = if config.screenshots_only {
                    None
                } else {
                    let key = parse(&config.hotkey)?;
                    manager.register(key)?;
                    Some(key)
                };
                for (mode, text) in protocol::SCREENSHOT_MODES
                    .into_iter()
                    .zip(&config.screenshot_hotkeys)
                {
                    if !modes.contains(&mode) {
                        continue;
                    }
                    let key = parse(text)?;
                    match manager.register(key) {
                        Ok(()) => registration.shots.push((key, mode)),
                        Err(error) => {
                            crate::util::log(&format!("{mode:?} shortcut unavailable: {error}"))
                        }
                    }
                }
                Ok((manager, hotkey))
            })();
            match result {
                Ok(native) => registration.native = Some(native),
                Err(error) => {
                    let _ = registration.events.send(Event::Error(format!(
                        "global hotkey unavailable: {error:#}"
                    )));
                }
            }
        } else {
            let (text, events, stop) = (
                (!config.screenshots_only).then(|| config.hotkey.clone()),
                registration.events.clone(),
                registration.stop.clone(),
            );
            let region = modes
                .contains(&Mode::Region)
                .then(|| config.screenshot_hotkeys[0].clone());
            let worker = thread::Builder::new()
                .name("global-shortcut".into())
                .spawn(move || {
                    let result = futures_lite::future::block_on(futures_lite::future::race(
                        portal(text.as_deref(), region.as_deref(), &events),
                        async {
                            while !stop.load(Ordering::Relaxed) {
                                async_io::Timer::after(Duration::from_millis(100)).await;
                            }
                            Ok(())
                        },
                    ));
                    if let Err(error) = result {
                        let _ = events.send(Event::Error(format!(
                            "global shortcut portal unavailable: {error:#}."
                        )));
                    }
                });
            match worker {
                Ok(worker) => registration.worker = Some(worker),
                Err(error) => {
                    let _ = registration.events.send(Event::Error(format!(
                        "starting global hotkey listener: {error}"
                    )));
                }
            }
        }
        registration
    }

    pub fn poll(&self) {
        while let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
            if event.state != HotKeyState::Pressed {
                continue;
            }
            if let Some((_, mode)) = self.shots.iter().find(|(key, _)| key.id() == event.id) {
                let _ = self.events.send(Event::Screenshot(*mode));
            } else if self
                .native
                .as_ref()
                .is_some_and(|(_, key)| key.is_some_and(|k| k.id() == event.id))
            {
                let _ = self.events.send(Event::Save);
            }
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some((manager, Some(hotkey))) = &self.native
            && let Err(error) = manager.unregister(*hotkey)
        {
            crate::util::log(&format!("unregistering hotkey: {error}"));
        }
        if let Some((manager, _)) = &self.native {
            for (key, _) in &self.shots {
                if let Err(error) = manager.unregister(*key) {
                    crate::util::log(&format!("unregistering screenshot shortcut: {error}"));
                }
            }
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn trigger(text: &str) -> Result<String> {
    let key = protocol::canonical_hotkey(text).map_err(anyhow::Error::msg)?;
    Ok(key
        .split('+')
        .map(|part| match part {
            "Ctrl" => "CTRL",
            "Alt" => "ALT",
            "Shift" => "SHIFT",
            "Win" => "LOGO",
            "PrintScreen" => "Print",
            "PageUp" => "Page_Up",
            "PageDown" => "Page_Down",
            "ScrollLock" => "Scroll_Lock",
            "home" => "Home",
            "end" => "End",
            "pause" => "Pause",
            _ => part,
        })
        .collect::<Vec<_>>()
        .join("+"))
}

async fn portal(
    text: Option<&str>,
    region: Option<&str>,
    events: &mpsc::Sender<Event>,
) -> Result<()> {
    let portal = GlobalShortcuts::new().await?;
    let session = Session(portal.create_session().await?);
    let session_path = serde_json::to_value(&session.0)?;
    let mut shortcuts = Vec::new();
    if let Some(key) = text {
        shortcuts.push(
            NewShortcut::new("save-clip", "Save replay clip")
                .preferred_trigger(trigger(key)?.as_str()),
        );
    }
    if let Some(key) = region {
        shortcuts.push(
            NewShortcut::new("region", "Capture screenshot")
                .preferred_trigger(trigger(key)?.as_str()),
        );
    }
    let mut activated = portal.receive_activated().await?;
    portal
        .bind_shortcuts(&session.0, &shortcuts, None)
        .await?
        .response()?;
    while let Some(event) = activated.next().await {
        if Some(event.session_handle().as_str()) == session_path.as_str() {
            match event.shortcut_id() {
                "save-clip" if text.is_some() => events.send(Event::Save)?,
                "region" if region.is_some() => events.send(Event::Screenshot(Mode::Region))?,
                _ => {}
            }
        }
    }
    Ok(())
}

struct Session(ashpd::desktop::Session<'static, GlobalShortcuts<'static>>);

impl Drop for Session {
    fn drop(&mut self) {
        if let Err(error) = futures_lite::future::block_on(self.0.close()) {
            crate::util::log(&format!("closing global shortcut session: {error}"));
        }
    }
}
