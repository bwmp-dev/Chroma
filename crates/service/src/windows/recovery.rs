use std::ptr::null_mut;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

use crate::engine::Engine;

const DISPLAY: u8 = 1;
const RESUME: u8 = 2;
static PENDING: AtomicU8 = AtomicU8::new(0);

// Broadcasts can arrive synchronously inside a driver call. Never take the engine
// lock or tear down capture here. Handle a burst of changes on the next timer tick.
unsafe extern "system" fn events(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_CLOSE => {
            unsafe { PostQuitMessage(0) };
            0
        }
        WM_POWERBROADCAST if w == PBT_APMRESUMEAUTOMATIC as usize => {
            PENDING.fetch_or(RESUME, Ordering::Relaxed);
            1
        }
        WM_DISPLAYCHANGE => {
            PENDING.fetch_or(DISPLAY, Ordering::Relaxed);
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

pub(super) struct Recovery {
    window: HWND,
    retry: Retry,
}

impl Recovery {
    pub(super) fn new() -> Result<Self> {
        unsafe {
            // A hidden top-level window receives broadcasts even in builds without the tray.
            let class = WNDCLASSW {
                lpfnWndProc: Some(events),
                hInstance: GetModuleHandleW(null_mut()),
                lpszClassName: w!("ChromaRecorderEvents"),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(std::io::Error::last_os_error()).context("registering recorder events");
            }
            let window = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.lpszClassName,
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                class.hInstance,
                null_mut(),
            );
            if window.is_null() {
                return Err(std::io::Error::last_os_error())
                    .context("creating recorder event window");
            }
            let watcher = Self {
                window,
                retry: Retry::default(),
            };
            if SetTimer(window, 1, 1000, None) == 0 {
                return Err(std::io::Error::last_os_error())
                    .context("starting recorder recovery timer");
            }
            Ok(watcher)
        }
    }

    pub(super) fn tick(&mut self, hwnd: HWND, engine: &Engine) -> bool {
        if hwnd != self.window {
            return false;
        }
        let changes = PENDING.swap(0, Ordering::Relaxed);
        let now = Instant::now();
        if changes != 0 || self.retry.due(now) {
            let restarted = engine.recover(changes & RESUME != 0, changes & DISPLAY != 0);
            self.retry.observe(now, restarted);
        }
        true
    }
}

impl Drop for Recovery {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.window);
        }
    }
}

#[derive(Default)]
struct Retry {
    next: Option<Instant>,
    delay: Duration,
}

impl Retry {
    fn due(&self, now: Instant) -> bool {
        self.next.is_none_or(|next| now >= next)
    }

    fn observe(&mut self, now: Instant, restarted: bool) {
        if restarted {
            self.delay = (self.delay * 2).clamp(Duration::from_secs(1), Duration::from_secs(30));
            self.next = Some(now + self.delay);
        } else if self
            .next
            .is_some_and(|next| now.duration_since(next) >= Duration::from_secs(10))
        {
            *self = Self::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persistent_failures_back_off_and_healthy_recording_resets_the_delay() {
        let mut schedule = Retry::default();
        let mut now = Instant::now();
        for wait in [1, 2, 4, 8, 16, 30, 30] {
            assert!(schedule.due(now));
            schedule.observe(now, true);
            now += Duration::from_secs(wait);
            assert!(!schedule.due(now - Duration::from_millis(1)));
        }
        now += Duration::from_secs(10);
        schedule.observe(now, false);
        schedule.observe(now, true);
        assert!(schedule.due(now + Duration::from_secs(1)));
    }
}
