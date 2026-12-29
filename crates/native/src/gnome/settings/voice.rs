use library::config::Field;
use protocol::HeardPhrase;

use super::audio::input_level;
use super::rows::{self, Group, button, choice, field, group, icon_button, row, switch};
use crate::shared::settings::audio::microphone_choices;
use crate::shared::settings::voice::*;
use crate::shared::settings::{Edit, Event, Form, Settings};

pub fn groups(settings: &Settings, form: &Form, heard: Option<&HeardPhrase>) -> Vec<Group> {
    let mut listen = vec![
        row(
            "Save by Voice",
            "Say a phrase to save a clip. Speech is recognised on this PC and never sent anywhere.",
        )
        .with(switch(form.voice, |on| Event::Edit(Edit::Voice(on)))),
    ];
    if !form.voice {
        return vec![group("", listen)];
    }
    let devices = microphone_choices(
        "Same as recording microphone",
        settings,
        form.voice_device.as_deref(),
    );
    listen.extend([
        row(
            "Listen On",
            "The input voice phrases are heard on. A dedicated mic that doesn't pick up game \
             sound works best.",
        )
        .with(choice(devices, &form.voice_device, |device| {
            Event::Edit(Edit::VoiceDevice(device))
        })),
        row("Input Level", "").with(input_level(settings)),
        row("Last Heard", heard_text(heard)),
    ]);
    let edit = Event::Phrase;
    let mut phrases = vec![
        row(
            "Phrases",
            "Set a length in seconds, or leave it empty for the full replay.",
        )
        .problem(settings.problem(Field::Phrases))
        .with(button("Add", move || edit(PhraseEdit::Add)).named("Add Phrase")),
    ];
    phrases.extend(form.phrases.iter().enumerate().map(|(index, text)| {
        let name = format!("Phrase {}", index + 1);
        row(&name, "")
            .inset()
            .with(field(
                rows::Field::Phrase,
                &text.phrase,
                "clip that",
                move |text| edit(PhraseEdit::Phrase(index, text)),
            ))
            .with(
                field(
                    rows::Field::Number("s"),
                    &text.seconds,
                    "Full",
                    move |text| edit(PhraseEdit::Seconds(index, text)),
                )
                .named(format!("Length of {name} in Seconds")),
            )
            .with(icon_button(
                "list-remove-symbolic",
                &format!("Remove {name}"),
                move || edit(PhraseEdit::Remove(index)),
            ))
    }));
    vec![group("", listen), group("", phrases)]
}
