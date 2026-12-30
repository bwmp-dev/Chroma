use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, ensure};
use chroma_overlay::upload::Account;
use library::clips;
use library::editing::encode_for_sharing;
use library::thumbnail::{self, first_frame};

use super::clipboard;
use super::mixer::Mix;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    /// A copy no larger than this many megabytes.
    Discord(u64),
    Upload,
    Gif,
}

impl Target {
    pub const ALL: [Self; 4] = [
        Self::Discord(10),
        Self::Discord(50),
        Self::Gif,
        Self::Upload,
    ];
    pub const SCREENSHOT: [Self; 1] = [Self::Upload];

    pub fn label(self) -> String {
        match self {
            Self::Discord(megabytes) => format!("Discord · {megabytes} MB"),
            Self::Upload => "Upload and copy link".into(),
            Self::Gif => "GIF".into(),
        }
    }
}

/// Tells the thread that shares a clip to stop.
#[derive(Clone, Debug, Default)]
pub struct Stop(Arc<AtomicBool>);

impl Stop {
    pub fn stop(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_stopped(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn check(&self) -> Result<()> {
        ensure!(!self.is_stopped(), "stopped");
        Ok(())
    }
}

impl PartialEq for Stop {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Share {
    pub path: PathBuf,
    pub mix: Option<Mix>,
    pub duration: f64,
    pub audio: Option<u32>,
    pub target: Target,
    pub stop: Stop,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Progress {
    /// From 0 to 1.
    Encoding(f32),
    Uploading,
}

impl Target {
    /// What to tell the user when it fails.
    pub fn failure(self, error: &str) -> String {
        match self {
            Self::Discord(_) => format!("Couldn't make a copy for Discord: {error}"),
            Self::Upload => format!("Couldn't upload the clip: {error}"),
            Self::Gif => format!("Couldn't make a GIF: {error}"),
        }
    }
}

/// Returns what to tell the user about something uploaded.
pub fn copy_link(kind: &str, link: &str) -> String {
    match clipboard::copy_text(link) {
        Ok(()) => format!("Uploaded the {kind} and copied its link."),
        Err(_) => format!("Uploaded the {kind}, but couldn't copy its link: {link}"),
    }
}

/// Where clips are uploaded to.
trait Host {
    /// The largest file it takes, in bytes.
    fn available(&self) -> Result<u64>;
    /// Returns the link to the file, which is remembered under `name`.
    fn send(&self, file: &Path, name: &str) -> Result<String>;
}

impl Host for Account {
    fn available(&self) -> Result<u64> {
        self.available()
    }

    fn send(&self, file: &Path, name: &str) -> Result<String> {
        self.send_clip(file, name, first_frame(file, thumbnail::WIDTH).ok())
    }
}

impl Share {
    /// Makes the copy or uploads the clip, and puts the result on the clipboard. Returns what to
    /// tell the user.
    pub fn run(&self, progress: impl FnMut(Progress)) -> Result<String, String> {
        let shared = match self.target {
            Target::Discord(megabytes) => self.copy(megabytes, progress).map(|(copy, bytes)| {
                let size = bytes as f64 / 1_000_000.0;
                match clipboard::copy_file(&copy) {
                    Ok(()) => {
                        format!("Made a {size:.1} MB copy and copied it. Paste it into Discord.")
                    }
                    Err(e) => format!(
                        "Made a {size:.1} MB copy next to the clip, but couldn't copy it to the \
                         clipboard: {e}"
                    ),
                }
            }),
            Target::Upload => Account::current()
                .and_then(|account| self.upload(&account, progress))
                .map(|link| copy_link("clip", &link)),
            Target::Gif => self.gif(progress).map(|(gif, bytes)| {
                let name = gif.file_name().unwrap_or_default().display();
                let saved = format!("Saved {name} ({:.1} MB)", bytes as f64 / 1_000_000.0);
                match clipboard::copy_file(&gif) {
                    Ok(()) => format!("{saved} and copied it."),
                    Err(e) => format!("{saved}, but couldn't copy it: {e}"),
                }
            }),
        };
        shared.map_err(|e| format!("{e:#}"))
    }

    fn source(&self) -> PathBuf {
        let mix = self.mix.as_ref();
        mix.map_or_else(|| self.path.clone(), Mix::path)
    }

    /// Passes progress on each time it is another percent.
    fn encoding(&self, mut progress: impl FnMut(Progress)) -> impl FnMut(f32) -> Result<()> {
        let mut last = None;
        move |value| {
            self.stop.check()?;
            let percent = (value * 100.0) as u32;
            if last.replace(percent) != Some(percent) {
                progress(Progress::Encoding(value));
            }
            Ok(())
        }
    }

    fn copy(&self, megabytes: u64, progress: impl FnMut(Progress)) -> Result<(PathBuf, u64)> {
        // The clips folder never holds an unfinished clip.
        let folder = tempfile::tempdir()?;
        let file = folder.path().join("clip.mp4");
        let bytes = media::export::export(
            &self.source(),
            &file,
            0.0,
            self.duration,
            megabytes * 1_000_000,
            self.audio,
            self.encoding(progress),
        )?;
        self.stop.check()?;
        let copy = save_next_to(&file, &self.path, &format!("{megabytes}MB"))?;
        Ok((copy, bytes))
    }

    fn gif(&self, progress: impl FnMut(Progress)) -> Result<(PathBuf, u64)> {
        let gif = clips::gif_path(&self.path);
        let progress = self.encoding(progress);
        let bytes = media::gif::export(&self.source(), &gif, 0.0, self.duration, progress)?;
        Ok((gif, bytes))
    }

    fn upload(&self, host: &impl Host, mut progress: impl FnMut(Progress)) -> Result<String> {
        let available = host.available()?;
        let folder = tempfile::tempdir()?;
        let file = folder.path().join("clip.mp4");
        encode_for_sharing(
            &self.source(),
            &file,
            0.0,
            self.duration,
            self.audio,
            available,
            self.encoding(&mut progress),
        )?;
        self.stop.check()?;
        progress(Progress::Uploading);
        let link = host.send(&file, &clips::display_title(&self.path))?;
        self.stop.check()?;
        Ok(link)
    }
}

/// Copies a finished file next to a clip, under a free name.
pub fn save_next_to(file: &Path, clip: &Path, suffix: &str) -> Result<PathBuf> {
    let copy = clips::sibling_path(clip, suffix);
    let partial = copy.with_extension("mp4.part");
    let saved = fs::copy(file, &partial).and_then(|_| fs::rename(&partial, &copy));
    if saved.is_err() {
        _ = fs::remove_file(&partial);
    }
    saved?;
    Ok(copy)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::process::Command;

    use super::*;

    struct Stub {
        available: u64,
        sent: RefCell<Vec<u64>>,
    }

    impl Host for Stub {
        fn available(&self) -> Result<u64> {
            Ok(self.available)
        }

        fn send(&self, file: &Path, _: &str) -> Result<String> {
            self.sent.borrow_mut().push(fs::metadata(file)?.len());
            Ok("https://files.example/f/a".into())
        }
    }

    fn clip(folder: &Path, seconds: u32) -> Share {
        let path = folder.join("clip.mp4");
        let length = seconds.to_string();
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-nostdin", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=1280x720:rate=60")
            .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"])
            .args(["-t", &length, "-c:v", "libx264", "-preset", "ultrafast"])
            .args(["-g", "60", "-ac", "2", "-c:a", "aac"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        let info = media::trim::probe(&path).unwrap();
        Share {
            path,
            mix: None,
            duration: info.duration,
            audio: info.audio_indices.first().copied(),
            target: Target::Discord(10),
            stop: Stop::default(),
        }
    }

    fn names(folder: &Path) -> Vec<String> {
        let files = fs::read_dir(folder).unwrap();
        let mut names: Vec<_> = files
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    #[ignore = "requires FFmpeg and Windows Media Foundation"]
    fn a_two_minute_clip_fits_in_a_discord_copy() {
        let folder = tempfile::tempdir().unwrap();
        let share = clip(folder.path(), 120);
        let original = fs::read(&share.path).unwrap();
        let mut last = 0.0;
        let (copy, bytes) = share
            .copy(10, |progress| {
                if let Progress::Encoding(value) = progress {
                    last = value;
                }
            })
            .unwrap();
        assert!(bytes <= 10_000_000 && fs::metadata(&copy).unwrap().len() == bytes);
        assert_eq!(last, 1.0);
        let info = media::trim::probe(&copy).unwrap();
        assert!((info.duration - 120.0).abs() < 0.2, "{}", info.duration);
        assert_eq!(info.audio_tracks.len(), 1);
        assert_eq!(names(folder.path()), ["clip.mp4", "clip_10MB.mp4"]);
        assert_eq!(fs::read(&share.path).unwrap(), original);
    }

    #[test]
    #[ignore = "requires FFmpeg and Windows Media Foundation"]
    fn a_stopped_copy_leaves_nothing_behind() {
        let folder = tempfile::tempdir().unwrap();
        let share = clip(folder.path(), 5);
        let mut calls = 0;
        let stopped = share.copy(10, |_| {
            calls += 1;
            if calls == 3 {
                share.stop.stop();
            }
        });
        assert!(stopped.is_err());
        assert_eq!(calls, 3);
        assert_eq!(names(folder.path()), ["clip.mp4"]);

        let folder = tempfile::tempdir().unwrap();
        let partial = folder.path().join("partial.mp4");
        let stop = |_| anyhow::bail!("stopped");
        let duration = share.duration;
        assert!(
            media::export::export(&share.path, &partial, 0.0, duration, 1_000_000, None, stop)
                .is_err()
        );
        assert!(!partial.exists());
    }

    #[test]
    #[ignore = "requires FFmpeg and Windows Media Foundation"]
    fn a_gif_is_saved_next_to_its_clip_unless_it_is_stopped() {
        let folder = tempfile::tempdir().unwrap();
        let share = clip(folder.path(), 2);
        let (gif, bytes) = share.gif(|_| ()).unwrap();
        assert_eq!(gif, folder.path().join("clip.gif"));
        assert_eq!(fs::metadata(gif).unwrap().len(), bytes);
        assert!(share.gif(|_| share.stop.stop()).is_err());
        assert_eq!(names(folder.path()), ["clip.gif", "clip.mp4"]);
    }

    #[test]
    #[ignore = "requires FFmpeg and Windows Media Foundation"]
    fn an_upload_fits_the_account_and_can_be_stopped_before_it_is_sent() {
        let folder = tempfile::tempdir().unwrap();
        let share = clip(folder.path(), 5);
        let host = Stub {
            available: 600_000,
            sent: RefCell::default(),
        };
        let mut uploading = false;
        let link = share.upload(&host, |progress| {
            uploading = progress == Progress::Uploading
        });
        assert_eq!(link.unwrap(), "https://files.example/f/a");
        assert!(uploading);
        assert!(host.sent.borrow()[0] <= 600_000);

        let stopped = share.upload(&host, |_| share.stop.stop());
        assert!(stopped.is_err());
        assert_eq!(host.sent.borrow().len(), 1);
    }
}
