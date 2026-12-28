use anyhow::{Context, Result, bail};
use image::{RgbaImage, imageops};
use windows::{
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
};

// Windows misses text of ordinary interface size, and short text close to an edge, unless the
// picture is enlarged and has a margin.
const MARGIN: u32 = 24;

/// Reads the text in an image on this PC, or `None` when there is none.
pub fn read(image: &RgbaImage) -> Result<Option<String>> {
    read_with(
        available(OcrEngine::TryCreateFromUserProfileLanguages())?,
        image,
    )
}

fn available(engine: windows::core::Result<OcrEngine>) -> Result<OcrEngine> {
    match engine {
        // Windows returns nothing, without an error, when no language can be read.
        Err(error) if error.code().is_ok() => bail!(
            "Windows can't read text in your languages yet. In Windows Settings, open Time & language > Language & region, choose Language options for your language, and add its optical character recognition feature."
        ),
        engine => engine.context("Windows text recognition is unavailable"),
    }
}

fn read_with(engine: OcrEngine, image: &RgbaImage) -> Result<Option<String>> {
    let mut padded = RgbaImage::from_pixel(
        image.width() + 2 * MARGIN,
        image.height() + 2 * MARGIN,
        *image.get_pixel(0, 0),
    );
    imageops::replace(&mut padded, image, MARGIN.into(), MARGIN.into());
    let (width, height) = fit(padded.dimensions(), OcrEngine::MaxImageDimension()?);
    let mut pixels = imageops::resize(&padded, width, height, imageops::FilterType::Triangle);
    drop(padded);
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let writer = DataWriter::new()?;
    writer.WriteBytes(&pixels)?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &writer.DetachBuffer()?,
        BitmapPixelFormat::Bgra8,
        width as i32,
        height as i32,
    )?;
    let result = engine
        .RecognizeAsync(&bitmap)?
        .join()
        .context("Windows could not read the text")?;
    let mut lines = Vec::new();
    for line in result.Lines()? {
        let mut words = Vec::new();
        for word in line.Words()? {
            words.push(word.Text()?.to_string());
        }
        lines.push(join(&words));
    }
    let text = lines.join("\r\n");
    Ok((!text.trim().is_empty()).then_some(text))
}

/// Twice the size, or as large as Windows accepts.
fn fit((width, height): (u32, u32), max: u32) -> (u32, u32) {
    let longest = width.max(height);
    let target = max.min(longest * 2);
    let scaled = |side: u32| ((side as u64 * target as u64 / longest as u64) as u32).max(1);
    (scaled(width), scaled(height))
}

/// Windows reports each Chinese or Japanese character as a word of its own.
fn join(words: &[String]) -> String {
    let unspaced = |c: char| matches!(c, '\u{3000}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}');
    let mut line = String::new();
    for word in words {
        if let (Some(before), Some(after)) = (line.chars().last(), word.chars().next())
            && !(unspaced(before) && unspaced(after))
        {
            line.push(' ');
        }
        line.push_str(word);
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        overlay::paint,
        selection::{Frame, Mark, Point, Rect, Selection, Tool},
    };
    use windows::{Globalization::Language, core::HSTRING};

    #[test]
    fn images_grow_or_shrink_in_proportion_within_the_limit() {
        assert_eq!(fit((300, 40), 2600), (600, 80));
        assert_eq!(fit((2000, 400), 2600), (2600, 520));
        assert_eq!(fit((5200, 1000), 2600), (2600, 500));
        assert_eq!(fit((1, 9000), 2600), (1, 2600));
    }

    #[test]
    fn only_chinese_and_japanese_characters_are_joined_without_spaces() {
        let line = |words: &[&str]| join(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>());
        assert_eq!(line(&["Save", "the", "clip"]), "Save the clip");
        assert_eq!(line(&["設", "定", "を", "開", "く"]), "設定を開く");
        assert_eq!(line(&["設", "定", "Chroma", "2"]), "設定 Chroma 2");
        assert_eq!(line(&["설정", "열기"]), "설정 열기");
    }

    #[test]
    fn a_missing_language_explains_what_to_install() {
        let klingon = Language::CreateLanguage(&HSTRING::from("tlh")).unwrap();
        let error = available(OcrEngine::TryCreateFromLanguage(&klingon)).unwrap_err();
        assert!(error.to_string().contains("Language & region"), "{error:#}");
    }

    const WHITE: u32 = 0xffffffff;

    fn english() -> Option<OcrEngine> {
        let english = Language::CreateLanguage(&HSTRING::from("en-US")).unwrap();
        let engine = OcrEngine::TryCreateFromLanguage(&english).ok();
        if engine.is_none() {
            eprintln!("Skipped: English text recognition isn't installed.");
        }
        engine
    }

    fn mark(tool: Tool, start: (u32, u32), end: (u32, u32), text: &str, scale: f32) -> Mark {
        let point = |(x, y)| Point { x, y };
        Mark {
            tool,
            start: point(start),
            end: point(end),
            color: 0x7a8288,
            scale,
            path: Vec::new(),
            text: text.into(),
        }
    }

    fn picture(width: u32, height: u32, background: u32, marks: Vec<Mark>) -> RgbaImage {
        let frame = Frame {
            origin: (0, 0),
            pointer: Point::default(),
            width,
            height,
            pixels: vec![background; (width * height) as usize],
        };
        let mut selection = Selection::default();
        selection.marks = marks;
        let font = ab_glyph::FontRef::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT).unwrap();
        paint::output(&frame, &selection, Rect::at(0, 0, width, height), &font)
    }

    #[test]
    fn reads_a_single_small_word_on_light_and_dark_backgrounds() {
        let Some(engine) = english() else { return };
        for background in [WHITE, 0xff101418] {
            let word = vec![mark(Tool::Text, (6, 4), (6, 4), "Save", 0.64)];
            let text = read_with(engine.clone(), &picture(50, 24, background, word)).unwrap();
            assert_eq!(text.as_deref(), Some("Save"));
        }
    }

    #[test]
    fn reads_lines_but_nothing_under_a_redaction() {
        let Some(engine) = english() else { return };
        let lines = || {
            vec![
                mark(Tool::Text, (20, 20), (20, 20), "Public heading", 1.),
                mark(Tool::Text, (20, 80), (20, 80), "Password hunter", 1.),
            ]
        };
        let text = read_with(engine.clone(), &picture(420, 140, WHITE, lines())).unwrap();
        assert_eq!(text.as_deref(), Some("Public heading\r\nPassword hunter"));

        let mut marks = lines();
        marks.push(mark(Tool::Redact, (10, 70), (410, 130), "", 1.));
        let text = read_with(engine, &picture(420, 140, WHITE, marks)).unwrap();
        assert_eq!(text.as_deref(), Some("Public heading"));
    }

    #[test]
    fn blank_tiny_and_oversized_images_are_handled() {
        let Some(engine) = english() else { return };
        for (width, height) in [(300, 200), (1, 1), (5, 400)] {
            let text =
                read_with(engine.clone(), &picture(width, height, WHITE, Vec::new())).unwrap();
            assert_eq!(text, None);
        }
        let wide = OcrEngine::MaxImageDimension().unwrap() + 1500;
        let marks = vec![
            mark(Tool::Text, (50, 40), (50, 40), "Wide", 3.),
            mark(
                Tool::Text,
                (wide - 500, 40),
                (wide - 500, 40),
                "desktop",
                3.,
            ),
        ];
        let text = read_with(engine, &picture(wide, 200, WHITE, marks)).unwrap();
        assert_eq!(text.as_deref(), Some("Wide\r\ndesktop"));
    }
}
