use anyhow::Result;
use ashpd::desktop::notification::{Notification, NotificationProxy};
use std::path::Path;

pub fn saved(title: &str, path: &Path, seconds: f32) -> Result<()> {
    let icon = crate::thumbnail::preview(path, seconds).map(ashpd::desktop::Icon::Bytes);
    let body = format!("{seconds:.1}s - {}", path.display());
    show(
        "clip-saved",
        Notification::new(title).icon(icon).body(body.as_str()),
    )
}

/// Says why a recording ended by itself.
pub fn recording_failed(error: &str) -> Result<()> {
    show(
        "recording-failed",
        Notification::new("Recording stopped").body(error),
    )
}

fn show(id: &str, notification: Notification) -> Result<()> {
    futures_lite::future::block_on(async {
        let proxy = NotificationProxy::new().await?;
        proxy.add_notification(id, notification).await?;
        Ok(())
    })
}
