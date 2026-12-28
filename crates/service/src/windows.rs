mod recovery;
use crate::{replay::Recorder, screenshots};
use protocol::Mode;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[cfg(feature = "tray")]
use crate::tray::Tray;
use anyhow::{Context, Result};
#[cfg(feature = "tray")]
use tray_icon::menu::MenuEvent;
#[cfg(feature = "tray")]
use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};
use windows::Win32::Media::MediaFoundation::{
    MF_VERSION, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey};
#[cfg(feature = "tray")]
use windows::Win32::UI::WindowsAndMessaging::PostQuitMessage;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MB_ICONERROR, MB_ICONHAND, MSG, MessageBoxW, PostThreadMessageW,
    TranslateMessage, WM_HOTKEY, WM_TIMER,
};
use windows::core::HSTRING;

use crate::com::ComThread;
use crate::engine::Engine;
use crate::hotkey::Hotkey;
use crate::util::log;
use crate::{ipc, notify, voice};

/// What a registered shortcut does; its ID is its position, counted from one.
#[derive(Clone, Copy)]
enum Shortcut {
    Save(Option<u32>),
    Record,
    Screenshot(Mode),
}

/// Saying a phrase twice in a row ("clip that, clip that") should save one clip.
const VOICE_COOLDOWN: Duration = Duration::from_secs(3);

pub fn main() {
    if let Err(e) = run() {
        let message = format!("{e:#}");
        log(&format!("fatal: {message}"));
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(message),
                &HSTRING::from("Chroma recorder"),
                MB_ICONERROR,
            )
        };
    }
}

fn run() -> Result<()> {
    let _com = ComThread::sta()?;
    let listener = match ipc::bind()? {
        ipc::Bind::Listening(listener) => listener,
        ipc::Bind::AlreadyRunning => return Ok(()),
    };
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.context("starting Media Foundation")?;

    let config = protocol::load_config()
        .with_context(|| format!("reading {}", protocol::config_path().display()))?;
    config.validate().map_err(anyhow::Error::msg)?;
    if !config.screenshots_only
        && config.notify_on_save
        && let Err(e) = notify::register()
    {
        log(&format!("notifications unavailable: {e:#}"));
    }
    let main_thread = unsafe { GetCurrentThreadId() };
    let engine = Arc::new(Engine::new(config, main_thread));
    engine.clean_up_async();
    let service = Arc::new(chroma_core::Service {
        replay: Some(Box::new(Recorder {
            engine: engine.clone(),
            config_changed: Box::new(move || {
                unsafe {
                    PostThreadMessageW(
                        main_thread,
                        ipc::WM_CONFIG_CHANGED,
                        Default::default(),
                        Default::default(),
                    )?
                };
                Ok(())
            }),
        })),
        screenshots: Box::new(screenshots::Desktop::new({
            let engine = engine.clone();
            move || engine.clean_up_async()
        })?),
    });
    let modes = service.screenshots.modes();
    let mut shortcuts = register_shortcuts(&engine, modes);
    {
        let service = service.clone();
        thread::Builder::new()
            .name("ipc".into())
            .spawn(move || listener.serve(service))?;
    }

    #[cfg(feature = "tray")]
    let mut tray = match Tray::new(service.screenshots.modes()) {
        Ok(tray) => Some(tray),
        Err(error) => {
            log(&format!("tray unavailable: {error:#}"));
            None
        }
    };
    #[cfg(feature = "tray")]
    if let Some(tray) = &mut tray {
        tray.update(&engine);
    }
    let mut recovery = recovery::Recovery::new()
        .map_err(|e| log(&format!("automatic capture recovery unavailable: {e:#}")))
        .ok();
    let mut last_voice_clip: Option<Instant> = None;
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        match msg.message {
            WM_TIMER
                if recovery
                    .as_mut()
                    .is_some_and(|watch| watch.tick(msg.hwnd.0, &engine)) =>
            {
                #[cfg(feature = "tray")]
                if let Some(tray) = &mut tray {
                    tray.update(&engine);
                }
            }
            WM_HOTKEY => match msg.wParam.0.checked_sub(1).and_then(|i| shortcuts.get(i)) {
                Some(Shortcut::Save(seconds)) => save_clip_async(engine.clone(), *seconds),
                Some(Shortcut::Record) => toggle_recording_async(engine.clone()),
                Some(Shortcut::Screenshot(mode)) => screenshots::take(&service, *mode, false),
                None => {}
            },
            voice::WM_VOICE_CLIP => {
                if last_voice_clip.is_none_or(|at| at.elapsed() >= VOICE_COOLDOWN) {
                    last_voice_clip = Some(Instant::now());
                    let seconds = Some(msg.wParam.0 as u32).filter(|&s| s > 0);
                    save_clip_async(engine.clone(), seconds);
                }
            }
            ipc::WM_CONFIG_CHANGED => {
                for (id, _) in (1..).zip(&shortcuts) {
                    unsafe { UnregisterHotKey(None, id).ok() };
                }
                shortcuts = register_shortcuts(&engine, modes);
                if engine.replay_enabled()
                    && engine.config().notify_on_save
                    && let Err(e) = notify::register()
                {
                    log(&format!("notifications unavailable: {e:#}"));
                }
                #[cfg(feature = "tray")]
                if let Some(tray) = &mut tray {
                    tray.update(&engine);
                }
            }
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }

        #[cfg(feature = "tray")]
        if let Some(tray) = &tray {
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                if event.id == tray.save.id() {
                    save_clip_async(engine.clone(), None);
                } else if event.id == tray.record.id() {
                    toggle_recording_async(engine.clone());
                } else if let Some(shot) = tray.screenshot(&event.id) {
                    screenshots::take(&service, shot.mode, shot.save);
                } else if event.id == tray.open.id() {
                    screenshots::open_manager();
                } else if event.id == tray.quit.id() {
                    unsafe { PostQuitMessage(0) };
                }
            }
            while let Ok(event) = TrayIconEvent::receiver().try_recv() {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    screenshots::open_manager();
                }
            }
        }
    }

    engine.shutdown();
    unsafe { MFShutdown() }.context("stopping Media Foundation")?;
    Ok(())
}

