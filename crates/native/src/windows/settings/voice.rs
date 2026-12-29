use std::rc::Rc;

use library::config::Field;
use protocol::{HeardPhrase, VoicePhrase};
use windows_reactor::*;

use super::super::shell::{Message, Shell};
use super::audio::{MIC_GLYPH, device_control, microphone_choices};
use super::rows::{beside, caption, choice, row, switch};
use super::{Edit, Event, Form, Settings};

const DEVICE_GLYPH: &str = "\u{E95B}";
const PHRASES_GLYPH: &str = "\u{E8BD}";
pub const REMOVE_GLYPH: &str = "\u{E711}";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PhraseText {
    pub phrase: String,
    pub seconds: String,
}

impl From<&VoicePhrase> for PhraseText {
    fn from(phrase: &VoicePhrase) -> Self {
        Self {
            phrase: phrase.phrase.clone(),
            seconds: phrase.seconds.map(|s| s.to_string()).unwrap_or_default(),
        }
    }
}

/// The phrases to save. Ones without text are left out.
pub fn parse(texts: &[PhraseText]) -> Result<Vec<VoicePhrase>, String> {
    let texts = texts.iter().filter(|text| !text.phrase.trim().is_empty());
    let phrases = texts.map(|text| {
        let phrase = text.phrase.trim();
        let seconds = match text.seconds.trim() {
            "" => None,
            seconds => Some(seconds.parse().map_err(|_| {
                format!("The length for \"{phrase}\" must be a whole number of seconds.")
            })?),
        };
        Ok(VoicePhrase {
            phrase: phrase.into(),
            seconds,
        })
    });
    phrases.collect()
}

#[derive(Clone, Debug, PartialEq)]
pub enum PhraseEdit {
    Add,
    Remove(usize),
    Phrase(usize, String),
    Seconds(usize, String),
}

impl PhraseEdit {
    pub fn apply(self, phrases: &mut Vec<PhraseText>) {
        match self {
            Self::Add => phrases.push(PhraseText::default()),
            Self::Remove(index) if index < phrases.len() => _ = phrases.remove(index),
            Self::Phrase(index, text) if index < phrases.len() => phrases[index].phrase = text,
            Self::Seconds(index, text) if index < phrases.len() => phrases[index].seconds = text,
            // A removed row may still report its text.
            Self::Remove(_) | Self::Phrase(..) | Self::Seconds(..) => {}
        }
    }
}

fn phrase_row(index: usize, text: &PhraseText, context: &ViewContext<Shell>) -> View {
    let edit = |edit| Message::Settings(Event::Phrase(edit));
    let number = index + 1;
    Grid::new()
        .columns([
            GridLength::STAR,
            GridLength::Auto,
            GridLength::Auto,
            GridLength::Auto,
        ])
        .column_spacing(8.0)
        .children((
            TextBox::new()
                .automation_name(format!("Phrase {number}"))
                .placeholder_text("clip that")
                .text(&text.phrase)
                .on_text_changed(context.callback(move |text: Rc<str>| {
                    edit(PhraseEdit::Phrase(index, text.to_string()))
                })),
            TextBox::new()
                .grid_column(1)
                .width(96.0)
                .automation_name(format!("Length of phrase {number} in s"))
                .placeholder_text("Full")
                .text(&text.seconds)
                .on_text_changed(context.callback(move |text: Rc<str>| {
                    edit(PhraseEdit::Seconds(index, text.to_string()))
                })),
            TextBlock::new()
                .grid_column(2)
                .text("s")
                .vertical_alignment(VerticalAlignment::Center),
            Button::new()
                .grid_column(3)
                .style(ButtonStyle::Subtle)
                .automation_name(format!("Remove phrase {number}"))
                .content(FontIcon::new().glyph(REMOVE_GLYPH).font_size(12.0))
                .on_click(context.callback(move |()| edit(PhraseEdit::Remove(index))))
                .tooltip("Remove phrase"),
        ))
        .into()
}

fn heard_text(heard: Option<&HeardPhrase>) -> String {
    match heard {
        Some(heard) if heard.accepted => format!(
            "Last heard \u{201c}{}\u{201d} at {}, and saved a clip.",
            heard.text, heard.at
        ),
        Some(heard) => format!(
            "Last heard \u{201c}{}\u{201d} at {}, but not clearly enough to save a clip.",
            heard.text, heard.at
        ),
        None => "Say one of your phrases to test it. What's heard shows up here.".into(),
    }
}

pub fn rows(
    settings: &Settings,
    form: &Form,
    heard: Option<&HeardPhrase>,
    context: &ViewContext<Shell>,
) -> Vec<View> {
    let mut rows = vec![row(
        MIC_GLYPH,
        "Save by voice",
        "Say a phrase to save a clip. Speech is recognised on this PC and never sent anywhere.",
        None,
        switch(
            "Save by voice",
            form.voice,
            None,
            true,
            context.callback(|on| Message::Settings(Event::Edit(Edit::Voice(on)))),
        ),
    )];
    if !form.voice {
        return rows;
    }
    let list = choice(
        "Listen on",
        microphone_choices(
            "Same as recording microphone",
            settings,
            form.voice_device.as_deref(),
        ),
        form.voice_device.clone(),
        Edit::VoiceDevice,
        context,
    );
    rows.push(row(
        DEVICE_GLYPH,
        "Listen on",
        "The input voice phrases are heard on. A dedicated mic that doesn't pick up game sound \
         works best.",
        None,
        device_control(list, settings),
    ));
    rows.push(row(
        PHRASES_GLYPH,
        Field::Phrases.label(),
        "Set a length in seconds, or leave it empty for the full replay.",
        settings.problem(Field::Phrases),
        beside(vec![
            Button::new()
                .content("Add phrase")
                .on_click(context.callback(|()| Message::Settings(Event::Phrase(PhraseEdit::Add))))
                .into(),
        ]),
    ));
    let phrases = form.phrases.iter().enumerate();
    let phrases = phrases.map(|(index, text)| phrase_row(index, text, context));
    rows.push(
        StackPanel::new()
            .spacing(8.0)
            // Lines the boxes up with the text of the row above.
            .margin(Thickness::new(59.0, 8.0, 0.0, 8.0))
            .children(phrases.collect::<Vec<_>>())
            .into(),
    );
    rows.push(
        caption(heard_text(heard))
            .automation_live_setting(AutomationLiveSetting::Polite)
            .into(),
    );
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_phrases_are_left_out_and_lengths_are_optional() {
        let text = |phrase: &str, seconds: &str| PhraseText {
            phrase: phrase.into(),
            seconds: seconds.into(),
        };
        let parsed = parse(&[
            text(" clip it ", " 20 "),
            text(" ", "x"),
            text("clip that", ""),
        ]);
        let expected =
            [("clip it", Some(20)), ("clip that", None)].map(|(phrase, seconds)| VoicePhrase {
                phrase: phrase.into(),
                seconds,
            });
        assert_eq!(parsed.unwrap(), expected);
        let error = parse(&[text("clip it", "long")]).unwrap_err();
        assert_eq!(
            library::config::field_for_error(&error),
            Some(Field::Phrases)
        );
    }

    #[test]
    fn a_removed_phrase_reports_nothing() {
        let mut phrases = vec![PhraseText::default()];
        PhraseEdit::Remove(0).apply(&mut phrases);
        PhraseEdit::Phrase(0, "late".into()).apply(&mut phrases);
        assert!(phrases.is_empty());
    }
}
