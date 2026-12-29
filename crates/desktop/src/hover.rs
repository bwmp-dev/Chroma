//! Silent playback of a clip on its thumbnail while the pointer rests on it.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;

use gpui::{AppContext, Context, RenderImage, Task};
use library::preview::{HOVER_DELAY, play};
use media::frame::Frame;

use crate::app::ChromaApp;
use crate::preview::to_image;

pub struct HoverPreview {
    pub path: PathBuf,
    pub frame: Option<Arc<RenderImage>>,
    /// Playback position as a fraction of the clip, for the progress bar.
    pub progress: f32,
    stop: Arc<AtomicBool>,
    _task: Task<()>,
}

impl HoverPreview {
    pub fn start(path: PathBuf, duration: f64, cx: &mut Context<ChromaApp>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, mut receiver) = mpsc::sync_channel::<(f32, Frame)>(1);
        let task = {
            let path = path.clone();
            let stop = stop.clone();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(HOVER_DELAY).await;
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let decoder_path = path.clone();
                let decoder_stop = stop.clone();
                let started =
                    thread::Builder::new()
                        .name("hover-preview".into())
                        .spawn(move || {
                            play(&decoder_path, duration, &decoder_stop, |progress, frame| {
                                sender.send((progress, frame)).is_ok()
                            })
                        });
                if started.is_err() {
                    return;
                }
                loop {
                    // The receiver moves into the blocking wait and back, since it isn't shareable.
                    let (back, message) = cx
                        .background_spawn(async move {
                            let message = receiver.recv();
                            (receiver, message)
                        })
                        .await;
                    receiver = back;
                    let Ok((progress, frame)) = message else {
                        break;
                    };
                    let image = to_image(frame);
                    let shown = this.update(cx, |app, cx| {
                        app.show_hover_frame(&path, image, progress, cx)
                    });
                    if shown.is_err() {
                        break;
                    }
                }
            })
        };
        Self {
            path,
            frame: None,
            progress: 0.0,
            stop,
            _task: task,
        }
    }

    /// Stops playback and hands back the frame on screen, for the owner to release.
    pub fn stop(self) -> Option<Arc<RenderImage>> {
        self.stop.store(true, Ordering::Relaxed);
        self.frame
    }
}
