pub mod pill;
pub mod popup;
pub mod settings;

use gpui::{
    App, Bounds, Div, Hsla, Pixels, Rgba, SharedString, Size, Window, WindowAppearance,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, div, point, prelude::*, px,
    rgb,
};
#[cfg(windows)]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
#[cfg(windows)]
use windows::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint},
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        Input::KeyboardAndMouse::{INPUT, INPUT_MOUSE, SendInput},
        WindowsAndMessaging::{GetCursorPos, SetForegroundWindow},
    },
};

#[derive(Clone, Copy)]
pub struct Theme {
    pub bg: Rgba,
    pub card: Rgba,
    pub hover: Rgba,
    pub line: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    pub accent: Rgba,
    pub on_accent: Rgba,
    pub danger: Rgba,
}

pub fn theme(window: &Window) -> Theme {
    match window.appearance() {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => Theme {
            bg: rgb(0x1b1d1f),
            card: rgb(0x25282b),
            hover: rgb(0x303438),
            line: rgb(0x3a3f44),
            text: rgb(0xf0f1f2),
            muted: rgb(0xa3a9af),
            accent: rgb(0x5cc8b5),
            on_accent: rgb(0x0c211d),
            danger: rgb(0xff7b72),
        },
        _ => Theme {
            bg: rgb(0xf6f7f7),
            card: rgb(0xffffff),
            hover: rgb(0xeaedee),
            line: rgb(0xd9dddf),
            text: rgb(0x1a1d1f),
            muted: rgb(0x5b6369),
            accent: rgb(0x0b7a69),
            on_accent: rgb(0xffffff),
            danger: rgb(0xc0322b),
        },
    }
}

/// A glyph from the icon font that ships with Windows 11. On macOS, a plain symbol
/// from the system fonts.
pub fn icon(code: char, size: f32, color: impl Into<Hsla>) -> Div {
    div()
        .flex_none()
        .when(cfg!(windows), |d| d.font_family("Segoe Fluent Icons"))
        .text_size(px(size))
        .line_height(px(size))
        .text_color(color)
        .child(SharedString::from(code.to_string()))
}

#[cfg(windows)]
mod glyphs {
    pub const CLOSE: char = '\u{E8BB}';
    pub const CHECK: char = '\u{E73E}';
    pub const COPY: char = '\u{E8C8}';
    pub const WARN: char = '\u{E7BA}';
    pub const MIC: char = '\u{E720}';
}
#[cfg(not(windows))]
mod glyphs {
    pub const CLOSE: char = '✕';
    pub const CHECK: char = '✓';
    pub const COPY: char = '⧉';
    pub const WARN: char = '⚠';
    pub const MIC: char = '●';
}
pub use glyphs::*;

pub enum Place {
    /// Just below the pointer, where the selection is.
    Pointer,
    /// Bottom centre of the screen the pointer is on.
    Bottom,
}

/// Options for a small borderless window that floats above everything else.
/// `reserve` is how tall it may grow, so growing never runs off the screen.
#[cfg(windows)]
pub fn floating(size: Size<Pixels>, reserve: f32, place: Place, focus: bool, cx: &App) -> WindowOptions {
    let (mut cursor, mut info) = (POINT::default(), MONITORINFO::default());
    let (mut dpi, mut dpi_y) = (96, 96);
    info.cbSize = size_of::<MONITORINFO>() as u32;
    unsafe {
        let _ = GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY);
        let _ = GetMonitorInfoW(monitor, &mut info);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
    }
    let scale = dpi as f32 / 96.0;
    let at = |v: i32| v as f32 / scale;
    let work = info.rcWork;
    let (w, h) = (f32::from(size.width), f32::from(size.height));
    let (x, y) = match place {
        Place::Pointer => (at(cursor.x) - 40.0, at(cursor.y) + 18.0),
        Place::Bottom => ((at(work.left) + at(work.right) - w) / 2.0, at(work.bottom) - h - 24.0),
    };
    let x = x.min(at(work.right) - w - 12.0).max(at(work.left) + 12.0);
    let y = y.min(at(work.bottom) - reserve - 12.0).max(at(work.top) + 12.0);
    let monitor = point(px(at(info.rcMonitor.left)), px(at(info.rcMonitor.top)));
    let display = cx.displays().into_iter().find(|d| {
        let o = d.bounds().origin;
        (o.x - monitor.x).abs() < px(2.0) && (o.y - monitor.y).abs() < px(2.0)
    });
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(x), px(y)), size))),
        display_id: display.map(|d| d.id()),
        titlebar: None,
        focus,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    }
}

