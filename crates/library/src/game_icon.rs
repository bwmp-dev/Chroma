use std::path::PathBuf;

use image::RgbaImage;

/// A small picture of a game from its artwork, or else from its program file.
pub fn load(art: Option<PathBuf>, binary: Option<PathBuf>) -> Option<RgbaImage> {
    if let Some(path) = art
        && std::fs::metadata(&path).is_ok_and(|m| m.len() <= 4 * 1024 * 1024)
        && let Ok(mut reader) = image::ImageReader::open(path)
    {
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(2048);
        limits.max_image_height = Some(2048);
        reader.limits(limits);
        if let Ok(img) = reader.decode() {
            return Some(img.thumbnail(48, 48).into_rgba8());
        }
    }
    #[cfg(windows)]
    return native(binary?);
    #[cfg(not(windows))]
    {
        let _ = binary;
        None
    }
}

#[cfg(windows)]
fn native(path: PathBuf) -> Option<RgbaImage> {
    use windows::Win32::{
        Graphics::Gdi::*,
        UI::{Shell::ExtractIconExW, WindowsAndMessaging::*},
    };
    use windows::core::HSTRING;
    if !path.is_absolute()
        || !matches!(path.components().next(),Some(std::path::Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::Disk(_)))
        || !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        return None;
    }
    let mut icon = HICON::default();
    let path = HSTRING::from(path.as_os_str());
    // Extract resources without launching or loading the game into the UI.
    unsafe {
        if ExtractIconExW(&path, 0, Some(&mut icon), None, 1) != 1 || icon.is_invalid() {
            return None;
        }
        let dc = CreateCompatibleDC(None);
        let frame = (|| {
            if dc.is_invalid() {
                return None;
            }
            let header = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: 32,
                biHeight: -32,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            };
            let info = BITMAPINFO {
                bmiHeader: header,
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap =
                CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            if bits.is_null() {
                let _ = DeleteObject(bitmap.into());
                return None;
            }
            bits.cast::<u8>().write_bytes(0, 4096);
            let old = SelectObject(dc, bitmap.into());
            let image = if !old.is_invalid()
                && DrawIconEx(dc, 0, 0, icon, 32, 32, 0, None, DI_NORMAL).is_ok()
            {
                let _ = GdiFlush();
                let mut bytes = std::slice::from_raw_parts(bits.cast::<u8>(), 4096).to_vec();
                if bytes.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
                    for p in bytes.as_chunks_mut::<4>().0 {
                        p[3] = 255
                    }
                }
                for p in bytes.as_chunks_mut::<4>().0 {
                    p.swap(0, 2)
                }
                RgbaImage::from_raw(32, 32, bytes)
            } else {
                None
            };
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            image
        })();
        if !dc.is_invalid() {
            let _ = DeleteDC(dc);
        }
        let _ = DestroyIcon(icon);
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn extracts_the_icon_of_a_program() {
        let exe = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("explorer.exe");
        assert!(load(None, Some(exe)).is_some());
    }

    #[test]
    fn local_art_and_missing_icons() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/chroma.png");
        assert!(load(Some(path.clone()), None).is_some());
        let path = path.with_extension("missing");
        assert!(load(Some(path), None).is_none());
    }
}
