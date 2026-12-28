//! windows-reactor can't keep a window from closing, so this handles the request before it does.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, GWLP_WNDPROC, SetWindowLongPtrW, WM_CLOSE, WNDPROC,
};

struct Hook {
    previous: WNDPROC,
    ask: Rc<Cell<bool>>,
    asked: Rc<dyn Fn()>,
}

thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

/// Calls `asked` instead of closing the window, while `ask` is set. For the app's only window.
pub fn intercept(window: *mut c_void, ask: Rc<Cell<bool>>, asked: impl Fn() + 'static) {
    HOOK.with_borrow_mut(|hook| {
        let new = procedure as *const () as isize;
        let previous = unsafe { SetWindowLongPtrW(HWND(window), GWLP_WNDPROC, new) };
        *hook = Some(Hook {
            // The value replaced is the window's procedure, or 0 if this failed.
            previous: unsafe { std::mem::transmute::<isize, WNDPROC>(previous) },
            ask,
            asked: Rc::new(asked),
        });
    });
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Not borrowed during the calls below, which can come back here.
    let (previous, asked) = HOOK.with_borrow(|hook| {
        let hook = hook.as_ref();
        let asked = hook.filter(|hook| message == WM_CLOSE && hook.ask.get());
        (
            hook.and_then(|hook| hook.previous),
            asked.map(|hook| Rc::clone(&hook.asked)),
        )
    });
    if let Some(asked) = asked {
        asked();
        return LRESULT(0);
    }
    unsafe { CallWindowProcW(previous, window, message, wparam, lparam) }
}
