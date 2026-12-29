//! The mic hotkey and the Cmd+C+C detector, from one keyboard event tap on its own
//! thread, plus the menu bar icon. The tap needs the Accessibility permission.
use crate::{Event, clip, config::Hotkey, permissions, send};
use objc2::{rc::Retained, runtime::AnyObject};
use objc2_app_kit::{NSEvent, NSEventMask};
use std::{
    cell::RefCell,
    ffi::c_void,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

/// How quickly the second C must follow the first.
const DOUBLE_MS: u64 = 500;

static HOTKEY: Mutex<Option<Hotkey>> = Mutex::new(None);
static BOUND: AtomicBool = AtomicBool::new(true);
static CAPTURING: AtomicBool = AtomicBool::new(false);
/// Esc cancels a dictation instead of reaching the app being typed in.
static ESC_CANCELS: AtomicBool = AtomicBool::new(false);
static ESC_HELD: AtomicBool = AtomicBool::new(false);
static LAST_C: AtomicU64 = AtomicU64::new(0);
static SEQ_BEFORE: AtomicU32 = AtomicU32::new(0);
static TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

type Ref = *const c_void;
type TapCallback = extern "C" fn(Ref, u32, Ref, *mut c_void) -> Ref;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn CGEventTapCreate(tap: u32, place: u32, options: u32, mask: u64, cb: TapCallback, info: *mut c_void) -> Ref;
    fn CGEventTapEnable(tap: Ref, enable: bool);
    fn CGEventGetIntegerValueField(event: Ref, field: u32) -> i64;
    fn CGEventGetFlags(event: Ref) -> u64;
    fn CGEventGetTimestamp(event: Ref) -> u64;
    fn CGEventSourceFlagsState(state: u32) -> u64;
    fn CGEventCreateKeyboardEvent(source: Ref, key: u16, down: bool) -> Ref;
    fn CGEventSetFlags(event: Ref, flags: u64);
    fn CGEventPost(tap: u32, event: Ref);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFMachPortCreateRunLoopSource(alloc: Ref, port: Ref, order: isize) -> Ref;
    fn CFRunLoopGetCurrent() -> Ref;
    fn CFRunLoopAddSource(rl: Ref, source: Ref, mode: Ref);
    fn CFRunLoopRunInMode(mode: Ref, seconds: f64, return_after_one: bool) -> i32;
    fn CFMachPortInvalidate(port: Ref);
    fn CFRelease(r: Ref);
    static kCFRunLoopCommonModes: Ref;
    static kCFRunLoopDefaultMode: Ref;
}

const KEY_DOWN: u32 = 10;
const KEY_UP: u32 = 11;
const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;
const FIELD_AUTOREPEAT: u32 = 8;
const FIELD_KEYCODE: u32 = 9;

const FLAG_SHIFT: u64 = 0x2_0000;
const FLAG_CONTROL: u64 = 0x4_0000;
const FLAG_OPTION: u64 = 0x8_0000;
const FLAG_COMMAND: u64 = 0x10_0000;

const KEY_C: i64 = 8;
const KEY_ESCAPE: i64 = 53;

/// Same bits as on Windows, with Option as Alt and Command as the Windows key.
fn mods(flags: u64) -> u32 {
    [(FLAG_OPTION, 1), (FLAG_CONTROL, 2), (FLAG_SHIFT, 4), (FLAG_COMMAND, 8)]
        .iter()
        .filter(|(f, _)| flags & f != 0)
        .map(|(_, b)| b)
        .sum()
}

