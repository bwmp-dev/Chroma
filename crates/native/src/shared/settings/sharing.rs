use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;

use chroma_overlay::upload::{Account, Connection, History, SentLog, Upload};
use library::clips::format_size;

use super::super::image::{Thumbnail, thumbnail};
use super::super::{Choose, clipboard};
use super::{Action, Settings, Work};

/// A typed API key. Its `Debug` output leaves the key out.
#[derive(Clone, Default, PartialEq)]
pub struct ApiKey(pub String);

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(…)")
    }
}

/// An upload to remove, as it was when the user was asked about it.
#[derive(Clone, Debug, PartialEq)]
pub struct Removal {
    id: String,
    pub name: String,
    link: Option<String>,
    page: u32,
}

/// The pictures of the uploads that Chroma made, by the upload's ID.
pub type Pictures = HashMap<String, Thumbnail>;

#[derive(Debug)]
pub enum SharingEvent {
    Type(ApiKey),
    Connect,
    Import,
    Check,
    Forget,
    Load(u32),
    Copy(String),
    Copied(String, Result<(), String>),
    AskToRemove(String),
    Remove(Removal),
    Done(Result<Outcome, String>),
}

#[derive(Debug, PartialEq)]
pub enum Request {
    Read,
    Connect(ApiKey),
    Import,
    Check,
    Forget,
    Load(u32),
    Remove(Removal),
}

#[derive(Debug)]
pub enum Outcome {
    Connection(Option<Connection>),
    Forgotten,
    History(History, Pictures),
    /// The upload was removed, but the history couldn't be read again.
    Removed(String),
    Cancelled,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Doing {
    Connection,
    History,
}

#[derive(Default)]
pub struct Sharing {
    /// `None` until read.
    pub connection: Option<Option<Connection>>,
    pub key: ApiKey,
    pub history: Option<History>,
    pub pictures: Pictures,
    /// The upload whose link was copied last.
    pub copied: Option<String>,
    /// The request being made. Another one has to wait for it.
    pub doing: Option<Doing>,
}

impl Sharing {
    /// Reads which uploader is connected, without contacting it.
    pub fn open(&mut self) -> Option<Work> {
        self.start(Request::Read)
    }

    pub fn leave(&mut self) {
        self.key = ApiKey::default();
        self.history = None;
        self.pictures = Pictures::new();
        self.copied = None;
    }

    fn start(&mut self, request: Request) -> Option<Work> {
        if self.doing.is_some() {
            return None;
        }
        self.doing = Some(match request {
            Request::Load(_) | Request::Remove(_) => Doing::History,
            _ => Doing::Connection,
        });
        Some(Work::Sharing(request))
    }

