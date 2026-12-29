use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use std::collections::BTreeMap;
use std::hash::{BuildHasher, RandomState};
use ureq::http::HeaderMap;

/// The parts of a ShareX custom uploader that sending a file needs.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Config {
    version: Option<String>,
    name: Option<String>,
    destination_type: Option<String>,
    request_method: Option<String>,
    #[serde(rename = "RequestURL")]
    request_url: Option<String>,
    parameters: Option<BTreeMap<String, String>>,
    headers: Option<BTreeMap<String, String>>,
    body: Option<String>,
    arguments: Option<BTreeMap<String, String>>,
    file_form_name: Option<String>,
    #[serde(rename = "URL")]
    url: Option<String>,
}

pub(super) struct Uploader {
    config: Config,
    name: String,
    agent: Agent,
}

impl Uploader {
    pub(super) fn import(profile: &Value) -> Result<Self> {
        let mut config = Config::deserialize(with_known_names(profile))
            .map_err(|_| anyhow!("This file is not a ShareX custom uploader."))?;
        if let Some(url) = config
            .request_url
            .as_mut()
            .filter(|url| !url.contains("://"))
        {
            url.insert_str(0, "https://");
        }
        let version = version(config.version.as_deref().unwrap_or_default());
        ensure!(
            version > [12, 3, 1],
            "This uploader is from an old version of ShareX. Import it there and export it again."
        );
        if version <= [13, 7, 1] {
            ensure!(
                profile["RegexList"].as_array().is_none_or(Vec::is_empty),
                "This uploader is from an old version of ShareX. Import it there and export it \
                 again."
            );
            config.templates_mut().for_each(|text| *text = modern(text));
        }
        Self::new(config)
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub(super) fn from_saved(saved: &str) -> Result<Self> {
        let config = serde_json::from_str(saved)
            .map_err(|_| anyhow!("The saved uploader is damaged. Connect it again."))?;
        Self::new(config)
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub(super) fn to_saved(&self) -> Result<Vec<u8>> {
        let mut config = serde_json::to_value(&self.config)?;
        if let Some(fields) = config.as_object_mut() {
            fields.retain(|_, value| !value.is_null());
        }
        Ok(serde_json::to_vec(&config)?)
    }

    fn new(config: Config) -> Result<Self> {
        let url = config.request_url.as_deref().unwrap_or_default();
        let host = host(url).context("This uploader needs a fixed address with https://.")?;
        ensure!(
            config.takes("FileUploader") || config.takes("ImageUploader"),
            "This uploader doesn't take files or images."
        );
        ensure!(
            matches!(config.method().as_str(), "POST" | "PUT" | "PATCH"),
            "Chroma can't send files with this uploader's request method."
        );
        match config.body().as_str() {
            "binary" => {}
            "multipartformdata" => {
                let field = config.file_form_name.as_deref().unwrap_or_default();
                ensure!(
                    !field.is_empty(),
                    "This uploader has no name for the file's form field."
                );
            }
            _ => bail!("Chroma only supports uploaders that send a form with a file, or a file."),
        }
        for name in config.headers.iter().flatten().map(|(name, _)| name) {
            ensure!(
                name.parse::<HeaderName>().is_ok(),
                "This uploader has an invalid header."
            );
        }
        for text in config.request_templates() {
            check(&parse(text)?, false)?;
        }
        check(&parse(config.url.as_deref().unwrap_or_default())?, true)?;
        Ok(Self {
            name: config.display_name(host),
            config,
            agent: client(),
        })
    }

    pub(super) fn name(&self) -> &str {
        &self.name
    }

    pub(super) fn takes_clips(&self) -> bool {
        self.config.takes("FileUploader")
    }

    pub(super) fn ensure_takes_clips(&self) -> Result<()> {
        ensure!(self.takes_clips(), "{} only takes screenshots.", self.name);
        Ok(())
    }

    pub(super) fn send(&self, media: Media<'_>) -> Result<String> {
        let extension = match media {
            Media::Png(_) => "png",
            Media::Clip(_) => {
                self.ensure_takes_clips()?;
                "mp4"
            }
        };
        // Some services store a file under the name it is sent with, replacing an earlier one.
        let file_name = format!("{:016x}.{extension}", random());
        let fill = |text: &str| render(&parse(text)?, &file_name, None);

        let config = &self.config;
        let url = fill(config.request_url.as_deref().unwrap_or_default())?;
        let name = &self.name;
        ensure!(
            url.parse::<Uri>().is_ok(),
            "The address of {name} is not valid."
        );
        let mut request = match config.method().as_str() {
            "PUT" => self.agent.put(url),
            "PATCH" => self.agent.patch(url),
            _ => self.agent.post(url),
        };
        for (name, value) in config.parameters.iter().flatten() {
            request = request.query(name, fill(value)?);
        }
        let binary = config.body() == "binary";
        let mut typed = false;
        for (name, value) in config.headers.iter().flatten() {
            let content_type = name.eq_ignore_ascii_case("content-type");
            // The length and the form's boundary are only known here.
            if name.eq_ignore_ascii_case("content-length") || content_type && !binary {
                continue;
            }
            typed |= content_type;
            let mut value = HeaderValue::from_str(&fill(value)?)
                .map_err(|_| anyhow!("This uploader has an invalid header."))?;
            value.set_sensitive(true);
            request = request.header(name, value);
        }
        if binary && !typed {
            request = request.header("Content-Type", media.mime());
        }
        let request = request
            .config()
            .timeout_global(Some(UPLOAD_TIMEOUT))
            .build();
        let result = if binary {
            match media {
                Media::Png(png) => request.send(png),
                Media::Clip(path) => request.send(fs::File::open(path)?),
            }
        } else {
            let mut arguments = Vec::new();
            for (name, value) in config.arguments.iter().flatten() {
                arguments.push((name, fill(value)?));
            }
            let mut form = Form::new();
            for (name, value) in &arguments {
                form = form.text(name, value);
            }
            let field = config.file_form_name.as_deref().unwrap_or_default();
            request.send(form.part(field, media.part(&file_name)?))
        };

        let mut response = result.map_err(|e| match e {
            ureq::Error::HostNotFound
            | ureq::Error::ConnectionFailed
            | ureq::Error::Timeout(ureq::Timeout::Resolve | ureq::Timeout::Connect) => {
                anyhow!("Could not reach {name}.")
            }
            _ => anyhow!("No confirmation from {name}. The file may have been uploaded anyway."),
        })?;
        check_status(response.status().as_u16(), name)?;
        let link = read_reply(&mut response).ok().and_then(|bytes| {
            let text = String::from_utf8(bytes).ok()?;
            let reply = Reply {
                text: text.trim(),
                headers: response.headers(),
            };
            let link = match config.url.as_deref().unwrap_or_default() {
                "" => reply.text.into(),
                url => render(&parse(url).ok()?, &file_name, Some(&reply)).ok()?,
            };
            is_link(&link).then_some(link)
        });
        link.with_context(|| format!("{name} took the file, but returned no valid link to it."))
    }
}

impl Config {
    fn method(&self) -> String {
        let method = self.request_method.as_deref().unwrap_or("POST");
        method.to_ascii_uppercase()
    }

    fn body(&self) -> String {
        self.body
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase()
    }

    fn takes(&self, destination: &str) -> bool {
        let Some(types) = &self.destination_type else {
            return true;
        };
        let mut types = types.split(',').map(str::trim);
        types
            .any(|kind| kind.eq_ignore_ascii_case(destination) || kind.eq_ignore_ascii_case("None"))
    }

    /// Includes the host, because the name could claim to be another service.
    fn display_name(&self, host: &str) -> String {
        let name = self.name.as_deref().unwrap_or_default();
        let name: String = name.chars().filter(|c| !c.is_control()).take(40).collect();
        match name.trim() {
            name if name.is_empty() || name.eq_ignore_ascii_case(host) => host.into(),
            name => format!("{name} ({host})"),
        }
    }

    fn request_templates(&self) -> impl Iterator<Item = &String> {
        let maps = [&self.parameters, &self.headers, &self.arguments];
        let values = maps.into_iter().flatten().flat_map(BTreeMap::values);
        self.request_url.iter().chain(values)
    }

    fn templates_mut(&mut self) -> impl Iterator<Item = &mut String> {
        let maps = [&mut self.parameters, &mut self.headers, &mut self.arguments];
        let values = maps.into_iter().flatten().flat_map(BTreeMap::values_mut);
        self.request_url
            .iter_mut()
            .chain(&mut self.url)
            .chain(values)
    }
}

/// Finds the host that files are sent to, which can't depend on `{ }`.
fn host(url: &str) -> Option<&str> {
    let scheme = url.get(..8)?;
    let rest = url[8..].split(['/', '?', '#']).next()?;
    let host = rest.split(':').next()?;
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
    let valid = scheme.eq_ignore_ascii_case("https://")
        && !host.is_empty()
        && host.chars().all(plain)
        && rest.parse::<Uri>().is_ok();
    valid.then_some(host)
}

/// Spells the settings like `Config` does, because ShareX ignores their case.
fn with_known_names(profile: &Value) -> Value {
    const NAMES: [&str; 11] = [
        "Version",
        "Name",
        "DestinationType",
        "RequestMethod",
        "RequestURL",
        "Parameters",
        "Headers",
        "Body",
        "Arguments",
        "FileFormName",
        "URL",
    ];
    let fields = profile.as_object().into_iter().flatten();
    let known = fields.filter_map(|(name, value)| {
        let known = NAMES
            .iter()
            .find(|known| known.eq_ignore_ascii_case(name))?;
        Some((known.to_string(), value.clone()))
    });
    Value::Object(known.collect())
}

fn is_link(link: &str) -> bool {
    let rest = link
        .strip_prefix("https://")
        .or_else(|| link.strip_prefix("http://"));
    rest.is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'))
        && !link.contains(|c: char| c.is_whitespace() || c.is_control())
}

fn version(text: &str) -> [u32; 3] {
    let mut parts = text.split('.').map(|part| part.parse().unwrap_or(0));
    [(); 3].map(|()| parts.next().unwrap_or(0))
}

/// Turns `$json:url$`, as ShareX 13.7.1 and older wrote it, into `{json:url}`.
fn modern(text: &str) -> String {
    let mut out = String::new();
    let mut open = false;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '$' => {
                out.push(if open { '}' } else { '{' });
                open = !open;
            }
            '{' | '}' => out.extend(['\\', c]),
            '\\' => {
                out.push('\\');
                out.extend(chars.next());
            }
            _ => out.push(c),
        }
    }
    out
}

