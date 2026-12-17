use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
use objc2_foundation::NSString;
use std::{thread::sleep, time::Duration};

/// Goes up by one each time anything is copied, like Windows' sequence number.
pub fn sequence() -> u32 {
    NSPasteboard::generalPasteboard().changeCount() as u32
}

pub fn read() -> Option<String> {
    let s = unsafe { NSPasteboard::generalPasteboard().stringForType(NSPasteboardTypeString) }?;
    Some(s.to_string())
}

pub fn write(text: &str) -> bool {
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    unsafe { board.setString_forType(&NSString::from_str(text), NSPasteboardTypeString) }
}

/// Waits for the copy that Cmd+C just asked for. `before` is the change count from
/// before the first press. Returns None when nothing was copied.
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
