use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Datelike, Local, Timelike};
use image::RgbaImage;

/// Copies while adding the finished screenshot to the library, if the user wants that. On Linux
/// `copy` lasts until something else is copied, so neither can wait for the other.
pub fn alongside(image: &RgbaImage, copy: impl FnOnce() -> Result<()>) -> Result<()> {
    std::thread::scope(|scope| {
        scope.spawn(|| {
            if let Err(error) = keep(image) {
                crate::app::show_error(
                    &error.context("Chroma couldn't keep this screenshot in your library"),
                );
            }
        });
        copy()
    })
}

fn keep(image: &RgbaImage) -> Result<()> {
    let config = protocol::load_config().context("Could not read the settings")?;
    if config.keep_screenshots {
        write(&config.clips_dir, image, Local::now())?;
    }
    Ok(())
}

fn write(dir: &Path, image: &RgbaImage, taken: DateTime<Local>) -> Result<PathBuf> {
    // Encoded first, so the library is unlikely to come across a half-written picture.
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png)?;
    std::fs::create_dir_all(dir).with_context(|| format!("Could not open {}", dir.display()))?;
    let stem = protocol::clip_stem(
        Some("Screenshot"),
        [
            taken.year() as u16,
            taken.month() as u16,
            taken.day() as u16,
        ],
        [
            taken.hour() as u16,
            taken.minute() as u16,
            taken.second() as u16,
        ],
    );
    let mut path = dir.join(format!("{stem}.png"));
    let mut n = 2;
    let mut file = loop {
        match std::fs::File::create_new(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                path = dir.join(format!("{stem}_{n}.png"));
                n += 1;
            }
            result => {
                break result.with_context(|| format!("Could not save {}", path.display()))?;
            }
        }
    };
    let written = file.write_all(png.get_ref());
    drop(file);
    if let Err(error) = written {
        let _ = std::fs::remove_file(&path);
        return Err(error).with_context(|| format!("Could not save {}", path.display()));
    }
    if let Err(error) = protocol::ownership::register(&path) {
        eprintln!("Automatic cleanup will leave {}. {error}", path.display());
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::ownership::{OWNED_DIR, owned};

    #[test]
    fn screenshots_in_the_same_second_are_all_kept_unchanged_and_can_be_cleaned_up() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path().join("new folder");
        let taken = Local::now();
        let first = RgbaImage::from_pixel(3, 2, image::Rgba([10, 20, 30, 255]));
        let second = RgbaImage::from_pixel(4, 5, image::Rgba([0, 0, 0, 255]));
        let paths = [&first, &second].map(|image| write(&dir, image, taken).unwrap());
        assert_ne!(paths[0], paths[1]);
        for (path, image) in paths.iter().zip([first, second]) {
            assert_eq!(image::open(path).unwrap().into_rgba8(), image);
            let stem = path.file_stem().unwrap().to_str().unwrap();
            let name = protocol::parse_clip_stem(stem).unwrap();
            assert_eq!(name.game.as_deref(), Some("Screenshot"));
            assert_eq!(u32::from(name.hour), taken.hour());
            assert!(owned(
                path,
                &dir.join(OWNED_DIR),
                &path.symlink_metadata().unwrap()
            ));
        }
    }

    #[test]
    fn an_unusable_folder_is_reported() {
        let folder = tempfile::tempdir().unwrap();
        let blocked = folder.path().join("file");
        std::fs::write(&blocked, b"personal").unwrap();
        let error = write(&blocked, &RgbaImage::new(1, 1), Local::now()).unwrap_err();
        assert!(format!("{error:#}").contains("Could not open"));
        assert_eq!(std::fs::read(blocked).unwrap(), b"personal");
    }
}