/// A number that can't be guessed. The standard library seeds its hashers from the system.
fn random() -> u64 {
    RandomState::new().hash_one(())
}

enum Piece {
    Text(String),
    Call(String, Vec<Vec<Piece>>),
}

struct Reply<'a> {
    text: &'a str,
    headers: &'a HeaderMap,
}

fn parse(text: &str) -> Result<Vec<Piece>> {
    parse_until(&mut text.chars().peekable(), 0)
}

/// Reads up to the `|` or `}` that ends an argument, or to the end outside of calls.
fn parse_until(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    depth: u32,
) -> Result<Vec<Piece>> {
    const INVALID: &str = "This uploader has an unfinished { }.";
    ensure!(depth < 16, INVALID);
    let mut pieces = Vec::new();
    let mut text = String::new();
    while let Some(&c) = chars.peek() {
        if depth > 0 && matches!(c, '|' | '}') {
            break;
        }
        chars.next();
        match c {
            '\\' => text.extend(chars.next()),
            '{' => {
                if !text.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut text)));
                }
                let mut name = String::new();
                let mut arguments = Vec::new();
                loop {
                    match chars.next().context(INVALID)? {
                        '}' => break,
                        ':' => {
                            loop {
                                arguments.push(parse_until(chars, depth + 1)?);
                                if chars.next().context(INVALID)? == '}' {
                                    break;
                                }
                            }
                            break;
                        }
                        c => name.push(c.to_ascii_lowercase()),
                    }
                }
                pieces.push(Piece::Call(name, arguments));
            }
            _ => text.push(c),
        }
    }
    if !text.is_empty() {
        pieces.push(Piece::Text(text));
    }
    Ok(pieces)
}

