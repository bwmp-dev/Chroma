use anyhow::{Context, Result, ensure};
use chroma_core::Screenshots;
use protocol::{Frame, Mode, Screenshot};
use std::path::PathBuf;
use std::process::Command;

fn executable(variable: &str, name: &str) -> Result<PathBuf> {
    if let Some(value) = std::env::var_os(variable) {
        let path = PathBuf::from(value);
        ensure!(
            path.is_absolute(),
            "{variable} must be an absolute executable path"
        );
        Ok(path)
    } else {
        Ok(std::env::current_exe()?
            .with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
    }
}

fn launch(mut command: Command) -> Result<()> {
    let child = command
        .spawn()
        .with_context(|| format!("starting {}", command.get_program().to_string_lossy()))?;
    #[cfg(unix)]
    std::thread::Builder::new()
        .name("ui-wait".into())
        .spawn(move || {
            let mut child = child;
            match child.wait() {
                Ok(status) if status.success() => {}
                Ok(status) => crate::util::log(&format!("UI exited with {status}")),
                Err(error) => crate::util::log(&format!("waiting for UI: {error}")),
            }
        })?;
    #[cfg(windows)]
    drop(child);
    Ok(())
}

#[cfg(all(feature = "tray", any(windows, target_os = "linux")))]
pub fn open_manager() {
    let result = (|| {
        #[cfg(target_os = "linux")]
        if std::env::var_os("CHROMA_UI").is_none()
            && let Some(image) = protocol::appimage_path()
        {
            return launch(Command::new(image));
        }
        launch(Command::new(executable("CHROMA_UI", "chroma")?))
    })();
    if let Err(error) = result {
        crate::util::log(&format!("opening Chroma: {error:#}"));
    }
}

pub struct Desktop {
    overlay: PathBuf,
    raw: bool,
}

impl Desktop {
    pub fn new() -> Result<Self> {
        #[cfg(target_os = "linux")]
        let raw = !crate::target::wayland() && std::env::var_os("DISPLAY").is_some();
        #[cfg(not(target_os = "linux"))]
        let raw = cfg!(windows);
        Ok(Self {
            overlay: executable("CHROMA_OVERLAY", "chroma-overlay")?,
            raw,
        })
    }
}

impl Screenshots for Desktop {
    fn modes(&self) -> &[Mode] {
        if !self.overlay.is_file() {
            return &[];
        }
        if self.raw {
            &[Mode::Region, Mode::Controls, Mode::Active]
        } else {
            &[Mode::Region]
        }
    }

    fn has_desktop_frame(&self) -> bool {
        self.raw
    }

    fn desktop_frame(&self) -> Result<Frame> {
        ensure!(self.raw, "Desktop access requires a system picker");
        #[cfg(any(windows, target_os = "linux"))]
        return crate::capture::desktop();
        #[cfg(not(any(windows, target_os = "linux")))]
        anyhow::bail!("No raw desktop backend for this platform")
    }

    fn start(&self, shot: Screenshot) -> Result<()> {
        let mut command = Command::new(&self.overlay);
        command.arg(match shot.mode {
            Mode::Region => "region",
            Mode::Controls => "controls",
            Mode::Active => "active",
        });
        if shot.save {
            command.arg("--save");
        }
        launch(command)
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub fn take(service: &chroma_core::Service, mode: Mode, save: bool) {
    if let protocol::Response::Error(reason) =
        service.handle(protocol::Request::Screenshot(Screenshot { mode, save }))
    {
        crate::util::log(&format!("screenshot: {reason}"));
    }
}
