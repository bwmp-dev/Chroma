use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use library::preview;
use media::frame::Frame;
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use windows::core::BOOL;

use super::surface::Bgra;

/// Which card plays its clip while the pointer rests on it.
#[derive(Default)]
pub struct Hover {
    over: Option<PathBuf>,
    playing: bool,
    /// Raised for each card the pointer enters, so an earlier wait starts nothing.
    number: u32,
}

impl Hover {
    /// Returns the number to call `rested` with after `preview::HOVER_DELAY`.
    pub fn enter(&mut self, path: PathBuf) -> Option<u32> {
        if self.over.as_ref() == Some(&path) {
            return None;
        }
        self.number += 1;
        self.over = Some(path);
        self.playing = false;
        Some(self.number)
    }

    pub fn rested(&mut self, number: u32) {
        self.playing = self.over.is_some() && self.number == number;
    }

    pub fn stop(&mut self) {
        self.over = None;
        self.playing = false;
    }

    pub fn is_over(&self, path: &Path) -> bool {
        self.over.as_deref() == Some(path)
    }

    pub fn over(&self) -> Option<&PathBuf> {
        self.over.as_ref()
    }

    /// The clip to play, and a number that differs each time one starts.
    pub fn playing(&self) -> Option<(&PathBuf, u32)> {
        self.over
            .as_ref()
            .filter(|_| self.playing)
            .map(|path| (path, self.number))
    }
}

struct Decoded {
    progress: f32,
    image: Bgra,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    /// The newest frame that isn't shown yet.
    waiting: Mutex<Option<Decoded>>,
}

/// A clip playing on its card. Dropping it stops the decoder.
pub struct Preview {
    pub number: u32,
    /// The last frame, and its position as a fraction of the clip.
    pub shown: Option<(Rc<Bgra>, f32)>,
    shared: Arc<Shared>,
}

impl Preview {
    /// Calls `ready` with `number` when `show` has a new frame, until it returns false.
    pub fn start(
        number: u32,
        path: PathBuf,
        duration: f64,
        ready: impl Fn(u32) -> bool + Send + 'static,
    ) -> Self {
        let preview = Self {
            number,
            shown: None,
            shared: Arc::default(),
        };
        let shared = Arc::clone(&preview.shared);
        let decode = move || {
            preview::play(&path, duration, &shared.stop, |progress, frame| {
                shared.offer(progress, frame).is_none_or(|()| ready(number))
            });
        };
        // Without a thread the thumbnail stays, like for a clip that can't be decoded.
        if let Err(e) = thread::Builder::new()
            .name("hover-preview".into())
            .spawn(decode)
        {
            eprintln!("Couldn't start a preview: {e}");
        }
        preview
    }

    pub fn show(&mut self, number: u32) {
        if number != self.number {
            return;
        }
        let decoded = self.shared.waiting.lock().expect("no panics").take();
        if let Some(Decoded { progress, image }) = decoded {
            self.shown = Some((Rc::new(image), progress));
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

impl Shared {
    /// Replaces the waiting frame. Returns nothing if there was one, which was announced already.
    fn offer(&self, progress: f32, frame: Frame) -> Option<()> {
        let image = cover(frame);
        let mut waiting = self.waiting.lock().expect("no panics");
        let announced = waiting.replace(Decoded { progress, image }).is_some();
        (!announced).then_some(())
    }
}

/// Cuts a frame to the shape of a thumbnail, like `Stretch::UniformToFill` does.
fn cover(frame: Frame) -> Bgra {
    let (width, height) = (frame.width, frame.height);
    let new_width = width.min((height * 16).div_ceil(9));
    let new_height = height.min((width * 9).div_ceil(16));
    let (left, top) = ((width - new_width) / 2, (height - new_height) / 2);
    let pixels = if (new_width, new_height) == (width, height) {
        frame.bgra
    } else {
        let rows = frame.bgra.chunks_exact(width as usize * 4);
        let columns = left as usize * 4..(left + new_width) as usize * 4;
        rows.skip(top as usize)
            .take(new_height as usize)
            .flat_map(|row| &row[columns.clone()])
            .copied()
            .collect()
    };
    Bgra {
        width: new_width,
        height: new_height,
        pixels,
    }
}

/// Whether Windows is set to show animations.
pub fn animations_enabled() -> bool {
    let mut enabled = BOOL::from(true);
    let result = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut enabled).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    result.is_err() || enabled.as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u32, height: u32) -> Frame {
        let pixel = |i: u32| [(i % width) as u8, (i / width) as u8, 0, 255];
        Frame {
            width,
            height,
            bgra: (0..width * height).flat_map(pixel).collect(),
        }
    }

    #[test]
    fn only_one_preview_runs() {
        let [a, b] = ["a.mp4", "b.mp4"].map(PathBuf::from);
        let mut hover = Hover::default();
        let first = hover.enter(a.clone()).unwrap();
        assert_eq!(hover.enter(a.clone()), None);
        assert_eq!(hover.playing(), None);
        hover.rested(first);
        assert_eq!(hover.playing(), Some((&a, first)));

        let second = hover.enter(b.clone()).unwrap();
        assert_eq!(hover.playing(), None);
        assert!(!hover.is_over(&a));
        hover.rested(first);
        assert_eq!(hover.playing(), None);
        hover.rested(second);
        assert_eq!(hover.playing(), Some((&b, second)));

        hover.stop();
        hover.rested(second);
        assert_eq!(hover.playing(), None);
    }

    #[test]
    fn a_late_frame_never_lands_on_another_card() {
        let mut preview = Preview {
            number: 2,
            shown: None,
            shared: Arc::default(),
        };
        preview.shared.offer(0.5, frame(16, 9));
        preview.show(1);
        assert!(preview.shown.is_none());
        preview.show(2);
        assert!(preview.shown.is_some());
    }

    #[test]
    fn frames_the_window_is_too_slow_for_are_skipped() {
        let shared = Shared::default();
        assert_eq!(shared.offer(0.1, frame(16, 9)), Some(()));
        assert_eq!(shared.offer(0.2, frame(16, 9)), None);
        let waiting = shared.waiting.lock().unwrap().take();
        assert_eq!(waiting.unwrap().progress, 0.2);
        assert_eq!(shared.offer(0.3, frame(16, 9)), Some(()));
    }

    #[test]
    fn a_frame_of_another_shape_is_cut_around_its_middle() {
        let wide = cover(frame(40, 9));
        assert_eq!((wide.width, wide.height), (16, 9));
        assert_eq!(wide.pixels.len(), 16 * 9 * 4);
        assert_eq!(wide.pixels[..2], [12, 0]);

        let tall = cover(frame(16, 29));
        assert_eq!((tall.width, tall.height), (16, 9));
        assert_eq!(tall.pixels[..2], [0, 10]);
    }
}
