use anyhow::{Context, Result, bail};
pub use protocol::Mode;
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    window::WindowId,
};

const NAME: &str = "Chroma";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    Copy,
    Save,
    Upload,
}

pub enum Event {
    Uploaded(Result<String>, image::RgbaImage),
    #[cfg(windows)]
    TextRead(Result<Option<String>>),
}

pub fn show_error(error: &anyhow::Error) {
    eprintln!("{NAME} — {error:#}");
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(NAME)
        .set_description(format!("{error:#}"))
        .show();
}

pub fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args
        .next()
        .and_then(|name| Mode::from_name(&name))
        .context("Use chroma-ctl screenshot, which starts this with a mode")?;
    let mut destination = Destination::Copy;
    let mut delay = 0;
    while let Some(option) = args.next() {
        match option.as_str() {
            "--save" => destination = Destination::Save,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            "--upload" => destination = Destination::Upload,
            "--delay" => {
                delay = args
                    .next()
                    .and_then(|seconds| seconds.parse().ok())
                    .filter(|seconds| *seconds <= protocol::MAX_SCREENSHOT_DELAY)
                    .context("Unknown screenshot delay")?;
            }
            _ => bail!("Unknown screenshot option"),
        }
    }
    let dir = protocol::config_path();
    std::fs::create_dir_all(dir.parent().context("No settings directory")?)?;
    let lock = std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.with_file_name("overlay.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    std::thread::sleep(std::time::Duration::from_secs(delay.into()));
    let mut builder = EventLoop::<Event>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory);
    }
    let event_loop = builder.build()?;
    let mut app = App {
        proxy: event_loop.create_proxy(),
        initial: Some((destination, mode)),
        lock: Some(lock),
        #[cfg(any(windows, target_os = "linux"))]
        overlay: None,
        clipboard: None,
        working: false,
        failure: None,
    };
    event_loop.run_app(&mut app)?;
    match app.failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

struct App {
    proxy: EventLoopProxy<Event>,
    initial: Option<(Destination, Mode)>,
    lock: Option<std::fs::File>,
    #[cfg(any(windows, target_os = "linux"))]
    overlay: Option<crate::overlay::Overlay>,
    clipboard: Option<arboard::Clipboard>,
    working: bool,
    failure: Option<anyhow::Error>,
}

impl App {
    fn start(&mut self, event_loop: &ActiveEventLoop, destination: Destination, mode: Mode) {
        #[cfg(target_os = "macos")]
        {
            if mode != Mode::Region {
                return self.complete(
                    event_loop,
                    Err(anyhow::anyhow!("This system uses the native region picker")),
                );
            }
            let result =
                mac_capture(destination).and_then(|shot| self.native_output(destination, shot));
            self.complete(event_loop, result);
        }
        #[cfg(target_os = "linux")]
        if is_wayland(event_loop) {
            let result = crate::capture::portal()
                .context("Screenshot portal failed")
                .and_then(|shot| self.native_output(destination, shot));
            self.complete(event_loop, result);
            return;
        }
        #[cfg(any(windows, target_os = "linux"))]
        match crate::overlay::Overlay::open(event_loop, destination, mode) {
            Ok(overlay) => self.overlay = Some(overlay),
            Err(error) => self.complete(event_loop, Err(error)),
        }
    }

    fn complete(&mut self, event_loop: &ActiveEventLoop, result: Result<()>) {
        if !self.working {
            self.failure = result.err();
            event_loop.exit();
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn native_output(
        &mut self,
        destination: Destination,
        shot: Option<image::RgbaImage>,
    ) -> Result<()> {
        let Some(image) = shot else {
            return Ok(());
        };
        if destination == Destination::Upload {
            use rfd::{MessageButtons, MessageDialog, MessageDialogResult};
            let connection = match crate::upload::Account::current() {
                Ok(account) => account.connection(),
                Err(e) => return self.uploaded(Err(e), image),
            };
            let choice = MessageDialog::new()
                .set_title(NAME)
                .set_description(format!(
                    "Upload the {} × {} capture to {} and copy the share link?",
                    image.width(),
                    image.height(),
                    connection.name
                ))
                .set_buttons(MessageButtons::OkCancel)
                .show();
            if choice != MessageDialogResult::Ok {
                return Ok(());
            }
        }
        self.export(destination, image)
    }

    fn clipboard(&mut self) -> Result<&mut arboard::Clipboard> {
        if self.clipboard.is_none() {
            self.clipboard = Some(arboard::Clipboard::new()?);
        }
        Ok(self.clipboard.as_mut().unwrap())
    }

    fn begin_upload(&mut self, image: image::RgbaImage) -> Result<()> {
        let proxy = self.proxy.clone();
        std::thread::Builder::new()
            .name("screenshot-upload".into())
            .spawn(move || {
                let result = crate::upload::send(&image, "Screenshot");
                let _ = proxy.send_event(Event::Uploaded(result, image));
            })
            .context("Could not start screenshot upload.")?;
        self.working = true;
        Ok(())
    }

    #[cfg(windows)]
    fn begin_text(&mut self, image: image::RgbaImage) -> Result<()> {
        drop(self.lock.take());
        let proxy = self.proxy.clone();
        std::thread::Builder::new()
            .name("screenshot-text".into())
            .spawn(move || {
                let _ = proxy.send_event(Event::TextRead(crate::text::read(&image)));
            })
            .context("Could not start reading text.")?;
        self.working = true;
        Ok(())
    }

    #[cfg(windows)]
    fn text_read(&mut self, result: Result<Option<String>>) -> Result<()> {
        if let Some(text) = result? {
            return self.copy_text(text).context("Could not copy the text.");
        }
        rfd::MessageDialog::new()
            .set_title("Chroma — Copy text")
            .set_description(
                "No text was found in the selected area. Your clipboard hasn't changed.",
            )
            .show();
        Ok(())
    }

    fn copy_text(&mut self, text: String) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            use arboard::SetExtLinux;
            self.clipboard()?.set().wait().text(text)?;
        }
        #[cfg(not(target_os = "linux"))]
        self.clipboard()?.set_text(text)?;
        Ok(())
    }

