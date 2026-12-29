use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use library::session::ClipAction;

use crate::shared::settings::Action;

/// What an error is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key {
    /// The recorder's own state, which clears itself.
    Recorder,
    StartRecorder,
    SaveClip,
    Screenshot,
    Source,
    Settings(Action),
    SaveCopy,
    SaveAs,
    Share,
    Uploads,
    /// The levels or tracks of the open clip.
    Audio,
    Clip(ClipAction),
}

struct Error {
    /// The clip it is about, if any.
    clip: Option<PathBuf>,
    text: String,
}

/// The latest error of each action, so one action never hides another's.
#[derive(Default)]
pub struct Errors(BTreeMap<Key, Error>);

impl Errors {
    /// Keeps an action's error, or removes its last one after a success. A success with nothing to
    /// say only removes an error about the same clip. Returns what to show in a toast.
    pub fn finish(
        &mut self,
        key: Key,
        clip: Option<&Path>,
        result: Result<Option<String>, String>,
    ) -> Option<String> {
        match result {
            Err(text) => {
                let clip = clip.map(Path::to_owned);
                self.0.insert(key, Error { clip, text });
                None
            }
            Ok(Some(text)) => {
                self.0.remove(&key);
                Some(text)
            }
            Ok(None) => {
                let last = self.0.get(&key);
                if last.is_some_and(|last| last.clip.as_deref() == clip) {
                    self.0.remove(&key);
                }
                None
            }
        }
    }

    pub fn dismiss(&mut self, key: Key) {
        self.0.remove(&key);
    }

    pub fn text(&self, key: Key) -> Option<&str> {
        self.0.get(&key).map(|error| error.text.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_action_clears_an_error() {
        let mut errors = Errors::default();
        errors.finish(Key::StartRecorder, None, Err("missing".into()));
        assert_eq!(errors.finish(Key::Screenshot, None, Ok(None)), None);
        let saved = errors.finish(Key::SaveClip, None, Ok(Some("Saved a.mp4".into())));
        assert_eq!(saved.as_deref(), Some("Saved a.mp4"));
        assert_eq!(errors.text(Key::SaveClip), None);
        assert_eq!(errors.text(Key::StartRecorder), Some("missing"));

        errors.finish(Key::StartRecorder, None, Ok(None));
        assert_eq!(errors.text(Key::StartRecorder), None);
    }

    #[test]
    fn a_later_error_replaces_the_last_of_its_action() {
        let mut errors = Errors::default();
        assert_eq!(
            errors.finish(Key::SaveClip, None, Err("disk full".into())),
            None
        );
        errors.finish(Key::SaveClip, None, Err("denied".into()));
        errors.finish(
            Key::Settings(Action::Startup),
            None,
            Err("read-only".into()),
        );
        assert_eq!(errors.text(Key::SaveClip), Some("denied"));
        assert_eq!(
            errors.text(Key::Settings(Action::Startup)),
            Some("read-only")
        );

        errors.dismiss(Key::SaveClip);
        assert_eq!(errors.text(Key::SaveClip), None);
        assert_eq!(
            errors.text(Key::Settings(Action::Startup)),
            Some("read-only")
        );
    }

    #[test]
    fn another_clip_clears_an_error_only_with_a_toast() {
        let (a, b) = (Path::new("a.png"), Path::new("b.png"));
        let mut errors = Errors::default();
        let favorite = Key::Clip(ClipAction::Favorite);
        errors.finish(favorite, Some(a), Err("denied".into()));
        errors.finish(favorite, Some(b), Ok(None));
        assert_eq!(errors.text(favorite), Some("denied"));
        errors.finish(favorite, Some(a), Ok(None));
        assert_eq!(errors.text(favorite), None);

        let copy = Key::Clip(ClipAction::Copy);
        errors.finish(copy, Some(a), Err("denied".into()));
        errors.finish(copy, Some(b), Ok(Some("Copied b.png".into())));
        assert_eq!(errors.text(copy), None);
    }
}
