use anyhow::Result;
use ashpd::desktop::notification::{Notification, NotificationProxy};
use std::path::Path;

pub fn clip_saved(path: &Path, seconds: f32) -> Result<()> {
    let icon = crate::thumbnail::preview(path, seconds).map(ashpd::desktop::Icon::Bytes);
    futures_lite::future::block_on(async {
        let proxy = NotificationProxy::new().await?;
        let body = format!("{seconds:.1}s - {}", path.display());
        proxy
            .add_notification(
                "clip-saved",
                Notification::new("Clip saved")
                    .icon(icon)
                    .body(body.as_str()),
            )
            .await?;
        Ok(())
    })
}
