use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use library::editing::{MIX_NAME, channels};
use tempfile::TempDir;
use windows_reactor::*;

use super::details::Event;
use super::shell::{CAPTION_SIZE, Message, SECONDARY_OPACITY, Shell};

/// How long the levels must stay the same before they are mixed.
pub const DELAY: Duration = Duration::from_millis(260);

const VOLUME_GLYPH: &str = "\u{E767}";
const MUTED_GLYPH: &str = "\u{E74F}";
const MIC_GLYPH: &str = "\u{E720}";
const MIC_OFF_GLYPH: &str = "\u{EC54}";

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
    label: String,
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

    fn message(&self) -> &str {
        match (&self.error, self.levels.len()) {
            (Some(error), _) => error,
            _ if self.waiting.is_some() => "Updating audio…",
            (None, 0) => "This clip has no audio.",
            (None, 1) => "This clip has one audio track.",
            (None, _) => "Applies to playback and to copies you make.",
        }
    }

    /// The button that shows the levels.
    pub fn view(&self, context: &ViewContext<Shell>) -> View {
        let waiting = self.waiting.is_some();
        let label = if waiting {
            "Updating audio levels"
        } else {
            "Audio levels"
        };
        let content: View = if waiting {
            ProgressRing::new().width(16.0).height(16.0).into()
        } else {
            FontIcon::new().glyph(VOLUME_GLYPH).font_size(16.0).into()
        };
        Button::new()
            .automation_name(label)
            .content(content)
            .tooltip(label)
            .flyout_with(Flyout::rich(self.panel(context)))
    }

    fn panel(&self, context: &ViewContext<Shell>) -> View {
        let heading = Grid::new()
            .columns([GridLength::STAR, GridLength::Auto])
            .children((
                TextBlock::new()
                    .text("Audio levels")
                    .font_weight(FontWeight::SEMI_BOLD)
                    .vertical_alignment(VerticalAlignment::Center),
                Button::new()
                    .grid_column(1)
                    .content("Reset")
                    .is_enabled(self.levels.iter().any(|level| level.volume != 100))
                    .on_click(context.callback(|()| Message::Details(Event::ResetLevels))),
            ));
        let message = TextBlock::new()
            .text(self.message())
            .font_size(CAPTION_SIZE)
            .text_wrapping(TextWrapping::Wrap)
            .automation_live_setting(AutomationLiveSetting::Polite);
        let message = if self.error.is_some() {
            message.foreground(ThemeBrush::SystemCritical)
        } else {
            message.opacity(SECONDARY_OPACITY)
        };
        let mut parts = vec![keyed("heading", heading)];
        let levels = self.levels.iter().enumerate();
        parts.extend(levels.map(|(index, level)| keyed(index, level.view(index, context))));
        parts.push(keyed("message", message));
        StackPanel::new()
            .width(320.0)
            .spacing(8.0)
            .keyed_children(parts)
            .into()
    }
}

impl Level {
    fn view(&self, index: usize, context: &ViewContext<Shell>) -> View {
        let muted = self.volume == 0;
        let glyph = match (self.label == "Mic", muted) {
            (true, true) => MIC_OFF_GLYPH,
            (true, false) => MIC_GLYPH,
            (false, true) => MUTED_GLYPH,
            (false, false) => VOLUME_GLYPH,
        };
        let mute = if muted { "Unmute" } else { "Mute" };
        Grid::new()
            .columns([
                GridLength::Auto,
                GridLength::Pixel(56.0),
                GridLength::STAR,
                GridLength::Pixel(44.0),
            ])
            .column_spacing(8.0)
            .children((
                Button::new()
                    .style(ButtonStyle::Subtle)
                    .automation_name(format!("{mute} {}", self.label))
                    .content(FontIcon::new().glyph(glyph).font_size(16.0))
                    .on_click(context.callback(move |()| Message::Details(Event::Mute(index))))
                    .tooltip(mute),
                TextBlock::new()
                    .grid_column(1)
                    .text(&self.label)
                    .text_trimming(TextTrimming::CharacterEllipsis)
                    .vertical_alignment(VerticalAlignment::Center),
                Slider::new()
                    .grid_column(2)
                    .automation_name(format!("{} level in percent", self.label))
                    .maximum(200.0)
                    .step_frequency(1.0)
                    .value(f64::from(self.volume))
                    .vertical_alignment(VerticalAlignment::Center)
                    .on_value_changed(context.callback(move |volume: f64| {
                        Message::Details(Event::Level(index, volume.round() as u32))
                    })),
                TextBlock::new()
                    .grid_column(3)
                    .text(format!("{}%", self.volume))
                    .text_alignment(TextAlignment::Right)
                    .vertical_alignment(VerticalAlignment::Center),
            ))
            .into()
    }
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
