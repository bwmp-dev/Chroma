use std::os::fd::{AsRawFd, OwnedFd};

use anyhow::{Context, Result};
use ashpd::desktop::{
    PersistMode, Session,
    screencast::{CursorMode, Screencast, SourceType},
};
use gstreamer as gst;

pub struct Capture {
    session: Session<'static, Screencast<'static>>,
    _remote: OwnedFd,
    pub source: gst::Element,
    pub size: Option<(u32, u32)>,
}

impl Capture {
    pub fn open() -> Result<Self> {
        futures_lite::future::block_on(async {
            let portal = Screencast::new().await?;
            let session = portal.create_session().await?;
            let token_path = protocol::config_path().with_file_name("capture-token");
            let token = match std::fs::read_to_string(&token_path) {
                Ok(token) => Some(token),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            portal
                .select_sources(
                    &session,
                    CursorMode::Embedded,
                    SourceType::Monitor | SourceType::Window,
                    false,
                    token.as_deref(),
                    PersistMode::ExplicitlyRevoked,
                )
                .await?
                .response()?;
            let response = portal.start(&session, None).await?.response()?;
            let stream = response
                .streams()
                .first()
                .context("no capture source was selected")?;
            let remote = portal.open_pipe_wire_remote(&session).await?;
            let source = gst::ElementFactory::make("pipewiresrc")
                .property("fd", remote.as_raw_fd())
                .property("path", stream.pipe_wire_node_id().to_string())
                .property("do-timestamp", true)
                .build()
                .context("install the GStreamer PipeWire plugin")?;
            if let Some(token) = response.restore_token() {
                if let Some(parent) = token_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                use std::io::Write;
                use std::os::unix::fs::OpenOptionsExt;
                std::fs::OpenOptions::new()
                    .create(true)
                    .truncate(true)
                    .write(true)
                    .mode(0o600)
                    .open(token_path)?
                    .write_all(token.as_bytes())?;
            }
            Ok(Self {
                session,
                _remote: remote,
                source,
                size: stream
                    .size()
                    .filter(|(width, height)| *width > 0 && *height > 0)
                    .map(|(width, height)| (width as u32, height as u32)),
            })
        })
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Err(error) = futures_lite::future::block_on(self.session.close()) {
            crate::util::log(&format!("closing capture portal: {error}"));
        }
    }
}
