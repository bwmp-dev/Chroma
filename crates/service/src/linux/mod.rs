mod hotkey;
pub(super) mod portal;

use crate::{replay::Recorder, screenshots};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::engine::Engine;
#[cfg(feature = "tray")]
use crate::tray::Tray;
use crate::util::log;
use crate::{ipc, target};
use anyhow::{Context, Result, bail};
use protocol::{Config, SourceChoice};
#[cfg(feature = "tray")]
use tray_icon::menu::MenuEvent;
#[cfg(feature = "tray")]
use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

static QUIT: AtomicBool = AtomicBool::new(false);
extern "C" fn quit_signal(_: libc::c_int) {
    QUIT.store(true, Ordering::Relaxed);
}

#[derive(Clone)]
pub enum Event {
    Save(Option<u32>),
    Record,
    Screenshot(protocol::Mode),
    SaveVoice(u32),
    ConfigChanged,
    Error(String),
}

pub fn validate(config: &Config) -> Result<()> {
    anyhow::ensure!(
        !config.capture_discord
            && (!config.capture_system_audio
                || config.audio_target == protocol::AudioTarget::Desktop),
        "Per-app audio is unavailable on Linux. Select desktop audio."
    );
    for text in config.hotkeys() {
        hotkey::parse(text).context("invalid hotkey")?;
    }
    // Per-game choices are dormant during portal capture and remain usable back on X11.
    Ok(())
}

pub fn validate_source(source: &SourceChoice) -> Result<()> {
    if target::wayland() && matches!(source, SourceChoice::Window(_)) {
        bail!("select a window in the Wayland desktop capture picker");
    }
    Ok(())
}

pub fn main() {
    if let Err(error) = run() {
        log(&format!("fatal: {error:#}"));
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let listener = match ipc::bind()? {
        ipc::Bind::Listening(listener) => listener,
        ipc::Bind::AlreadyRunning => return Ok(()),
    };
    unsafe {
        libc::signal(libc::SIGINT, quit_signal as *const () as libc::sighandler_t);
        libc::signal(
            libc::SIGTERM,
            quit_signal as *const () as libc::sighandler_t,
        );
    }
    let (events, receiver) = mpsc::channel();
    let config = protocol::load_config()?;
    config.validate().map_err(anyhow::Error::msg)?;
    let engine = Arc::new(Engine::new(config, events.clone()));
    engine.clean_up_async();
    let stop = Arc::new(AtomicBool::new(false));
    let changed = events.clone();
    let service = Arc::new(chroma_core::Service {
        replay: Some(Box::new(Recorder {
            engine: engine.clone(),
            config_changed: Box::new(move || {
                changed.send(Event::ConfigChanged)?;
                Ok(())
            }),
        })),
        screenshots: Box::new(screenshots::Desktop::new({
            let engine = engine.clone();
            move || engine.clean_up_async()
        })?),
    });
    let server = {
        let (service, stop) = (service.clone(), stop.clone());
        thread::Builder::new()
            .name("ipc".into())
            .spawn(move || listener.serve(service, stop))?
    };
    #[cfg(feature = "tray")]
    let mut tray = match Tray::new(service.screenshots.modes()) {
        Ok(tray) => Some(tray),
        Err(error) => {
            log(&format!(
                "tray unavailable: {error:#}; the recorder remains accessible from the Chroma app"
            ));
            None
        }
    };
    let mut current_hotkey = engine.config();
    let mut hotkey =
        hotkey::Registration::start(&current_hotkey, events.clone(), service.screenshots.modes());
    let mut last_voice = None::<Instant>;
    #[cfg(feature = "tray")]
    let mut updated = Instant::now();
    while !QUIT.load(Ordering::Relaxed) {
        match receiver.recv_timeout(Duration::from_millis(25)) {
            Ok(Event::Screenshot(mode)) => screenshots::take(&service, mode, false),
            Ok(Event::Save(seconds)) => save(engine.clone(), seconds),
            Ok(Event::Record) => toggle_recording(engine.clone()),
            Ok(Event::SaveVoice(seconds))
                if last_voice.is_none_or(|time| time.elapsed() >= Duration::from_secs(3)) =>
            {
                last_voice = Some(Instant::now());
                save(engine.clone(), Some(seconds).filter(|seconds| *seconds > 0));
            }
            Ok(Event::ConfigChanged) => {
                let configured = engine.config();
                if configured.screenshots_only != current_hotkey.screenshots_only
                    || configured.save_shortcuts != current_hotkey.save_shortcuts
                    || !configured.hotkeys().eq(current_hotkey.hotkeys())
                {
                    drop(hotkey);
                    hotkey = hotkey::Registration::start(
                        &configured,
                        events.clone(),
                        service.screenshots.modes(),
                    );
                    current_hotkey = configured;
                }
            }
            Ok(Event::Error(error)) => log(&error),
            Ok(Event::SaveVoice(_)) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        hotkey.poll();
        #[cfg(feature = "tray")]
        if let Some(tray) = &mut tray {
            if updated.elapsed() >= Duration::from_secs(1) {
                tray.update(&engine);
                updated = Instant::now();
            }
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                if event.id == tray.save.id() {
                    save(engine.clone(), None);
                } else if event.id == tray.record.id() {
                    toggle_recording(engine.clone());
                } else if let Some(shot) = tray.screenshot(&event.id) {
                    screenshots::take(&service, shot.mode, shot.save);
                } else if event.id == tray.open.id() {
                    screenshots::open_manager();
                } else if event.id == tray.quit.id() {
                    QUIT.store(true, Ordering::Relaxed);
                }
            }
            while let Ok(event) = TrayIconEvent::receiver().try_recv() {
                if matches!(
                    event,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    }
                ) {
                    screenshots::open_manager();
                }
            }
        }
    }
    drop(hotkey);
    stop.store(true, Ordering::Relaxed);
    server
        .join()
        .map_err(|_| anyhow::anyhow!("IPC worker panicked"))??;
    engine.shutdown();
    Ok(())
}

fn save(engine: Arc<Engine>, seconds: Option<u32>) {
    thread::spawn(move || {
        if let Err(error) = engine.save_clip(seconds) {
            log(&format!("save failed: {error:#}"));
        }
    });
}

fn toggle_recording(engine: Arc<Engine>) {
    thread::spawn(move || {
        if let Err(error) = engine.toggle_recording() {
            log(&format!("recording to a file failed: {error:#}"));
        }
    });
}
