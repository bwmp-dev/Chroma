use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
use windows::Win32::System::Com::{CoTaskMemFree, IDataObject};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY, OleInitialize, OleUninitialize,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
    RegSetKeyValueW,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, DROPFILES, FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI,
    FOF_SILENT, FOF_WANTNUKEWARNING, SHCreateShellItemArrayFromIDLists, SHDoDragDrop,
    SHFILEOPSTRUCTW, SHFileOperationW, SHParseDisplayName, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, MB_ICONERROR,
    MB_OK, MessageBoxW, SM_CXICON, SM_CXSMICON, SW_SHOWNORMAL, SendMessageW, WM_SETICON,
};
use windows::core::{HSTRING, PCWSTR, w};

const RECORDER_EXE: &str = "chroma-service.exe";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
// Results of SHFileOperationW. The first is only documented, not declared.
const DE_OPCANCELLED: i32 = 0x75;
const ERROR_CANCELLED: i32 = 0x4c7;
/// The icon's resource number in Chroma's executables.
const ICON_RESOURCE: usize = 1;

/// Gives a window the executable's icon, for the taskbar and Alt+Tab.
pub fn set_window_icon(window: *mut c_void) -> io::Result<()> {
    unsafe {
        let module = GetModuleHandleW(None)?;
        for (kind, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
            let size = GetSystemMetrics(metric);
            let icon = LoadImageW(
                Some(module.into()),
                PCWSTR(ICON_RESOURCE as *const u16),
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            )?;
            // The window uses the icon until the process ends, so it is never destroyed.
            SendMessageW(
                HWND(window),
                WM_SETICON,
                Some(WPARAM(kind as usize)),
                Some(LPARAM(icon.0 as isize)),
            );
        }
    }
    Ok(())
}

/// Shows an error in a message box and waits until it is closed.
pub fn show_error(title: &str, text: &str) {
    let (title, text) = (HSTRING::from(title), HSTRING::from(text));
    unsafe { MessageBoxW(None, &text, &title, MB_OK | MB_ICONERROR) };
}

/// Opens a web page in the browser. Explorer opens a folder instead for some links with a query.
pub fn open_link(link: &str) -> io::Result<()> {
    let link = HSTRING::from(link);
    let opened = unsafe { ShellExecuteW(None, w!("open"), &link, None, None, SW_SHOWNORMAL) };
    // It returns a number above 32 rather than a handle.
    if opened.0 as usize > 32 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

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
        // The warning makes Windows ask before it deletes a file that can't be recycled, which
        // FOF_NOCONFIRMATION alone would allow silently.
        fFlags: (FOF_ALLOWUNDO
            | FOF_NOCONFIRMATION
            | FOF_WANTNUKEWARNING
            | FOF_SILENT
            | FOF_NOERRORUI)
            .0 as u16,
        ..Default::default()
    };
    let result = unsafe { SHFileOperationW(&mut operation) };
    recycled(result, operation.fAnyOperationsAborted.as_bool())
}

fn recycled(result: i32, aborted: bool) -> io::Result<()> {
    match result {
        0 if !aborted => Ok(()),
        // Windows may also report 0 when the user or Windows itself canceled it.
        0 | DE_OPCANCELLED | ERROR_CANCELLED => Err(io::Error::other("the deletion was canceled")),
        _ => Err(io::Error::other(format!(
            "Windows couldn't move it to the Recycle Bin (error {result:#x})"
        ))),
    }
}

/// Renames a file, but never over another one. The error's kind is `CrossesDevices` if the new name
/// is on another drive.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (wide(from, 1), wide(to, 1));
    let from = PCWSTR(from.as_ptr());
    let renamed = unsafe { MoveFileExW(from, PCWSTR(to.as_ptr()), MOVE_FILE_FLAGS(0)) };
    renamed.map_err(|_| io::Error::last_os_error())
}

/// Puts the file on the clipboard the way Explorer's Copy does, so it pastes into Discord,
/// chat apps and folders.
pub fn copy_to_clipboard(path: &Path) -> io::Result<()> {
    let list = wide(path, 2);
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        pt: POINT::default(),
        fNC: false.into(),
        fWide: true.into(),
    };
    let mut data = vec![0; size_of::<DROPFILES>()];
    unsafe {
        data.as_mut_ptr()
            .cast::<DROPFILES>()
            .write_unaligned(header)
    };
    data.extend(list.into_iter().flat_map(u16::to_ne_bytes));
    set_clipboard(CF_HDROP.0, &data)
}

/// Lets the user drop copies of the files on another app, and returns once they did or gave up.
/// Must be called on a window's thread while a mouse button is held. Windows are drawn meanwhile.
pub fn drag_files(paths: &[PathBuf]) -> io::Result<()> {
    let items = paths
        .iter()
        .map(|path| ItemId::parse(path))
        .collect::<io::Result<Vec<_>>>()?;
    let ids: Vec<_> = items.iter().map(|item| item.0.cast_const()).collect();
    unsafe {
        OleInitialize(None)?;
        let result = SHCreateShellItemArrayFromIDLists(&ids)
            .and_then(|files| files.BindToHandler(None, &BHID_DataObject))
            .and_then(|data: IDataObject| SHDoDragDrop(None, &data, None, DROPEFFECT_COPY));
        OleUninitialize();
        result?;
    }
    Ok(())
}

