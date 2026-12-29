use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Opens a web page in the browser.
pub fn open_link(link: &str) -> io::Result<()> {
    open_with_default_app(Path::new(link))
}

pub fn open_with_default_app(path: &Path) -> io::Result<()> {
    let mut command = Command::new("xdg-open");
    if protocol::appimage_path().is_some() {
        for name in [
            "APPDIR",
            "FONTCONFIG_PATH",
            "GST_PLUGIN_SYSTEM_PATH_1_0",
            "GST_PLUGIN_PATH_1_0",
            "GST_PLUGIN_SCANNER_1_0",
            "GST_REGISTRY_1_0",
            "SPA_PLUGIN_DIR",
            "PIPEWIRE_MODULE_DIR",
            "PIPEWIRE_CONFIG_DIR",
            "GIO_MODULE_DIR",
            "CHROMA_APPIMAGE",
            "APPIMAGE",
        ] {
            command.env_remove(name);
        }
        if let Some(path) = std::env::var_os("CHROMA_HOST_PATH") {
            command.env("PATH", path);
        }
    }
    command.arg(path).spawn().map(drop)
}

pub fn show_in_explorer(path: &Path) -> io::Result<()> {
    let uri = url::Url::from_file_path(std::fs::canonicalize(path)?)
        .map_err(|()| io::Error::other("invalid file path"))?;
    checked(Command::new("gdbus").args([
        "call",
        "--session",
        "--dest",
        "org.freedesktop.FileManager1",
        "--object-path",
        "/org/freedesktop/FileManager1",
        "--method",
        "org.freedesktop.FileManager1.ShowItems",
        "--timeout",
        "3",
        &format!("[\"{uri}\"]"),
        "",
    ]))
}

fn checked(command: &mut Command) -> io::Result<()> {
    let output = command.output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    Ok(())
}

fn recorder_path() -> io::Result<PathBuf> {
    let recorder = std::env::current_exe()?.with_file_name("chroma-service");
    if !recorder.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} is missing", recorder.display()),
        ));
    }
    Ok(recorder)
}

pub fn start_recorder() -> io::Result<()> {
    if let Some(image) = protocol::appimage_path() {
        return Command::new(image).arg("--recorder").spawn().map(drop);
    }
    Command::new(recorder_path()?).spawn().map(drop)
}
pub fn recycle(path: &Path) -> io::Result<()> {
    checked(Command::new("gio").arg("trash").arg("--").arg(path))
}

/// Renames a file, but never over another one. The error's kind is `CrossesDevices` if the file has
/// to be copied instead.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    // Unlike `rename`, this fails if the name is taken.
    std::fs::hard_link(from, to).map_err(|e| match e.kind() {
        // Some file systems have no hard links.
        io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported => {
            io::ErrorKind::CrossesDevices.into()
        }
        _ => e,
    })?;
    std::fs::remove_file(from).inspect_err(|_| _ = std::fs::remove_file(to))
}

pub fn copy_to_clipboard(path: &Path) -> io::Result<()> {
    let uri = url::Url::from_file_path(std::fs::canonicalize(path)?)
        .map_err(|()| io::Error::other("invalid file path"))?;
    copy("text/uri-list", format!("{uri}\r\n").as_bytes())
}

pub fn copy_text(text: &str) -> io::Result<()> {
    copy("text/plain;charset=utf-8", text.as_bytes())
}

pub fn copy_png(png: &[u8]) -> io::Result<()> {
    copy("image/png", png)
}

fn copy(kind: &str, data: &[u8]) -> io::Result<()> {
    let mut command = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        let mut command = Command::new("wl-copy");
        command.args(["--type", kind]);
        command
    } else {
        let mut command = Command::new("xclip");
        command.args(["-selection", "clipboard", "-t", kind]);
        command
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("clipboard: install wl-clipboard on Wayland or xclip on X11: {error}"),
            )
        })?;
    let write = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("clipboard helper has no input"))?
        .write_all(data);
    if write.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    write?;
    if !status.success() {
        // On success a background copy of the helper keeps this pipe open until
        // something else is copied.
        let mut message = Vec::new();
        if let Some(mut errors) = child.stderr.take() {
            errors.read_to_end(&mut message)?;
        }
        return Err(io::Error::other(
            String::from_utf8_lossy(&message).trim().to_owned(),
        ));
    }
    Ok(())
}

