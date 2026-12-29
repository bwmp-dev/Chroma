use windows_reactor::*;

use super::details::Event;
use super::shell::{CAPTION_SIZE, Message, SECONDARY_OPACITY, Shell};

pub use crate::shared::mixer::*;

const VOLUME_GLYPH: &str = "\u{E767}";
const MUTED_GLYPH: &str = "\u{E74F}";
const MIC_GLYPH: &str = "\u{E720}";
const MIC_OFF_GLYPH: &str = "\u{EC54}";

impl Mixer {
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