#[cfg(windows)]
pub fn hwnd(window: &Window) -> Option<HWND> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as _)),
        _ => None,
    }
}

/// Windows only lets the app that got the last input take focus. The Ctrl+C+C keys
/// went to another app, so send an empty input event of our own first.
#[cfg(windows)]
pub fn take_focus(window: &Window) {
    if let Some(h) = hwnd(window) {
        unsafe {
            let nothing = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
            SendInput(&[nothing], size_of::<INPUT>() as i32);
            let _ = SetForegroundWindow(h);
        }
    }
}

/// Same as on Windows. gpui places a window relative to the top left of its display,
/// and AppKit counts from the bottom left of the main screen, so convert.
#[cfg(target_os = "macos")]
pub fn floating(size: Size<Pixels>, reserve: f32, place: Place, focus: bool, cx: &App) -> WindowOptions {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSEvent, NSScreen};
    let mtm = MainThreadMarker::new().expect("windows open on the main thread");
    // Closing the popup hides Parlo to hand focus back; a hidden app's windows don't show.
    objc2_app_kit::NSApplication::sharedApplication(mtm).unhideWithoutActivation();
    let cursor = NSEvent::mouseLocation();
    let screens = NSScreen::screens(mtm);
    let inside = |s: &objc2::rc::Retained<NSScreen>| {
        let f = s.frame();
        cursor.x >= f.origin.x
            && cursor.x <= f.origin.x + f.size.width
            && cursor.y >= f.origin.y
            && cursor.y <= f.origin.y + f.size.height
    };
    let screen = screens.iter().find(inside).or_else(|| NSScreen::mainScreen(mtm));
    let (frame, work, number) = match &screen {
        Some(s) => {
            let number = s
                .deviceDescription()
                .objectForKey(&objc2_foundation::NSString::from_str("NSScreenNumber"))
                .and_then(|n| n.downcast::<objc2_foundation::NSNumber>().ok())
                .map(|n| n.unsignedIntValue());
            (s.frame(), s.visibleFrame(), number)
        }
        None => return WindowOptions::default(),
    };
    // To the screen's own top-left based coordinates.
    let top = frame.origin.y + frame.size.height;
    let (cx_, cy) = ((cursor.x - frame.origin.x) as f32, (top - cursor.y) as f32);
    let left = (work.origin.x - frame.origin.x) as f32;
    let right = left + work.size.width as f32;
    let work_top = (top - (work.origin.y + work.size.height)) as f32;
    let bottom = work_top + work.size.height as f32;
    let (w, h) = (f32::from(size.width), f32::from(size.height));
    let (x, y) = match place {
        Place::Pointer => (cx_ - 40.0, cy + 18.0),
        Place::Bottom => ((left + right - w) / 2.0, bottom - h - 24.0),
    };
    let x = x.min(right - w - 12.0).max(left + 12.0);
    let y = y.min(bottom - reserve - 12.0).max(work_top + 12.0);
    let display = number.and_then(|n| cx.displays().into_iter().find(|d| u64::from(d.id()) == n as u64));
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(x), px(y)), size))),
        display_id: display.map(|d| d.id()),
        titlebar: None,
        focus,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    }
}

/// Parlo runs in the background, so bring it forward for the window to get the keys.
#[cfg(target_os = "macos")]
#[allow(deprecated)]
pub fn take_focus(window: &Window) {
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        objc2_app_kit::NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    }
    window.activate_window();
}
