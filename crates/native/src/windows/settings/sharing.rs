use std::fmt;
use std::path::Path;
use std::rc::Rc;

use chroma_overlay::upload::{Account, Connection, History, Upload};
use library::clips::format_size;
use library::platform;
use windows_reactor::*;

use super::super::annotate::Owner;
use super::super::shell::{Message, Shell};
use super::rows::{beside, caption, card, row, row_content};
use super::{Action, Event, Settings, Work};

const SHARE_GLYPH: &str = "\u{E72D}";
const IMPORT_GLYPH: &str = "\u{E8B5}";
const KEY_GLYPH: &str = "\u{E8D7}";
const HISTORY_GLYPH: &str = "\u{E81C}";
const FILE_GLYPH: &str = "\u{E8A5}";
const TRASH_GLYPH: &str = "\u{E74D}";
const KEY_WIDTH: f64 = 200.0;

/// A typed API key. Its `Debug` output leaves the key out.
#[derive(Clone, Default, PartialEq)]
pub struct ApiKey(String);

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
    page: u32,
}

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
    History(History),
    /// The upload was removed, but the history couldn't be read again.
    Removed(String),
    Cancelled,
}

#[derive(Clone, Copy, PartialEq)]
enum Doing {
    Connection,
    History,
}

#[derive(Default)]
pub struct Sharing {
    /// `None` until read.
    connection: Option<Option<Connection>>,
    key: ApiKey,
    history: Option<History>,
    /// The upload whose link was copied last.
    copied: Option<String>,
    /// The request being made. Another one has to wait for it.
    doing: Option<Doing>,
}

impl Sharing {
    /// Reads which uploader is connected, without contacting it.
    pub fn open(&mut self) -> Option<Work> {
        self.start(Request::Read)
    }

