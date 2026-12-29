use ::image::RgbaImage;
use anyhow::Result;
use media::frame::Frame;
#[cfg(windows)]
use windows_reactor::EncodedImage;

/// A small picture in the form the window draws, so that decoding it again isn't needed.
#[cfg(windows)]
pub type Thumbnail = EncodedImage;
#[cfg(target_os = "linux")]
pub type Thumbnail = gtk::gdk::Texture;

/// Reads a PNG picture, or nothing if it is damaged.
#[cfg(windows)]
pub fn thumbnail(png: Vec<u8>) -> Option<Thumbnail> {
    Some(EncodedImage::new(png))
}

#[cfg(target_os = "linux")]
pub fn thumbnail(png: Vec<u8>) -> Option<Thumbnail> {
    Thumbnail::from_bytes(&gtk::glib::Bytes::from_owned(png)).ok()
}

/// Puts a picture on the clipboard.
#[cfg(windows)]
pub fn copy(image: RgbaImage) -> Result<()> {
    let (width, height) = (image.width() as usize, image.height() as usize);
    arboard::Clipboard::new()?.set_image(arboard::ImageData {
        width,
        height,
        bytes: image.into_raw().into(),
    })?;
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn copy(image: RgbaImage) -> Result<()> {
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, ::image::ImageFormat::Png)?;
    super::clipboard::copy_png(png.into_inner())?;
    Ok(())
}

/// An image of 8-bit BGRA pixels, rows top to bottom.
pub struct Bgra {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Where an image is drawn inside an area, both in the area's units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    image: (u32, u32),
}

/// Centers an image in an area at the largest size that shows all of it.
pub fn fit(image: (u32, u32), area: (f64, f64)) -> Option<Placement> {
    let (image_width, image_height) = (f64::from(image.0), f64::from(image.1));
    let scale = (area.0 / image_width).min(area.1 / image_height);
    if image.0 == 0 || image.1 == 0 || scale <= 0.0 {
        return None;
    }
    let (width, height) = (image_width * scale, image_height * scale);
    Some(Placement {
        x: (area.0 - width) / 2.0,
        y: (area.1 - height) / 2.0,
        width,
        height,
        image,
    })
}

impl Placement {
    /// The image pixel under a point of the area, or nothing outside the image.
    pub fn to_image(self, x: f64, y: f64) -> Option<(u32, u32)> {
        let (x, y) = ((x - self.x) / self.width, (y - self.y) / self.height);
        let inside = 0.0..=1.0;
        (inside.contains(&x) && inside.contains(&y)).then(|| {
            let pixel = |at: f64, size: u32| ((at * f64::from(size)) as u32).min(size - 1);
            (pixel(x, self.image.0), pixel(y, self.image.1))
        })
    }

    /// The point of the image closest to a point of the area. The right and bottom edges are one
    /// past the last pixel.
    pub fn nearest(self, x: f64, y: f64) -> (u32, u32) {
        let pixel = |at: f64, size: u32| (at.clamp(0.0, 1.0) * f64::from(size)) as u32;
        (
            pixel((x - self.x) / self.width, self.image.0),
            pixel((y - self.y) / self.height, self.image.1),
        )
    }

    /// Where a point of the image is in the area.
    pub fn to_area(self, x: u32, y: u32) -> (f64, f64) {
        (
            self.x + f64::from(x) / self.pixels(),
            self.y + f64::from(y) / self.pixels(),
        )
    }

    /// How many image pixels one unit of the area covers.
    pub fn pixels(self) -> f64 {
        f64::from(self.image.0) / self.width
    }
}

impl From<Frame> for Bgra {
    fn from(frame: Frame) -> Self {
        Self {
            width: frame.width,
            height: frame.height,
            pixels: frame.bgra,
        }
    }
}

impl From<RgbaImage> for Bgra {
    fn from(image: RgbaImage) -> Self {
        let (width, height) = image.dimensions();
        let mut pixels = image.into_raw();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        Self {
            width,
            height,
            pixels,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_is_scaled_and_centered() {
        let placed = fit((1920, 1080), (800.0, 800.0)).unwrap();
        assert_eq!(
            (placed.x, placed.y, placed.width, placed.height),
            (0.0, 175.0, 800.0, 450.0)
        );
    }

    #[test]
    fn empty_bands_are_outside_the_image() {
        let placed = fit((1920, 1080), (800.0, 800.0)).unwrap();
        assert_eq!(placed.to_image(400.0, 174.0), None);
        assert_eq!(placed.to_image(400.0, 626.0), None);
        assert_eq!(placed.to_image(-1.0, 400.0), None);
        assert_eq!(placed.to_image(400.0, 400.0), Some((960, 540)));
    }

    #[test]
    fn corners_map_to_the_first_and_last_pixel() {
        let placed = fit((1920, 1080), (800.0, 800.0)).unwrap();
        assert_eq!(placed.to_image(0.0, 175.0), Some((0, 0)));
        assert_eq!(placed.to_image(800.0, 625.0), Some((1919, 1079)));
    }

    #[test]
    fn empty_area_or_image_has_no_placement() {
        assert_eq!(fit((1920, 1080), (0.0, 800.0)), None);
        assert_eq!(fit((1920, 1080), (800.0, 0.0)), None);
        assert_eq!(fit((0, 1080), (800.0, 800.0)), None);
    }
}
