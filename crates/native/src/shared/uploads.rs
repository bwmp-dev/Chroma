use std::collections::HashMap;
use std::time::SystemTime;

use chroma_overlay::upload::{Sent, SentLog};
use chrono::{DateTime, Local, NaiveDate};
use library::platform;

use super::clipboard;
use super::image::{Thumbnail, thumbnail};

/// How many uploads are shown at first, and how many more each time.
const BATCH: usize = 60;

pub const EMPTY_TEXT: &str = "Clips and screenshots you upload with Chroma appear here.";

pub const FORGET_TEXT: &str =
    "The file stays online, but Chroma won't have its link or picture anymore.";

/// The folder's version when it was read, and its uploads.
type Contents = (Option<SystemTime>, Vec<Sent>);
pub type Picture = (String, Option<Thumbnail>);

#[derive(Debug)]
pub enum Event {
    Open,
    Close,
    /// Sent about every second.
    Tick,
    /// `None` if nothing changed.
    Read(Result<Option<Contents>, String>),
    Pictures(Vec<Picture>),
    More,
    Copy(String),
    Copied(String, Result<(), String>),
    Visit(String),
    Visited(Result<(), String>),
    AskToRemove(String),
    Remove(String),
    Removed(Result<(), String>),
}

#[derive(Debug, PartialEq)]
pub enum Work {
    /// Reads the uploads, unless the folder still has this version.
    Read(Option<Option<SystemTime>>),
    LoadPictures(Vec<String>),
    Copy(String, String),
    Visit(String),
    /// Asks about the upload with this ID and name.
    AskToRemove(String, String),
    Remove(String),
    /// Shows an error, or takes back the last one.
    Report(Result<(), String>),
}

/// What the page of uploads shows.
#[derive(Default)]
pub struct Uploads {
    open: bool,
    reading: bool,
    version: Option<Option<SystemTime>>,
    /// `None` until read.
    sent: Option<Vec<Sent>>,
    /// Why they can't be read.
    pub problem: Option<String>,
    /// How many more than the first batch are shown.
    more: usize,
    /// `None` for an upload without one.
    pictures: HashMap<String, Option<Thumbnail>>,
    loading: bool,
    /// The upload whose link was copied last.
    pub copied: Option<String>,
}

impl Uploads {
    pub fn handle(&mut self, event: Event) -> Vec<Work> {
        let work = match event {
            Event::Open => {
                self.open = true;
                self.read()
            }
            Event::Close => {
                self.open = false;
                self.more = 0;
                self.copied = None;
                None
            }
            Event::Tick => self.read(),
            Event::Read(result) => {
                self.reading = false;
                match result {
                    Ok(contents) => {
                        self.problem = None;
                        if let Some((version, sent)) = contents {
                            self.version = Some(version);
                            self.sent = Some(sent);
                            self.forget_pictures();
                        }
                    }
                    Err(e) => self.problem = Some(e),
                }
                self.load_pictures()
            }
            Event::Pictures(pictures) => {
                self.loading = false;
                self.pictures.extend(pictures);
                self.forget_pictures();
                self.load_pictures()
            }
            Event::More => {
                self.more += BATCH;
                self.load_pictures()
            }
            Event::Copy(id) => self
                .find(&id)
                .map(|sent| Work::Copy(sent.id.clone(), sent.link.clone())),
            Event::Copied(id, result) => {
                self.copied = result.is_ok().then_some(id);
                Some(Work::Report(result))
            }
            Event::Visit(id) => self.find(&id).map(|sent| Work::Visit(sent.link.clone())),
            Event::AskToRemove(id) => self
                .find(&id)
                .map(|sent| Work::AskToRemove(sent.id.clone(), sent.name.clone())),
            Event::Remove(id) => Some(Work::Remove(id)),
            Event::Visited(result) => Some(Work::Report(result)),
            Event::Removed(result) => {
                return [Some(Work::Report(result)), self.read()]
                    .into_iter()
                    .flatten()
                    .collect();
            }
        };
        work.into_iter().collect()
    }

