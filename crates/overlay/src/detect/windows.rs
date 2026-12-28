use super::{Frame, Point, Rect, Target};
use ::windows::{
    Win32::{
        Foundation::HWND,
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        UI::Accessibility::*,
    },
    core::Result,
};
use std::{
    sync::{Weak, mpsc},
    thread,
};
use windows_sys::Win32::{
    Foundation::{HWND as RawWindow, POINT, RECT},
    Graphics::{Dwm::*, Gdi::ClientToScreen},
    UI::WindowsAndMessaging::*,
};
use winit::window::Window;

fn enumerate(parent: Option<RawWindow>) -> Vec<RawWindow> {
    unsafe extern "system" fn collect(hwnd: RawWindow, data: isize) -> i32 {
        // Both enumeration APIs invoke this callback synchronously.
        let handles = unsafe { &mut *(data as *mut Vec<RawWindow>) };
        handles.push(hwnd);
        i32::from(handles.len() < 4096)
    }
    let mut handles = Vec::new();
    let data = &raw mut handles as isize;
    unsafe {
        match parent {
            Some(hwnd) => EnumChildWindows(hwnd, Some(collect), data),
            None => EnumWindows(Some(collect), data),
        };
    }
    handles
}

fn class_is(hwnd: RawWindow, name: &[u8]) -> bool {
    let mut class = [0; 80];
    let len = unsafe { GetClassNameA(hwnd, class.as_mut_ptr(), class.len() as i32) };
    &class[..len as usize] == name
}

fn bounds(hwnd: RawWindow, origin: (i32, i32), clip: Rect, top: bool) -> Option<Rect> {
    let mut r = RECT::default();
    unsafe {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return None;
        }
        if top {
            let mut cloaked = 0u32;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as _,
                (&raw mut cloaked).cast(),
                size_of::<u32>() as _,
            ) >= 0
                && cloaked != 0
            {
                return None;
            }
        }
        // GetWindowRect includes invisible resize borders on modern Windows.
        let visible = top
            && DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS as _,
                (&raw mut r).cast(),
                size_of::<RECT>() as _,
            ) >= 0;
        if !visible && GetWindowRect(hwnd, &mut r) == 0 {
            return None;
        }
    }
    Rect::from_screen(origin, [r.left, r.top, r.right, r.bottom], clip)
}

fn client(hwnd: RawWindow, origin: (i32, i32), clip: Rect) -> Option<Rect> {
    let mut r = RECT::default();
    let mut p = POINT::default();
    unsafe {
        if GetClientRect(hwnd, &mut r) == 0 || ClientToScreen(hwnd, &mut p) == 0 {
            return None;
        }
    }
    Rect::from_screen(
        origin,
        [
            p.x,
            p.y,
            p.x.saturating_add(r.right),
            p.y.saturating_add(r.bottom),
        ],
        clip,
    )
}

pub(super) fn snapshot(frame: &Frame, advanced: bool) -> Vec<Target> {
    let desktop = Rect::at(0, 0, frame.width, frame.height);
    let foreground = unsafe { GetForegroundWindow() };
    let shell = unsafe { GetShellWindow() };
    let mut windows = Vec::new();
    for hwnd in enumerate(None) {
        let Some(outer) = bounds(hwnd, frame.origin, desktop, true) else {
            continue;
        };
        if hwnd == shell
            || class_is(hwnd, b"WorkerW")
            || class_is(hwnd, b"Progman")
            || unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 } & WS_EX_TRANSPARENT != 0
        {
            continue;
        }
        let mut target = Target {
            bounds: outer,
            active: hwnd == foreground,
            handle: hwnd as isize,
            children: Vec::new(),
            document: None,
        };
        let area = client(hwnd, frame.origin, outer).unwrap_or(outer);
        if area != outer {
            target.children.push(area);
        }
        if advanced {
            for child in enumerate(Some(hwnd)) {
                let parent = unsafe { GetAncestor(child, GA_PARENT) };
                let clip = if parent == hwnd {
                    area
                } else if let Some(parent_area) = client(parent, frame.origin, area) {
                    parent_area
                } else {
                    continue;
                };
                if let Some(rect) = bounds(child, frame.origin, clip, false) {
                    if class_is(child, b"Chrome_RenderWidgetHostHWND") {
                        target.document = Some(rect);
                    } else {
                        target.children.push(rect);
                    }
                }
            }
        }
        windows.push(target);
    }
    windows
}

#[derive(Clone, Copy)]
struct Query {
    handle: isize,
    bounds: Rect,
    point: Point,
}

struct Hit {
    query: Query,
    controls: Vec<Rect>,
    document: Option<Rect>,
}

