use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use std::path::Path;

pub fn preview(path: &Path, seconds: f32) -> Option<Vec<u8>> {
    match encode(path, seconds) {
        Ok(png) => Some(png),
        Err(error) => {
            crate::util::log(&format!("could not create a clip preview: {error}"));
            None
        }
    }
}

fn encode(path: &Path, seconds: f32) -> anyhow::Result<Vec<u8>> {
    let frame = media::frame::frame_at(path, (f64::from(seconds) - 1.).max(0.), 240)?;
    let side = frame.height.min(frame.width);
    let mut rgb = Vec::with_capacity((side * side * 3) as usize);
    for y in 0..side {
        let offset =
            (((frame.height - side) / 2 + y) * frame.width + (frame.width - side) / 2) as usize * 4;
        for pixel in frame.bgra[offset..offset + side as usize * 4]
            .as_chunks::<4>()
            .0
        {
            rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
    }
    let mut png = Vec::new();
    PngEncoder::new(&mut png).write_image(&rgb, side, side, ExtendedColorType::Rgb8)?;
    Ok(png)
}

#[cfg(all(test, windows))]
#[test]
#[ignore = "requires FFmpeg and the platform video decoder"]
fn saved_clip_preview_is_a_square_png_with_correct_colors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.mp4");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=red:size=320x180:rate=15",
            "-t",
            "1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    let png = encode(&path, 1.).unwrap();
    let image = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
        .unwrap()
        .to_rgb8();
    assert_eq!(image.width(), image.height());
    assert!((100..=240).contains(&image.width()));
    let [red, green, blue] = image.get_pixel(50, 50).0;
    assert!(red > 200 && green < 40 && blue < 40);
}