    fn read(&mut self) -> Option<Work> {
        if !self.open || self.reading {
            return None;
        }
        self.reading = true;
        Some(Work::Read(self.version))
    }

    fn find(&self, id: &str) -> Option<&Sent> {
        self.sent.iter().flatten().find(|sent| sent.id == id)
    }

    pub fn is_read(&self) -> bool {
        self.sent.is_some()
    }

    pub fn shown(&self) -> &[Sent] {
        let sent = self.sent.as_deref().unwrap_or_default();
        &sent[..sent.len().min(BATCH + self.more)]
    }

    pub fn has_more(&self) -> bool {
        self.sent.as_ref().map_or(0, Vec::len) > self.shown().len()
    }

    pub fn picture(&self, id: &str) -> Option<&Thumbnail> {
        self.pictures.get(id)?.as_ref()
    }

    fn load_pictures(&mut self) -> Option<Work> {
        if self.loading {
            return None;
        }
        let missing = self.shown().iter().map(|sent| &sent.id);
        let missing = missing.filter(|id| !self.pictures.contains_key(*id));
        let missing: Vec<_> = missing.cloned().collect();
        self.loading = !missing.is_empty();
        self.loading.then_some(Work::LoadPictures(missing))
    }

    fn forget_pictures(&mut self) {
        let mut pictures = std::mem::take(&mut self.pictures);
        pictures.retain(|id, _| self.find(id).is_some());
        self.pictures = pictures;
    }
}

/// The service and the day, such as "twink.forsale · Today".
pub fn details(sent: &Sent) -> String {
    let time = DateTime::from_timestamp(sent.time, 0).map(|time| time.with_timezone(&Local));
    match time {
        Some(time) => format!(
            "{} · {}",
            sent.service,
            day(time.date_naive(), Local::now().date_naive())
        ),
        None => sent.service.clone(),
    }
}

fn day(day: NaiveDate, today: NaiveDate) -> String {
    match (today - day).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => day.format("%-d %b %Y").to_string(),
    }
}

