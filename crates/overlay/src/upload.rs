use anyhow::{Context, Result, anyhow, bail, ensure};
use image::{ExtendedColorType, ImageEncoder, RgbaImage, codecs::png::PngEncoder};
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;

#[cfg(windows)]
mod credentials;
use std::{env, fs, path::PathBuf, time::Duration};
use ureq::{
    Agent,
    http::{HeaderValue, Uri},
    tls::{RootCerts, TlsConfig, TlsProvider},
    unversioned::multipart::{Form, Part},
};

/// Why [`Account::current`] fails before an account is connected.
pub const NOT_CONNECTED: &str = "Connect twink.forsale in Settings > Sharing.";
/// Why a request fails when the account's key isn't accepted.
pub const KEY_REJECTED: &str =
    "Check your twink.forsale API key and permissions in Settings > Sharing.";

const HOST: &str = "https://twink.forsale";
const ENDPOINT: &str = "https://twink.forsale/upload";

fn current_key() -> Result<HeaderValue> {
    #[cfg(windows)]
    if let Some(header) = credentials::load()? {
        return Ok(header);
    }
    #[cfg(not(windows))]
    match fs::read_to_string(profile_path()) {
        Ok(path) => return read_profile(Path::new(&path)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => bail!("Could not read the configured uploader path."),
    }
    let path = env::var_os("CHROMA_SHAREX_CONFIG")
        .or_else(|| env::var_os("JTP_SHAREX_CONFIG"))
        .map(PathBuf::from)
        .or_else(|| dirs::document_dir().map(|dir| dir.join("ShareX/UploadersConfig.json")))
        .context(NOT_CONNECTED)?;
    read_profile(&path)
}

#[cfg(not(windows))]
fn profile_path() -> PathBuf {
    protocol::config_path().with_file_name("uploader-path")
}

fn read_profile(path: &Path) -> Result<HeaderValue> {
    let file = fs::File::open(path).map_err(|_| anyhow!(NOT_CONNECTED))?;
    use std::io::Read;
    let mut bytes = Vec::new();
    file.take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .context("Could not read the uploader profile.")?;
    ensure!(
        bytes.len() <= 4 * 1024 * 1024,
        "Uploader profile exceeds 4 MiB."
    );
    authorization(&bytes)
}

fn authorization(bytes: &[u8]) -> Result<HeaderValue> {
    let config: Value =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
            .map_err(|_| anyhow!("The ShareX profile is not valid JSON."))?;
    let profiles = config["CustomUploadersList"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(&config));
    // Only read the authorization for this exact host. Request URLs never come from the file.
    let mut matches = profiles.iter().filter(|p| {
        p["RequestURL"] == ENDPOINT
            && p["RequestMethod"] == "POST"
            && p["Body"] == "MultipartFormData"
            && p["FileFormName"] == "file"
    });
    let profile = matches
        .next()
        .context("No matching twink.forsale uploader found in ShareX.")?;
    ensure!(
        matches.next().is_none(),
        "Multiple twink.forsale profiles found. Set CHROMA_SHAREX_CONFIG to the .sxcu file to use."
    );
    let value = profile["Headers"]["Authorization"]
        .as_str()
        .context("Your twink.forsale profile is missing its authorization header.")?;
    bearer(value)
}

fn bearer(value: &str) -> Result<HeaderValue> {
    let credentials = value
        .strip_prefix("Bearer ")
        .context("Expected a twink.forsale bearer token.")?;
    ensure!(
        !credentials.is_empty()
            && credentials
                .bytes()
                .all(|b| b.is_ascii_graphic() && !matches!(b, b'{' | b'}')),
        "Check the twink.forsale API key."
    );
    let mut header = HeaderValue::from_str(value)
        .map_err(|_| anyhow!("Invalid twink.forsale authorization header."))?;
    header.set_sensitive(true);
    Ok(header)
}

fn client() -> Agent {
    Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .https_only(true)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(8)))
        .timeout_global(Some(Duration::from_secs(45)))
        .build()
        .new_agent()
}

