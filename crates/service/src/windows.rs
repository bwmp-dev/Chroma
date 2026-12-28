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
    DispatchMessageW, GetMessageW, MB_ICONERROR, MB_ICONHAND, MB_OK, MSG, MessageBoxW,
    PostThreadMessageW, TranslateMessage, WM_HOTKEY, WM_TIMER,
};
use windows::core::HSTRING;

use crate::com::ComThread;
use crate::engine::Engine;
use crate::hotkey::Hotkey;
use crate::util::log;
use crate::{ipc, notify, voice};

const HOTKEY_ID: i32 = 1;
const SCREEN_IDS: [i32; 3] = [2, 3, 4];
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
    register_shortcuts(&engine, modes);
    {
        let service = service.clone();
        thread::Builder::new()
            .name("ipc".into())
            .spawn(move || listener.serve(service))?;
    }

    #[cfg(feature = "tray")]
    let tray = match Tray::new(service.screenshots.modes()) {
        Ok(tray) => Some(tray),
        Err(error) => {
            log(&format!("tray unavailable: {error:#}"));
            None
        }
    };
    #[cfg(feature = "tray")]
    if let Some(tray) = &tray {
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
                    .is_some_and(|watch| watch.tick(msg.hwnd.0, &engine)) => {}
            WM_HOTKEY if msg.wParam.0 == HOTKEY_ID as usize => {
                save_clip_async(engine.clone(), None)
            }
            WM_HOTKEY => {
                if let Some(index) = SCREEN_IDS
                    .iter()
                    .position(|id| *id as usize == msg.wParam.0)
                {
                    screenshots::take(&service, protocol::SCREENSHOT_MODES[index], false);
                }
            }
            voice::WM_VOICE_CLIP => {
                if last_voice_clip.is_none_or(|at| at.elapsed() >= VOICE_COOLDOWN) {
                    last_voice_clip = Some(Instant::now());
                    let seconds = Some(msg.wParam.0 as u32).filter(|&s| s > 0);
                    save_clip_async(engine.clone(), seconds);
                }
            }
            ipc::WM_CONFIG_CHANGED => {
                unsafe { UnregisterHotKey(None, HOTKEY_ID).ok() };
                for id in SCREEN_IDS {
                    unsafe { UnregisterHotKey(None, id).ok() };
                }
                register_shortcuts(&engine, modes);
                if engine.replay_enabled()
                    && engine.config().notify_on_save
                    && let Err(e) = notify::register()
                {
                    log(&format!("notifications unavailable: {e:#}"));
                }
                #[cfg(feature = "tray")]
                if let Some(tray) = &tray {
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

fn register_shortcuts(engine: &Engine, modes: &[Mode]) {
    let mut failed = Vec::new();
    let mut register = |id, text: &str, parsed: Result<Hotkey>| {
        let result = parsed.and_then(|key| {
            Ok(unsafe { RegisterHotKey(None, id, key.modifiers | MOD_NOREPEAT, key.vk) }?)
        });
        if let Err(e) = result {
            log(&format!("hotkey \"{text}\" could not be registered: {e:#}"));
            failed.push(text.to_owned());
        }
    };
    let config = engine.config();
    for ((id, mode), key) in SCREEN_IDS
        .into_iter()
        .zip(protocol::SCREENSHOT_MODES)
        .zip(&config.screenshot_hotkeys)
    {
        if modes.contains(&mode) {
            register(id, key, Hotkey::parse(key));
        }
    }
    if !config.screenshots_only {
        register(HOTKEY_ID, &config.hotkey, Hotkey::parse(&config.hotkey));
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
}

fn save_clip_async(engine: Arc<Engine>, seconds: Option<u32>) {
    thread::spawn(move || {
        let beep = match engine.save_clip(seconds) {
            Ok(_) => MB_OK,
            Err(e) => {
                log(&format!("save failed: {e:#}"));
                MB_ICONHAND
            }
        };
        let _ = unsafe { MessageBeep(beep) };
    });
}