fn register_shortcuts(engine: &Engine, modes: &[Mode]) -> Vec<Shortcut> {
    let config = engine.config();
    let mut keys: Vec<(&String, Shortcut)> = protocol::SCREENSHOT_MODES
        .into_iter()
        .zip(&config.screenshot_hotkeys)
        .filter(|(mode, _)| modes.contains(mode))
        .map(|(mode, key)| (key, Shortcut::Screenshot(mode)))
        .collect();
    if !config.screenshots_only {
        keys.push((&config.hotkey, Shortcut::Save(None)));
        keys.extend(
            config
                .save_shortcuts
                .iter()
                .map(|extra| (&extra.hotkey, Shortcut::Save(extra.seconds))),
        );
        keys.extend(
            config
                .record_hotkey
                .iter()
                .map(|key| (key, Shortcut::Record)),
        );
    }
    let mut failed = Vec::new();
    for (id, (text, _)) in (1..).zip(&keys) {
        let result = Hotkey::parse(text).and_then(|key| {
            Ok(unsafe { RegisterHotKey(None, id, key.modifiers | MOD_NOREPEAT, key.vk) }?)
        });
        if let Err(e) = result {
            log(&format!("hotkey \"{text}\" could not be registered: {e:#}"));
            failed.push(text.as_str());
        }
    }
    engine.set_hotkey_check(protocol::Check {
        name: "Keyboard shortcuts".into(),
        ok: failed.is_empty(),
        detail: if failed.is_empty() {
            "All configured shortcuts are registered.".into()
        } else {
            format!("Unavailable shortcuts: {}. Close other capture tools or change the shortcut, then restart the recorder.", failed.join(", "))
        },
    });
    keys.into_iter().map(|(_, shortcut)| shortcut).collect()
}

fn save_clip_async(engine: Arc<Engine>, seconds: Option<u32>) {
    thread::spawn(move || {
        if let Err(e) = engine.save_clip(seconds) {
            report_failure("save failed", &e);
        }
    });
}

fn toggle_recording_async(engine: Arc<Engine>) {
    thread::spawn(move || {
        if let Err(e) = engine.toggle_recording() {
            report_failure("recording to a file failed", &e);
        }
    });
}

fn report_failure(action: &str, error: &anyhow::Error) {
    log(&format!("{action}: {error:#}"));
    let _ = unsafe { MessageBeep(MB_ICONHAND) };
}
