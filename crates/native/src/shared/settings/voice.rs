use protocol::{HeardPhrase, VoicePhrase};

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

pub fn heard_text(heard: Option<&HeardPhrase>) -> String {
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

#[cfg(test)]
mod tests {
    use library::config::Field;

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
