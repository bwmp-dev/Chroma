use std::path::PathBuf;

use protocol::{OpenWindow, WindowTarget};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetForegroundWindow, GetWindow, GetWindowLongW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

#[derive(Clone)]
pub struct AppWindow {
    pub hwnd: HWND,
    pub executable: String,
    pub path: PathBuf,
    pub title: String,
    pub area: i64,
}

/// Visible, uncloaked, unowned top-level windows of other processes: what a user would call "app windows".
pub fn app_windows() -> Vec<AppWindow> {
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
        list.push(hwnd);
        true.into()
    }
    let mut handles: Vec<HWND> = Vec::new();
    // EnumWindows only fails if the callback asks it to stop, which ours never does.
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&mut handles as *mut _ as isize)) };

    let own_pid = unsafe { GetCurrentProcessId() };
    handles
        .into_iter()
        .filter_map(|hwnd| describe(hwnd, own_pid))
        .collect()
}

fn describe(hwnd: HWND, own_pid: u32) -> Option<AppWindow> {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool()
            || GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid())
        {
            return None;
        }
        if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
            return None;
        }
        let mut cloaked = 0u32;
        let cloaked_ok = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            size_of::<u32>() as u32,
        );
        if cloaked_ok.is_ok() && cloaked != 0 {
            return None;
        }

        let length = GetWindowTextLengthW(hwnd);
        if length == 0 {
            return None;
        }
        let mut title = vec![0u16; length as usize + 1];
        let copied = GetWindowTextW(hwnd, &mut title);
        let title = String::from_utf16_lossy(&title[..copied as usize]);
        if title == "Program Manager" {
            return None;
        }

        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == own_pid {
            return None;
        }
        let path = process_executable(pid)?;
        let executable = path.file_name()?.to_string_lossy().into_owned();

        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).ok()?;
        let area = (rect.right - rect.left) as i64 * (rect.bottom - rect.top) as i64;
        Some(AppWindow {
            hwnd,
            path,
            executable,
            title,
            area,
        })
    }
}

fn process_executable(pid: u32) -> Option<PathBuf> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(process);
        result.ok()?;
        let path = String::from_utf16_lossy(&buffer[..length as usize]);
        Some(path.into())
    }
}

pub fn running_games(catalog: &games::Catalog) -> anyhow::Result<Vec<protocol::GameInfo>> {
    Ok(app_windows()
        .into_iter()
        .filter_map(|w| catalog.identify(&w.path, &w.title))
        .collect())
}

/// The window, if it still is an app window.
pub fn window(hwnd: HWND) -> Option<AppWindow> {
    describe(hwnd, unsafe { GetCurrentProcessId() })
}

/// The app window the user is currently using.
pub fn foreground() -> Option<AppWindow> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return None;
    }
    window(hwnd)
}

/// One entry per executable, for the target picker; Chroma's own clip manager is left out.
pub fn list() -> Vec<OpenWindow> {
    let mut windows = app_windows();
    windows.retain(|w| {
        !["chroma.exe", "chroma-overlay.exe", "chroma-service.exe"]
            .iter()
            .any(|name| w.executable.eq_ignore_ascii_case(name))
    });
    windows.sort_by_key(|w| std::cmp::Reverse(w.area));
    let mut targets: Vec<OpenWindow> = Vec::new();
    for window in windows {
        if !targets
            .iter()
            .any(|t| games::manual_match(&t.target, &window.executable, &window.title))
        {
            targets.push(OpenWindow {
                binary: Some(window.path),
                target: WindowTarget {
                    executable: window.executable,
                    title: window.title,
                    quality: None,
                },
            });
        }
    }
    targets.sort_by_key(|t| t.target.title.to_lowercase());
    targets
}