/// Finds what can't work before anything is uploaded.
fn check(pieces: &[Piece], has_reply: bool) -> Result<()> {
    for piece in pieces {
        let Piece::Call(name, arguments) = piece else {
            continue;
        };
        for argument in arguments {
            check(argument, has_reply)?;
        }
        let supported = match (name.as_str(), arguments.len()) {
            ("filename" | "input", 0) | ("random", 1..) | ("base64", 1) => true,
            ("response", 0) | ("header", 1) | ("json", 1 | 2) | ("regex", 1..=3) => has_reply,
            _ => false,
        };
        if !supported {
            // Anything else between braces could be part of a key.
            const NAMES: [&str; 14] = [
                "filename",
                "input",
                "random",
                "base64",
                "response",
                "responseurl",
                "header",
                "json",
                "xml",
                "regex",
                "select",
                "prompt",
                "inputbox",
                "outputbox",
            ];
            let used = NAMES.iter().find(|known| *known == name);
            let used = used.map_or("{ }".into(), |name| format!("{{{name}}}"));
            bail!("This uploader uses {used} in a way Chroma doesn't support.");
        }
        let pattern = match (name.as_str(), arguments.as_slice()) {
            ("json", [.., path]) => {
                if let [Piece::Text(path)] = path.as_slice() {
                    json_path(path)?;
                }
                continue;
            }
            ("regex", [pattern] | [pattern, _] | [_, pattern, _]) => pattern,
            _ => continue,
        };
        if let [Piece::Text(pattern)] = pattern.as_slice() {
            regex(pattern)?;
        }
    }
    Ok(())
}

