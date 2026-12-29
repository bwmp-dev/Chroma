use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use library::editing::{MIX_NAME, channels};
use tempfile::TempDir;

/// How long the levels must stay the same before they are mixed.
pub const DELAY: Duration = Duration::from_millis(260);

/// A copy of a clip with its levels applied, deleted once nothing uses it.
#[derive(Clone, Debug)]
pub struct Mix(Arc<TempDir>);

impl Mix {
    pub fn new(folder: TempDir) -> Self {
        Self(Arc::new(folder))
    }

    pub fn path(&self) -> PathBuf {
        self.0.path().join(MIX_NAME)
    }
}

impl PartialEq for Mix {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

pub struct Level {
    pub label: String,
    track: usize,
    /// In percent.
    pub volume: u32,
    /// What unmuting returns to.
    previous: u32,
}

#[derive(Default)]
pub struct Mixer {
    pub levels: Vec<Level>,
    pub mix: Option<Mix>,
    /// The number of the mix that is waited for.
    pub waiting: Option<u32>,
    /// Why the levels couldn't be applied.
    pub error: Option<String>,
}

impl Mixer {
    pub fn new(tracks: &[String]) -> Self {
        let levels = channels(tracks).into_iter();
        Self {
            levels: levels
                .map(|(track, label)| Level {
                    label,
                    track,
                    volume: 100,
                    previous: 100,
                })
                .collect(),
            ..Self::default()
        }
    }

    /// Whether what is heard and shared has the chosen levels.
    pub fn is_ready(&self) -> bool {
        self.waiting.is_none() && self.error.is_none()
    }

    /// Whether the original audio doesn't have the chosen levels, and nothing is being done.
    pub fn needs_mix(&self) -> bool {
        self.is_ready() && self.mix.is_none() && self.levels.iter().any(|level| level.volume != 100)
    }

    /// Each track and its level in percent.
    pub fn gains(&self) -> Vec<(usize, u32)> {
        let levels = self.levels.iter();
        levels.map(|level| (level.track, level.volume)).collect()
    }

    /// Returns whether the level is another one now.
    pub fn set(&mut self, index: usize, volume: u32) -> bool {
        let Some(level) = self.levels.get_mut(index) else {
            return false;
        };
        if volume != 0 {
            level.previous = volume;
        }
        std::mem::replace(&mut level.volume, volume) != volume
    }

    pub fn toggle_mute(&mut self, index: usize) -> bool {
        let level = self.levels.get(index);
        let volume = level.map(|level| if level.volume == 0 { level.previous } else { 0 });
        volume.is_some_and(|volume| self.set(index, volume))
    }

    /// Returns whether there was anything to reset.
    pub fn reset(&mut self) -> bool {
        (0..self.levels.len()).fold(false, |changed, index| self.set(index, 100) | changed)
    }

    pub fn message(&self) -> &str {
        match (&self.error, self.levels.len()) {
            (Some(error), _) => error,
            _ if self.waiting.is_some() => "Updating audio…",
            (None, 0) => "This clip has no audio.",
            (None, 1) => "This clip has one audio track.",
            (None, _) => "Applies to playback and to copies you make.",
        }
    }
}

/// What to tell the user when the levels can't be applied.
pub fn failure(error: &str) -> String {
    format!("Couldn't change the audio levels: {error}. Reset them to use the original audio.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmuting_returns_to_the_last_level() {
        let tracks = [protocol::DESKTOP_AUDIO_TRACK, protocol::MIC_TRACK].map(String::from);
        let mut mixer = Mixer::new(&tracks);
        assert!(!mixer.needs_mix());
        assert!(mixer.set(1, 40));
        assert!(!mixer.set(1, 40));
        assert!(mixer.toggle_mute(1));
        assert_eq!(mixer.gains(), [(0, 100), (1, 0)]);
        assert!(mixer.toggle_mute(1));
        assert_eq!(mixer.gains(), [(0, 100), (1, 40)]);
        assert!(mixer.needs_mix());
        assert!(mixer.reset());
        assert!(!mixer.reset() && !mixer.needs_mix());
        mixer.toggle_mute(1);
        mixer.toggle_mute(1);
        assert_eq!(mixer.gains(), [(0, 100), (1, 100)]);
    }
}
