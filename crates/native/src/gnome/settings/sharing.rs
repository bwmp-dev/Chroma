use chroma_overlay::upload::{Connection, Upload};
use library::clips::format_size;

use super::rows::{self, Group, Picture, Row, button, field, group, icon_button, row, spinner};
use crate::shared::settings::sharing::*;
use crate::shared::settings::{Event, Settings};

pub fn groups(settings: &Settings) -> Vec<Group> {
    let sharing = &settings.sharing;
    let connect = vec![
        row(
            "ShareX Uploader",
            "Import a custom uploader (.sxcu) for any service. Keep the file, because Chroma \
             reads it for each upload.",
        )
        .with(
            button("Import…", || Event::Sharing(SharingEvent::Import))
                .named("Import a ShareX Uploader"),
        ),
        row(
            "twink.forsale",
            "Chroma verifies the key and saves it in your keyring.",
        )
        .with(
            field(rows::Field::Secret, &sharing.key.0, "API Key", |key| {
                Event::Sharing(SharingEvent::Type(ApiKey(key)))
            })
            .named("twink.forsale API Key"),
        )
        .with(
            button("Connect", || Event::Sharing(SharingEvent::Connect))
                .named("Connect twink.forsale")
                .enabled(!sharing.key.0.trim().is_empty()),
        ),
    ];
    let mut groups = vec![
        group("", vec![connection_row(sharing)]),
        group("Connect an Uploader", connect),
    ];
    let managed = |connection: &Connection| connection.managed;
    let shows_history = sharing.connection.iter().flatten().any(managed);
    groups.push(group(
        "",
        if shows_history {
            history_rows(sharing)
        } else {
            Vec::new()
        },
    ));
    groups
}

fn connection_row(sharing: &Sharing) -> Row {
    let (title, subtitle) = match &sharing.connection {
        None => ("Uploads", String::new()),
        Some(None) => (
            "No Uploader Connected",
            "Connect one below to upload clips and screenshots.".into(),
        ),
        Some(Some(connection)) => (connection.name.as_str(), describe(connection)),
    };
    let managed = matches!(&sharing.connection, Some(Some(connection)) if connection.managed);
    // A connection that can't be read can still be forgotten.
    let saved = |connection: &Option<Connection>| connection.as_ref().is_some_and(|c| c.saved);
    let forgettable = sharing.connection.as_ref().is_none_or(saved);
    row(title, subtitle)
        .key("connection")
        .with(spinner(
            "Connecting",
            sharing.doing == Some(Doing::Connection),
        ))
        .with(
            button("Check", || Event::Sharing(SharingEvent::Check))
                .named("Check Connection")
                .visible(managed),
        )
        .with(
            button("Forget", || Event::Sharing(SharingEvent::Forget))
                .named("Forget Connection")
                .visible(forgettable),
        )
}

fn history_rows(sharing: &Sharing) -> Vec<Row> {
    let load = |page| move || Event::Sharing(SharingEvent::Load(page));
    let label = match sharing.history {
        Some(_) => "Refresh",
        None => "Load History",
    };
    let mut rows = vec![
        row(
            "Upload History",
            "All active files on this account, including uploads from other apps.",
        )
        .with(spinner(
            "Loading History",
            sharing.doing == Some(Doing::History),
        ))
        .with(button(label, load(1))),
    ];
    let Some(history) = &sharing.history else {
        return rows;
    };
    if history.uploads.is_empty() {
        rows.push(row("No Active Uploads", ""));
        return rows;
    }
    let uploads = history.uploads.iter();
    rows.extend(uploads.map(|upload| {
        let picture = sharing.pictures.get(&upload.id).cloned();
        upload_row(upload, sharing.copied.as_ref()).picture(Picture::Upload(picture))
    }));
    let pages = history.filtered_total.div_ceil(history.page_size.max(1));
    if pages > 1 {
        let page = history.page;
        rows.push(
            row(format!("Page {page} of {pages}"), "")
                .key("page")
                .with(button("Newer", load(page.saturating_sub(1))).enabled(page > 1))
                .with(button("Older", load(page.saturating_add(1))).enabled(page < pages)),
        );
    }
    rows
}

fn upload_row(upload: &Upload, copied: Option<&String>) -> Row {
    let name = &upload.original_name;
    let label = match upload.link() {
        Some(_) if copied == Some(&upload.id) => "Copied",
        Some(_) => "Copy Link",
        None => "Unavailable",
    };
    let details = format!(
        "{} · {}",
        upload.created_at.get(..10).unwrap_or_default(),
        format_size(upload.size)
    );
    let (copy, remove) = (upload.id.clone(), upload.id.clone());
    row(name, details)
        .key(format!("upload {}", upload.id))
        .with(
            button(label, move || {
                Event::Sharing(SharingEvent::Copy(copy.clone()))
            })
            .named(format!("{label}: {name}"))
            .enabled(upload.link().is_some()),
        )
        .with(icon_button(
            "user-trash-symbolic",
            &format!("Move {name} to Trash"),
            move || Event::Sharing(SharingEvent::AskToRemove(remove.clone())),
        ))
}
