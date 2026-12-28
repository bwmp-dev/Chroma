use anyhow::{Context, Result, ensure};
use chroma_core::Screenshots;
use protocol::{Frame, Mode, Screenshot};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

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

fn launch(mut command: Command, closed: impl FnOnce() + Send + 'static) -> Result<()> {
    let child = command
        .spawn()
        .with_context(|| format!("starting {}", command.get_program().to_string_lossy()))?;
    std::thread::Builder::new()
        .name("ui-wait".into())
        .spawn(move || {
            let mut child = child;
            match child.wait() {
                Ok(status) if status.success() => {}
                Ok(status) => crate::util::log(&format!("UI exited with {status}")),
                Err(error) => crate::util::log(&format!("waiting for UI: {error}")),
            }
            closed();
        })?;
    Ok(())
}

#[cfg(all(feature = "tray", any(windows, target_os = "linux")))]
pub fn open_manager() {
    let result = (|| {
        #[cfg(target_os = "linux")]
        if std::env::var_os("CHROMA_UI").is_none()
            && let Some(image) = protocol::appimage_path()
        {
            return launch(Command::new(image), || {});
        }
        launch(Command::new(executable("CHROMA_UI", "chroma")?), || {})
    })();
    if let Err(error) = result {
        crate::util::log(&format!("opening Chroma: {error:#}"));
    }
}

pub struct Desktop {
    overlay: PathBuf,
    raw: bool,
    closed: Arc<dyn Fn() + Send + Sync>,
}

impl Desktop {
    /// `closed` runs whenever a screenshot is done, when it may have been added to the library.
    pub fn new(closed: impl Fn() + Send + Sync + 'static) -> Result<Self> {
        #[cfg(target_os = "linux")]
        let raw = !crate::target::wayland() && std::env::var_os("DISPLAY").is_some();
        #[cfg(not(target_os = "linux"))]
        let raw = cfg!(windows);
        Ok(Self {
            overlay: executable("CHROMA_OVERLAY", "chroma-overlay")?,
            raw,
            closed: Arc::new(closed),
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
        let closed = self.closed.clone();
        launch(command, move || closed())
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

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests {
    use super::*;
    use crate::{cleanup, engine::Engine};
    use protocol::Config;
    use std::time::{Duration, Instant};

    #[test]
    fn limits_apply_to_a_kept_screenshot_once_the_overlay_closes() {
        let dir = std::env::temp_dir().join(format!("chroma-kept-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let config = Config {
            screenshots_only: true,
            keep_screenshots: true,
            cleanup_max_gb: Some(0),
            clips_dir: dir.clone(),
            ..Config::default()
        };
        #[cfg(windows)]
        let engine = Engine::new(config, 0);
        #[cfg(target_os = "linux")]
        let engine = Engine::new(config, std::sync::mpsc::channel().0);
        let desktop = Desktop {
            // Stands in for the overlay: given "active", it finds no such test and exits.
            overlay: std::env::current_exe().unwrap(),
            raw: false,
            closed: Arc::new(move || engine.clean_up_async()),
        };
        let kept = dir.join("kept.png");
        let imported = dir.join("imported.png");
        for path in [&kept, &imported] {
            std::fs::write(path, b"picture").unwrap();
        }
        cleanup::register(&kept).unwrap();
        desktop
            .start(Screenshot {
                mode: Mode::Active,
                save: false,
            })
            .unwrap();
        let started = Instant::now();
        while kept.exists() && started.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!kept.exists() && imported.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
