use anyhow::{Context, Result, anyhow, bail, ensure};
use image::{ExtendedColorType, ImageEncoder, RgbaImage, codecs::png::PngEncoder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

#[cfg(windows)]
mod credentials;
#[cfg(target_os = "linux")]
#[path = "upload/keyring.rs"]
mod credentials;
mod sent;
mod sharex;
mod twink;
pub use sent::{Sent, SentLog};
use std::hash::{BuildHasher, RandomState};
#[cfg(not(windows))]
use std::path::PathBuf;
use std::{env, fs, time::Duration};
use ureq::{
    Agent,
    http::{HeaderName, HeaderValue, Uri},
    tls::{RootCerts, TlsConfig, TlsProvider},
    unversioned::multipart::{Form, Part},
};

const NOT_CONNECTED: &str = "Connect an uploader in Settings > Sharing.";
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// A service that takes uploads. A new one needs a variant here and a saved form that
/// `Provider::from_saved` can tell apart.
enum Provider {
    Twink(twink::Twink),
    ShareX(Box<sharex::Uploader>),
}

impl Provider {
    fn import(path: &Path) -> Result<Self> {
        Self::from_profiles(&profiles(path)?)
    }

    fn from_profiles(profiles: &[Value]) -> Result<Self> {
        if let Some(twink) = twink_profile(profiles)? {
            return Ok(Self::Twink(twink));
        }
        match profiles {
            [] => bail!("This file has no uploader."),
            [profile] => Ok(Self::ShareX(Box::new(sharex::Uploader::import(profile)?))),
            _ => bail!(
                "This file has several uploaders. In ShareX, export the one to use as a .sxcu file."
            ),
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn from_saved(saved: &str) -> Result<Self> {
        Ok(if saved.starts_with('{') {
            Self::ShareX(Box::new(sharex::Uploader::from_saved(saved)?))
        } else {
            Self::Twink(twink::Twink::new(twink::bearer(saved)?))
        })
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn to_saved(&self) -> Result<Vec<u8>> {
        match self {
            Self::Twink(twink) => Ok(twink.auth.as_bytes().to_vec()),
            Self::ShareX(uploader) => uploader.to_saved(),
        }
    }
}

fn twink_profile(profiles: &[Value]) -> Result<Option<twink::Twink>> {
    let mut matches = profiles.iter().filter(|profile| twink::matches(profile));
    let profile = matches.next();
    ensure!(
        matches.next().is_none(),
        "Multiple twink.forsale profiles found. Set CHROMA_SHAREX_CONFIG to the .sxcu file to use."
    );
    profile.map(twink::Twink::from_profile).transpose()
}

fn profiles(path: &Path) -> Result<Vec<Value>> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let file = fs::File::open(path).context("Could not open the uploader file.")?;
    use std::io::Read;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .context("Could not read the uploader file.")?;
    ensure!(
        bytes.len() as u64 <= LIMIT,
        "The uploader file exceeds 4 MiB."
    );
    parse_profiles(&bytes)
}

fn parse_profiles(bytes: &[u8]) -> Result<Vec<Value>> {
    let mut config: Value =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
            .map_err(|_| anyhow!("The uploader file is not valid JSON."))?;
    Ok(
        match config.get_mut("CustomUploadersList").map(Value::take) {
            Some(Value::Array(profiles)) => profiles,
            _ => vec![config],
        },
    )
}

#[cfg(not(windows))]
fn profile_path() -> PathBuf {
    protocol::config_path().with_file_name("uploader-path")
}

#[cfg(not(windows))]
fn forget_profile_path() -> Result<()> {
    match fs::remove_file(profile_path()) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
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

fn is_link(link: &str) -> bool {
    let rest = link
        .strip_prefix("https://")
        .or_else(|| link.strip_prefix("http://"));
    rest.is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'))
        && !link.contains(|c: char| c.is_whitespace() || c.is_control())
}

/// A number that can't be guessed. The standard library seeds its hashers from the system.
fn random() -> u64 {
    RandomState::new().hash_one(())
}

fn check_status(status: u16, name: &str) -> Result<()> {
    match status {
        200..=299 => Ok(()),
        401 | 403 => bail!("{name} refused access. Check its key and permissions."),
        413 => bail!("The file exceeds the file size or storage limit on {name}."),
        429 => bail!("The upload or request limit on {name} has been reached."),
        code => bail!("{name} returned HTTP {code}."),
    }
}

fn read_reply(response: &mut ureq::http::Response<ureq::Body>) -> Result<Vec<u8>, ureq::Error> {
    response
        .body_mut()
        .with_config()
        .limit(256 * 1024)
        .read_to_vec()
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

#[derive(Clone, Copy)]
enum Media<'a> {
    Png(&'a [u8]),
    Clip(&'a Path),
}

impl<'a> Media<'a> {
    fn generic_name(self) -> &'static str {
        match self {
            Self::Png(_) => "screenshot.png",
            Self::Clip(_) => "clip.mp4",
        }
    }

    fn mime(self) -> &'static str {
        match self {
            Self::Png(_) => "image/png",
            Self::Clip(_) => "video/mp4",
        }
    }

    fn part(self, name: &str) -> Result<Part<'a>> {
        let part = match self {
            Self::Png(png) => Part::bytes(png),
            Self::Clip(path) => Part::file(path)?,
        };
        Ok(part.file_name(name).mime_str(self.mime())?)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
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

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct History {
    pub uploads: Vec<Upload>,
    pub page: u32,
    pub page_size: u32,
    pub filtered_total: u32,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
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
        (!self.is_revoked && !self.is_pending && twink::valid_url(&self.url)).then_some(&self.url)
    }
}

/// What the connected service is and offers.
#[derive(Clone, Debug, PartialEq)]
pub struct Connection {
    pub name: String,
    /// Whether it has limits, an upload history and a Trash.
    pub managed: bool,
    /// Whether it takes clips, not only screenshots.
    pub clips: bool,
    /// Whether `Account::forget` removes it. Otherwise ShareX's settings hold it.
    pub saved: bool,
    /// Only known after asking the service.
    pub limits: Option<Limits>,
}

pub struct Account {
    provider: Provider,
    /// Whether `forget` removes it. Otherwise ShareX's settings hold it.
    saved: bool,
}

impl Account {
    pub fn find() -> Result<Option<Self>> {
        let account = |provider, saved| Self { provider, saved };
        #[cfg(not(windows))]
        match fs::read_to_string(profile_path()) {
            Ok(path) => return Ok(Some(account(Provider::import(Path::new(&path))?, true))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => bail!("Could not read the configured uploader path."),
        }
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(saved) = credentials::load()? {
            return Ok(Some(account(Provider::from_saved(&saved)?, true)));
        }
        if let Some(path) =
            env::var_os("CHROMA_SHAREX_CONFIG").or_else(|| env::var_os("JTP_SHAREX_CONFIG"))
        {
            return Ok(Some(account(Provider::import(Path::new(&path))?, false)));
        }
        let shared = dirs::document_dir().map(|dir| dir.join("ShareX/UploadersConfig.json"));
        let Some(shared) = shared.filter(|path| path.is_file()) else {
            return Ok(None);
        };
        // Nobody chose this file, so the other uploaders in it aren't used.
        let twink = twink_profile(&profiles(&shared)?)?;
        Ok(twink.map(|twink| account(Provider::Twink(twink), false)))
    }

    pub fn current() -> Result<Self> {
        Self::find()?.context(NOT_CONNECTED)
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub fn connect(key: &str) -> Result<Connection> {
        let key = key.trim();
        let key = key.strip_prefix("Bearer ").unwrap_or(key);
        let twink = twink::Twink::new(twink::bearer(&format!("Bearer {key}"))?);
        let account = Self {
            provider: Provider::Twink(twink),
            saved: true,
        };
        let connection = account.check()?;
        credentials::save(account.provider.to_saved()?)?;
        #[cfg(not(windows))]
        forget_profile_path()?;
        Ok(connection)
    }

    pub fn import(path: &Path) -> Result<Connection> {
        let account = Self {
            provider: Provider::import(path)?,
            saved: true,
        };
        let connection = account.check()?;
        #[cfg(windows)]
        credentials::save(account.provider.to_saved()?)?;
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
        Ok(connection)
    }

    pub fn forget() -> Result<()> {
        #[cfg(not(windows))]
        forget_profile_path()?;
        #[cfg(any(windows, target_os = "linux"))]
        credentials::forget()?;
        Ok(())
    }

    pub fn connection(&self) -> Connection {
        match &self.provider {
            Provider::Twink(_) => Connection {
                name: twink::NAME.into(),
                managed: true,
                clips: true,
                saved: self.saved,
                limits: None,
            },
            Provider::ShareX(uploader) => Connection {
                name: uploader.name().into(),
                managed: false,
                clips: uploader.takes_clips(),
                saved: self.saved,
                limits: None,
            },
        }
    }

    /// Asks the service whether it accepts the account, if it offers a way to.
    pub fn check(&self) -> Result<Connection> {
        let limits = match &self.provider {
            Provider::Twink(twink) => Some(twink.limits()?),
            Provider::ShareX(_) => None,
        };
        Ok(Connection {
            limits,
            ..self.connection()
        })
    }

    /// How large a clip may be, in bytes.
    pub fn available(&self) -> Result<u64> {
        match &self.provider {
            Provider::Twink(twink) => twink.limits()?.available(),
            Provider::ShareX(uploader) => {
                uploader.ensure_takes_clips()?;
                Ok(u64::MAX)
            }
        }
    }

    pub fn history(&self, page: u32) -> Result<History> {
        self.managed()?.history(page)
    }

    pub fn trash(&self, id: &str) -> Result<()> {
        self.managed()?.trash(id)
    }

    fn managed(&self) -> Result<&twink::Twink> {
        match &self.provider {
            Provider::Twink(twink) => Ok(twink),
            Provider::ShareX(uploader) => {
                bail!("{} has no upload history in Chroma.", uploader.name())
            }
        }
    }

    /// Uploads a clip and remembers it under `name` with a picture of it.
    pub fn send_clip(&self, path: &Path, name: &str, picture: Option<RgbaImage>) -> Result<String> {
        self.send(Media::Clip(path), name, picture, &SentLog::open())
    }

    fn send(
        &self,
        media: Media<'_>,
        name: &str,
        picture: Option<RgbaImage>,
        log: &SentLog,
    ) -> Result<String> {
        let link = match &self.provider {
            Provider::Twink(twink) => twink.send(media),
            Provider::ShareX(uploader) => uploader.send(media),
        }?;
        let sent = Sent {
            id: String::new(),
            name: name.into(),
            service: self.connection().name,
            link: link.clone(),
            clip: matches!(media, Media::Clip(_)),
            time: 0,
        };
        // The file is online, so the user needs the link in any case.
        if let Err(e) = log.add(sent, picture) {
            eprintln!("Couldn't remember the upload: {e:#}");
        }
        Ok(link)
    }
}

/// Uploads a screenshot and remembers it under `name`.
pub fn send(image: &RgbaImage, name: &str) -> Result<String> {
    let account = Account::current()?;
    let png = encoded_png(image)?;
    account.send(
        Media::Png(&png),
        name,
        Some(image.clone()),
        &SentLog::open(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn upload_png_preserves_the_composited_selection() {
        let mut selected = RgbaImage::from_pixel(12, 7, image::Rgba([231, 56, 103, 255]));
        selected.put_pixel(5, 2, image::Rgba([0, 0, 0, 255]));
        let png = encoded_png(&selected).unwrap();
        let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png).unwrap();
        assert_eq!(decoded.to_rgba8(), selected);
    }

    fn twink() -> Value {
        json!({
            "RequestURL":"https://twink.forsale/upload", "RequestMethod":"POST",
            "Body":"MultipartFormData", "FileFormName":"file",
            "Headers":{"Authorization":"Bearer example-only"}
        })
    }

    fn other() -> Value {
        json!({
            "Version":"17.0.0", "Name":"Files", "RequestURL":"https://files.example/upload",
            "Body":"MultipartFormData", "FileFormName":"file", "URL":"{json:url}",
            "Headers":{"Authorization":"secret-key"}
        })
    }

    fn import(config: &Value) -> Result<Connection> {
        let profiles = parse_profiles(format!("\u{feff}{config}").as_bytes())?;
        let provider = Provider::from_profiles(&profiles)?;
        let saved = true;
        Ok(Account { provider, saved }.connection())
    }

    #[test]
    fn a_profile_connects_the_service_it_is_for() {
        for config in [
            twink(),
            json!({"CustomUploadersList":[other(), other(), twink()]}),
        ] {
            let connection = import(&config).unwrap();
            assert!(connection.managed && connection.name == "twink.forsale");
        }
        for config in [other(), json!({"CustomUploadersList":[other()]})] {
            let connection = import(&config).unwrap();
            assert!(!connection.managed && connection.clips);
            assert_eq!(connection.name, "Files (files.example)");
        }
        for profiles in [
            vec![],
            vec![other(), other()],
            vec![twink(), twink(), other()],
        ] {
            assert!(import(&json!({"CustomUploadersList":profiles})).is_err());
        }
        for config in [json!([twink()]), json!("text"), json!(1), Value::Null] {
            assert!(import(&config).is_err());
        }
    }

    #[test]
    fn only_twink_forsale_is_taken_from_a_file_nobody_chose() {
        assert!(twink_profile(&[other()]).unwrap().is_none());
        assert!(twink_profile(&[other(), twink()]).unwrap().is_some());
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn saved_connections_open_the_same_service() {
        for (config, name) in [
            (twink(), "twink.forsale"),
            (other(), "Files (files.example)"),
        ] {
            let provider = Provider::from_profiles(&[config]).unwrap();
            let saved = String::from_utf8(provider.to_saved().unwrap()).unwrap();
            let provider = Provider::from_saved(&saved).unwrap();
            assert_eq!(provider.to_saved().unwrap(), saved.as_bytes());
            let saved = true;
            assert_eq!(Account { provider, saved }.connection().name, name);
        }
    }
}
