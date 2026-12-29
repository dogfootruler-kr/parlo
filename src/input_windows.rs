//! One thread that owns everything needing a Win32 message loop: the mic hotkey,
//! the Ctrl+C+C keyboard hook and the tray icon.
use crate::{Event, clip, config::Hotkey, send};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering::Relaxed},
};
use std::time::{Duration, Instant};
use windows::{
    Win32::{
        Foundation::*,
        System::{LibraryLoader::GetModuleHandleW, Threading::*},
        UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::{PCWSTR, w},
};

pub const CLASS: PCWSTR = w!("ParloTray");
const WM_TRAY: u32 = WM_APP + 1;
const WM_REBIND: u32 = WM_APP + 2;
/// Sent by a second launch, so starting Parlo again opens its settings.
pub const WM_SHOW: u32 = WM_APP + 3;
/// How quickly the second C must follow the first.
const DOUBLE_MS: u64 = 500;

static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static HOTKEY: Mutex<Option<Hotkey>> = Mutex::new(None);
static CAPTURING: AtomicBool = AtomicBool::new(false);
/// Esc cancels a dictation instead of reaching the app being typed in.
static ESC_CANCELS: AtomicBool = AtomicBool::new(false);
static ESC_HELD: AtomicBool = AtomicBool::new(false);
static C_DOWN: AtomicBool = AtomicBool::new(false);
static LAST_C: AtomicU64 = AtomicU64::new(0);
static SEQ_BEFORE: AtomicU32 = AtomicU32::new(0);

pub fn start(hotkey: Hotkey) {
    *HOTKEY.lock().unwrap() = Some(hotkey);
    std::thread::spawn(|| unsafe { run() });
}

pub fn rebind(hotkey: Hotkey) {
    *HOTKEY.lock().unwrap() = Some(hotkey);
    post(WM_REBIND, 1);
}

/// While on, the next key press is reported as `HotkeyCaptured` instead of acting.
pub fn capture(on: bool) {
    CAPTURING.store(on, Relaxed);
    // Release the current shortcut, or pressing it again could never be captured.
    post(WM_REBIND, !on as usize);
}

/// While on, Esc on its own is reported as `CancelDictation`.
pub fn esc_cancels(on: bool) {
    ESC_CANCELS.store(on, Relaxed);
}

fn post(msg: u32, w: usize) {
    unsafe {
        let hwnd = HWND(TRAY_HWND.load(Relaxed) as _);
        let _ = PostMessageW(Some(hwnd), msg, WPARAM(w), LPARAM(0));
    }
}

unsafe fn run() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("Parlo"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        ) else {
            return;
        };
        TRAY_HWND.store(hwnd.0 as isize, Relaxed);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Relaxed);
        bind(hwnd);
        let _hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), Some(instance), 0);
        tray(hwnd, NIM_ADD);
        send(Event::Ready(Instant::now()));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}

unsafe fn bind(hwnd: HWND) {
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), 1);
        let Some(h) = *HOTKEY.lock().unwrap() else { return };
        let mods = HOT_KEY_MODIFIERS(h.mods) | MOD_NOREPEAT;
        send(Event::HotkeyBound(RegisterHotKey(Some(hwnd), 1, mods, h.vk).is_ok()));
    }
}

unsafe fn tray(hwnd: HWND, action: NOTIFY_ICON_MESSAGE) {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let icon = LoadImageW(
            Some(instance),
            PCWSTR(1 as _),
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default();
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: icon,
            ..Default::default()
        };
        for (d, s) in data.szTip.iter_mut().zip("Parlo".encode_utf16()) {
            *d = s;
        }
        let _ = Shell_NotifyIconW(action, &data);
    }
}

unsafe fn menu(hwnd: HWND) {
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(m, MF_STRING, 1, w!("Start or stop dictation"));
        let _ = AppendMenuW(m, MF_STRING, 2, w!("Translate clipboard"));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(m, MF_STRING, 3, w!("Settings"));
        let _ = AppendMenuW(m, MF_STRING, 4, w!("Quit Parlo"));
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        // Without this the menu won't close on an outside click.
        let _ = SetForegroundWindow(hwnd);
        let pick = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, hwnd, None);
        let _ = DestroyMenu(m);
        match pick.0 {
            1 => send(Event::MicKey),
            2 => {
                if let Some(t) = clip::read().filter(|t| !t.trim().is_empty()) {
                    send(Event::Translate(t));
                }
            }
            3 => send(Event::Settings),
            4 => {
                tray(hwnd, NIM_DELETE);
                send(Event::Quit);
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_HOTKEY => send(Event::MicKey),
            WM_REBIND if w.0 == 1 => bind(hwnd),
            WM_REBIND => {
                let _ = UnregisterHotKey(Some(hwnd), 1);
            }
            WM_SHOW => send(Event::Settings),
            WM_TRAY => match l.0 as u32 {
                WM_LBUTTONUP => send(Event::Settings),
                WM_RBUTTONUP => menu(hwnd),
                _ => {}
            },
            WM_CLOSE => {
                tray(hwnd, NIM_DELETE);
                send(Event::Quit);
            }
            // Explorer restarted and dropped every tray icon.
            m if m != 0 && m == TASKBAR_CREATED.load(Relaxed) => tray(hwnd, NIM_ADD),
            _ => return DefWindowProcW(hwnd, msg, w, l),
        }
        LRESULT(0)
    }
}

