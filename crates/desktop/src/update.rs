use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use semver::Version;
use serde_json::Value;
use tempfile::TempPath;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
};
use windows::core::w;

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const REPOSITORY: &str = "bwmp-dev/Chroma";
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const UPDATE_SCRIPT: &str = concat!(
    include_str!("signing.ps1"),
    "\n",
    include_str!("update.ps1")
);

#[derive(Clone, Debug)]
pub struct Release {
    pub version: Version,
    pub page: String,
    package: Option<Package>,
}

#[derive(Clone, Debug)]
struct Package {
    url: String,
    size: u64,
    digest: String,
}

impl Release {
    pub fn can_install(&self) -> bool {
        self.package.is_some()
    }
}

type Result<T> = std::result::Result<T, &'static str>;

fn parse_release(data: &[u8], current: &str) -> Result<Option<Release>> {
    const INVALID: &str = "GitHub returned incomplete release information.";
    let json: Value = serde_json::from_slice(data).map_err(|_| INVALID)?;
    if json["draft"] != false || json["prerelease"] != false {
        return Err(INVALID);
    }
    let tag = json["tag_name"].as_str().ok_or(INVALID)?;
    let version = Version::parse(tag.strip_prefix('v').unwrap_or(tag)).map_err(|_| INVALID)?;
    if !version.pre.is_empty()
        || !version.build.is_empty()
        || version <= Version::parse(current).map_err(|_| INVALID)?
    {
        return Ok(None);
    }

    let name = format!("Chroma-{version}-windows-x64.msi");
    let url = format!("https://github.com/{REPOSITORY}/releases/download/{tag}/{name}");
    let package = json["assets"]
        .as_array()
        .ok_or(INVALID)?
        .iter()
        .find_map(|asset| {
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
        });
    Ok(Some(Release {
        version,
        page: format!("https://github.com/{REPOSITORY}/releases/tag/{tag}"),
        package,
    }))
}

fn client(timeout: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(concat!("Chroma/", env!("CARGO_PKG_VERSION")))
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .https_only(true)
        .max_redirects(4)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(6)))
        .timeout_global(Some(Duration::from_secs(timeout)))
        .build()
        .new_agent()
}

pub fn check() -> Result<Option<Release>> {
    let mut response = client(15)
        .get(format!(
            "https://api.github.com/repos/{REPOSITORY}/releases/latest"
        ))
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|_| "Couldn’t reach GitHub. Check your connection and try again.")?;
    match response.status().as_u16() {
        200 => (),
        404 => return Err("No public Chroma release is available on GitHub yet."),
        403 | 429 => return Err("GitHub limited update checks. Try again later."),
        _ => return Err("GitHub couldn’t provide an update. Try again later."),
    }
    let data = response
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_to_vec()
        .map_err(|_| "Couldn’t read the GitHub release.")?;
    let mut release = parse_release(&data, CURRENT)?;
    if let Some(release) = &mut release
        && release.package.is_some()
        && !signed_installation()
    {
        release.package = None;
    }
    Ok(release)
}

fn powershell() -> io::Result<Command> {
    let root = std::env::var_os("SystemRoot")
        .ok_or_else(|| io::Error::other("Missing Windows directory"))?;
    let mut cmd = Command::new(
        std::path::PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
    );
    cmd.creation_flags(0x08000000)
        .env("CHROMA_MANAGER", std::env::current_exe()?)
        .args(["-NoProfile", "-NonInteractive", "-Command"]);
    Ok(cmd)
}

fn signed_installation() -> bool {
    powershell()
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

pub fn prepare(release: Release) -> Result<Ready> {
    let asset = release
        .package
        .ok_or("Open the GitHub release to update manually.")?;
    const DOWNLOAD_ERROR: &str = "Couldn’t download the installer. Try again.";
    let mut response = client(180)
        .get(&asset.url)
        .call()
        .map_err(|_| DOWNLOAD_ERROR)?;
    if response.status() != 200 {
        return Err(DOWNLOAD_ERROR);
    }
    let mut package = save_package(response.body_mut().as_reader(), asset.size)
        .map_err(|_| "Couldn’t save the complete installer. Check available disk space.")?;
    const VERIFY_ERROR: &str = "Couldn’t verify the installer. Chroma hasn’t been changed.";
    let mut worker = powershell()
        .map_err(|_| VERIFY_ERROR)?
        .arg(UPDATE_SCRIPT)
        .env("CHROMA_PACKAGE", &package)
        .env("CHROMA_VERSION", release.version.to_string())
        .env("CHROMA_DIGEST", asset.digest)
        .env("CHROMA_PID", std::process::id().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| VERIFY_ERROR)?;
    let mut line = String::new();
    BufReader::new(worker.stdout.take().ok_or(VERIFY_ERROR)?)
        .read_line(&mut line)
        .map_err(|_| VERIFY_ERROR)?;
    if line.trim() == "BUSY" {
        return Err("Close other Chroma windows and the screenshot editor, then try again.");
    }
    let recorder = line
        .trim()
        .strip_prefix("READY ")
        .and_then(|s| s.parse().ok())
        .ok_or(VERIFY_ERROR)?;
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
                    return Err(STOP_ERROR);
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
    use super::*;
    use serde_json::json;

    fn fixture() -> Value {
        json!({
            "draft":false, "prerelease":false, "tag_name":"v0.1.10",
            "assets":[{
                "name":"Chroma-0.1.10-windows-x64.msi",
                "browser_download_url":format!("https://github.com/{REPOSITORY}/releases/download/v0.1.10/Chroma-0.1.10-windows-x64.msi"),
                "state":"uploaded","size":1200, "digest":format!("sha256:{}", "ab".repeat(32))
            }]
        })
    }

    fn read(json: &Value) -> Result<Option<Release>> {
        parse_release(&serde_json::to_vec(json).unwrap(), "0.1.9")
    }

    #[test]
    fn selects_the_stable_windows_package_by_numeric_version() {
        let mut json = fixture();
        let release = read(&json).unwrap().unwrap();
        assert!(release.can_install());
        assert_eq!(release.version, Version::new(0, 1, 10));
        for tag in ["0.1.9", "v0.1.1", "v1.0.0-beta.1", "1.0.0+dev"] {
            json["tag_name"] = json!(tag);
            assert!(read(&json).unwrap().is_none());
        }
    }

    #[test]
    fn rejects_unpublished_and_malformed_metadata() {
        for field in ["draft", "prerelease"] {
            let mut json = fixture();
            json[field] = json!(true);
            assert!(read(&json).is_err());
        }
        let mut json = fixture();
        json["tag_name"] = json!("v1.2.3/../../external");
        assert!(read(&json).is_err());
        assert!(parse_release(b"{}", CURRENT).is_err());
    }

    #[test]
    fn incomplete_or_mismatched_assets_can_only_open_the_expected_release_page() {
        for (key, value) in [
            ("name", json!("Chroma-0.1.10-windows-arm64.msi")),
            ("state", json!("new")),
            ("size", json!(MAX_BYTES + 1)),
            ("size", json!(0)),
            ("digest", Value::Null),
            ("digest", json!("sha256:short")),
            (
                "browser_download_url",
                json!("https://example.invalid/other.msi"),
            ),
        ] {
            let mut json = fixture();
            json["assets"][0][key] = value;
            json["html_url"] = json!("file:///C:/other.exe");
            let release = read(&json).unwrap().unwrap();
            assert!(!release.can_install());
            assert_eq!(
                release.page,
                format!("https://github.com/{REPOSITORY}/releases/tag/v0.1.10")
            );
        }
    }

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
        assert!(!signed_installation());
    }
}