fn autostart_path(app: &str) -> io::Result<PathBuf> {
    protocol::config_path()
        .parent()
        .and_then(Path::parent)
        .map(|path| path.join(format!("autostart/{}.desktop", app.to_lowercase())))
        .ok_or_else(|| io::Error::other("no configuration directory"))
}

/// Whether `app` starts at sign-in. Each app has its own entry.
pub fn autostart_enabled(app: &str) -> bool {
    autostart_path(app).is_ok_and(|path| path.is_file())
}

fn desktop_exec(path: &Path) -> String {
    let mut value = String::from("\"");
    for ch in path.to_string_lossy().chars() {
        if ch == '%' {
            value.push_str("%%");
        } else {
            if matches!(ch, '\\' | '"' | '`' | '$') {
                value.push('\\');
            }
            value.push(ch);
        }
    }
    value.push('"');
    value.replace('\\', "\\\\")
}

pub fn set_autostart(app: &str, enabled: bool) -> io::Result<()> {
    let path = autostart_path(app)?;
    if enabled {
        let image = protocol::appimage_path();
        let executable = match &image {
            Some(path) => path.clone(),
            None => recorder_path()?,
        };
        if executable.as_os_str().as_encoded_bytes().contains(&b'\n') {
            return Err(io::Error::other("executable path contains a newline"));
        }
        std::fs::create_dir_all(
            path.parent()
                .ok_or_else(|| io::Error::other("no autostart directory"))?,
        )?;
        std::fs::write(
            path,
            format!(
                "[Desktop Entry]\nType=Application\nName={app}\nExec={}{}\nTerminal=false\n",
                desktop_exec(&executable),
                if image.is_some() { " --recorder" } else { "" }
            ),
        )
    } else {
        match std::fs::remove_file(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}

pub const DEFAULT_DEVICE: &str = "System default";
pub const STARTUP_LABEL: &str = "Start at sign-in";
pub const STARTUP_HINT: &str = "Starts Chroma in the tray at sign-in. Applies right away.";
pub const STARTUP_DESCRIPTION: &str = "How Chroma starts when you sign in.";
pub const NOTIFICATION_DESCRIPTION: &str = "Shows a desktop notification for each clip.";
pub const REVEAL_LABEL: &str = "Show in file manager";
pub fn capture_picker() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quotes_desktop_exec_without_shell_expansion() {
        assert_eq!(
            desktop_exec(Path::new("/opt/Clip Dat/chroma-service")),
            "\"/opt/Clip Dat/chroma-service\""
        );
        assert_eq!(
            desktop_exec(Path::new("/opt/100%/chroma")),
            "\"/opt/100%%/chroma\""
        );
        assert_eq!(
            desktop_exec(Path::new("/opt/$user/chroma")),
            "\"/opt/\\\\$user/chroma\""
        );
    }

    #[test]
    fn appimage_launch_and_autostart_use_the_persistent_image_path() {
        use std::os::unix::fs::PermissionsExt;
        if let Some(directory) = std::env::var_os("CHROMA_LAUNCH_TEST_DIR") {
            let directory = PathBuf::from(directory);
            let image = directory.join("Chroma test.AppImage");
            assert_eq!(protocol::appimage_path(), Some(image.clone()));
            start_recorder().unwrap();
            set_autostart("Chroma", true).unwrap();
            let entry = autostart_path("Chroma").unwrap();
            assert!(entry.ends_with("autostart/chroma.desktop"));
            let entry = std::fs::read_to_string(entry).unwrap();
            assert!(entry.contains("\nName=Chroma\n"));
            assert!(entry.contains(&format!("Exec={} --recorder\n", desktop_exec(&image))));
            set_autostart("Chroma", false).unwrap();
            assert!(!autostart_enabled("Chroma"));
            return;
        }

        let directory =
            std::env::temp_dir().join(format!("chroma-appimage-launch-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let image = directory.join("Chroma test.AppImage");
        let output = directory.join("arguments");
        std::fs::write(
            &image,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$CHROMA_LAUNCH_OUTPUT\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o755)).unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "platform::tests::appimage_launch_and_autostart_use_the_persistent_image_path",
            ])
            .env("CHROMA_LAUNCH_TEST_DIR", &directory)
            .env("CHROMA_LAUNCH_OUTPUT", &output)
            .env("CHROMA_APPIMAGE", "1")
            .env("APPIMAGE", &image)
            .env("XDG_CONFIG_HOME", directory.join("config"))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !output.is_file() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(std::fs::read_to_string(output).unwrap(), "--recorder\n");
        std::fs::remove_dir_all(directory).unwrap();
    }
}
