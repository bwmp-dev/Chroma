#![cfg(target_os = "linux")]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command};
use std::thread::sleep;
use std::time::{Duration, Instant};

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        if self.0.try_wait().unwrap().is_none() {
            self.0.kill().unwrap();
        }
        self.0.wait().unwrap();
    }
}

fn wait_for(path: &Path) {
    let start = Instant::now();
    while !path.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "Missing {}",
            path.display()
        );
        sleep(Duration::from_millis(20));
    }
}

// Deliberately do not use the Rust client. A replacement frontend needs only the wire contract.
fn send(path: &Path, request: &str) -> serde_json::Value {
    let mut socket = UnixStream::connect(path).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    writeln!(socket, "{request}").unwrap();
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn independent_clients_and_custom_picker_share_one_service() {
    let dir = std::env::temp_dir().join(format!("chroma-clients-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let overlay = dir.join("external picker");
    fs::write(&overlay, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$XDG_RUNTIME_DIR/pending\"\nmv \"$XDG_RUNTIME_DIR/pending\" \"$XDG_RUNTIME_DIR/received\"\n").unwrap();
    fs::set_permissions(&overlay, fs::Permissions::from_mode(0o700)).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_chroma-service"));
    command
        .arg("--screenshots-only")
        .env("XDG_RUNTIME_DIR", &dir)
        .env("CHROMA_OVERLAY", &overlay)
        .env("WAYLAND_DISPLAY", "portal-test")
        .env_remove("DISPLAY");
    let mut running = Running(command.spawn().unwrap());
    let path = dir.join("chroma/service-v1.sock");
    wait_for(&path);
    assert!(command.status().unwrap().success());
    let caps = send(&path, r#""Capabilities""#);
    assert_eq!(
        caps,
        serde_json::json!({"Capabilities":{"version":1,"replay":false,"desktop_frame":false,"screenshot_modes":["region"]}})
    );
    assert!(send(&path, r#""DesktopFrame""#)["Error"].is_string());
    assert!(send(&path, r#""SaveClip""#)["Error"].is_string());
    assert!(send(&path, r#""ListGames""#)["Error"].is_string());
    assert!(send(&path, r#"{"Screenshot":{"mode":"active"}}"#)["Error"].is_string());
    assert!(!dir.join("received").exists());
    assert_eq!(
        send(&path, r#"{"Screenshot":{"mode":"region","save":true}}"#),
        "ScreenshotStarted"
    );
    let receipt = dir.join("received");
    wait_for(&receipt);
    assert_eq!(fs::read_to_string(receipt).unwrap(), "region\n--save\n");
    assert_eq!(
        send(&path, r#""Status""#)["Status"]["capabilities"],
        caps["Capabilities"]
    );
    assert!(running.0.try_wait().unwrap().is_none());
    drop(running);
    fs::remove_dir_all(&dir).unwrap();
}
