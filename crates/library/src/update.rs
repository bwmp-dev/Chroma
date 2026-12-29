use std::time::Duration;

use semver::Version;
use serde_json::Value;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

#[cfg(windows)]
#[path = "update/windows.rs"]
mod installer;
#[cfg(target_os = "linux")]
#[path = "update/linux.rs"]
mod installer;

use installer::Package;
pub use installer::{Ready, prepare};

const REPOSITORY: &str = "bwmp-dev/Chroma";

/// An app that updates itself.
#[derive(Debug)]
pub struct Product {
    pub name: &'static str,
    /// Its folder in the user's programs.
    #[cfg(windows)]
    folder: &'static str,
    #[cfg(windows)]
    registry_key: &'static str,
    #[cfg(windows)]
    upgrade_code: &'static str,
    package_prefix: &'static str,
    tag_prefix: &'static str,
    /// Where GitHub lists its releases.
    releases: &'static str,
    pub current: &'static str,
}

pub const CHROMA: Product = Product {
    name: "Chroma",
    #[cfg(windows)]
    folder: "Chroma",
    #[cfg(windows)]
    registry_key: r"HKCU:\Software\Chroma\Installer",
    #[cfg(windows)]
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
        #[cfg(windows)]
        folder: "Chroma Native",
        #[cfg(windows)]
        registry_key: r"HKCU:\Software\Chroma Native\Installer",
        #[cfg(windows)]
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

    let package = installer::package(json, tag, &version, product);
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
        && !installer::can_install(product)
    {
        release.package = None;
    }
    Ok(release)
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
        assert_eq!(release.can_install(), cfg!(windows));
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
        assert_eq!(release.can_install(), cfg!(windows));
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
            ("size", json!(128 * 1024 * 1024 + 1)),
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
}
