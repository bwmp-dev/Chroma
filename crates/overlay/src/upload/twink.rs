use super::*;

pub(super) const NAME: &str = "twink.forsale";
const HOST: &str = "https://twink.forsale";
const ENDPOINT: &str = "https://twink.forsale/upload";

pub(super) struct Twink {
    pub(super) auth: HeaderValue,
    pub(super) agent: Agent,
    #[cfg(test)]
    test_host: Option<String>,
}

pub(super) fn matches(profile: &Value) -> bool {
    profile["RequestURL"] == ENDPOINT
        && profile["RequestMethod"] == "POST"
        && profile["Body"] == "MultipartFormData"
        && profile["FileFormName"] == "file"
}

pub(super) fn bearer(value: &str) -> Result<HeaderValue> {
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

impl Twink {
    pub(super) fn new(auth: HeaderValue) -> Self {
        Self {
            auth,
            agent: client(),
            #[cfg(test)]
            test_host: None,
        }
    }

    pub(super) fn from_profile(profile: &Value) -> Result<Self> {
        let value = profile["Headers"]["Authorization"]
            .as_str()
            .context("Your twink.forsale profile is missing its authorization header.")?;
        Ok(Self::new(bearer(value)?))
    }

    fn endpoint(&self, path: &str) -> String {
        #[cfg(test)]
        if let Some(host) = &self.test_host {
            return format!("{host}/{path}");
        }
        format!("{HOST}/{path}")
    }

    pub(super) fn limits(&self) -> Result<Limits> {
        response(
            self.agent
                .get(self.endpoint("settings"))
                .header("Authorization", self.auth.clone())
                .call(),
        )
    }

    pub(super) fn history(&self, page: u32) -> Result<History> {
        response(
            self.agent
                .get(self.endpoint(&format!("uploads?page={page}&pageSize=10")))
                .header("Authorization", self.auth.clone())
                .call(),
        )
    }

    pub(super) fn trash(&self, id: &str) -> Result<()> {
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

    pub(super) fn send(&self, media: Media<'_>) -> Result<String> {
        let result: Value = response(
            self.agent
                .post(self.endpoint("upload"))
                .header("Authorization", self.auth.clone())
                .header("Accept", "application/json")
                .config()
                .timeout_global(Some(UPLOAD_TIMEOUT))
                .build()
                .send(Form::new().part("file", media.part(media.generic_name())?)),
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
    check_status(response.status().as_u16(), NAME)?;
    let bytes = read_reply(&mut response)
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

pub(super) fn valid_url(value: &str) -> bool {
    let Ok(uri) = value.parse::<Uri>() else {
        return false;
    };
    // Accounts may have a custom sharing domain. Only copy the public file link.
    uri.scheme_str() == Some("https")
        && uri.host().is_some_and(|host| !host.is_empty())
        && !value.contains(['@', '#', '?', '\\'])
        && uri.path().strip_prefix("/f/").is_some_and(valid_code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn local_host(status: u16, reply: Value) -> (Twink, thread::JoinHandle<(String, Vec<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut account = Twink::from_profile(&profile()).unwrap();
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
            account.send(Media::Clip(&path)).unwrap(),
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
    fn only_a_finished_upload_is_remembered() {
        let folder = tempfile::tempdir().unwrap();
        let log = SentLog(folder.path().join("uploads"));
        let picture = || Some(RgbaImage::new(8, 8));
        let link = "https://files.example/f/abc";
        for (status, reply) in [(413, json!({})), (200, json!({"url":link}))] {
            let (twink, request) = local_host(status, reply);
            let account = Account {
                provider: Provider::Twink(twink),
                saved: true,
            };
            let sent = account.send(Media::Png(b"png"), "Shot", picture(), &log);
            request.join().unwrap();
            assert_eq!(sent.is_ok(), status == 200);
        }
        let uploads = log.read().unwrap();
        let [sent] = &uploads[..] else {
            panic!("one upload finished");
        };
        assert_eq!((&*sent.name, &*sent.link, sent.clip), ("Shot", link, false));
        assert_eq!(sent.service, NAME);
        assert!(log.picture(&sent.id).is_some());

        // A folder that can't be written to doesn't hide the link.
        fs::write(folder.path().join("file"), "").unwrap();
        let log = SentLog(folder.path().join("file"));
        let (twink, request) = local_host(200, json!({"url":link}));
        let account = Account {
            provider: Provider::Twink(twink),
            saved: true,
        };
        let sent = account.send(Media::Png(b"png"), "Shot", picture(), &log);
        request.join().unwrap();
        assert_eq!(sent.unwrap(), link);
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

    fn profile() -> Value {
        json!({
            "RequestURL":ENDPOINT, "RequestMethod":"POST", "Body":"MultipartFormData",
            "FileFormName":"file", "Headers":{"Authorization":"Bearer example-only"}
        })
    }

    #[test]
    fn only_the_exact_host_is_matched_and_its_key_is_sensitive() {
        let mut other = profile();
        other["RequestURL"] = json!("https://twink.forsale.example/upload");
        assert!(!matches(&other) && matches(&profile()));
        let auth = Twink::from_profile(&profile()).unwrap().auth;
        assert!(auth.is_sensitive());
        assert_eq!(auth, "Bearer example-only");
    }

    #[test]
    fn rejects_invalid_authorization_without_echoing_it() {
        let mut bad = profile();
        bad["Headers"]["Authorization"] = json!("Bearer invalid-value\r\nX-Test: a");
        let error = Twink::from_profile(&bad).err().unwrap();
        assert!(!error.to_string().contains("invalid-value"));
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