pub fn start(hotkey: Hotkey) {
    *HOTKEY.lock().unwrap() = Some(hotkey);
    std::thread::spawn(|| {
        let mut asked = false;
        let mut started = false;
        loop {
            // Until the permission is granted the tap can't be made: ask once, then wait.
            let tap = loop {
                let tap = unsafe {
                    CGEventTapCreate(
                        0, // kCGHIDEventTap
                        0, // head insert
                        0, // active: may swallow the hotkey
                        1 << KEY_DOWN | 1 << KEY_UP,
                        callback,
                        std::ptr::null_mut(),
                    )
                };
                if !tap.is_null() {
                    break tap;
                }
                if !asked {
                    asked = true;
                    bound(false);
                    permissions::ask_accessibility();
                }
                std::thread::sleep(Duration::from_secs(2));
            };
            TAP.store(tap as *mut _, Relaxed);
            bound(true);
            if !started {
                started = true;
                send(Event::Ready(Instant::now()));
            }
            unsafe {
                let source = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
                CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopCommonModes);
                CGEventTapEnable(tap, true);
                // A tap made before the permission was taken away stays dead when it comes
                // back, so start over with a new one.
                while permissions::accessibility() {
                    CFRunLoopRunInMode(kCFRunLoopDefaultMode, 2.0, false);
                }
                TAP.store(std::ptr::null_mut(), Relaxed);
                CFMachPortInvalidate(tap); // also takes its source off the run loop
                CFRelease(source);
                CFRelease(tap);
            }
            asked = true; // the user just turned it off, so don't ask for it
            bound(false);
        }
    });
}

fn bound(ok: bool) {
    BOUND.store(ok, Relaxed);
    send(Event::HotkeyBound(ok));
}

pub fn rebind(hotkey: Hotkey) {
    *HOTKEY.lock().unwrap() = Some(hotkey);
    capture(false);
    send(Event::HotkeyBound(BOUND.load(Relaxed)));
}

thread_local! {
    static MONITOR: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
}

/// While on, the next key press is reported as `HotkeyCaptured` instead of acting.
/// Call on the main thread.
///
/// The tap sees keys first, but only exists with the Accessibility permission. Keys typed
/// into Parlo's own window need no permission, so those are watched as well.
pub fn capture(on: bool) {
    CAPTURING.store(on, Relaxed);
    MONITOR.with_borrow_mut(|monitor| {
        if let Some(m) = monitor.take() {
            unsafe { NSEvent::removeMonitor(&m) };
        }
        if on {
            let watch = block2::RcBlock::new(|event: std::ptr::NonNull<NSEvent>| {
                if !CAPTURING.load(Relaxed) {
                    return event.as_ptr();
                }
                let e = unsafe { event.as_ref() };
                if !e.isARepeat() {
                    captured(e.keyCode() as i64, mods(e.modifierFlags().0 as u64));
                }
                std::ptr::null_mut()
            });
            *monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &watch) };
        }
    });
}

/// While on, Esc on its own is reported as `CancelDictation`.
pub fn esc_cancels(on: bool) {
    ESC_CANCELS.store(on, Relaxed);
}

/// Runs for every keystroke, so it only compares a few numbers and never stores or
/// forwards what was typed. Returning null swallows the event.
extern "C" fn callback(_proxy: Ref, kind: u32, event: Ref, _: *mut c_void) -> Ref {
    if kind == TAP_DISABLED_BY_TIMEOUT || kind == TAP_DISABLED_BY_USER_INPUT {
        let tap = TAP.load(Relaxed);
        if !tap.is_null() {
            unsafe { CGEventTapEnable(tap, true) };
        }
        return event;
    }
    let (code, repeat, flags) = unsafe {
        (
            CGEventGetIntegerValueField(event, FIELD_KEYCODE),
            CGEventGetIntegerValueField(event, FIELD_AUTOREPEAT) != 0,
            CGEventGetFlags(event),
        )
    };
    let m = mods(flags);
    if CAPTURING.load(Relaxed) {
        if kind == KEY_DOWN && !repeat {
            captured(code, m);
        }
        return std::ptr::null();
    }
    let hotkey = *HOTKEY.lock().unwrap();
    if let Some(h) = hotkey
        && h.vk == code as u32
        && h.mods == m
    {
        if kind == KEY_DOWN && !repeat {
            send(Event::MicKey);
        }
        return std::ptr::null();
    }
    if code == KEY_ESCAPE && esc(kind == KEY_DOWN, m) {
        return std::ptr::null();
    }
    if kind == KEY_DOWN {
        if code == KEY_C && m == 8 {
            if !repeat {
                c_pressed(unsafe { CGEventGetTimestamp(event) } / 1_000_000);
            }
        } else {
            LAST_C.store(0, Relaxed);
        }
    }
    event
}

