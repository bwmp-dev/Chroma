#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod audio;
#[cfg(any(windows, target_os = "linux"))]
mod buffer;
#[cfg(any(windows, target_os = "linux"))]
mod cleanup;
#[cfg(windows)]
mod com;
#[cfg_attr(target_os = "linux", path = "linux/devices.rs")]
#[cfg(any(windows, target_os = "linux"))]
mod devices;
#[cfg_attr(target_os = "linux", path = "linux/diagnostics.rs")]
#[cfg(any(windows, target_os = "linux"))]
mod diagnostics;
#[cfg(any(windows, target_os = "linux"))]
mod engine;
#[cfg(windows)]
mod hotkey;
#[cfg_attr(unix, path = "unix_ipc.rs")]
mod ipc;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(windows, target_os = "linux"))]
mod mux;
#[cfg_attr(target_os = "linux", path = "linux/notify.rs")]
#[cfg(any(windows, target_os = "linux"))]
mod notify;
#[cfg_attr(target_os = "linux", path = "linux/capture.rs")]
#[cfg(any(windows, target_os = "linux"))]
mod pipeline;
#[cfg_attr(target_os = "linux", path = "linux/target.rs")]
#[cfg(any(windows, target_os = "linux"))]
mod target;
#[cfg(any(windows, target_os = "linux"))]
mod thumbnail;
#[cfg(all(feature = "tray", any(windows, target_os = "linux")))]
mod tray;
#[cfg_attr(target_os = "linux", path = "linux/util.rs")]
#[cfg(any(windows, target_os = "linux"))]
mod util;
#[cfg(windows)]
mod video;
#[cfg_attr(target_os = "linux", path = "linux/voice.rs")]
#[cfg(any(windows, target_os = "linux"))]
mod voice;
#[cfg(windows)]
mod windows;

#[cfg(any(windows, target_os = "linux"))]
mod capture;
#[cfg(any(windows, target_os = "linux"))]
mod discovery;
#[cfg(any(windows, target_os = "linux"))]
mod recording;
#[cfg(any(windows, target_os = "linux"))]
mod replay;
mod screenshots;
#[cfg_attr(target_os = "linux", path = "linux/sound.rs")]
#[cfg(any(windows, target_os = "linux"))]
mod sound;

#[cfg(not(any(windows, target_os = "linux")))]
mod util {
    pub fn log(message: &str) {
        eprintln!("{message}");
    }
}

fn main() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
        };
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let screenshots = match args.as_slice() {
        [] => !cfg!(any(windows, target_os = "linux")),
        [flag] if flag == "--screenshots-only" => true,
        _ => {
            eprintln!(
                "Usage: chroma-service [--screenshots-only]. Use chroma-ctl for capture commands."
            );
            std::process::exit(2);
        }
    };
    if screenshots {
        if let Err(error) = screenshots_only() {
            util::log(&format!("Chroma service: {error:#}"));
            std::process::exit(1);
        }
        return;
    }
    #[cfg(windows)]
    windows::main();
    #[cfg(target_os = "linux")]
    linux::main();
}

fn screenshots_only() -> anyhow::Result<()> {
    let ipc::Bind::Listening(listener) = ipc::bind()? else {
        return Ok(());
    };
    let service = std::sync::Arc::new(chroma_core::Service {
        replay: None,
        screenshots: Box::new(screenshots::Desktop::new(|| {})?),
    });
    #[cfg(windows)]
    listener.serve(service);
    #[cfg(unix)]
    listener.serve(service, std::sync::Arc::default())?;
    Ok(())
}
