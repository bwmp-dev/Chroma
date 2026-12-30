pub(crate) mod paint;
use chroma_overlay::raster;
mod toolbar;

use raster::Canvas;
use toolbar::{Button, Toolbar};

use crate::{
    app::{Destination, Mode},
    capture,
    detect::Detector,
    last_region,
    selection::{COLORS, Frame, Point, Rect, Selection, Tool},
};
use anyhow::{Context as _, Result, anyhow, ensure};
use softbuffer::{Context, Surface};
use std::sync::Arc;
use winit::{
    dpi::{PhysicalPosition, PhysicalSize},
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::ActiveEventLoop,
    keyboard::{Key, ModifiersState, NamedKey},
    platform::modifier_supplement::KeyEventExtModifierSupplement,
    window::{CursorIcon, Window, WindowLevel},
};

pub enum Action {
    Continue,
    Cancel,
    Finish(Destination),
    #[cfg(windows)]
    CopyText,
}

pub struct Overlay {
    pub window: Arc<Window>,
    surface: Surface<Arc<Window>, Arc<Window>>,
    frame: Frame,
    detector: Detector,
    scroll: f64,
    #[cfg(target_os = "linux")]
    pub wheel_release: bool,
    #[cfg(target_os = "linux")]
    pressed_keys: std::collections::HashSet<winit::keyboard::PhysicalKey>,
    selection: Selection,
    destination: Destination,
    modifiers: ModifiersState,
    pressed_button: Option<Button>,
    flip_toolbar: bool,
    icons: image::GrayImage,
    font: ab_glyph::FontRef<'static>,
    monitors: Vec<(Rect, f32)>,
    active_monitor: usize,
    last_region: Option<Rect>,
    #[cfg(target_os = "linux")]
    previous_focus: Option<u32>,
}