/// Returns true when Esc was used up. That includes its repeats and its release, so
/// holding it a little long doesn't also close something in the app underneath.
fn esc(pressed: bool, mods: u32) -> bool {
    if !pressed {
        return ESC_HELD.swap(false, Relaxed);
    }
    if ESC_HELD.load(Relaxed) {
        return true;
    }
    if mods != 0 || !ESC_CANCELS.swap(false, Relaxed) {
        return false;
    }
    ESC_HELD.store(true, Relaxed);
    send(Event::CancelDictation);
    true
}

fn c_pressed(now: u64) {
    let last = LAST_C.load(Relaxed);
    if last != 0 && now.wrapping_sub(last) <= DOUBLE_MS {
        LAST_C.store(0, Relaxed);
        let before = SEQ_BEFORE.load(Relaxed);
        std::thread::spawn(move || {
            if let Some(text) = clip::wait_for_copy(before) {
                send(Event::Translate(text));
            }
        });
    } else {
        SEQ_BEFORE.store(clip::sequence(), Relaxed);
        LAST_C.store(now, Relaxed);
    }
}

/// The app being worked in, by process id, so it can cross threads.
pub fn foreground() -> isize {
    objc2_app_kit::NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .map_or(0, |a| a.processIdentifier() as isize)
}

/// Presses Cmd+V in `app`. Does nothing if the user has moved to another app since,
/// or keeps a modifier held: the text is still in the clipboard.
/// Returns whether the keys were pressed.
pub fn paste(app: isize) -> bool {
    const KEY_V: u16 = 9;
    const HID_STATE: u32 = 1;
    // The text can be ready before the shortcut is released, and a held key would
    // turn Cmd+V into something else.
    let held = || unsafe { CGEventSourceFlagsState(HID_STATE) } & (FLAG_SHIFT | FLAG_CONTROL | FLAG_OPTION | FLAG_COMMAND) != 0;
    let start = Instant::now();
    while held() {
        if start.elapsed() > Duration::from_secs(2) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if foreground() != app || CAPTURING.load(Relaxed) {
        return false;
    }
    unsafe {
        for down in [true, false] {
            let e = CGEventCreateKeyboardEvent(std::ptr::null(), KEY_V, down);
            if e.is_null() {
                return false;
            }
            CGEventSetFlags(e, FLAG_COMMAND);
            CGEventPost(0, e); // kCGHIDEventTap
            CFRelease(e);
        }
    }
    true
}

/// Function keys, and keys this table doesn't know (media keys and the like), can be
/// shortcuts on their own. A bare letter can't: it would become untypable.
fn standalone(code: i64) -> bool {
    matches!(code, 96..=101 | 103 | 105..=107 | 109 | 111 | 113 | 118 | 120 | 122 | 64 | 79 | 80 | 90)
        || name(code as u32).is_none()
}

fn captured(code: i64, mods: u32) {
    if let Some(pick) = pick(code, mods) {
        CAPTURING.store(false, Relaxed);
        send(Event::HotkeyCaptured(pick));
    }
}

/// `Some(None)` keeps the current shortcut; `None` waits for a key that can be one.
fn pick(code: i64, mods: u32) -> Option<Option<Hotkey>> {
    if code == KEY_ESCAPE && mods == 0 {
        Some(None)
    } else if mods & !4 == 0 && !standalone(code) {
        None
    } else {
        Some(Some(Hotkey { mods, vk: code as u32 }))
    }
}

fn name(code: u32) -> Option<&'static str> {
    const ANSI: [&str; 51] = [
        "A", "S", "D", "F", "H", "G", "Z", "X", "C", "V", "§", "B", "Q", "W", "E", "R", "Y", "T", "1", "2", "3",
        "4", "6", "5", "=", "9", "7", "-", "8", "0", "]", "O", "U", "[", "I", "P", "Return", "L", "J", "'", "K",
        ";", "\\", ",", "/", "N", "M", ".", "Tab", "Space", "`",
    ];
    Some(match code {
        0..=50 => ANSI[code as usize],
        51 => "Delete",
        53 => "Esc",
        96 => "F5",
        97 => "F6",
        98 => "F7",
        99 => "F3",
        100 => "F8",
        101 => "F9",
        103 => "F11",
        105 => "F13",
        106 => "F16",
        107 => "F14",
        109 => "F10",
        111 => "F12",
        113 => "F15",
        118 => "F4",
        120 => "F2",
        122 => "F1",
        64 => "F17",
        79 => "F18",
        80 => "F19",
        90 => "F20",
        123 => "←",
        124 => "→",
        125 => "↓",
        126 => "↑",
        _ => return None,
    })
}

