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

const REPOSITORY: &str = "bwmp-dev/Chroma";
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const UPDATE_SCRIPT: &str = concat!(
    include_str!("signing.ps1"),
    "\n",
    include_str!("update-rules.ps1"),
    "\n",
    include_str!("update.ps1")
);

/// An app that updates itself.
#[derive(Debug)]
pub struct Product {
    pub name: &'static str,
    /// Its folder in the user's programs.
    folder: &'static str,
    registry_key: &'static str,
    upgrade_code: &'static str,
    package_prefix: &'static str,
    tag_prefix: &'static str,
    /// Where GitHub lists its releases.
    releases: &'static str,
    pub current: &'static str,
}

pub const CHROMA: Product = Product {
    name: "Chroma",
    folder: "Chroma",
    registry_key: r"HKCU:\Software\Chroma\Installer",
    upgrade_code: "{EF7EB04C-8291-4B81-8D85-0FA5FD583563}",
    package_prefix: "Chroma",
    tag_prefix: "v",
    releases: "releases/latest",
    current: env!("CARGO_PKG_VERSION"),
};

/// Its releases are never marked latest, because Chroma would offer them.
pub const fn chroma_native(current: &'static str) -> Product {
    Product {
        name: "Chroma Native",
        folder: "Chroma Native",
        registry_key: r"HKCU:\Software\Chroma Native\Installer",
        upgrade_code: "{3550B9B2-74D2-44FC-A89D-BBB01F176D91}",
        package_prefix: "Chroma-Native",
        tag_prefix: "native-v",
        releases: "releases?per_page=100",
        current,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: Version,
    pub page: String,
    package: Option<Package>,
}

#[derive(Clone, Debug, PartialEq)]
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

type Result<T> = std::result::Result<T, String>;

const INVALID: &str = "GitHub returned incomplete release information.";

/// The newest release in GitHub's reply, which is a list or the latest release.
fn parse_releases(data: &[u8], product: &Product) -> Result<Option<Release>> {
    let json: Value = serde_json::from_slice(data).map_err(|_| INVALID)?;
    let Value::Array(releases) = json else {
        return parse_release(&json, product);
    };
    let mut newest: Option<Release> = None;
    let mut unreadable = None;
    for json in &releases {
        let tag = json["tag_name"].as_str().ok_or(INVALID)?;
        let other = !tag.starts_with(product.tag_prefix);
        if other || json["draft"] == true || json["prerelease"] == true {
            continue;
        }
        match parse_release(json, product) {
            Ok(Some(release)) if newest.as_ref().is_none_or(|n| n.version < release.version) => {
                newest = Some(release);
            }
            Ok(_) => {}
            Err(e) => unreadable = Some(e),
        }
    }
    match (newest, unreadable) {
        (None, Some(e)) => Err(e),
        (newest, _) => Ok(newest),
    }
}

fn parse_release(json: &Value, product: &Product) -> Result<Option<Release>> {
    if json["draft"] != false || json["prerelease"] != false {
        return Err(INVALID.into());
    }
    let tag = json["tag_name"].as_str().ok_or(INVALID)?;
    let version = match tag.strip_prefix(product.tag_prefix) {
        Some(version) => version,
        None if product.tag_prefix == CHROMA.tag_prefix => tag,
        None => return Err(INVALID.into()),
    };
    let version = Version::parse(version).map_err(|_| INVALID)?;
    if !version.pre.is_empty()
        || !version.build.is_empty()
        || version <= Version::parse(product.current).map_err(|_| INVALID)?
    {
        return Ok(None);
    }

    let name = format!("{}-{version}-windows-x64.msi", product.package_prefix);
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

fn client(product: &Product, timeout: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(format!("{}/{}", product.package_prefix, product.current))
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

pub fn check(product: &Product) -> Result<Option<Release>> {
    let mut response = client(product, 15)
        .get(format!(
            "https://api.github.com/repos/{REPOSITORY}/{}",
            product.releases
        ))
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|_| "Couldn’t reach GitHub. Check your connection and try again.")?;
    match response.status().as_u16() {
        200 => (),
        404 => {
            return Err(format!(
                "No public {} release is available on GitHub yet.",
                product.name
            ));
        }
        403 | 429 => return Err("GitHub limited update checks. Try again later.".into()),
        _ => return Err("GitHub couldn’t provide an update. Try again later.".into()),
    }
    let data = response
        .body_mut()
        .with_config()
        .limit(8 * 1024 * 1024)
        .read_to_vec()
        .map_err(|_| "Couldn’t read the GitHub release.")?;
    let mut release = parse_releases(&data, product)?;
    if let Some(release) = &mut release
        && release.package.is_some()
        && !signed_installation(product)
    {
        release.package = None;
    }
    Ok(release)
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

fn signed_installation(product: &Product) -> bool {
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
        const PREVIOUS: Product = Product {
            current: "0.1.9",
            ..CHROMA
        };
        parse_releases(&serde_json::to_vec(json).unwrap(), &PREVIOUS)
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
    fn native_ignores_other_tags() {
        let release = |tag: &str, draft: bool| {
            let mut json = fixture();
            let name = format!("Chroma-Native-{}-windows-x64.msi", &tag[8..]);
            let url = format!("https://github.com/{REPOSITORY}/releases/download/{tag}/{name}");
            json["tag_name"] = json!(tag);
            json["draft"] = json!(draft);
            json["assets"][0]["name"] = json!(name);
            json["assets"][0]["browser_download_url"] = json!(url);
            json
        };
        let mut other = fixture();
        other["tag_name"] = json!("v9.0.0");
        let mut untagged = fixture();
        untagged["tag_name"] = json!("9.0.0");
        let list = json!([
            other,
            untagged,
            release("native-v0.2.0-beta.1", false),
            release("native-v0.3.0", false),
            release("native-v0.2.0", false),
            release("native-v0.4.0", true),
        ]);
        let newest = |current| {
            let data = serde_json::to_vec(&list).unwrap();
            parse_releases(&data, &chroma_native(current)).unwrap()
        };
        let unreadable = json!([release("native-vnext", false)]);
        let data = serde_json::to_vec(&unreadable).unwrap();
        assert!(parse_releases(&data, &chroma_native("0.1.0")).is_err());
        let release = newest("0.1.0").unwrap();
        assert_eq!(release.version, Version::new(0, 3, 0));
        assert!(release.can_install());
        assert_eq!(newest("0.3.0"), None);
        assert_eq!(parse_releases(b"[]", &chroma_native("0.1.0")), Ok(None));
    }

    #[test]
    fn the_current_app_never_offers_a_native_release() {
        let mut json = fixture();
        json["tag_name"] = json!("native-v9.0.0");
        assert!(!matches!(read(&json), Ok(Some(_))));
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
        assert!(parse_releases(b"{}", &CHROMA).is_err());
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
        assert!(!signed_installation(&CHROMA));
        assert!(!signed_installation(&chroma_native("0.1.0")));
    }
}