fn encoded_png(image: &RgbaImage) -> Result<Vec<u8>> {
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(
            image,
            image.width(),
            image.height(),
            ExtendedColorType::Rgba8,
        )
        .context("Could not encode the screenshot as PNG.")?;
    Ok(png)
}

pub struct Account {
    auth: HeaderValue,
    agent: Agent,
    #[cfg(test)]
    test_host: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub max_file_size: u64,
    pub max_storage_limit: Option<u64>,
    pub storage_used: u64,
}

impl Limits {
    pub fn available(&self) -> Result<u64> {
        let remaining = self.max_storage_limit.map_or(self.max_file_size, |limit| {
            limit.saturating_sub(self.storage_used)
        });
        let available = remaining.min(self.max_file_size);
        ensure!(available > 0, "No upload space left on twink.forsale.");
        Ok(available)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct History {
    pub uploads: Vec<Upload>,
    pub page: u32,
    pub page_size: u32,
    pub filtered_total: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Upload {
    pub id: String,
    pub original_name: String,
    pub size: u64,
    pub created_at: String,
    pub is_revoked: bool,
    pub is_pending: bool,
    url: String,
}

impl Upload {
    pub fn link(&self) -> Option<&str> {
        (!self.is_revoked && !self.is_pending && valid_url(&self.url)).then_some(&self.url)
    }
}

impl Account {
    fn new(auth: HeaderValue) -> Self {
        Self {
            auth,
            agent: client(),
            #[cfg(test)]
            test_host: None,
        }
    }

    pub fn current() -> Result<Self> {
        Ok(Self::new(current_key()?))
    }

    #[cfg(windows)]
    pub fn connect(key: &str) -> Result<Limits> {
        let key = key.trim();
        let account = Self::new(bearer(&format!(
            "Bearer {}",
            key.strip_prefix("Bearer ").unwrap_or(key)
        ))?);
        let limits = account.limits()?;
        credentials::save(&account.auth)?;
        Ok(limits)
    }

    pub fn import(path: &Path) -> Result<Limits> {
        let account = Self::new(read_profile(path)?);
        let limits = account.limits()?;
        #[cfg(windows)]
        credentials::save(&account.auth)?;
        #[cfg(not(windows))]
        {
            let dest = profile_path();
            let path = path.canonicalize()?;
            fs::create_dir_all(dest.parent().context("Missing config directory.")?)?;
            fs::write(
                dest,
                path.to_str().context("The profile path must be UTF-8.")?,
            )?;
        }
        Ok(limits)
    }

    pub fn forget() -> Result<()> {
        #[cfg(windows)]
        return credentials::forget();
        #[cfg(not(windows))]
        match fs::remove_file(profile_path()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn endpoint(&self, path: &str) -> String {
        #[cfg(test)]
        if let Some(host) = &self.test_host {
            return format!("{host}/{path}");
        }
        format!("{HOST}/{path}")
    }

    pub fn limits(&self) -> Result<Limits> {
        response(
            self.agent
                .get(self.endpoint("settings"))
                .header("Authorization", self.auth.clone())
                .call(),
        )
    }

    pub fn history(&self, page: u32) -> Result<History> {
        response(
            self.agent
                .get(self.endpoint(&format!("uploads?page={page}&pageSize=10")))
                .header("Authorization", self.auth.clone())
                .call(),
        )
    }

    pub fn trash(&self, id: &str) -> Result<()> {
        ensure!(valid_code(id), "Invalid upload ID.");
        let result: Value = response(
            self.agent
                .delete(self.endpoint(&format!("uploads/{id}")))
                .header("Authorization", self.auth.clone())
                .call(),
        )?;
        ensure!(
            result["success"] == true,
            "Could not confirm removal. Refresh upload history."
        );
        Ok(())
    }

    pub fn send_clip(&self, path: &Path) -> Result<String> {
        self.post(
            Part::file(path)?
                .file_name("clip.mp4")
                .mime_str("video/mp4")?,
        )
    }

    fn post(&self, file: Part<'_>) -> Result<String> {
        let result: Value = response(
            self.agent
                .post(self.endpoint("upload"))
                .header("Authorization", self.auth.clone())
                .header("Accept", "application/json")
                .config()
                .timeout_global(Some(Duration::from_secs(600)))
                .build()
                .send(Form::new().part("file", file)),
        )?;
        share_url(&result)
    }
}

fn response<T: serde::de::DeserializeOwned>(
    result: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<T> {
    let mut response = result.map_err(|_| {
        anyhow!("No confirmation from twink.forsale. Check upload history before retrying.")
    })?;
    match response.status().as_u16() {
        200..=299 => {}
        401 | 403 => {
            bail!(KEY_REJECTED)
        }
        413 => bail!("The file exceeds the file size or storage limit on twink.forsale."),
        429 => bail!("The twink.forsale upload or request limit has been reached."),
        code => bail!("twink.forsale returned HTTP {code}."),
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(256 * 1024)
        .read_to_vec()
        .map_err(|_| anyhow!("Could not read the twink.forsale response. Check upload history."))?;
    serde_json::from_slice(&bytes)
        .map_err(|_| anyhow!("Unexpected twink.forsale response. Check upload history."))
}

fn valid_code(code: &str) -> bool {
    !code.is_empty()
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn share_url(response: &Value) -> Result<String> {
    let invalid =
        "Upload accepted, but no valid share link was returned. Check your twink.forsale uploads.";
    let value = response["url"].as_str().context(invalid)?;
    ensure!(valid_url(value), invalid);
    Ok(value.to_owned())
}

fn valid_url(value: &str) -> bool {
    let Ok(uri) = value.parse::<Uri>() else {
        return false;
    };
    // Accounts may have a custom sharing domain. Only copy the public file link.
    uri.scheme_str() == Some("https")
        && uri.host().is_some_and(|host| !host.is_empty())
        && !value.contains(['@', '#', '?', '\\'])
        && uri.path().strip_prefix("/f/").is_some_and(valid_code)
}

pub fn send(image: &RgbaImage) -> Result<String> {
    let account = Account::current()?;
    let png = encoded_png(image)?;
    account.post(
        Part::bytes(&png)
            .file_name("screenshot.png")
            .mime_str("image/png")?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn local_host(status: u16, reply: Value) -> (Account, thread::JoinHandle<(String, Vec<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut account = Account::new(authorization(profile().to_string().as_bytes()).unwrap());
        account.test_host = Some(format!("http://{}", listener.local_addr().unwrap()));
        account.agent = Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(4)))
            .build()
            .new_agent();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut headers).unwrap() > 0);
            }
            let headers = headers.to_ascii_lowercase();
            assert!(headers.contains("\r\nauthorization: bearer example-only\r\n"));
            let len = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap_or("0")
                .parse()
                .unwrap();
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            let text = reply.to_string();
            write!(stream, "HTTP/1.1 {status} Test\r\nLocation: /unexpected\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len()).unwrap();
            (headers, body)
        });
        (account, handle)
    }

    #[test]
    fn upload_budget_respects_file_and_storage_limits() {
        let (account, request) = local_host(
            200,
            json!({"maxFileSize": 500,"maxStorageLimit": 1000,"storageUsed":920}),
        );
        let mut limits = account.limits().unwrap();
        assert!(request.join().unwrap().0.starts_with("get /settings "));
        assert_eq!(limits.available().unwrap(), 80);
        limits.storage_used = 1001;
        assert!(limits.available().is_err());
        limits.max_storage_limit = None;
        assert_eq!(limits.available().unwrap(), 500);
    }

    #[test]
    fn history_uses_validated_links_and_only_authenticated_trash() {
        let (account, request) = local_host(
            200,
            json!({"page":2,"pageSize":10,"filteredTotal":11,
            "uploads":[{"id":"id-1","originalName":"clip.mp4","size":111,"createdAt":"2026-12-27T00:00:00Z",
            "url":"https://files.example/f/pub","isRevoked":false,"isPending":false}]}),
        );
        let mut history = account.history(2).unwrap();
        assert!(
            request
                .join()
                .unwrap()
                .0
                .starts_with("get /uploads?page=2&pagesize=10 ")
        );
        let item = &mut history.uploads[0];
        assert_eq!(item.link(), Some("https://files.example/f/pub"));
        item.is_revoked = true;
        assert!(item.link().is_none());
        let (account, request) = local_host(200, json!({"success":true}));
        assert!(account.trash("id-1?permanent=true").is_err());
        assert!(account.trash("../settings").is_err());
        account.trash(&item.id).unwrap();
        assert!(
            request
                .join()
                .unwrap()
                .0
                .starts_with("delete /uploads/id-1 ")
        );
    }

    #[test]
    fn sends_file_bytes_with_generic_name_and_returns_only_public_url() {
        let (account, request) = local_host(
            200,
            json!({"url":"https://files.example/f/abc","deletionUrl":"private"}),
        );
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        assert_eq!(
            account.send_clip(&path).unwrap(),
            "https://files.example/f/abc"
        );
        let (headers, body) = request.join().unwrap();
        assert!(headers.starts_with("post /upload "));
        let body = String::from_utf8(body).unwrap();
        assert!(body.contains("name=\"file\"; filename=\"clip.mp4\""));
        assert!(body.contains("video/mp4"));
        assert!(body.contains(&fs::read_to_string(path).unwrap()));
    }

    #[test]
    fn rejected_keys_redirects_and_invalid_replies_never_echo_the_response() {
        for status in [200, 302, 401, 413, 429] {
            let (account, request) = local_host(status, json!({"message":"sensitive"}));
            let error = account.limits().err().unwrap().to_string();
            assert!(!error.contains("sensitive") && !error.contains("example-only"));
            request.join().unwrap();
        }
    }

    #[test]
    fn upload_png_preserves_the_composited_selection() {
        let mut selected = RgbaImage::from_pixel(12, 7, image::Rgba([231, 56, 103, 255]));
        selected.put_pixel(5, 2, image::Rgba([0, 0, 0, 255]));
        let png = encoded_png(&selected).unwrap();
        let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png).unwrap();
        assert_eq!(decoded.to_rgba8(), selected);
    }

    fn profile() -> Value {
        json!({
            "RequestURL":ENDPOINT, "RequestMethod":"POST", "Body":"MultipartFormData",
            "FileFormName":"file", "Headers":{"Authorization":"Bearer example-only"}
        })
    }

    #[test]
    fn reads_single_or_combined_sharex_configs_for_the_exact_host() {
        let single = profile();
        let mut other = profile();
        other["RequestURL"] = json!("https://twink.forsale.example/upload");
        assert!(authorization(other.to_string().as_bytes()).is_err());
        let list = json!({"CustomUploadersList":[other,single]});
        for config in [single, list] {
            let header = authorization(format!("\u{feff}{config}").as_bytes()).unwrap();
            assert!(header.is_sensitive());
            assert_eq!(header, "Bearer example-only");
        }
    }

    #[test]
    fn rejects_invalid_or_ambiguous_authorization_without_echoing_it() {
        let mut bad = profile();
        bad["Headers"]["Authorization"] = json!("Bearer invalid-value\r\nX-Test: a");
        let error = authorization(bad.to_string().as_bytes()).unwrap_err();
        assert!(!error.to_string().contains("invalid-value"));
        let two = json!({"CustomUploadersList":[profile(),profile()]});
        assert!(authorization(two.to_string().as_bytes()).is_err());
    }

    #[test]
    fn only_returns_https_share_links_including_custom_domains() {
        let url = "https://files.example/f/abc123";
        assert_eq!(
            share_url(&json!({"url":url,"deletion_url":"private"})).unwrap(),
            url
        );
        for bad in [
            "http://files.example/f/test",
            "https://files.example/delete/test",
            "file:///tmp/name",
            "https://key@files.example/f/abc123",
            "https://files.example/f/abc?secret",
        ] {
            assert!(share_url(&json!({"url":bad})).is_err());
        }
    }
}