fn down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(vk.0 as i32) < 0 }
}

/// The window being worked in, as a plain number so it can cross threads.
pub fn foreground() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

/// Presses Ctrl+V in `window`. Does nothing if the user has moved to another window
/// since, or keeps a modifier held: the text is still in the clipboard.
/// Returns whether the keys were pressed.
pub fn paste(window: isize) -> bool {
    // The text can be ready before the shortcut is released, and a held Win key
    // would turn Ctrl+V into something else.
    let held = || [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN].into_iter().any(down);
    let start = Instant::now();
    while held() {
        if start.elapsed() > Duration::from_secs(2) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if foreground() != window || CAPTURING.load(Relaxed) {
        return false;
    }
    let key = |vk, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: flags, ..Default::default() } },
    };
    let press = KEYBD_EVENT_FLAGS(0);
    let keys = [
        key(VK_CONTROL, press),
        key(VK_V, press),
        key(VK_V, KEYEVENTF_KEYUP),
        key(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    unsafe {
        SendInput(&keys, size_of::<INPUT>() as i32) == keys.len() as u32
    }
}

/// Runs for every keystroke on the PC, so it only compares a few numbers and never
/// stores or forwards what was typed.
unsafe extern "system" fn hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 {
            let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
            let vk = VIRTUAL_KEY(k.vkCode as u16);
            let pressed = matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            if CAPTURING.load(Relaxed) {
                if pressed && captured(vk) {
                    return LRESULT(1);
                }
            } else if vk == VK_ESCAPE && esc(pressed) {
                return LRESULT(1);
            } else if vk == VK_C {
                // swap() skips auto-repeat, so holding Ctrl+C doesn't count as two.
                if !pressed {
                    C_DOWN.store(false, Relaxed);
                } else if !C_DOWN.swap(true, Relaxed) {
                    c_pressed(k.time as u64);
                }
            } else if pressed && !matches!(vk, VK_LCONTROL | VK_RCONTROL | VK_CONTROL) {
                LAST_C.store(0, Relaxed);
            }
        }
        CallNextHookEx(None, code, w, l)
    }
}

/// Returns true when Esc was used up. That includes its repeats and its release, so
/// holding it a little long doesn't also close something in the app underneath.
fn esc(pressed: bool) -> bool {
    if !pressed {
        return ESC_HELD.swap(false, Relaxed);
    }
    if ESC_HELD.load(Relaxed) {
        return true;
    }
    // Ctrl+Shift+Esc and the like keep their meaning.
    let modified = [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN].into_iter().any(down);
    if modified || !ESC_CANCELS.swap(false, Relaxed) {
        return false;
    }
    ESC_HELD.store(true, Relaxed);
    send(Event::CancelDictation);
    true
}

fn c_pressed(now: u64) {
    if !down(VK_CONTROL) || down(VK_SHIFT) || down(VK_MENU) || down(VK_LWIN) || down(VK_RWIN) {
        LAST_C.store(0, Relaxed);
        return;
    }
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

/// Returns true when the key press was used up, either as the new shortcut, as Esc
/// to cancel, or because it can't be a shortcut.
fn captured(vk: VIRTUAL_KEY) -> bool {
    if matches!(
        vk,
        VK_CONTROL
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_SHIFT
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_MENU
            | VK_LMENU
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
    ) {
        return false;
    }
    let mut mods = 0;
    for (key, bit) in [(VK_MENU, 1), (VK_CONTROL, 2), (VK_SHIFT, 4), (VK_LWIN, 8), (VK_RWIN, 8)] {
        if down(key) {
            mods |= bit;
        }
    }
    // A bare letter would make that letter untypable; function and media keys are fine.
    let standalone =
        (VK_F1.0..=VK_F24.0).contains(&vk.0) || (0xA6..=0xB7).contains(&vk.0) || vk == VK_PAUSE;
    let pick = if vk == VK_ESCAPE && mods == 0 {
        None
    } else if mods & !4 == 0 && !standalone {
        return true;
    } else {
        Some(Hotkey { mods, vk: vk.0 as u32 })
    };
    CAPTURING.store(false, Relaxed);
    send(Event::HotkeyCaptured(pick));
    true
}

pub fn label(h: Hotkey) -> String {
    let mut s = String::new();
    for (bit, name) in [(8, "Win + "), (2, "Ctrl + "), (1, "Alt + "), (4, "Shift + ")] {
        if h.mods & bit != 0 {
            s += name;
        }
    }
    let vk = h.vk as u16;
    if (VK_F1.0..=VK_F24.0).contains(&vk) {
        return s + &format!("F{}", vk - VK_F1.0 + 1);
    }
    unsafe {
        let c = MapVirtualKeyW(h.vk, MAPVK_VK_TO_CHAR) & 0x7FFF;
        if let Some(c) = char::from_u32(c).filter(char::is_ascii_graphic) {
            s.push(c);
            return s;
        }
        let scan = MapVirtualKeyW(h.vk, MAPVK_VK_TO_VSC_EX);
        let extended = if scan & 0xFF00 != 0 { 1 << 24 } else { 0 };
        let mut buf = [0u16; 64];
        let n = GetKeyNameTextW((((scan & 0xFF) << 16) | extended) as i32, &mut buf);
        if n > 0 {
            s + &String::from_utf16_lossy(&buf[..n as usize])
        } else {
            s + &format!("Key {vk:#X}")
        }
    }
}