    pub fn leave(&mut self) {
        self.key = ApiKey::default();
        self.history = None;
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
                let name = sharing.upload(&id)?.original_name.clone();
                let page = sharing.history.as_ref()?.page;
                return Some(Work::AskToRemove(Removal { id, name, page }));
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
                    Outcome::History(history) => {
                        sharing.history = shown.then_some(history);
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

pub fn run(request: Request, owner: Option<Owner>) -> Result<Outcome, String> {
    let (failed, result) = match request {
        Request::Read => (
            "Couldn't read the connected uploader",
            Account::find()
                .map(|account| Outcome::Connection(account.map(|account| account.connection()))),
        ),
        Request::Connect(key) => ("Couldn't connect", Account::connect(&key.0).map(connected)),
        Request::Import => {
            let Some(path) = choose(owner) else {
                return Ok(Outcome::Cancelled);
            };
            (
                "Couldn't import the uploader",
                Account::import(Path::new(&path)).map(connected),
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
                .map(Outcome::History),
        ),
        Request::Remove(removal) => (
            "Couldn't move the upload to Trash",
            Account::current().and_then(|account| {
                account.trash(&removal.id)?;
                Ok(reload(&account, removal.page))
            }),
        ),
    };
    result.map_err(|e| format!("{failed}: {e:#}"))
}

fn connected(connection: Connection) -> Outcome {
    Outcome::Connection(Some(connection))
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
        Ok(history) => Outcome::History(history),
        Err(e) => Outcome::Removed(format!(
            "Moved to Trash, but couldn't reload the history: {e:#}"
        )),
    }
}

pub fn copy_link(id: String, link: &str) -> SharingEvent {
    let result = platform::copy_text(link).map_err(|e| format!("Couldn't copy the link: {e}"));
    SharingEvent::Copied(id, result)
}

fn choose(owner: Option<Owner>) -> Option<std::path::PathBuf> {
    let mut dialog = rfd::FileDialog::new()
        .set_title("Import a ShareX uploader")
        .add_filter("ShareX uploader", &["sxcu", "json"]);
    if let Some(owner) = &owner {
        dialog = dialog.set_parent(owner);
    }
    dialog.pick_file()
}

pub fn rows(settings: &Settings, context: &ViewContext<Shell>) -> Vec<View> {
    let sharing = &settings.sharing;
    let act = context.callback(|event| Message::Settings(Event::Sharing(event)));
    let (connect, change) = (act.clone(), act.clone());
    let import = act.clone();
    let mut rows = vec![
        connection_row(sharing, &act),
        row(
            IMPORT_GLYPH,
            "ShareX uploader",
            "Import a custom uploader (.sxcu) for any service. Chroma saves its settings and keys \
             in Windows Credential Manager.",
            None,
            Button::new()
                .content("Import…")
                .automation_name("Import a ShareX uploader")
                .on_click(move || import.call(SharingEvent::Import)),
        ),
        row(
            KEY_GLYPH,
            "twink.forsale",
            "Chroma verifies the key and saves it in Windows Credential Manager.",
            None,
            beside(vec![
                PasswordBox::new()
                    .automation_name("twink.forsale API key")
                    .placeholder_text("API key")
                    .width(KEY_WIDTH)
                    .password(&sharing.key.0)
                    .on_password_changed(move |key: Rc<str>| {
                        change.call(SharingEvent::Type(ApiKey(key.to_string())));
                    })
                    .into(),
                Button::new()
                    .content("Connect")
                    .automation_name("Connect twink.forsale")
                    .is_enabled(!sharing.key.0.trim().is_empty())
                    .on_click(move || connect.call(SharingEvent::Connect))
                    .into(),
            ]),
        ),
    ];
    let managed = |connection: &Connection| connection.managed;
    if sharing.connection.iter().flatten().any(managed) {
        rows.extend(history_rows(sharing, &act));
    }
    rows
}

fn connection_row(sharing: &Sharing, act: &Callback<SharingEvent>) -> View {
    let mut controls = progress(sharing, Doing::Connection, "Connecting");
    let mut button = |label: &str, name: &str, event: fn() -> SharingEvent| {
        let act = act.clone();
        controls.push(
            Button::new()
                .content(label)
                .automation_name(name)
                .on_click(move || act.call(event()))
                .into(),
        );
    };
    let (title, description) = match &sharing.connection {
        None => ("Uploads", String::new()),
        Some(None) => (
            "No uploader connected",
            "Connect one below to upload clips and screenshots.".into(),
        ),
        Some(Some(connection)) => {
            if connection.managed {
                button("Check", "Check connection", || SharingEvent::Check);
            }
            (connection.name.as_str(), describe(connection))
        }
    };
    // A connection that can't be read can still be forgotten.
    let saved = |connection: &Option<Connection>| connection.as_ref().is_some_and(|c| c.saved);
    if sharing.connection.as_ref().is_none_or(saved) {
        button("Forget", "Forget connection", || SharingEvent::Forget);
    }
    row(SHARE_GLYPH, title, &description, None, beside(controls))
}

fn describe(connection: &Connection) -> String {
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

fn progress(sharing: &Sharing, doing: Doing, name: &str) -> Vec<View> {
    let ring = (sharing.doing == Some(doing)).then(|| {
        ProgressRing::new()
            .automation_name(name)
            .width(20.0)
            .height(20.0)
            .vertical_alignment(VerticalAlignment::Center)
            .into()
    });
    ring.into_iter().collect()
}

fn history_rows(sharing: &Sharing, act: &Callback<SharingEvent>) -> Vec<View> {
    let page = |label: &str, page: u32, enabled: bool| {
        let act = act.clone();
        Button::new()
            .content(label)
            .is_enabled(enabled)
            .on_click(move || act.call(SharingEvent::Load(page)))
    };
    let label = match sharing.history {
        Some(_) => "Refresh",
        None => "Load history",
    };
    let mut controls = progress(sharing, Doing::History, "Loading history");
    controls.push(page(label, 1, true).into());
    let mut rows = vec![row(
        HISTORY_GLYPH,
        "Upload history",
        "All active files on this account, including uploads from other apps.",
        None,
        beside(controls),
    )];
    let Some(history) = &sharing.history else {
        return rows;
    };
    if history.uploads.is_empty() {
        rows.push(caption("No active uploads.").margin(8.0).into());
        return rows;
    }
    let uploads = history.uploads.iter().map(|upload| {
        let copied = sharing.copied.as_ref() == Some(&upload.id);
        keyed(upload.id.as_str(), upload_row(upload, copied, act))
    });
    rows.push(
        StackPanel::new()
            .spacing(4.0)
            .keyed_children(uploads)
            .into(),
    );
    let pages = history.filtered_total.div_ceil(history.page_size.max(1));
    if pages > 1 {
        let current = history.page;
        rows.push(
            beside(vec![
                page("Newer", current.saturating_sub(1), current > 1).into(),
                TextBlock::new()
                    .text(format!("Page {current} of {pages}"))
                    .vertical_alignment(VerticalAlignment::Center)
                    .into(),
                page("Older", current.saturating_add(1), current < pages).into(),
            ])
            .horizontal_alignment(HorizontalAlignment::Center)
            .margin(8.0)
            .into(),
        );
    }
    rows
}

fn upload_row(upload: &Upload, copied: bool, act: &Callback<SharingEvent>) -> Border {
    let name = &upload.original_name;
    let label = match upload.link() {
        Some(_) if copied => "Copied",
        Some(_) => "Copy link",
        None => "Unavailable",
    };
    let button = |name: String, event: fn(String) -> SharingEvent| {
        let (act, id) = (act.clone(), upload.id.clone());
        Button::new()
            .automation_name(name)
            .on_click(move || act.call(event(id.clone())))
    };
    let details = format!(
        "{}   {}",
        upload.created_at.get(..10).unwrap_or_default(),
        format_size(upload.size)
    );
    card().content(row_content(
        FILE_GLYPH,
        name,
        &details,
        None,
        beside(vec![
            button(format!("{label}: {name}"), SharingEvent::Copy)
                .content(label)
                .is_enabled(upload.link().is_some())
                .into(),
            button(format!("Move {name} to Trash"), SharingEvent::AskToRemove)
                .content(FontIcon::new().glyph(TRASH_GLYPH).font_size(16.0))
                .tooltip("Move to Trash"),
        ]),
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::Section;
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
        done(&mut settings, Outcome::History(history(1, &["a", "b"])));
        let mut work = act(&mut settings, SharingEvent::AskToRemove("b".into()));
        let Some(Work::AskToRemove(removal)) = work.pop() else {
            panic!("the user is asked");
        };
        done(&mut settings, Outcome::History(history(2, &["c", "d"])));
        let confirmed = SharingEvent::Remove(removal);
        let work = act(&mut settings, confirmed);
        let expected = Removal {
            id: "b".into(),
            name: "b.mp4".into(),
            page: 1,
        };
        assert_eq!(work, [Work::Sharing(Request::Remove(expected))]);

        // The removal must not reach an account that is being connected.
        done(&mut settings, Outcome::History(history(1, &["a"])));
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
        done(&mut settings, Outcome::History(history(1, &[])));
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
        done(&mut settings, Outcome::History(history(1, &["a"])));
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
        done(&mut settings, Outcome::History(history(1, &["a"])));
        assert!(act(&mut settings, SharingEvent::Copy("b".into())).is_empty());
        let link = "https://files.example/f/a".into();
        assert_eq!(
            act(&mut settings, SharingEvent::Copy("a".into())),
            [Work::CopyLink("a".into(), link)]
        );
    }
}