fn render(pieces: &[Piece], file_name: &str, reply: Option<&Reply>) -> Result<String> {
    let mut out = String::new();
    for piece in pieces {
        match piece {
            Piece::Text(text) => out.push_str(text),
            Piece::Call(name, arguments) => {
                let arguments = arguments
                    .iter()
                    .map(|argument| render(argument, file_name, reply))
                    .collect::<Result<Vec<_>>>()?;
                let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
                out.push_str(&call(name, &arguments, file_name, reply)?);
            }
        }
    }
    Ok(out)
}

fn call(name: &str, arguments: &[&str], file_name: &str, reply: Option<&Reply>) -> Result<String> {
    let reply = || reply.context("There is no response yet.");
    Ok(match (name, arguments) {
        ("filename", []) => file_name.into(),
        // It stands for text or an address being shared, never for a file.
        ("input", []) => String::new(),
        ("random", choices @ [_, ..]) => {
            let index = random() % choices.len() as u64;
            choices[index as usize].into()
        }
        ("base64", [text]) => STANDARD.encode(text),
        ("response", []) => reply()?.text.into(),
        ("header", [name]) => {
            let value = reply()?.headers.get(*name);
            let value = value.and_then(|value| value.to_str().ok());
            value.context("The header is missing.")?.into()
        }
        ("json", [path]) => json(reply()?.text, path)?,
        ("json", [input, path]) => json(input, path)?,
        ("regex", [pattern]) => find(reply()?.text, pattern, "")?,
        ("regex", [pattern, group]) => find(reply()?.text, pattern, group)?,
        ("regex", [input, pattern, group]) => find(input, pattern, group)?,
        _ => bail!("Unsupported function."),
    })
}

fn regex(pattern: &str) -> Result<Regex> {
    Regex::new(pattern).map_err(|_| anyhow!("Chroma doesn't support this uploader's {{regex}}."))
}

fn find(text: &str, pattern: &str, group: &str) -> Result<String> {
    let found = regex(pattern)?.captures(text).context("Nothing matches.")?;
    let part = match group.parse() {
        _ if group.is_empty() => found.get(0),
        Ok(index) => found.get(index),
        Err(_) => found.name(group),
    };
    Ok(part.context("Nothing matches.")?.as_str().into())
}

#[derive(Debug, PartialEq)]
enum Step {
    Key(String),
    Index(usize),
}

/// Reads a path such as `files[0].url` or `$['files'][0]`.
fn json_path(path: &str) -> Result<Vec<Step>> {
    let unsupported = || anyhow!("Chroma doesn't support this uploader's {{json}}.");
    let mut steps = Vec::new();
    let mut rest = path.strip_prefix('$').unwrap_or(path);
    while !rest.is_empty() {
        if let Some(inside) = rest.strip_prefix('[') {
            let quote = inside.chars().next().filter(|c| matches!(c, '\'' | '"'));
            if let Some(quote) = quote {
                let (key, after) = inside[1..].split_once(quote).ok_or_else(unsupported)?;
                steps.push(Step::Key(key.into()));
                rest = after.strip_prefix(']').ok_or_else(unsupported)?;
            } else {
                let (index, after) = inside.split_once(']').ok_or_else(unsupported)?;
                steps.push(Step::Index(index.parse().map_err(|_| unsupported())?));
                rest = after;
            }
            continue;
        }
        let name = rest.strip_prefix('.').unwrap_or(rest);
        let end = name.find(['.', '[']).unwrap_or(name.len());
        let (key, after) = name.split_at(end);
        if key.is_empty() || key.contains(['*', '?', '(']) {
            return Err(unsupported());
        }
        steps.push(Step::Key(key.into()));
        rest = after;
    }
    Ok(steps)
}