    fn uploaded(&mut self, result: Result<String>, image: image::RgbaImage) -> Result<()> {
        match result {
            Ok(link) => {
                drop(self.lock.take());
                crate::keep::alongside(&image, || self.copy_text(link))
                    .context("Could not copy the share link.")
            }
            Err(error) => {
                use rfd::{MessageButtons, MessageDialog, MessageDialogResult};
                let reply = MessageDialog::new()
                    .set_title("Chroma — Upload")
                    .set_level(rfd::MessageLevel::Error)
                    .set_description(format!("{error}\n\nSave the selection as a PNG instead?"))
                    .set_buttons(MessageButtons::YesNo)
                    .show();
                if reply == MessageDialogResult::Yes {
                    save(&image)?;
                }
                Ok(())
            }
        }
    }

    fn export(&mut self, destination: Destination, image: image::RgbaImage) -> Result<()> {
        if destination != Destination::Upload {
            // Clipboard ownership on Linux may outlive the visible selection window.
            drop(self.lock.take());
        }
        match destination {
            Destination::Upload => return self.begin_upload(image),
            Destination::Save => return save(&image),
            Destination::Copy => {}
        }
        #[cfg(target_os = "macos")]
        unreachable!("macOS copies through its native screenshot picker");
        #[cfg(any(windows, target_os = "linux"))]
        crate::keep::alongside(&image, || self.copy_image(&image))
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn copy_image(&mut self, image: &image::RgbaImage) -> Result<()> {
        let data = arboard::ImageData {
            width: image.width() as usize,
            height: image.height() as usize,
            bytes: image.as_raw().into(),
        };
        #[cfg(target_os = "linux")]
        {
            use arboard::SetExtLinux;
            // X11 and Wayland may have no clipboard manager. Own the selection until replaced.
            return self
                .clipboard()?
                .set()
                .wait()
                .image(data)
                .context("Could not copy the screenshot");
        }
        #[cfg(not(target_os = "linux"))]
        self.clipboard()?
            .set_image(data)
            .context("Could not copy the screenshot")
    }
}

impl ApplicationHandler<Event> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if let Some((destination, mode)) = self.initial.take() {
            self.start(event_loop, destination, mode);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Event) {
        self.working = false;
        let result = match event {
            Event::Uploaded(result, image) => self.uploaded(result, image),
            #[cfg(windows)]
            Event::TextRead(result) => self.text_read(result),
        };
        self.complete(event_loop, result);
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        use crate::overlay::Action;
        let Some(overlay) = self
            .overlay
            .as_mut()
            .filter(|overlay| overlay.window.id() == id)
        else {
            return;
        };
        let action = overlay.event(event);
        if matches!(action, Ok(Action::Continue)) {
            return;
        }
        let overlay = self.overlay.take().unwrap();
        overlay.hide();
        let result = action.and_then(|action| match action {
            Action::Finish(destination) => {
                let image = overlay.output()?;
                drop(overlay);
                self.export(destination, image)
            }
            #[cfg(windows)]
            Action::CopyText => {
                let image = overlay.output()?;
                drop(overlay);
                self.begin_text(image)
            }
            Action::Continue | Action::Cancel => Ok(()),
        });
        self.complete(event_loop, result);
    }

    #[cfg(target_os = "macos")]
    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}

    #[cfg(target_os = "linux")]
    fn device_event(
        &mut self,
        _: &ActiveEventLoop,
        _: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        if let Some(overlay) = &mut self.overlay
            && let winit::event::DeviceEvent::Button {
                button: 4 | 5,
                state,
            } = event
        {
            // X11 legacy wheel buttons produce a winit scroll on both press and release.
            overlay.wheel_release = !state.is_pressed();
        }
    }
}

#[cfg(target_os = "linux")]
fn is_wayland(event_loop: &ActiveEventLoop) -> bool {
    use winit::platform::wayland::ActiveEventLoopExtWayland;
    event_loop.is_wayland()
}

fn save(image: &image::RgbaImage) -> Result<()> {
    let mut dialog = rfd::FileDialog::new()
        .set_title("Save screenshot")
        .add_filter("PNG image", &["png"]);
    if let Ok(config) = protocol::load_config()
        && std::fs::create_dir_all(&config.clips_dir).is_ok()
    {
        dialog = dialog.set_directory(config.clips_dir);
    }
    let path = dialog.set_file_name("Screenshot.png").save_file();
    if let Some(path) = path {
        image
            .save_with_format(&path, image::ImageFormat::Png)
            .with_context(|| format!("Could not save {}", path.display()))?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn mac_capture(destination: Destination) -> Result<Option<image::RgbaImage>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("capture.png");
    let mut command = std::process::Command::new("/usr/sbin/screencapture");
    command.args(["-i", "-x"]);
    match destination {
        Destination::Copy => command.arg("-c"),
        Destination::Save | Destination::Upload => command.args(["-t", "png"]).arg(&path),
    };
    let output = command.output()?;
    if !output.status.success() {
        if output.status.code() == Some(1) && output.stderr.is_empty() {
            return Ok(None);
        }
        bail!(
            "macOS could not capture the screen. {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    if path.exists() {
        return Ok(Some(image::open(path)?.into_rgba8()));
    }
    Ok(None)
}
