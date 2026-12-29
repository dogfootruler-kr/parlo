use std::{thread::sleep, time::Duration};
use windows::{
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL},
        System::{DataExchange::*, Memory::*},
    },
    core::w,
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
    write_with(text, false)
}

/// Like `write`, but keeps the text out of clipboard history (Win+V) and cloud sync.
pub fn write_private(text: &str) -> bool {
    write_with(text, true)
}

fn write_with(text: &str, private: bool) -> bool {
    let wide = text.replace("\r\n", "\n").replace('\n', "\r\n");
    let bytes: Vec<u8> = wide.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    let Some(_open) = open() else { return false };
    if unsafe { EmptyClipboard() }.is_err() {
        return false;
    }
    if private {
        mark_private();
    }
    put(CF_UNICODETEXT, &bytes)
}

/// Clipboard history, cloud sync and most clipboard managers skip content that has this.
fn mark_private() {
    let format = unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
    put(format, &[0; 4]);
}

/// Adds one format to the clipboard, which must be open.
fn put(format: u32, bytes: &[u8]) -> bool {
    unsafe {
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) else { return false };
        let p = GlobalLock(mem) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(mem));
            return false;
        }
        p.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
        let _ = GlobalUnlock(mem);
        if SetClipboardData(format, Some(HANDLE(mem.0))).is_err() {
            let _ = GlobalFree(Some(mem));
            return false;
        }
        true
    }
}

/// Everything that was in the clipboard, in every format: text, images, files.
pub struct Saved(Vec<(u32, Vec<u8>)>);

pub fn save() -> Option<Saved> {
    let _open = open()?;
    let mut all = Vec::new();
    let mut format = 0;
    loop {
        format = unsafe { EnumClipboardFormats(format) };
        if format == 0 {
            return Some(Saved(all));
        }
        if !copyable(format) {
            continue;
        }
        unsafe {
            let Ok(h) = GetClipboardData(format) else { continue };
            let mem = HGLOBAL(h.0);
            let p = GlobalLock(mem) as *const u8;
            if !p.is_null() {
                all.push((format, std::slice::from_raw_parts(p, GlobalSize(mem)).to_vec()));
                let _ = GlobalUnlock(mem);
            }
        }
    }
}

/// Whether a format is plain memory that still means something once copied.
fn copyable(format: u32) -> bool {
    match format {
        // Handles to bitmaps, metafiles and palettes. Windows makes a bitmap again from
        // CF_DIB, which is always there next to one.
        2 | 3 | 9 | 14 => false,
        // Drawn by, or private to, the app that copied.
        0x80..=0x8E | 0x200..=0x3FF => false,
        // OLE's pointers back to the app that copied.
        0xC000.. => {
            let mut name = [0u16; 64];
            let len = unsafe { GetClipboardFormatNameW(format, &mut name) }.max(0) as usize;
            !matches!(String::from_utf16_lossy(&name[..len]).as_str(), "DataObject" | "Ole Private Data")
        }
        _ => true,
    }
}

/// Puts back what `save` found, unless something else than `text` was copied since.
pub fn restore(saved: Saved, text: &str) {
    let same = |now: String| now.replace("\r\n", "\n") == text.replace("\r\n", "\n");
    if !read().is_some_and(same) {
        return;
    }
    let Some(_open) = open() else { return };
    if unsafe { EmptyClipboard() }.is_err() || saved.0.is_empty() {
        return;
    }
    // It's in the history already, if it belongs there.
    mark_private();
    for (format, bytes) in &saved.0 {
        put(*format, bytes);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "uses the real clipboard"]
    fn puts_the_clipboard_back() {
        let yours = save().unwrap();
        let custom = unsafe { RegisterClipboardFormatW(w!("Parlo test")) };
        assert!(write("before"));
        {
            let _open = open().unwrap();
            assert!(put(custom, b"rich"));
        }

        let saved = save().unwrap();
        assert!(write_private("one\ntwo"));
        assert_eq!(read().unwrap(), "one\r\ntwo");
        restore(saved, "one\ntwo");
        assert_eq!(read().unwrap(), "before");
        let now = save().unwrap();
        assert!(now.0.iter().any(|(f, b)| *f == custom && b.starts_with(b"rich")));

        // Something copied in the meantime wins.
        assert!(write_private("dictated"));
        assert!(write("newer"));
        restore(now, "dictated");
        assert_eq!(read().unwrap(), "newer");

        // An empty clipboard ends up empty again.
        restore(Saved(Vec::new()), "newer");
        assert!(read().is_none());

        assert!(write("done"));
        restore(yours, "done");
    }
}
