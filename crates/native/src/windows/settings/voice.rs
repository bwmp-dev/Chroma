use std::rc::Rc;

use library::config::Field;
use protocol::HeardPhrase;
use windows_reactor::*;

use super::super::shell::{Message, Shell};
use super::audio::{MIC_GLYPH, device_control};
use super::rows::{beside, caption, choice, row, switch};
use super::{Edit, Event, Form, Settings};
use crate::shared::settings::audio::microphone_choices;
use crate::shared::settings::voice::*;

const DEVICE_GLYPH: &str = "\u{E95B}";
const PHRASES_GLYPH: &str = "\u{E8BD}";

pub const REMOVE_GLYPH: &str = "\u{E711}";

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