pub(super) struct Automation {
    requests: mpsc::Sender<Query>,
    replies: mpsc::Receiver<Hit>,
    last: Option<Hit>,
}

impl Automation {
    pub(super) fn start(window: Weak<Window>, origin: (i32, i32)) -> Option<Self> {
        let (requests, queue) = mpsc::channel::<Query>();
        let (results, replies) = mpsc::channel();
        let start = thread::Builder::new()
            .name("control-bounds".into())
            .spawn(move || {
                let run = || -> Result<()> {
                    let ui: IUIAutomation2 =
                        unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)? };
                    let (condition, cache) = unsafe {
                        ui.SetConnectionTimeout(300)?;
                        ui.SetTransactionTimeout(300)?;
                        let cache = ui.CreateCacheRequest()?;
                        cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
                        cache.AddProperty(UIA_ControlTypePropertyId)?;
                        cache.AddProperty(UIA_IsOffscreenPropertyId)?;
                        (ui.CreateTrueCondition()?, cache)
                    };
                    while let Ok(mut query) = queue.recv() {
                        // Coalesce motion while an out-of-process provider was answering.
                        for newer in queue.try_iter() {
                            query = newer;
                        }
                        if window.strong_count() == 0 {
                            break;
                        }
                        let mut hit = Hit {
                            query,
                            controls: Vec::new(),
                            document: None,
                        };
                        // Controls can disappear or deny access. Keep all known native bounds.
                        if let Err(error) = probe(&ui, &condition, &cache, origin, &mut hit) {
                            eprintln!("Control bounds unavailable. {}", error.code());
                        }
                        if results.send(hit).is_err() {
                            break;
                        }
                        if let Some(window) = window.upgrade() {
                            window.request_redraw();
                        }
                    }
                    Ok(())
                };
                // COM objects are created, used and released entirely on this worker.
                unsafe {
                    match CoInitializeEx(None, COINIT_MULTITHREADED).ok() {
                        Ok(()) => {
                            if let Err(error) = run() {
                                eprintln!("Control detection unavailable. {error}");
                            }
                            CoUninitialize();
                        }
                        Err(error) => eprintln!("Could not initialize UI Automation. {error}"),
                    }
                }
            });
        if let Err(error) = start {
            eprintln!("Could not start control detection. {error}");
            return None;
        }
        Some(Self {
            requests,
            replies,
            last: None,
        })
    }

    pub(super) fn request(&self, target: &Target, point: Point) {
        if self.last.as_ref().is_some_and(|hit| {
            hit.query.handle == target.handle && hit.document.is_some_and(|r| r.contains(point))
        }) {
            return;
        }
        let _ = self.requests.send(Query {
            handle: target.handle,
            bounds: target.bounds,
            point,
        });
    }

    pub(super) fn result(&mut self, target: &Target, point: Point) -> (&[Rect], Option<Rect>) {
        for hit in self.replies.try_iter() {
            if hit.query.handle == target.handle
                && (hit.query.point == point || hit.document.is_some_and(|r| r.contains(point)))
            {
                self.last = Some(hit);
            }
        }
        if let Some(hit) = &self.last
            && hit.query.handle == target.handle
        {
            return (&hit.controls, hit.document);
        }
        (&[], None)
    }
}

fn probe(
    ui: &IUIAutomation,
    condition: &IUIAutomationCondition,
    cache: &IUIAutomationCacheRequest,
    origin: (i32, i32),
    hit: &mut Hit,
) -> Result<()> {
    // Point-based desktop hit testing would return our own overlay. Walk the
    // original window's control tree and stop at the visible document surface.
    unsafe {
        let mut node = ui.ElementFromHandle(HWND(hit.query.handle as _))?;
        let mut clip = hit.query.bounds;
        for _ in 0..24 {
            let children = node.FindAllBuildCache(TreeScope_Children, condition, cache)?;
            let mut next = None;
            for i in 0..children.Length()?.min(256) {
                let child = children.GetElement(i)?;
                if child.CachedIsOffscreen()?.as_bool() {
                    continue;
                }
                let r = child.CachedBoundingRectangle()?;
                let Some(rect) =
                    Rect::from_screen(origin, [r.left, r.top, r.right, r.bottom], clip)
                        .filter(|r| r.contains(hit.query.point))
                else {
                    continue;
                };
                hit.controls.push(rect);
                if child.CachedControlType()? == UIA_DocumentControlTypeId {
                    hit.document = Some(rect);
                    return Ok(());
                }
                next = Some((child, rect));
            }
            let Some((child, rect)) = next else { break };
            node = child;
            clip = rect;
        }
        Ok(())
    }
}