struct ItemId(*mut ITEMIDLIST);

impl ItemId {
    fn parse(path: &Path) -> io::Result<Self> {
        let mut id = std::ptr::null_mut();
        unsafe { SHParseDisplayName(&HSTRING::from(path), None, &mut id, 0, None)? };
        Ok(Self(id))
    }
}

impl Drop for ItemId {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

pub fn copy_text(text: &str) -> io::Result<()> {
    let text = text.encode_utf16().chain([0]);
    let data: Vec<u8> = text.flat_map(u16::to_ne_bytes).collect();
    set_clipboard(CF_UNICODETEXT.0, &data)
}

fn set_clipboard(format: u16, bytes: &[u8]) -> io::Result<()> {
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let data = GlobalLock(memory).cast::<u8>();
        if data.is_null() {
            let error = io::Error::last_os_error();
            let _ = GlobalFree(Some(memory));
            return Err(error);
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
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
        let result =
            EmptyClipboard().and_then(|()| SetClipboardData(format.into(), Some(HANDLE(memory.0))));
        let _ = CloseClipboard();
        if let Err(e) = result {
            // The clipboard only takes ownership of the memory on success.
            let _ = GlobalFree(Some(memory));
            return Err(e.into());
        }
    }
    Ok(())
}

/// Whether Windows starts the recorder of `app` at sign-in. Each app has its own entry.
pub fn autostart_enabled(app: &str) -> bool {
    has_startup_entry(HKEY_CURRENT_USER, app)
}

pub fn set_autostart(app: &str, enabled: bool) -> io::Result<()> {
    let command = if enabled {
        Some(format!("\"{}\"", recorder_path()?.display()))
    } else {
        None
    };
    set_startup_entry(HKEY_CURRENT_USER, app, command.as_deref())
}

fn has_startup_entry(root: HKEY, app: &str) -> bool {
    let mut size = 0u32;
    unsafe {
        RegGetValueW(
            root,
            &HSTRING::from(RUN_KEY),
            &HSTRING::from(app),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    }
    .is_ok()
}

fn set_startup_entry(root: HKEY, app: &str, command: Option<&str>) -> io::Result<()> {
    let key = HSTRING::from(RUN_KEY);
    let name = HSTRING::from(app);
    let result = if let Some(command) = command {
        let data: Vec<u16> = command.encode_utf16().chain([0]).collect();
        unsafe {
            RegSetKeyValueW(
                root,
                &key,
                &name,
                REG_SZ.0,
                Some(data.as_ptr().cast()),
                (data.len() * 2) as u32,
            )
        }
    } else {
        unsafe { RegDeleteKeyValueW(root, &key, &name) }
    };
    result.ok().map_err(io::Error::from)
}

pub const DEFAULT_DEVICE: &str = "Windows default";
pub const STARTUP_LABEL: &str = "Start with Windows";
pub const STARTUP_HINT: &str = "Starts Chroma in the tray at sign-in. Applies right away.";
pub const STARTUP_DESCRIPTION: &str = "How Chroma starts with Windows.";
pub const NOTIFICATION_DESCRIPTION: &str = "Shows a Windows notification for each clip.";
pub const REVEAL_LABEL: &str = "Show in Explorer";
pub fn capture_picker() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::Registry::{KEY_ALL_ACCESS, RegCloseKey, RegLoadAppKeyW};

    use super::*;

    #[test]
    fn a_declined_delete_is_a_failure_without_an_error_code() {
        let text = |result, aborted| recycled(result, aborted).map_err(|e| e.to_string());
        assert_eq!(text(0, false), Ok(()));
        for (result, aborted) in [(0, true), (0x75, false), (0x4c7, true)] {
            let expected = Err("the deletion was canceled".to_string());
            assert_eq!(text(result, aborted), expected, "{result:#x}");
        }
        let locked = text(0x20, true).unwrap_err();
        assert!(locked.contains("0x20"), "{locked}");
    }

    #[test]
    fn each_app_changes_only_its_own_startup_entry() {
        let folder = tempfile::tempdir().unwrap();
        // A private registry file, so the user's own entries are never touched.
        let file = HSTRING::from(folder.path().join("registry").as_path());
        let mut root = HKEY::default();
        unsafe { RegLoadAppKeyW(&file, &mut root, KEY_ALL_ACCESS.0, 0, None) }
            .ok()
            .unwrap();
        let entries = || ["Chroma", "Chroma Native"].map(|app| has_startup_entry(root, app));

        assert_eq!(entries(), [false, false]);
        set_startup_entry(root, "Chroma", Some("a.exe")).unwrap();
        assert_eq!(entries(), [true, false]);
        set_startup_entry(root, "Chroma Native", Some("b.exe")).unwrap();
        set_startup_entry(root, "Chroma", None).unwrap();
        assert_eq!(entries(), [false, true]);
        _ = unsafe { RegCloseKey(root) };
    }
}
