use anyhow::Result;

pub fn desktop() -> Result<protocol::Frame> {
    match protocol::send(&protocol::Request::DesktopFrame)? {
        protocol::Response::Frame(frame) => Ok(frame),
        protocol::Response::Error(reason) => anyhow::bail!("{reason}"),
        _ => anyhow::bail!("Unexpected desktop frame response"),
    }
}

#[cfg(windows)]
pub fn bounds() -> Result<((i32, i32), u32, u32)> {
    use anyhow::ensure;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    // The winit event loop sets per-monitor DPI awareness before this call.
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

#[cfg(target_os = "linux")]
pub fn portal() -> Result<Option<image::RgbaImage>> {
    use ashpd::desktop::{ResponseError, screenshot::Screenshot};
    let result = pollster::block_on(async {
        Screenshot::request()
            .interactive(true)
            .send()
            .await?
            .response()
    });
    let shot = match result {
        Ok(shot) => shot,
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let file = url::Url::parse(&shot.uri().to_string())?
        .to_file_path()
        .map_err(|_| anyhow::anyhow!("Expected a local file from the screenshot portal"))?;
    Ok(Some(image::open(file)?.into_rgba8()))
}
