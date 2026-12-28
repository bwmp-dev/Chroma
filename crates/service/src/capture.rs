use anyhow::{Result, ensure};
use protocol::{Frame, Point};

#[cfg(windows)]
pub fn bounds() -> Result<((i32, i32), u32, u32)> {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    // Keep all coordinates in physical pixels, including negative origins.
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        ensure!(w > 0 && h > 0, "No active desktop");
        Ok(((x, y), w as u32, h as u32))
    }
}

#[cfg(windows)]
pub fn desktop() -> Result<Frame> {
    use std::{io, ptr::null_mut};
    use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::GetCursorPos};
    let ((x, y), width, height) = bounds()?;
    let (w, h) = (width as i32, height as i32);
    unsafe {
        let mut pixels = vec![0u32; Frame::pixel_count(width, height)?];
        let screen = GetDC(null_mut());
        ensure!(!screen.is_null(), "Could not access the desktop");
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let result = (|| -> Result<()> {
            ensure!(
                !dc.is_null() && !bitmap.is_null(),
                "Could not allocate the screenshot"
            );
            let previous = SelectObject(dc, bitmap);
            ensure!(
                !previous.is_null(),
                "Could not select the screenshot bitmap"
            );
            let copied = BitBlt(dc, 0, 0, w, h, screen, x, y, SRCCOPY | CAPTUREBLT);
            let error = io::Error::last_os_error();
            SelectObject(dc, previous);
            ensure!(copied != 0, "Screen capture failed. {error}");

            let info = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            };
            let mut info = BITMAPINFO {
                bmiHeader: info,
                ..Default::default()
            };
            let rows = GetDIBits(
                dc,
                bitmap,
                0,
                h as u32,
                pixels.as_mut_ptr().cast(),
                &mut info,
                DIB_RGB_COLORS,
            );
            ensure!(rows == h, "Windows returned an incomplete screenshot");
            Ok(())
        })();
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
        if !dc.is_null() {
            DeleteDC(dc);
        }
        ReleaseDC(null_mut(), screen);
        result?;
        let mut pointer = windows_sys::Win32::Foundation::POINT::default();
        ensure!(
            GetCursorPos(&mut pointer) != 0,
            "Could not locate the mouse pointer"
        );
        Ok(Frame {
            origin: (x, y),
            pointer: Point {
                x: (pointer.x - x).clamp(0, w - 1) as u32,
                y: (pointer.y - y).clamp(0, h - 1) as u32,
            },
            width: w as u32,
            height: h as u32,
            pixels,
        })
    }
}

#[cfg(target_os = "linux")]
pub fn desktop() -> Result<Frame> {
    use x11rb::{
        connection::Connection,
        protocol::xproto::{ConnectionExt, ImageFormat, ImageOrder},
    };

    let (conn, index) = x11rb::connect(None)?;
    let setup = conn.setup();
    let root = &setup.roots[index];
    let width = root.width_in_pixels;
    let height = root.height_in_pixels;
    let visual = root
        .allowed_depths
        .iter()
        .flat_map(|depth| &depth.visuals)
        .find(|v| v.visual_id == root.root_visual);
    ensure!(
        setup
            .pixmap_formats
            .iter()
            .any(|f| f.depth == root.root_depth && f.bits_per_pixel == 32)
            && visual.is_some_and(
                |v| (v.red_mask, v.green_mask, v.blue_mask) == (0xff0000, 0xff00, 0xff)
            ),
        "This X11 display needs a 24-bit RGB or 32-bit RGB visual"
    );
    Frame::pixel_count(width.into(), height.into())?;
    let reply = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            root.root,
            0,
            0,
            width,
            height,
            u32::MAX,
        )?
        .reply()?;
    ensure!(
        reply.data.len() == width as usize * height as usize * 4,
        "Incomplete X11 screenshot"
    );
    let little_endian = setup.image_byte_order == ImageOrder::LSB_FIRST;
    let pixels = reply
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&bytes| {
            if little_endian {
                u32::from_le_bytes(bytes)
            } else {
                u32::from_be_bytes(bytes)
            }
        })
        .collect();
    let pointer = conn.query_pointer(root.root)?.reply()?;
    Ok(Frame {
        origin: (0, 0),
        pointer: Point {
            x: (pointer.root_x.max(0) as u32).min(u32::from(width) - 1),
            y: (pointer.root_y.max(0) as u32).min(u32::from(height) - 1),
        },
        width: width.into(),
        height: height.into(),
        pixels,
    })
}
