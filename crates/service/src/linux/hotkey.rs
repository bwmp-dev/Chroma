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
    native: Option<GlobalHotKeyManager>,
    keys: Vec<(HotKey, Event)>,
    worker: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    events: mpsc::Sender<Event>,
}

impl Registration {
    pub fn start(config: &protocol::Config, events: mpsc::Sender<Event>, modes: &[Mode]) -> Self {
        let mut registration = Self {
            native: None,
            keys: Vec::new(),
            worker: None,
            stop: Arc::new(AtomicBool::new(false)),
            events,
        };
        if !crate::target::wayland() {
            match GlobalHotKeyManager::new() {
                Ok(manager) => {
                    let mut shortcuts = recorder_shortcuts(config);
                    shortcuts.extend(
                        protocol::SCREENSHOT_MODES
                            .into_iter()
                            .zip(&config.screenshot_hotkeys)
                            .filter(|(mode, _)| modes.contains(mode))
                            .map(|(mode, key)| Shortcut {
                                id: String::new(),
                                description: format!("{mode:?} screenshot"),
                                key: key.clone(),
                                event: Event::Screenshot(mode),
                            }),
                    );
                    for shortcut in shortcuts {
                        let registered = parse(&shortcut.key)
                            .and_then(|key| Ok(manager.register(key).map(|()| key)?));
                        match registered {
                            Ok(key) => registration.keys.push((key, shortcut.event)),
                            Err(error) => {
                                let _ = registration.events.send(Event::Error(format!(
                                    "shortcut {} unavailable: {}: {error:#}",
                                    shortcut.key, shortcut.description
                                )));
                            }
                        }
                    }
                    registration.native = Some(manager);
                }
                Err(error) => {
                    let _ = registration.events.send(Event::Error(format!(
                        "global hotkey unavailable: {error:#}"
                    )));
                }
            }
        } else {
            let (events, stop) = (registration.events.clone(), registration.stop.clone());
            let mut shortcuts = recorder_shortcuts(config);
            if modes.contains(&Mode::Region) {
                shortcuts.push(Shortcut {
                    id: "region".into(),
                    description: "Capture screenshot".into(),
                    key: config.screenshot_hotkeys[0].clone(),
                    event: Event::Screenshot(Mode::Region),
                });
            }
            let worker = thread::Builder::new()
                .name("global-shortcut".into())
                .spawn(move || {
                    let result = futures_lite::future::block_on(futures_lite::future::race(
                        portal(&shortcuts, &events),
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
            if let Some((_, event)) = self.keys.iter().find(|(key, _)| key.id() == event.id) {
                let _ = self.events.send(event.clone());
            }
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(manager) = &self.native {
            for (key, _) in &self.keys {
                if let Err(error) = manager.unregister(*key) {
                    crate::util::log(&format!("unregistering shortcut: {error}"));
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

struct Shortcut {
    /// Desktops remember the keys chosen for each portal shortcut by this.
    id: String,
    description: String,
    key: String,
    event: Event,
}

fn recorder_shortcuts(config: &protocol::Config) -> Vec<Shortcut> {
    if config.screenshots_only {
        return Vec::new();
    }
    let mut shortcuts = vec![Shortcut {
        id: "save-clip".into(),
        description: "Save replay clip".into(),
        key: config.hotkey.clone(),
        event: Event::Save(None),
    }];
    for (number, extra) in (1..).zip(&config.save_shortcuts) {
        shortcuts.push(Shortcut {
            id: format!("save-clip-{number}"),
            description: extra.seconds.map_or_else(
                || "Save replay clip".into(),
                |seconds| format!("Save the last {seconds} seconds"),
            ),
            key: extra.hotkey.clone(),
            event: Event::Save(extra.seconds),
        });
    }
    if let Some(key) = &config.record_hotkey {
        shortcuts.push(Shortcut {
            id: "record".into(),
            description: "Start or stop recording to a file".into(),
            key: key.clone(),
            event: Event::Record,
        });
    }
    shortcuts
}

async fn portal(shortcuts: &[Shortcut], events: &mpsc::Sender<Event>) -> Result<()> {
    let portal = GlobalShortcuts::new().await?;
    let session = Session(portal.create_session().await?);
    let session_path = serde_json::to_value(&session.0)?;
    let bindings = shortcuts
        .iter()
        .map(|shortcut| {
            Ok(
                NewShortcut::new(shortcut.id.as_str(), shortcut.description.as_str())
                    .preferred_trigger(trigger(&shortcut.key)?.as_str()),
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let mut activated = portal.receive_activated().await?;
    portal
        .bind_shortcuts(&session.0, &bindings, None)
        .await?
        .response()?;
    while let Some(event) = activated.next().await {
        if Some(event.session_handle().as_str()) == session_path.as_str()
            && let Some(shortcut) = shortcuts
                .iter()
                .find(|shortcut| shortcut.id == event.shortcut_id())
        {
            events.send(shortcut.event.clone())?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{Config, SaveShortcut};

    #[test]
    fn every_recorder_shortcut_has_its_own_id_and_length() {
        let mut config = Config {
            record_hotkey: Some("Alt+F7".into()),
            save_shortcuts: [Some(30), None]
                .map(|seconds| SaveShortcut {
                    hotkey: "Alt+F8".into(),
                    seconds,
                })
                .into(),
            ..Config::default()
        };
        let shortcuts = recorder_shortcuts(&config);
        let ids: Vec<_> = shortcuts.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["save-clip", "save-clip-1", "save-clip-2", "record"]);
        assert!(matches!(shortcuts[1].event, Event::Save(Some(30))));
        assert!(matches!(shortcuts[3].event, Event::Record));
        config.screenshots_only = true;
        assert!(recorder_shortcuts(&config).is_empty());
    }
}
