use chroma_overlay::upload::Sent;
use library::browse;
use windows_reactor::*;

use super::library::{CARD_MIN_WIDTH, Explanation, GAP};
use super::settings::rows::{beside, card};
use super::shell::{CAPTION_SIZE, PAGE_MARGIN, SECONDARY_OPACITY};
use crate::shared::uploads::{EMPTY_TEXT, Event, Uploads, details};

const UPLOAD_GLYPH: &str = "\u{E898}";
const WARNING_GLYPH: &str = "\u{E7BA}";
const VIDEO_GLYPH: &str = "\u{E714}";
const PHOTO_GLYPH: &str = "\u{E91B}";
const OPEN_GLYPH: &str = "\u{E8A7}";
const REMOVE_GLYPH: &str = "\u{E738}";
const PADDING: f64 = 12.0;

/// `width` is about how wide the page is.
pub fn page(uploads: &Uploads, width: f64, act: &Callback<Event>) -> View {
    let explain = |glyph, title, detail: &str| Explanation {
        glyph,
        title,
        detail: detail.into(),
    };
    if !uploads.is_read() || uploads.shown().is_empty() {
        let explanation = match &uploads.problem {
            Some(e) => explain(Some(WARNING_GLYPH), "Couldn't read your uploads", e),
            None if uploads.is_read() => {
                explain(Some(UPLOAD_GLYPH), "Nothing uploaded yet", EMPTY_TEXT)
            }
            None => explain(None, "Loading uploads", ""),
        };
        return explanation.view();
    }
    let columns = browse::columns(width, CARD_MIN_WIDTH, GAP);
    let card_width = (width + GAP) / columns as f64 - GAP;
    let height = (card_width * 9.0 / 16.0).round();
    let rows = uploads.shown().chunks(columns).map(|row| {
        let cards = row.iter().zip(0..).map(|(sent, column)| {
            let card = upload_card(uploads, sent, height, act);
            keyed(sent.id.as_str(), card.grid_column(column))
        });
        Grid::new()
            .columns(vec![GridLength::STAR; columns])
            .column_spacing(GAP)
            .keyed_children(cards)
            .into()
    });
    let mut rows: Vec<View> = rows.collect();
    if uploads.has_more() {
        let act = act.clone();
        rows.push(
            Button::new()
                .content("Show more")
                .horizontal_alignment(HorizontalAlignment::Center)
                .on_click(move || act.call(Event::More))
                .into(),
        );
    }
    ScrollViewer::new()
        // Puts the scroll bar at the window's edge.
        .margin(Thickness::new(-PAGE_MARGIN, 0.0, -PAGE_MARGIN, 0.0))
        .content(
            StackPanel::new()
                .spacing(GAP)
                .margin(Thickness::new(PAGE_MARGIN, 0.0, PAGE_MARGIN, PAGE_MARGIN))
                .children(rows),
        )
        .into()
}

fn upload_card(uploads: &Uploads, sent: &Sent, height: f64, act: &Callback<Event>) -> Border {
    let name = &sent.name;
    let picture: View = match uploads.picture(&sent.id) {
        Some(picture) => Image::new()
            .source_data(picture.clone())
            .stretch(Stretch::Uniform)
            .into(),
        None => FontIcon::new()
            .glyph(if sent.clip { VIDEO_GLYPH } else { PHOTO_GLYPH })
            .font_size(24.0)
            .opacity(0.4)
            .into(),
    };
    let line = |text: &str| {
        TextBlock::new()
            .text(text)
            .text_trimming(TextTrimming::CharacterEllipsis)
    };
    let button = |name: String, event: fn(String) -> Event| {
        let (act, id) = (act.clone(), sent.id.clone());
        Button::new()
            .automation_name(name)
            .on_click(move || act.call(event(id.clone())))
    };
    let icon = |glyph| FontIcon::new().glyph(glyph).font_size(16.0);
    let copy = if uploads.copied.as_ref() == Some(&sent.id) {
        "Copied"
    } else {
        "Copy link"
    };
    let buttons = beside(vec![
        button(format!("{copy}: {name}"), Event::Copy)
            .content(copy)
            .into(),
        button(format!("Open {name} in the browser"), Event::Visit)
            .content(icon(OPEN_GLYPH))
            .tooltip("Open in browser"),
        button(format!("Remove {name} from the list"), Event::AskToRemove)
            .content(icon(REMOVE_GLYPH))
            .tooltip("Remove from list"),
    ]);
    card().padding(0.0).content(
        StackPanel::new().children((
            Grid::new().height(height).keyed_children([keyed(
                if uploads.picture(&sent.id).is_some() {
                    "picture"
                } else {
                    "placeholder"
                },
                picture,
            )]),
            StackPanel::new().margin(PADDING).children((
                line(name),
                line(&details(sent))
                    .font_size(CAPTION_SIZE)
                    .opacity(SECONDARY_OPACITY),
                buttons.margin(Thickness::new(0.0, PADDING, 0.0, 0.0)),
            )),
        )),
    )
}
