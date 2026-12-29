use std::rc::Rc;

use chroma_overlay::upload::{Connection, Upload};
use library::clips::format_size;
use windows_reactor::*;

use super::super::shell::{Message, Shell};
use super::rows::{beside, caption, card, glyph, row, row_content_with};
use super::{Event, Settings};
use crate::shared::image::Thumbnail;
use crate::shared::settings::sharing::*;

const SHARE_GLYPH: &str = "\u{E72D}";
const IMPORT_GLYPH: &str = "\u{E8B5}";
const KEY_GLYPH: &str = "\u{E8D7}";
const HISTORY_GLYPH: &str = "\u{E81C}";
const FILE_GLYPH: &str = "\u{E8A5}";
const TRASH_GLYPH: &str = "\u{E74D}";
const PICTURE_WIDTH: f64 = 80.0;
const KEY_WIDTH: f64 = 200.0;

pub fn rows(settings: &Settings, context: &ViewContext<Shell>) -> Vec<View> {
    let sharing = &settings.sharing;
    let act = context.callback(|event| Message::Settings(Event::Sharing(event)));
    let (connect, change) = (act.clone(), act.clone());
    let import = act.clone();
    let mut rows = vec![
        connection_row(sharing, &act),
        row(
            IMPORT_GLYPH,
            "ShareX uploader",
            "Import a custom uploader (.sxcu) for any service. Chroma saves its settings and keys \
             in Windows Credential Manager.",
            None,
            Button::new()
                .content("Import…")
                .automation_name("Import a ShareX uploader")
                .on_click(move || import.call(SharingEvent::Import)),
        ),
        row(
            KEY_GLYPH,
            "twink.forsale",
            "Chroma verifies the key and saves it in Windows Credential Manager.",
            None,
            beside(vec![
                PasswordBox::new()
                    .automation_name("twink.forsale API key")
                    .placeholder_text("API key")
                    .width(KEY_WIDTH)
                    .password(&sharing.key.0)
                    .on_password_changed(move |key: Rc<str>| {
                        change.call(SharingEvent::Type(ApiKey(key.to_string())));
                    })
                    .into(),
                Button::new()
                    .content("Connect")
                    .automation_name("Connect twink.forsale")
                    .is_enabled(!sharing.key.0.trim().is_empty())
                    .on_click(move || connect.call(SharingEvent::Connect))
                    .into(),
            ]),
        ),
    ];
    let managed = |connection: &Connection| connection.managed;
    if sharing.connection.iter().flatten().any(managed) {
        rows.extend(history_rows(sharing, &act));
    }
    rows
}

fn connection_row(sharing: &Sharing, act: &Callback<SharingEvent>) -> View {
    let mut controls = progress(sharing, Doing::Connection, "Connecting");
    let mut button = |label: &str, name: &str, event: fn() -> SharingEvent| {
        let act = act.clone();
        controls.push(
            Button::new()
                .content(label)
                .automation_name(name)
                .on_click(move || act.call(event()))
                .into(),
        );
    };
    let (title, description) = match &sharing.connection {
        None => ("Uploads", String::new()),
        Some(None) => (
            "No uploader connected",
            "Connect one below to upload clips and screenshots.".into(),
        ),
        Some(Some(connection)) => {
            if connection.managed {
                button("Check", "Check connection", || SharingEvent::Check);
            }
            (connection.name.as_str(), describe(connection))
        }
    };
    // A connection that can't be read can still be forgotten.
    let saved = |connection: &Option<Connection>| connection.as_ref().is_some_and(|c| c.saved);
    if sharing.connection.as_ref().is_none_or(saved) {
        button("Forget", "Forget connection", || SharingEvent::Forget);
    }
    row(SHARE_GLYPH, title, &description, None, beside(controls))
}

fn progress(sharing: &Sharing, doing: Doing, name: &str) -> Vec<View> {
    let ring = (sharing.doing == Some(doing)).then(|| {
        ProgressRing::new()
            .automation_name(name)
            .width(20.0)
            .height(20.0)
            .vertical_alignment(VerticalAlignment::Center)
            .into()
    });
    ring.into_iter().collect()
}

fn history_rows(sharing: &Sharing, act: &Callback<SharingEvent>) -> Vec<View> {
    let page = |label: &str, page: u32, enabled: bool| {
        let act = act.clone();
        Button::new()
            .content(label)
            .is_enabled(enabled)
            .on_click(move || act.call(SharingEvent::Load(page)))
    };
    let label = match sharing.history {
        Some(_) => "Refresh",
        None => "Load history",
    };
    let mut controls = progress(sharing, Doing::History, "Loading history");
    controls.push(page(label, 1, true).into());
    let mut rows = vec![row(
        HISTORY_GLYPH,
        "Upload history",
        "All active files on this account, including uploads from other apps.",
        None,
        beside(controls),
    )];
    let Some(history) = &sharing.history else {
        return rows;
    };
    if history.uploads.is_empty() {
        rows.push(caption("No active uploads.").margin(8.0).into());
        return rows;
    }
    let uploads = history.uploads.iter().map(|upload| {
        let copied = sharing.copied.as_ref() == Some(&upload.id);
        let picture = sharing.pictures.get(&upload.id);
        keyed(upload.id.as_str(), upload_row(upload, picture, copied, act))
    });
    rows.push(
        StackPanel::new()
            .spacing(4.0)
            .keyed_children(uploads)
            .into(),
    );
    let pages = history.filtered_total.div_ceil(history.page_size.max(1));
    if pages > 1 {
        let current = history.page;
        rows.push(
            beside(vec![
                page("Newer", current.saturating_sub(1), current > 1).into(),
                TextBlock::new()
                    .text(format!("Page {current} of {pages}"))
                    .vertical_alignment(VerticalAlignment::Center)
                    .into(),
                page("Older", current.saturating_add(1), current < pages).into(),
            ])
            .horizontal_alignment(HorizontalAlignment::Center)
            .margin(8.0)
            .into(),
        );
    }
    rows
}

fn upload_row(
    upload: &Upload,
    picture: Option<&Thumbnail>,
    copied: bool,
    act: &Callback<SharingEvent>,
) -> Border {
    let name = &upload.original_name;
    let label = match upload.link() {
        Some(_) if copied => "Copied",
        Some(_) => "Copy link",
        None => "Unavailable",
    };
    let button = |name: String, event: fn(String) -> SharingEvent| {
        let (act, id) = (act.clone(), upload.id.clone());
        Button::new()
            .automation_name(name)
            .on_click(move || act.call(event(id.clone())))
    };
    let details = format!(
        "{}   {}",
        upload.created_at.get(..10).unwrap_or_default(),
        format_size(upload.size)
    );
    let icon: View = match picture {
        Some(picture) => Image::new()
            .source_data(picture.clone())
            .width(PICTURE_WIDTH)
            .height(PICTURE_WIDTH * 9.0 / 16.0)
            .stretch(Stretch::Uniform)
            .horizontal_alignment(HorizontalAlignment::Left)
            .into(),
        None => glyph(FILE_GLYPH).width(PICTURE_WIDTH).into(),
    };
    card().content(row_content_with(
        icon,
        PICTURE_WIDTH + 16.0,
        name,
        &details,
        None,
        beside(vec![
            button(format!("{label}: {name}"), SharingEvent::Copy)
                .content(label)
                .is_enabled(upload.link().is_some())
                .into(),
            button(format!("Move {name} to Trash"), SharingEvent::AskToRemove)
                .content(FontIcon::new().glyph(TRASH_GLYPH).font_size(16.0))
                .tooltip("Move to Trash"),
        ]),
    ))
}
