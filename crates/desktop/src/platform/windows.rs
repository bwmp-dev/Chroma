use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND, POINT};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_HDROP;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::UI::Shell::{
    DROPFILES, FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
    SHFILEOPSTRUCTW, SHFileOperationW,
};
use windows::core::{HSTRING, PCWSTR};

const RECORDER_EXE: &str = "chroma-service.exe";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "Chroma";

/// Explorer resolves the file's default association, so no ShellExecute binding is needed.
pub fn open_with_default_app(path: &Path) -> io::Result<()> {
    Command::new("explorer").arg(path).spawn().map(drop)
}

/// Explorer's `/select,` parser needs the path quoted inside the same argument, which
/// std's argument escaping would mangle.
pub fn show_in_explorer(path: &Path) -> io::Result<()> {
    Command::new("explorer")
        .raw_arg(format!("/select,\"{}\"", path.display()))
        .spawn()
        .map(drop)
}

fn recorder_path() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let dir = exe
        .parent()
        .ok_or_else(|| io::Error::other("current executable has no parent directory"))?;
    let recorder = dir.join(RECORDER_EXE);
    if !recorder.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{RECORDER_EXE} not found in {}", dir.display()),
        ));
    }
    Ok(recorder)
}

pub fn start_recorder() -> io::Result<()> {
    let recorder = recorder_path()?;
    let dir = recorder.parent().map(Path::to_path_buf).unwrap_or_default();
    Command::new(recorder).current_dir(dir).spawn().map(drop)
}

fn wide(path: &Path, terminators: usize) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::repeat_n(0, terminators))
        .collect()
}

pub fn recycle(path: &Path) -> io::Result<()> {
    // pFrom is a list of paths ending with an empty string, hence two terminators.
    let from = wide(path, 2);
    let mut operation = SHFILEOPSTRUCTW {
        hwnd: HWND::default(),
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    let result = unsafe { SHFileOperationW(&mut operation) };
    if result != 0 || operation.fAnyOperationsAborted.as_bool() {
        return Err(io::Error::other(format!(
            "Windows couldn't move it to the Recycle Bin (error {result:#x})"
        )));
    }
    Ok(())
}

/// Puts the file on the clipboard the way Explorer's Copy does, so it pastes into Discord,
/// chat apps and folders.
pub fn copy_to_clipboard(path: &Path) -> io::Result<()> {
    let list = wide(path, 2);
    let header = size_of::<DROPFILES>();
    let size = header + list.len() * 2;
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, size)?;
        let data = GlobalLock(memory).cast::<u8>();
        if data.is_null() {
            let error = io::Error::last_os_error();
            let _ = GlobalFree(Some(memory));
            return Err(error);
        }
        data.cast::<DROPFILES>().write_unaligned(DROPFILES {
            pFiles: header as u32,
            pt: POINT::default(),
            fNC: false.into(),
            fWide: true.into(),
        });
        std::ptr::copy_nonoverlapping(list.as_ptr().cast::<u8>(), data.add(header), list.len() * 2);
        // Reports an "error" once the lock count reaches zero, which is the expected outcome.
        let _ = GlobalUnlock(memory);

        // Another app may hold the clipboard for a moment.
        let mut opened = OpenClipboard(None);
        for _ in 0..10 {
            if opened.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            opened = OpenClipboard(None);
        }
        if let Err(e) = opened {
            let _ = GlobalFree(Some(memory));
            return Err(e.into());
        }
        let result = EmptyClipboard()
            .and_then(|()| SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(memory.0))));
        let _ = CloseClipboard();
        if let Err(e) = result {
            // The clipboard only takes ownership of the memory on success.
            let _ = GlobalFree(Some(memory));
            return Err(e.into());
        }
    }
    Ok(())
}

/// Whether Windows starts the recorder at sign-in.
pub fn autostart_enabled() -> bool {
    let mut size = 0u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(RUN_KEY),
            &HSTRING::from(RUN_VALUE),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    }
    .is_ok()
}

pub fn set_autostart(enabled: bool) -> io::Result<()> {
    let key = HSTRING::from(RUN_KEY);
    let name = HSTRING::from(RUN_VALUE);
    let result = if enabled {
        let command = format!("\"{}\"", recorder_path()?.display());
        let data: Vec<u16> = command.encode_utf16().chain([0]).collect();
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &key,
                &name,
                REG_SZ.0,
                Some(data.as_ptr().cast()),
                (data.len() * 2) as u32,
            )
        }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &key, &name) }
    };
    result.ok().map_err(io::Error::from)
}

pub const DEFAULT_DEVICE: &str = "Windows default";
pub const STARTUP_LABEL: &str = "Start with Windows";
pub const STARTUP_DESCRIPTION: &str = "How Chroma starts with Windows.";
pub const NOTIFICATION_DESCRIPTION: &str = "Shows a Windows notification for each clip.";
pub const REVEAL_LABEL: &str = "Show in Explorer";
pub fn capture_picker() -> bool {
    false
}