/// Does work in the background and returns what came of it. The window does the rest itself.
pub fn run(work: Work) -> Option<Event> {
    let log = SentLog::open();
    Some(match work {
        Work::Read(known) => {
            let version = log.version();
            Event::Read(if known == Some(version) {
                Ok(None)
            } else {
                log.read()
                    .map(|sent| Some((version, sent)))
                    .map_err(|e| e.to_string())
            })
        }
        Work::LoadPictures(ids) => Event::Pictures(
            ids.into_iter()
                .map(|id| {
                    let picture = log.picture(&id).and_then(thumbnail);
                    (id, picture)
                })
                .collect(),
        ),
        Work::Copy(id, link) => {
            let result = clipboard::copy_text(&link);
            Event::Copied(
                id,
                result.map_err(|e| format!("Couldn't copy the link: {e}")),
            )
        }
        Work::Visit(link) => {
            let result = platform::open_link(&link);
            Event::Visited(result.map_err(|e| format!("Couldn't open the link: {e}")))
        }
        Work::Remove(id) => {
            let result = log.remove(&id);
            Event::Removed(result.map_err(|e| format!("Couldn't remove the upload: {e}")))
        }
        Work::AskToRemove(..) | Work::Report(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn sent(id: usize) -> Sent {
        Sent {
            id: format!("{id:03}"),
            name: format!("shot {id}"),
            service: "Files".into(),
            link: format!("https://files.example/{id}"),
            clip: false,
            time: 0,
        }
    }

    fn version(seconds: u64) -> Option<SystemTime> {
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
    }

    fn read(uploads: &mut Uploads, seconds: u64, count: usize) -> Vec<Work> {
        let sent = (0..count).map(sent).collect();
        uploads.handle(Event::Read(Ok(Some((version(seconds), sent)))))
    }

    fn ids(range: std::ops::Range<usize>) -> Vec<String> {
        range.map(|id| sent(id).id).collect()
    }

    fn no_pictures(range: std::ops::Range<usize>) -> Event {
        Event::Pictures(ids(range).into_iter().map(|id| (id, None)).collect())
    }

    fn opened(count: usize) -> Uploads {
        let mut uploads = Uploads::default();
        assert_eq!(uploads.handle(Event::Open), [Work::Read(None)]);
        read(&mut uploads, 1, count);
        uploads
    }

    #[test]
    fn only_an_open_page_is_read_and_one_reply_at_a_time() {
        let mut uploads = Uploads::default();
        assert!(uploads.handle(Event::Tick).is_empty());
        assert_eq!(uploads.handle(Event::Open), [Work::Read(None)]);
        assert!(uploads.handle(Event::Tick).is_empty());
        read(&mut uploads, 1, 0);
        assert!(uploads.is_read() && uploads.shown().is_empty());
        let again = [Work::Read(Some(version(1)))];
        assert_eq!(uploads.handle(Event::Tick), again);
        uploads.handle(Event::Read(Ok(None)));
        uploads.handle(Event::Close);
        assert!(uploads.handle(Event::Tick).is_empty());
    }

    #[test]
    fn pictures_are_loaded_once_and_only_for_shown_uploads() {
        let mut uploads = Uploads::default();
        uploads.handle(Event::Open);
        let first = [Work::LoadPictures(ids(0..60))];
        assert_eq!(read(&mut uploads, 1, 70), first);
        assert!(uploads.has_more());
        assert!(uploads.handle(Event::More).is_empty());
        assert!(!uploads.has_more());
        let rest = [Work::LoadPictures(ids(60..70))];
        assert_eq!(uploads.handle(no_pictures(0..60)), rest);
        assert!(uploads.handle(no_pictures(60..70)).is_empty());
        assert!(uploads.handle(Event::Read(Ok(None))).is_empty());
    }

    #[test]
    fn pictures_of_a_removed_upload_are_dropped() {
        let mut uploads = opened(2);
        read(&mut uploads, 2, 1);
        uploads.handle(no_pictures(0..2));
        assert_eq!(uploads.pictures.len(), 1);
    }

    #[test]
    fn a_folder_that_cannot_be_read_keeps_what_is_shown() {
        let mut uploads = opened(1);
        uploads.handle(Event::Read(Err("denied".into())));
        assert_eq!(uploads.problem.as_deref(), Some("denied"));
        assert_eq!(uploads.shown().len(), 1);
        uploads.handle(Event::Read(Ok(None)));
        assert_eq!(uploads.problem, None);
    }

    #[test]
    fn removing_asks_first_and_then_reads_again() {
        let mut uploads = opened(1);
        let ask = uploads.handle(Event::AskToRemove("000".into()));
        assert_eq!(ask, [Work::AskToRemove("000".into(), "shot 0".into())]);
        assert!(uploads.handle(Event::AskToRemove("9".into())).is_empty());
        let removed = uploads.handle(Event::Removed(Ok(())));
        assert_eq!(
            removed,
            [Work::Report(Ok(())), Work::Read(Some(version(1)))]
        );
    }

    #[test]
    fn only_a_copied_link_is_marked() {
        let mut uploads = opened(1);
        let link = "https://files.example/0".to_string();
        let copy = uploads.handle(Event::Copy("000".into()));
        assert_eq!(copy, [Work::Copy("000".into(), link)]);
        uploads.handle(Event::Copied("000".into(), Ok(())));
        assert_eq!(uploads.copied.as_deref(), Some("000"));
        let failed = uploads.handle(Event::Copied("000".into(), Err("busy".into())));
        assert_eq!(failed, [Work::Report(Err("busy".into()))]);
        assert_eq!(uploads.copied, None);
    }

    #[test]
    fn recent_days_have_names() {
        let date = |day| NaiveDate::from_ymd_opt(2026, 12, day).unwrap();
        assert_eq!(day(date(29), date(29)), "Today");
        assert_eq!(day(date(28), date(29)), "Yesterday");
        assert_eq!(day(date(5), date(29)), "5 Dec 2026");
    }
}
