use std::path::Path;

use anyhow::{Context, Result};
use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegSetValueExW,
};
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows::core::{HSTRING, PCWSTR};

const APP_ID: &str = "Chroma.Recorder";

/// Unpackaged apps can only show notifications under an app ID registered for the current user.
pub fn register() -> Result<()> {
    let key_path = HSTRING::from(format!(r"Software\Classes\AppUserModelId\{APP_ID}"));
    let mut key = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &key_path,
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
        .ok()
        .context("registering the notification app ID")?;
        let set = |name: &str, value: &str| {
            let data: Vec<u16> = value.encode_utf16().chain([0]).collect();
            RegSetValueExW(
                key,
                &HSTRING::from(name),
                None,
                REG_SZ,
                Some(std::slice::from_raw_parts(
                    data.as_ptr().cast(),
                    data.len() * 2,
                )),
            )
            .ok()
        };
        let mut result = set("DisplayName", "Chroma");
        // The installer places the icon next to the recorder; development builds go without.
        let icon = std::env::current_exe()?.with_file_name("chroma.png");
        if result.is_ok() && icon.is_file() {
            result = set("IconUri", &icon.to_string_lossy());
        }
        let _ = RegCloseKey(key);
        result.context("naming the notification app ID")?;
        SetCurrentProcessExplicitAppUserModelID(PCWSTR(HSTRING::from(APP_ID).as_ptr()))?;
    }
    Ok(())
}

/// Says that `path` was saved; clicking it opens the file in the default player.
pub fn saved(title: &str, path: &Path, seconds: f32) -> Result<()> {
    let _com = crate::com::ComThread::mta()?;
    let preview =
        crate::thumbnail::preview(path, seconds).and_then(|png| match store_preview(&png) {
            Ok(file) => Some(file),
            Err(e) => {
                crate::util::log(&format!("toast thumbnail unavailable: {e}"));
                None
            }
        });
    show(&toast_xml(
        title,
        path,
        seconds,
        preview.as_ref().map(|file| file.path()),
    ))?;
    // Windows loads local toast images asynchronously after Show returns.
    if preview.is_some() {
        std::thread::sleep(std::time::Duration::from_secs(30));
    }
    Ok(())
}

/// Says why a recording ended by itself. It's shown even when notifications for saved clips are
/// off, as whoever is recording a game can't see it anywhere else.
pub fn recording_failed(error: &str) -> Result<()> {
    let _com = crate::com::ComThread::mta()?;
    register()?;
    show(&format!(
        r#"<toast><visual><binding template="ToastGeneric"><text>Recording stopped</text><text>{}</text></binding></visual></toast>"#,
        escape(error)
    ))
}

fn show(xml: &str) -> Result<()> {
    let document = XmlDocument::new()?;
    document.LoadXml(&HSTRING::from(xml))?;
    let toast = ToastNotification::CreateToastNotification(&document)?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))?.Show(&toast)?;
    Ok(())
}

fn store_preview(png: &[u8]) -> std::io::Result<tempfile::NamedTempFile> {
    use std::io::Write;
    let mut file = tempfile::Builder::new()
        .prefix("chroma-toast-")
        .suffix(".png")
        .tempfile()?;
    file.write_all(png)?;
    Ok(file)
}

fn toast_xml(title: &str, path: &Path, seconds: f32, preview: Option<&Path>) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let image = preview
        .map(|p| {
            format!(
                r#"<image placement="appLogoOverride" src="{}" alt="Clip preview"/>"#,
                escape(&file_uri(p))
            )
        })
        .unwrap_or_default();
    format!(
        r#"<toast activationType="protocol" launch="{uri}"><visual><binding template="ToastGeneric">{image}<text>{title}</text><text>{name} · {seconds:.0} s</text></binding></visual><audio silent="true"/></toast>"#,
        uri = escape(&file_uri(path)),
        name = escape(&name),
    )
}

fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file:///");
    for byte in path.to_string_lossy().replace('\\', "/").bytes() {
        if byte.is_ascii_alphanumeric() || b"/:-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_uses_temporary_image_or_text_only() {
        let clip = Path::new(r"C:\Clips\A & B.mp4");
        let png = Path::new(r"C:\Cache\foo #1.png");
        let xml = toast_xml("Clip saved", clip, 12., Some(png));
        assert!(xml.contains("file:///C:/Cache/foo%20%231.png"));
        assert!(xml.contains("A &amp; B.mp4"));
        assert!(!toast_xml("Clip saved", clip, 12., None).contains("<image"));
    }

    #[test]
    fn escapes_xml_special_characters() {
        assert_eq!(escape(r#"a&b<"c">"#), "a&amp;b&lt;&quot;c&quot;&gt;");
    }

    #[test]
    fn file_uri_percent_encodes_spaces() {
        assert_eq!(
            file_uri(Path::new(r"C:\My Clips\a#1.mp4")),
            "file:///C:/My%20Clips/a%231.mp4"
        );
    }
}
