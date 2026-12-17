use std::{thread::sleep, time::Duration};
use windows::Win32::{
    Foundation::{GlobalFree, HANDLE, HGLOBAL},
    System::{DataExchange::*, Memory::*},
};

const CF_UNICODETEXT: u32 = 13;

struct Open;
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// Another app often holds the clipboard for a moment, so retry briefly.
fn open() -> Option<Open> {
    for _ in 0..40 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return Some(Open);
        }
        sleep(Duration::from_millis(5));
    }
    None
}

pub fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

pub fn read() -> Option<String> {
    let _open = open()?;
    unsafe {
        let h = GetClipboardData(CF_UNICODETEXT).ok()?;
        let mem = HGLOBAL(h.0);
        let p = GlobalLock(mem) as *const u16;
        if p.is_null() {
            return None;
        }
        let max = GlobalSize(mem) / 2;
        let all = std::slice::from_raw_parts(p, max);
        let len = all.iter().position(|c| *c == 0).unwrap_or(max);
        let s = String::from_utf16_lossy(&all[..len]);
        let _ = GlobalUnlock(mem);
        Some(s)
    }
}

pub fn write(text: &str) -> bool {
    let wide: Vec<u16> =
        text.replace("\r\n", "\n").replace('\n', "\r\n").encode_utf16().chain([0]).collect();
    let Some(_open) = open() else { return false };
    unsafe {
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) else { return false };
        let p = GlobalLock(mem) as *mut u16;
        if p.is_null() {
            let _ = GlobalFree(Some(mem));
            return false;
        }
        p.copy_from_nonoverlapping(wide.as_ptr(), wide.len());
        let _ = GlobalUnlock(mem);
        if EmptyClipboard().is_err() || SetClipboardData(CF_UNICODETEXT, Some(HANDLE(mem.0))).is_err() {
            let _ = GlobalFree(Some(mem));
            return false;
        }
        true
    }
}

/// Waits for the copy that Ctrl+C just asked for. `before` is the sequence number
/// from before the first press. Returns None when nothing was copied, e.g. Ctrl+C
/// used to interrupt a terminal program.
pub fn wait_for_copy(before: u32) -> Option<String> {
    let mut seen = before;
    let mut steady = 0;
    for _ in 0..80 {
        let now = sequence();
        if now != seen {
            seen = now;
            steady = 0;
        } else if now != before {
            steady += 1;
            if steady >= 4 {
                return read().filter(|s| !s.trim().is_empty());
            }
        }
        sleep(Duration::from_millis(10));
    }
    None
}
