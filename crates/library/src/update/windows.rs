use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};

use semver::Version;
use serde_json::Value;
use tempfile::TempPath;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
};
use windows::core::w;

use super::{Product, REPOSITORY, Release, Result, client};

const MAX_BYTES: u64 = 128 * 1024 * 1024;
const UPDATE_SCRIPT: &str = concat!(
    include_str!("../signing.ps1"),
    "\n",
    include_str!("../update-rules.ps1"),
    "\n",
    include_str!("../update.ps1")
);

#[derive(Clone, Debug, PartialEq)]
pub struct Package {
    url: String,
    size: u64,
    digest: String,
}

/// The installer that a release has for this app, if it is complete.
pub(super) fn package(
    json: &Value,
    tag: &str,
    version: &Version,
    product: &Product,
) -> Option<Package> {
    let name = format!("{}-{version}-windows-x64.msi", product.package_prefix);
    let url = format!("https://github.com/{REPOSITORY}/releases/download/{tag}/{name}");
    json["assets"].as_array()?.iter().find_map(|asset| {
        let size = asset["size"].as_u64()?;
        let digest = asset["digest"].as_str()?.strip_prefix("sha256:")?;
        (asset["state"] == "uploaded"
            && asset["name"] == name
            && asset["browser_download_url"] == url
            && (1..=MAX_BYTES).contains(&size)
            && digest.len() == 64
            && digest.bytes().all(|c| c.is_ascii_hexdigit()))
        .then(|| Package {
            url: url.clone(),
            size,
            digest: digest.to_owned(),
        })
    })
}

fn powershell(product: &Product) -> io::Result<Command> {
    let root = std::env::var_os("SystemRoot")
        .ok_or_else(|| io::Error::other("Missing Windows directory"))?;
    let mut cmd = Command::new(
        std::path::PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
    );
    cmd.creation_flags(0x08000000)
        .env("CHROMA_MANAGER", std::env::current_exe()?)
        .env("CHROMA_NAME", product.name)
        .env("CHROMA_FOLDER", product.folder)
        .env("CHROMA_KEY", product.registry_key)
        .env("CHROMA_UPGRADE_CODE", product.upgrade_code)
        .args(["-NoProfile", "-NonInteractive", "-Command"]);
    Ok(cmd)
}

pub(super) fn can_install(product: &Product) -> bool {
    powershell(product)
        .and_then(|mut cmd| {
            cmd.arg(UPDATE_SCRIPT)
                .env_remove("CHROMA_PACKAGE")
                .stdin(Stdio::null())
                .output()
        })
        .is_ok_and(|out| out.status.success() && out.stdout.starts_with(b"SIGNED"))
}

fn save_package(mut input: impl Read, expected: u64) -> io::Result<TempPath> {
    let mut file = tempfile::Builder::new()
        .prefix("chroma-update-")
        .suffix(".msi")
        .tempfile()?;
    let bytes = io::copy(&mut input.by_ref().take(expected + 1), &mut file)?;
    if bytes != expected {
        return Err(io::Error::other("Unexpected installer size"));
    }
    Ok(file.into_temp_path())
}

pub struct Ready {
    worker: Child,
    recorder: u32,
}

pub fn prepare(product: &Product, release: Release) -> Result<Ready> {
    let asset = release
        .package
        .ok_or("Open the GitHub release to update manually.")?;
    const DOWNLOAD_ERROR: &str = "Couldn’t download the installer. Try again.";
    let mut response = client(product, 180)
        .get(&asset.url)
        .call()
        .map_err(|_| DOWNLOAD_ERROR)?;
    if response.status() != 200 {
        return Err(DOWNLOAD_ERROR.into());
    }
    let mut package = save_package(response.body_mut().as_reader(), asset.size)
        .map_err(|_| "Couldn’t save the complete installer. Check available disk space.")?;
    let verify_error = || {
        let name = product.name;
        format!("Couldn’t verify the installer. {name} hasn’t been changed.")
    };
    let mut worker = powershell(product)
        .map_err(|_| verify_error())?
        .arg(UPDATE_SCRIPT)
        .env("CHROMA_PACKAGE", &package)
        .env("CHROMA_VERSION", release.version.to_string())
        .env("CHROMA_DIGEST", asset.digest)
        .env("CHROMA_PID", std::process::id().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| verify_error())?;
    let mut line = String::new();
    BufReader::new(worker.stdout.take().ok_or_else(verify_error)?)
        .read_line(&mut line)
        .map_err(|_| verify_error())?;
    if line.trim() == "BUSY" {
        return Err(format!(
            "Close other {} windows and the screenshot editor, then try again.",
            product.name
        ));
    }
    let recorder = line
        .trim()
        .strip_prefix("READY ")
        .and_then(|s| s.parse().ok())
        .ok_or_else(verify_error)?;
    // The helper holds a read lock and cleans up after installation or cancellation.
    package.disable_cleanup(true);
    Ok(Ready { worker, recorder })
}

impl Ready {
    pub fn install(mut self) -> Result<()> {
        // Only stop the recorder that the helper matched to this exact installation.
        if self.recorder != 0 {
            const STOP_ERROR: &str = "Quit the recorder from the tray, then try again.";
            unsafe {
                let window =
                    FindWindowW(w!("ChromaRecorderEvents"), None).map_err(|_| STOP_ERROR)?;
                let mut pid = 0;
                GetWindowThreadProcessId(window, Some(&mut pid));
                if pid != self.recorder {
                    return Err(STOP_ERROR.into());
                }
                PostMessageW(
                    Some(window),
                    WM_CLOSE,
                    Default::default(),
                    Default::default(),
                )
                .map_err(|_| STOP_ERROR)?;
            }
        }
        self.worker
            .stdin
            .take()
            .and_then(|mut stdin| stdin.write_all(b"install\n").ok())
            .ok_or("Couldn’t start the updater. Check that the recorder is running.")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{CHROMA, chroma_native};
    use super::*;

    #[test]
    fn bounded_download_rejects_short_and_long_responses_and_cleans_up() {
        assert!(save_package(&b"12"[..], 3).is_err());
        assert!(save_package(&b"1234"[..], 3).is_err());
        let file = save_package(&b"123"[..], 3).unwrap();
        let path = file.to_path_buf();
        assert_eq!(std::fs::read(&path).unwrap(), b"123");
        drop(file);
        assert!(!path.exists());
    }

    #[test]
    fn uninstalled_executables_never_offer_in_place_updates() {
        assert!(!can_install(&CHROMA));
        assert!(!can_install(&chroma_native("0.1.0")));
    }
}