impl Overlay {
    pub fn open(
        event_loop: &ActiveEventLoop,
        destination: Destination,
        mode: Mode,
    ) -> Result<Self> {
        #[cfg(target_os = "linux")]
        let frame = capture::desktop()?;
        #[cfg(target_os = "linux")]
        let (origin, width, height) = (frame.origin, frame.width, frame.height);
        #[cfg(windows)]
        let (origin, width, height) = capture::bounds()?;
        let size = PhysicalSize::new(width, height);
        let pos = PhysicalPosition::new(origin.0, origin.1);
        let attrs = Window::default_attributes()
            .with_title("Chroma")
            .with_visible(false)
            .with_decorations(false)
            .with_resizable(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_position(pos)
            .with_inner_size(size);
        #[cfg(windows)]
        let attrs = {
            use winit::platform::windows::WindowAttributesExtWindows;
            attrs.with_skip_taskbar(true).with_undecorated_shadow(false)
        };
        #[cfg(target_os = "linux")]
        let attrs = {
            use winit::platform::x11::WindowAttributesExtX11;
            attrs.with_override_redirect(true)
        };
        let window = Arc::new(event_loop.create_window(attrs)?);
        window.set_outer_position(pos);
        let _ = window.request_inner_size(size);
        window.set_cursor(CursorIcon::Crosshair);
        let context = Context::new(window.clone()).map_err(|e| anyhow!("{e}"))?;
        let mut surface = Surface::new(&context, window.clone()).map_err(|e| anyhow!("{e}"))?;
        surface
            .resize(width.try_into()?, height.try_into()?)
            .map_err(|e| anyhow!("{e}"))?;
        let mut monitors: Vec<_> = event_loop
            .available_monitors()
            .filter_map(|monitor| {
                let left = (monitor.position().x - origin.0).max(0) as u32;
                let top = (monitor.position().y - origin.1).max(0) as u32;
                let right = (left + monitor.size().width).min(width);
                let bottom = (top + monitor.size().height).min(height);
                (left < right && top < bottom).then_some((
                    Rect {
                        left,
                        top,
                        right,
                        bottom,
                    },
                    monitor.scale_factor() as f32,
                ))
            })
            .collect();
        if monitors.is_empty() {
            monitors.push((
                Rect {
                    left: 0,
                    top: 0,
                    right: width,
                    bottom: height,
                },
                1.0,
            ));
        }
        let font = ab_glyph::FontRef::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT)?;
        let icons = image::load_from_memory(include_bytes!("../assets/tools.png"))?.into_rgba8();
        let icons = image::GrayImage::from_fn(icons.width(), icons.height(), |x, y| {
            image::Luma([icons.get_pixel(x, y)[3]])
        });
        #[cfg(windows)]
        let frame = {
            use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAK, DWMWA_TRANSITIONS_FORCEDISABLED};
            // Keep the window off the compositor until the first visible GDI paint is complete.
            set_dwm_flag(&window, DWMWA_TRANSITIONS_FORCEDISABLED, true)?;
            set_dwm_flag(&window, DWMWA_CLOAK, true)?;
            let frame = capture::desktop()?;
            ensure!(
                (frame.origin, frame.width, frame.height) == (origin, width, height),
                "Display configuration changed during capture"
            );
            frame
        };
        let detector = Detector::new(&frame, mode, &window);
        let mut selection = Selection::default();
        selection.cursor = frame.pointer;
        let last_region = last_region::load(&frame);
        selection.region = match mode {
            Mode::Region | Mode::Controls => None,
            Mode::Active => detector.active(),
            Mode::LastRegion => last_region,
            Mode::FullScreen => Some(monitors[monitor_at(&monitors, frame.pointer)].0),
        };
        let anchor = selection.region.map_or(frame.pointer, center);
        let active_monitor = monitor_at(&monitors, anchor);
        let mut overlay = Self {
            window,
            surface,
            frame,
            detector,
            scroll: 0.,
            #[cfg(target_os = "linux")]
            wheel_release: false,
            #[cfg(target_os = "linux")]
            pressed_keys: Default::default(),
            destination,
            monitors,
            active_monitor,
            last_region,
            font,
            selection,
            icons,
            modifiers: ModifiersState::empty(),
            pressed_button: None,
            flip_toolbar: false,
            #[cfg(target_os = "linux")]
            previous_focus: None,
        };
        #[cfg(windows)]
        {
            overlay.window.set_visible(true);
            overlay.draw()?;
            set_dwm_flag(
                &overlay.window,
                windows_sys::Win32::Graphics::Dwm::DWMWA_CLOAK,
                false,
            )?;
            overlay.window.focus_window();
        }
        #[cfg(target_os = "linux")]
        {
            overlay.draw()?;
            overlay.window.set_visible(true);
        }
        #[cfg(target_os = "linux")]
        {
            use x11rb::protocol::xproto::{ConnectionExt, InputFocus};
            // Override-redirect windows bypass the window manager's focus handling.
            let (conn, _) = x11rb::connect(None)?;
            let focus = conn.get_input_focus()?.reply()?;
            let id = u32::try_from(u64::from(overlay.window.id()))?;
            conn.set_input_focus(InputFocus::POINTER_ROOT, id, x11rb::CURRENT_TIME)?
                .check()?;
            overlay.previous_focus = Some(focus.focus);
        }
        overlay.window.request_redraw();
        Ok(overlay)
    }

    pub fn hide(&self) {
        #[cfg(target_os = "linux")]
        if let Some(previous) = self.previous_focus
            && let Err(error) = self.restore_focus(previous)
        {
            eprintln!("Could not restore X11 focus. {error}");
        }
        self.window.set_visible(false);
    }

    #[cfg(target_os = "linux")]
    fn restore_focus(&self, previous: u32) -> Result<()> {
        use x11rb::protocol::xproto::{ConnectionExt, InputFocus};
        let (conn, _) = x11rb::connect(None)?;
        let focus = conn.get_input_focus()?.reply()?;
        if u64::from(focus.focus) == u64::from(self.window.id()) {
            conn.set_input_focus(InputFocus::POINTER_ROOT, previous, x11rb::CURRENT_TIME)?
                .check()?;
        }
        Ok(())
    }

    pub fn output(&self) -> Result<image::RgbaImage> {
        let region = self.selection.region.context("Select an area first")?;
        // A full screen has its own shortcut, so it doesn't replace the area picked before it.
        if !self.monitors.iter().any(|(bounds, _)| *bounds == region)
            && let Err(error) = last_region::save(&self.frame, region)
        {
            eprintln!("Could not remember the selected area. {error:#}");
        }
        Ok(paint::output(
            &self.frame,
            &self.selection,
            region,
            &self.font,
        ))
    }

    fn toolbar(&self) -> Option<Toolbar> {
        if self.selection.dragging() {
            return None;
        }
        let (monitor, scale) = self.monitors[self.active_monitor];
        Some(Toolbar::new(
            self.selection.region?,
            monitor,
            scale,
            self.destination,
            self.flip_toolbar,
        ))
    }

    fn draw(&mut self) -> Result<()> {
        let bar = self.toolbar();
        let mut visible = self.selection.region;
        if visible.is_none() && !self.selection.dragging() {
            self.detector.refresh(self.selection.cursor);
            visible = self.detector.preview();
        }
        let mut pixels = self.surface.buffer_mut().map_err(|e| anyhow!("{e}"))?;
        ensure!(
            pixels.len() == self.frame.pixels.len(),
            "The desktop size changed during capture"
        );
        paint::background(&mut pixels, &self.frame, visible);
        let (monitor, scale) = self.monitors[self.active_monitor];
        let bounds = Rect::at(0, 0, self.frame.width, self.frame.height);
        let mut canvas = Canvas {
            pixels: &mut pixels,
            bounds,
            clip: bounds,
            font: &self.font,
        };
        if let Some(region) = visible {
            paint::paint(
                &mut canvas,
                &self.selection,
                region,
                monitor,
                scale,
                bar.as_ref(),
                (&self.icons, self.destination),
            );
        } else if !self.selection.dragging() {
            paint::hint(&mut canvas, monitor, scale, self.last_region.is_some());
        }
        if self.selection.aiming() {
            paint::magnifier(
                &mut canvas,
                &self.frame,
                self.selection.cursor,
                monitor,
                scale,
            );
        }
        self.window.pre_present_notify();
        pixels.present().map_err(|e| anyhow!("{e}"))
    }

    fn update_cursor(&self) {
        let s = &self.selection;
        let cursor = if let Some(bar) = self.toolbar() {
            if bar.bounds.contains(s.cursor) {
                CursorIcon::Pointer
            } else if s.tool == Tool::Move {
                let radius = (self.monitors[self.active_monitor].1 * 6.) as u32;
                match s
                    .region
                    .and_then(|r| r.edges(s.cursor, radius))
                    .map(|e| (e.x, e.y))
                {
                    Some((0, 0)) => CursorIcon::Move,
                    Some((_, 0)) => CursorIcon::EwResize,
                    Some((0, _)) => CursorIcon::NsResize,
                    Some((x, y)) if x == y => CursorIcon::NwseResize,
                    Some(_) => CursorIcon::NeswResize,
                    None => CursorIcon::Crosshair,
                }
            } else if s.tool == Tool::Text {
                CursorIcon::Text
            } else {
                CursorIcon::Crosshair
            }
        } else {
            CursorIcon::Crosshair
        };
        self.window.set_cursor(cursor);
    }

    fn activate(&mut self, button: Button) -> Action {
        let s = &mut self.selection;
        if button != Button::Undo {
            s.commit_text();
        }
        match button {
            Button::Cancel => return Action::Cancel,
            Button::Undo => s.undo(),
            Button::Tool(tool) => s.tool = tool,
            Button::Color => s.color = (s.color + 1) % COLORS.len(),
            Button::Export(destination) => {
                if s.region.is_some() {
                    return Action::Finish(destination);
                }
                self.destination = destination;
            }
            #[cfg(windows)]
            Button::CopyText => return Action::CopyText,
        }
        Action::Continue
    }

    fn keyboard(&mut self, event: winit::event::KeyEvent) -> Action {
        let shortcut = event.key_without_modifiers();
        let key = shortcut.as_ref();
        let s = &mut self.selection;
        if key == Key::Named(NamedKey::Escape) {
            if s.typing.take().is_some() {
                return Action::Continue;
            }
            return Action::Cancel;
        }
        if s.dragging() || self.pressed_button.is_some() {
            return Action::Continue;
        }
        if !self.modifiers.control_key()
            && let Some(mark) = &mut s.typing
        {
            match key {
                Key::Named(NamedKey::Enter) => s.commit_text(),
                Key::Named(NamedKey::Backspace) => {
                    mark.text.pop();
                }
                _ => {
                    if let Some(text) = event.text {
                        mark.text.extend(text.chars().filter(|c| !c.is_control()));
                    }
                }
            }
            return Action::Continue;
        }
        if event.repeat {
            return Action::Continue;
        }
        let button = match key {
            Key::Named(NamedKey::Enter) if s.region.is_some() => Button::Export(self.destination),
            Key::Character("c" | "C") => Button::Export(Destination::Copy),
            Key::Character("s" | "S") => Button::Export(Destination::Save),
            Key::Character("f" | "F") if s.region.is_none() => {
                s.region = Some(self.monitors[self.active_monitor].0);
                return Action::Continue;
            }
            Key::Character("l" | "L") if s.region.is_none() => {
                if let Some(region) = self.last_region {
                    s.region = Some(region);
                    self.active_monitor = monitor_at(&self.monitors, center(region));
                }
                return Action::Continue;
            }
            _ if s.region.is_none() => return Action::Continue,
            Key::Character("u" | "U") if self.modifiers.control_key() => {
                Button::Export(Destination::Upload)
            }
            #[cfg(windows)]
            Key::Character("t" | "T") if self.modifiers.control_key() => Button::CopyText,
            Key::Named(NamedKey::Backspace) | Key::Character("z" | "Z") => Button::Undo,
            Key::Character("v" | "V") => Button::Tool(Tool::Move),
            Key::Character("p" | "P") => Button::Tool(Tool::Pen),
            Key::Character("l" | "L") => Button::Tool(Tool::Line),
            Key::Character("a" | "A") => Button::Tool(Tool::Arrow),
            Key::Character("r" | "R") => Button::Tool(Tool::Box),
            Key::Character("e" | "E") => Button::Tool(Tool::Ellipse),
            Key::Character("h" | "H") => Button::Tool(Tool::Highlight),
            Key::Character("t" | "T") => Button::Tool(Tool::Text),
            Key::Character("n" | "N") => Button::Tool(Tool::Step),
            Key::Character("b" | "B") => Button::Tool(Tool::Redact),
            Key::Character("m" | "M") => Button::Tool(Tool::Pixelate),
            Key::Named(NamedKey::Tab) => {
                self.flip_toolbar = !self.flip_toolbar;
                return Action::Continue;
            }
            _ => return Action::Continue,
        };
        self.activate(button)
    }

    pub fn event(&mut self, event: WindowEvent) -> Result<Action> {
        let editing = self.selection.region.is_some() || self.selection.dragging();
        let action = match event {
            WindowEvent::CloseRequested => Action::Cancel,
            WindowEvent::RedrawRequested => {
                self.draw()?;
                return Ok(Action::Continue);
            }
            WindowEvent::ScaleFactorChanged {
                mut inner_size_writer,
                ..
            } => {
                inner_size_writer
                    .request_inner_size(PhysicalSize::new(self.frame.width, self.frame.height))?;
                Action::Continue
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
                return Ok(Action::Continue);
            }
            WindowEvent::CursorMoved { position, .. } => {
                let bar = self.toolbar();
                let s = &mut self.selection;
                let point = Point {
                    x: edge(position.x, self.frame.width),
                    y: edge(position.y, self.frame.height),
                };
                let old = s.cursor;
                if let Some(bar) = bar.as_ref()
                    && bar.hit(old) == bar.hit(point)
                {
                    s.cursor = point;
                    self.update_cursor();
                    return Ok(Action::Continue);
                }
                if (s.region.is_none() || (s.dragging() && s.tool == Tool::Move))
                    && let Some(index) = self
                        .monitors
                        .iter()
                        .position(|(bounds, _)| bounds.contains(point))
                {
                    self.active_monitor = index;
                }
                s.motion(point, self.frame.width, self.frame.height);
                if !s.dragging() && s.region.is_none() {
                    self.detector.hover(point);
                }
                Action::Continue
            }
            WindowEvent::MouseWheel { delta, .. }
                if self.selection.region.is_none() && !self.selection.dragging() =>
            {
                #[cfg(target_os = "linux")]
                if std::mem::take(&mut self.wheel_release) {
                    return Ok(Action::Continue);
                }
                self.scroll += match delta {
                    MouseScrollDelta::LineDelta(_, y) => f64::from(y),
                    MouseScrollDelta::PixelDelta(p) => {
                        p.y / (48. * f64::from(self.monitors[self.active_monitor].1))
                    }
                };
                if self.scroll.abs() < 1. {
                    return Ok(Action::Continue);
                }
                self.detector.cycle(self.scroll < 0.);
                self.scroll = self.scroll.fract();
                Action::Continue
            }
            WindowEvent::MouseInput {
                button: MouseButton::Right,
                state: ElementState::Pressed,
                ..
            } => Action::Cancel,
            WindowEvent::MouseInput {
                button: MouseButton::Left,
                state,
                ..
            } => {
                let mouse = self.selection.cursor;
                let bar = self.toolbar();
                if state.is_pressed() {
                    if let Some(bar) = bar
                        && bar.bounds.contains(mouse)
                    {
                        self.pressed_button = bar.hit(mouse);
                    } else {
                        self.selection.press(
                            self.monitors[self.active_monitor].1,
                            self.detector.preview(),
                        );
                    }
                    Action::Continue
                } else if let Some(button) = self.pressed_button.take() {
                    if bar.and_then(|b| b.hit(mouse)) == Some(button) {
                        self.activate(button)
                    } else {
                        Action::Continue
                    }
                } else {
                    self.selection.release(self.modifiers.shift_key());
                    Action::Continue
                }
            }
            #[cfg(target_os = "linux")]
            WindowEvent::KeyboardInput {
                mut event,
                is_synthetic,
                ..
            } => {
                // X11 can miss key-up after the last overlay closes and mark the
                // next capture's first Enter as a repeat. Track holds per overlay.
                if !event.state.is_pressed() {
                    self.pressed_keys.remove(&event.physical_key);
                    return Ok(Action::Continue);
                }
                event.repeat = !self.pressed_keys.insert(event.physical_key);
                if is_synthetic {
                    return Ok(Action::Continue);
                }
                self.keyboard(event)
            }
            #[cfg(windows)]
            WindowEvent::KeyboardInput { event, .. } if event.state.is_pressed() => {
                self.keyboard(event)
            }
            _ => return Ok(Action::Continue),
        };
        if editing && self.selection.region.is_none() && !self.selection.dragging() {
            self.detector.hover(self.selection.cursor);
        }
        self.update_cursor();
        self.window.request_redraw();
        Ok(action)
    }
}

#[cfg(windows)]
fn set_dwm_flag(window: &Window, flag: i32, enabled: bool) -> Result<()> {
    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(handle) = window.window_handle()?.as_raw() else {
        anyhow::bail!("Expected a Windows overlay");
    };
    let value = i32::from(enabled);
    // The window owns the HWND and both DWM settings take a 32-bit BOOL.
    let result = unsafe {
        DwmSetWindowAttribute(
            handle.hwnd.get() as _,
            flag as u32,
            (&raw const value).cast(),
            size_of::<i32>() as u32,
        )
    };
    ensure!(
        result >= 0,
        "Windows could not prepare the capture overlay ({result:#x})"
    );
    Ok(())
}

fn center(region: Rect) -> Point {
    Point {
        x: region.left + region.width() / 2,
        y: region.top + region.height() / 2,
    }
}

fn monitor_at(monitors: &[(Rect, f32)], point: Point) -> usize {
    monitors
        .iter()
        .position(|(bounds, _)| bounds.contains(point))
        .unwrap_or(0)
}

fn edge(value: f64, size: u32) -> u32 {
    let pixel = value.max(0.) as u32;
    if pixel >= size - 1 { size } else { pixel }
}