fn json(text: &str, path: &str) -> Result<String> {
    let value: Value = serde_json::from_str(text).context("The response isn't JSON.")?;
    let steps = json_path(path)?;
    let found = steps.iter().try_fold(&value, |value, step| match step {
        Step::Key(key) => value.get(key),
        Step::Index(index) => value.get(index),
    });
    Ok(match found.context("The value is missing.")? {
        Value::String(text) => text.clone(),
        value @ (Value::Number(_) | Value::Bool(_)) => value.to_string(),
        _ => bail!("The value isn't text."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread::{self, JoinHandle};

    fn profile() -> Value {
        json!({
            "Version": "17.0.0",
            "Name": "Files",
            "DestinationType": "ImageUploader, FileUploader",
            "RequestMethod": "POST",
            "RequestURL": "https://files.example/api/upload",
            "Parameters": {"folder": "a b"},
            "Headers": {"X-Key": "secret-key"},
            "Body": "MultipartFormData",
            "Arguments": {"token": "secret-token"},
            "FileFormName": "sharex",
            "URL": "{json:files[0].url}",
        })
    }

    fn with(changes: Value) -> Value {
        let mut profile = profile();
        for (key, value) in changes.as_object().unwrap() {
            profile[key] = value.clone();
        }
        profile
    }

    /// Sends a file to a local server, and returns the result and the request.
    fn send(changes: Value, media: Media, status: &str, reply: &str) -> (Result<String>, String) {
        let mut uploader = Uploader::import(&with(changes)).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let url = uploader.config.request_url.as_mut().unwrap();
        *url = url.replace("https://files.example", &format!("http://{address}"));
        uploader.agent = Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .new_agent();
        let answer = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        );
        let server: JoinHandle<String> = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let timeout = Some(Duration::from_secs(4));
            stream.set_read_timeout(timeout).unwrap();
            let mut reader = BufReader::new(&stream);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut request).unwrap() > 0);
            }
            let lower = request.to_ascii_lowercase();
            let length = lower
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "));
            let mut body = vec![0; length.unwrap().parse().unwrap()];
            reader.read_exact(&mut body).unwrap();
            stream.write_all(answer.as_bytes()).unwrap();
            request + &String::from_utf8_lossy(&body)
        });
        (uploader.send(media), server.join().unwrap())
    }

    const REPLY: &str = r#"{"files":[{"url":"https://files.example/a.mp4"}]}"#;

    #[test]
    fn a_form_carries_the_file_and_everything_the_uploader_adds() {
        let media = Media::Png(b"picture");
        let (link, request) = send(json!({}), media, "200 OK", REPLY);
        assert_eq!(link.unwrap(), "https://files.example/a.mp4");
        assert!(request.starts_with("POST /api/upload?folder=a%20b HTTP/1.1\r\n"));
        assert!(request.to_ascii_lowercase().contains("x-key: secret-key"));
        for part in [
            "name=\"token\"",
            "secret-token",
            "name=\"sharex\"",
            "picture",
        ] {
            assert!(request.contains(part), "{part}");
        }
    }

    #[test]
    fn files_can_be_sent_alone_under_a_new_name_each_time() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let changes = json!({
            "RequestMethod": "PUT",
            "RequestURL": "https://files.example/{filename}",
            "Parameters": null,
            "Body": "Binary",
            "FileFormName": null,
            "URL": "https://files.example/{filename}",
        });
        let upload = || send(changes.clone(), Media::Clip(&path), "201 Created", "");
        let (link, request) = upload();
        let link = link.unwrap();
        let name = link.strip_prefix("https://files.example/").unwrap();
        assert!(name.ends_with(".mp4"));
        assert!(request.starts_with(&format!("PUT /{name} HTTP/1.1\r\n")));
        assert!(request.contains("video/mp4"));
        assert!(request.ends_with(&fs::read_to_string(&path).unwrap()));
        assert_ne!(upload().0.unwrap(), link);
    }

    #[test]
    fn failures_never_echo_the_reply_or_the_keys() {
        for (status, reply) in [
            ("401 Unauthorized", "sensitive"),
            ("302 Found", "sensitive"),
            ("500 Error", "sensitive"),
            ("200 OK", "sensitive"),
            ("200 OK", r#"{"files":[]}"#),
            ("200 OK", r#"{"files":[{"url":"javascript:sensitive"}]}"#),
        ] {
            let (result, _) = send(json!({}), Media::Png(b""), status, reply);
            let error = format!("{:#}", result.unwrap_err());
            assert!(error.contains("Files (files.example)"), "{error}");
            assert!(!error.contains("sensitive") && !error.contains("secret"));
        }
    }

    #[test]
    fn an_empty_link_setting_takes_the_whole_reply() {
        let reply = "https://files.example/a.png\n";
        let (link, _) = send(json!({"URL": ""}), Media::Png(b""), "200 OK", reply);
        assert_eq!(link.unwrap(), "https://files.example/a.png");
    }

    #[test]
    fn uploaders_that_cannot_work_are_refused_when_imported() {
        for changes in [
            json!({"RequestURL": "http://files.example/"}),
            json!({"RequestURL": null}),
            json!({"RequestURL": "https://{random:files.example}/"}),
            json!({"RequestURL": "https://good.example@files.example/"}),
            json!({"RequestURL": "https:///upload"}),
            json!({"DestinationType": "URLShortener"}),
            json!({"RequestMethod": "GET"}),
            json!({"Body": "JSON"}),
            json!({"FileFormName": null}),
            json!({"Version": null}),
            json!({"Version": "12.3.1"}),
            json!({"Headers": {"a b": "c"}}),
            json!({"Headers": {"X-Key": "{inputbox:Key}"}}),
            json!({"Headers": {"X-Key": "{response}"}}),
            json!({"Headers": "text"}),
            json!({"URL": "{xml:/a}"}),
            json!({"URL": "{json:files[*].url}"}),
            json!({"URL": "{regex:(}"}),
            json!({"URL": "{json:url"}),
        ] {
            assert!(
                Uploader::import(&with(changes.clone())).is_err(),
                "{changes}"
            );
        }
        let error = Uploader::import(&with(json!({"Headers": {"X-Key": "{secret}"}})));
        assert!(!error.err().unwrap().to_string().contains("secret"));
    }

    #[test]
    fn handwritten_uploaders_work_like_in_sharex() {
        let profile = json!({
            "version": "17.0.0", "RequestUrl": "files.example/up", "requestMethod": "put",
            "destinationType": "none", "body": "binary", "url": "{response}",
        });
        let uploader = Uploader::import(&profile).unwrap();
        assert!(uploader.takes_clips() && uploader.name() == "files.example");
        assert_eq!(
            uploader.config.request_url.unwrap(),
            "https://files.example/up"
        );
    }

    #[test]
    fn image_uploaders_take_no_clips() {
        let profile = with(json!({"DestinationType": "ImageUploader"}));
        let uploader = Uploader::import(&profile).unwrap();
        assert!(!uploader.takes_clips());
        assert!(uploader.send(Media::Clip(Path::new("a.mp4"))).is_err());
    }

    #[test]
    fn templates_are_filled_in_like_sharex_does() {
        let mut headers = HeaderMap::new();
        headers.insert("location", HeaderValue::from_static("/b"));
        let reply = Reply {
            text: r#"{"a":{"b.c":[1,"x"]},"id":7}"#,
            headers: &headers,
        };
        for (template, expected) in [
            ("a|b", "a|b"),
            (r"\{a\}\\", r"{a}\"),
            ("{filename}{input}", "f.png"),
            ("{base64:user:{filename}}", "dXNlcjpmLnBuZw=="),
            ("{random:x|x}", "x"),
            ("{header:Location}", "/b"),
            ("{json:id}-{json:$.a['b.c'][1]}", "7-x"),
            (r#"{json:\{"k":"v"\}|k}"#, "v"),
            (r#"{regex:"id":(\\d+)|1}"#, "7"),
            (r"{regex:abc|(?<n>b)c|n}", "b"),
        ] {
            let pieces = parse(template).unwrap();
            check(&pieces, true).unwrap();
            let text = render(&pieces, "f.png", Some(&reply)).unwrap();
            assert_eq!(text, expected, "{template}");
        }
    }

    #[test]
    fn templates_of_older_versions_are_converted() {
        assert_eq!(modern(r"a{$json:url$}\$"), r"a\{{json:url}\}\$");
        let old = with(json!({"Version": "13.7.1", "URL": "$json:files[0].url$"}));
        let uploader = Uploader::import(&old).unwrap();
        assert_eq!(uploader.config.url.unwrap(), "{json:files[0].url}");
        let listed = with(json!({"Version": "13.7.1", "RegexList": ["a"], "URL": "$regex:1$"}));
        assert!(Uploader::import(&listed).is_err());
    }
}