pub fn label(h: Hotkey) -> String {
    let mut s = String::new();
    for (bit, sym) in [(2, "⌃"), (1, "⌥"), (4, "⇧"), (8, "⌘")] {
        if h.mods & bit != 0 {
            s += sym;
        }
    }
    match name(h.vk) {
        Some(n) => s + n,
        None => s + &format!("Key {}", h.vk),
    }
}

// ---------------------------------------------------------------- menu bar

/// The menu bar icon. Call on the main thread once the app has started, and keep it.
pub fn tray() -> Option<tray_icon::TrayIcon> {
    use tray_icon::{
        TrayIconBuilder,
        menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
    };
    let menu = Menu::new();
    let items = [
        MenuItem::with_id("dictate", "Start or stop dictation", true, None),
        MenuItem::with_id("translate", "Translate clipboard", true, None),
        MenuItem::with_id("settings", "Settings…", true, None),
        MenuItem::with_id("quit", "Quit Parlo", true, None),
    ];
    menu.append_items(&[&items[0], &items[1], &PredefinedMenuItem::separator(), &items[2], &items[3]]).ok()?;
    MenuEvent::set_event_handler(Some(|e: MenuEvent| match e.id.0.as_str() {
        "dictate" => send(Event::MicKey),
        "translate" => {
            if let Some(t) = clip::read().filter(|t| !t.trim().is_empty()) {
                send(Event::Translate(t));
            }
        }
        "settings" => send(Event::Settings),
        "quit" => send(Event::Quit),
        _ => {}
    }));
    TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Parlo")
        .with_icon(icon()?)
        .build()
        .ok()
}

/// The 32 px picture from the Windows icon file, which holds PNGs.
fn icon() -> Option<tray_icon::Icon> {
    let ico: &[u8] = include_bytes!("../assets/parlo.ico");
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let entry = (0..count).map(|i| &ico[6 + 16 * i..22 + 16 * i]).find(|e| e[0] == 32)?;
    let len = u32::from_le_bytes(entry[8..12].try_into().ok()?) as usize;
    let at = u32::from_le_bytes(entry[12..16].try_into().ok()?) as usize;
    let mut decoder = png::Decoder::new(ico.get(at..at + len)?);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba {
        return None;
    }
    buf.truncate(info.buffer_size());
    tray_icon::Icon::from_rgba(buf, info.width, info.height).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_only_keys_that_can_be_shortcuts() {
        let hotkey = |mods, vk| Some(Some(Hotkey { mods, vk }));
        assert_eq!(pick(KEY_ESCAPE, 0), Some(None));
        assert_eq!(pick(2, 0), None); // D
        assert_eq!(pick(2, 4), None); // Shift+D
        assert_eq!(pick(2, 8), hotkey(8, 2)); // Cmd+D
        assert_eq!(pick(96, 0), hotkey(0, 96)); // F5
        assert_eq!(pick(176, 0), hotkey(0, 176)); // a media key
    }
}