    fn upload(&self, id: &str) -> Option<&Upload> {
        let mut uploads = self.history.iter().flat_map(|history| &history.uploads);
        uploads.find(|upload| upload.id == id)
    }
}

impl Settings {
    pub(super) fn share(&mut self, event: SharingEvent, shown: bool) -> Option<Work> {
        let sharing = &mut self.sharing;
        let request = match event {
            SharingEvent::Type(key) => {
                sharing.key = key;
                return None;
            }
            SharingEvent::Connect => {
                if sharing.doing.is_some() || sharing.key.0.trim().is_empty() {
                    return None;
                }
                Request::Connect(std::mem::take(&mut sharing.key))
            }
            SharingEvent::Import => Request::Import,
            SharingEvent::Check => Request::Check,
            SharingEvent::Forget => Request::Forget,
            SharingEvent::Load(page) => Request::Load(page),
            SharingEvent::Remove(removal) => Request::Remove(removal),
            SharingEvent::Copy(id) => {
                let link = sharing.upload(&id)?.link()?.to_owned();
                return Some(Work::CopyLink(id, link));
            }
            SharingEvent::Copied(id, result) => {
                sharing.copied = result.is_ok().then_some(id);
                self.finish(Action::Sharing, result);
                return None;
            }
            // The account must not change between the question and the answer.
            SharingEvent::AskToRemove(_) if sharing.doing.is_some() => return None,
            SharingEvent::AskToRemove(id) => {
                let upload = sharing.upload(&id)?;
                let name = upload.original_name.clone();
                let link = upload.link().map(String::from);
                let page = sharing.history.as_ref()?.page;
                return Some(Work::AskToRemove(Removal {
                    id,
                    name,
                    link,
                    page,
                }));
            }
            SharingEvent::Done(result) => {
                sharing.doing = None;
                if let Ok(Outcome::Forgotten) = result {
                    sharing.connection = None;
                    sharing.history = None;
                    return sharing.open();
                }
                let result = result.map(|outcome| match outcome {
                    Outcome::Connection(connection) => {
                        sharing.connection = Some(connection);
                        sharing.history = None;
                        Ok(())
                    }
                    Outcome::History(history, pictures) => {
                        if shown {
                            sharing.history = Some(history);
                            sharing.pictures = pictures;
                        }
                        Ok(())
                    }
                    Outcome::Removed(e) => {
                        sharing.history = None;
                        Err(e)
                    }
                    Outcome::Forgotten | Outcome::Cancelled => Ok(()),
                });
                self.finish(Action::Sharing, result.flatten());
                return None;
            }
        };
        let work = sharing.start(request)?;
        self.errors.remove(&Action::Sharing);
        Some(work)
    }
}

pub fn run(
    request: Request,
    choose: impl FnOnce(Choose) -> Option<PathBuf>,
) -> Result<Outcome, String> {
    let (failed, result) = match request {
        Request::Read => (
            "Couldn't read the connected uploader",
            Account::find()
                .map(|account| Outcome::Connection(account.map(|account| account.connection()))),
        ),
        Request::Connect(key) => ("Couldn't connect", Account::connect(&key.0).map(connected)),
        Request::Import => {
            let Some(path) = choose(Choose::Uploader) else {
                return Ok(Outcome::Cancelled);
            };
            (
                "Couldn't import the uploader",
                Account::import(&path).map(connected),
            )
        }
        Request::Check => (
            "Couldn't check the connection",
            Account::current()
                .and_then(|account| account.check())
                .map(connected),
        ),
        Request::Forget => (
            "Couldn't forget the connection",
            Account::forget().map(|()| Outcome::Forgotten),
        ),
        Request::Load(page) => (
            "Couldn't load the upload history",
            Account::current()
                .and_then(|account| account.history(page))
                .map(with_pictures),
        ),
        Request::Remove(removal) => (
            "Couldn't move the upload to Trash",
            Account::current().and_then(|account| {
                account.trash(&removal.id)?;
                if let Some(link) = &removal.link
                    && let Err(e) = SentLog::open().remove_link(link)
                {
                    eprintln!("Couldn't forget the upload: {e}");
                }
                Ok(reload(&account, removal.page))
            }),
        ),
    };
    result.map_err(|e| format!("{failed}: {e:#}"))
}

fn connected(connection: Connection) -> Outcome {
    Outcome::Connection(Some(connection))
}

fn with_pictures(history: History) -> Outcome {
    let log = SentLog::open();
    let sent = log.read().unwrap_or_else(|e| {
        eprintln!("Couldn't read the pictures of uploads: {e}");
        Vec::new()
    });
    let picture = |upload: &Upload| {
        let link = upload.link()?;
        let sent = sent.iter().find(|sent| sent.link == link)?;
        let picture = thumbnail(log.picture(&sent.id)?)?;
        Some((upload.id.clone(), picture))
    };
    let pictures = history.uploads.iter().filter_map(picture).collect();
    Outcome::History(history, pictures)
}

fn reload(account: &Account, page: u32) -> Outcome {
    let history = account.history(page).and_then(|history| {
        // The last upload of the last page is gone.
        if history.uploads.is_empty() && page > 1 {
            account.history(page - 1)
        } else {
            Ok(history)
        }
    });
    match history {
        Ok(history) => with_pictures(history),
        Err(e) => Outcome::Removed(format!(
            "Moved to Trash, but couldn't reload the history: {e:#}"
        )),
    }
}

pub fn copy_link(id: String, link: &str) -> SharingEvent {
    let result = clipboard::copy_text(link).map_err(|e| format!("Couldn't copy the link: {e}"));
    SharingEvent::Copied(id, result)
}

pub fn describe(connection: &Connection) -> String {
    if let Some(limits) = &connection.limits {
        let size = format_size(limits.max_file_size);
        let used = format_size(limits.storage_used);
        return format!("Connected. {size} per file, {used} used.");
    }
    let takes = if connection.clips {
        "Clips and screenshots are uploaded here."
    } else {
        "Only screenshots are uploaded here. This uploader doesn't take clips."
    };
    if !connection.saved {
        return format!("{takes} Found in ShareX's settings.");
    }
    if connection.managed {
        return takes.into();
    }
    format!("{takes} Chroma can't check it, so the first upload shows whether it works.")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::{Event, Section};
    use super::*;

    const KEY: &str = "synthetic-key";

    fn connection() -> Connection {
        Connection {
            name: "twink.forsale".into(),
            managed: true,
            clips: true,
            saved: true,
            limits: None,
        }
    }

    fn history(page: u32, ids: &[&str]) -> History {
        let upload = |id: &&str| {
            json!({
                "id": id, "originalName": format!("{id}.mp4"), "size": 1,
                "createdAt": "2026-12-28T00:00:00Z", "isRevoked": false, "isPending": false,
                "url": format!("https://files.example/f/{id}"),
            })
        };
        let uploads: Vec<_> = ids.iter().map(upload).collect();
        let history = json!({
            "uploads": uploads, "page": page, "pageSize": 10, "filteredTotal": 30,
        });
        serde_json::from_value(history).unwrap()
    }

    fn act(settings: &mut Settings, event: SharingEvent) -> Vec<Work> {
        settings.handle(Event::Sharing(event))
    }

    fn done(settings: &mut Settings, outcome: Outcome) {
        assert!(act(settings, SharingEvent::Done(Ok(outcome))).is_empty());
    }

    fn connected_page() -> Settings {
        let mut settings = Settings::default();
        let work = settings.handle(Event::Show(Section::Sharing));
        assert!(work.contains(&Work::Sharing(Request::Read)));
        done(&mut settings, Outcome::Connection(Some(connection())));
        settings
    }

    #[test]
    fn the_key_is_dropped_when_the_page_closes() {
        let mut settings = connected_page();
        let typed = || SharingEvent::Type(ApiKey(KEY.into()));
        assert!(!format!("{:?}", typed()).contains(KEY));
        act(&mut settings, typed());
        assert_eq!(settings.sharing.key.0, KEY);
        settings.handle(Event::Close);
        assert_eq!(settings.sharing.key, ApiKey::default());

        settings.handle(Event::Show(Section::Sharing));
        done(&mut settings, Outcome::Connection(None));
        act(&mut settings, typed());
        let work = act(&mut settings, SharingEvent::Connect);
        assert_eq!(work, [Work::Sharing(Request::Connect(ApiKey(KEY.into())))]);
        assert!(!format!("{work:?}").contains(KEY));
        assert_eq!(settings.sharing.key, ApiKey::default());
    }

    #[test]
    fn trash_acts_on_the_confirmed_upload() {
        let mut settings = connected_page();
        act(&mut settings, SharingEvent::Load(1));
        done(
            &mut settings,
            Outcome::History(history(1, &["a", "b"]), Pictures::new()),
        );
        let mut work = act(&mut settings, SharingEvent::AskToRemove("b".into()));
        let Some(Work::AskToRemove(removal)) = work.pop() else {
            panic!("the user is asked");
        };
        done(
            &mut settings,
            Outcome::History(history(2, &["c", "d"]), Pictures::new()),
        );
        let confirmed = SharingEvent::Remove(removal);
        let work = act(&mut settings, confirmed);
        let expected = Removal {
            id: "b".into(),
            name: "b.mp4".into(),
            link: Some("https://files.example/f/b".into()),
            page: 1,
        };
        assert_eq!(work, [Work::Sharing(Request::Remove(expected))]);

        // The removal must not reach an account that is being connected.
        done(
            &mut settings,
            Outcome::History(history(1, &["a"]), Pictures::new()),
        );
        act(&mut settings, SharingEvent::Import);
        assert!(act(&mut settings, SharingEvent::AskToRemove("a".into())).is_empty());
    }

    #[test]
    fn requests_are_made_one_at_a_time() {
        let mut settings = connected_page();
        assert_eq!(
            act(&mut settings, SharingEvent::Load(1)),
            [Work::Sharing(Request::Load(1))]
        );
        act(&mut settings, SharingEvent::Type(ApiKey(KEY.into())));
        for event in [
            SharingEvent::Load(1),
            SharingEvent::Connect,
            SharingEvent::Forget,
        ] {
            assert!(act(&mut settings, event).is_empty());
        }
        assert_eq!(settings.sharing.key.0, KEY);
        done(
            &mut settings,
            Outcome::History(history(1, &[]), Pictures::new()),
        );
        assert_eq!(act(&mut settings, SharingEvent::Connect).len(), 1);
    }

    #[test]
    fn a_failure_is_shown_until_the_next_request() {
        let mut settings = connected_page();
        act(&mut settings, SharingEvent::Check);
        act(&mut settings, SharingEvent::Done(Err("refused".into())));
        let errors: Vec<_> = settings.errors().collect();
        assert_eq!(errors, [(Action::Sharing, "refused")]);
        assert_eq!(settings.sharing.connection, Some(Some(connection())));
        act(&mut settings, SharingEvent::Check);
        assert_eq!(settings.errors().count(), 0);
    }

    #[test]
    fn a_late_history_does_not_outlive_the_page() {
        let mut settings = connected_page();
        act(&mut settings, SharingEvent::Load(1));
        settings.handle(Event::Close);
        done(
            &mut settings,
            Outcome::History(history(1, &["a"]), Pictures::new()),
        );
        assert!(settings.sharing.history.is_none());
    }

    #[test]
    fn forgetting_shows_what_is_connected_afterwards() {
        let mut settings = connected_page();
        act(&mut settings, SharingEvent::Forget);
        let work = act(&mut settings, SharingEvent::Done(Ok(Outcome::Forgotten)));
        assert_eq!(work, [Work::Sharing(Request::Read)]);
        act(&mut settings, SharingEvent::Done(Err("unreadable".into())));
        assert_eq!(settings.sharing.connection, None);
        assert_eq!(settings.errors().count(), 1);
    }

    #[test]
    fn only_shown_links_are_copied() {
        let mut settings = connected_page();
        act(&mut settings, SharingEvent::Load(1));
        done(
            &mut settings,
            Outcome::History(history(1, &["a"]), Pictures::new()),
        );
        assert!(act(&mut settings, SharingEvent::Copy("b".into())).is_empty());
        let link = "https://files.example/f/a".into();
        assert_eq!(
            act(&mut settings, SharingEvent::Copy("a".into())),
            [Work::CopyLink("a".into(), link)]
        );
    }
}
