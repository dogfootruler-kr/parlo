use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardTypeString, NSPasteboardWriting};
use objc2_foundation::{NSArray, NSData, NSString};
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

/// Clipboard managers skip content that has this type. See nspasteboard.org.
const TRANSIENT: &str = "org.nspasteboard.TransientType";

/// Like `write`, but asks clipboard managers not to remember the text.
pub fn write_private(text: &str) -> bool {
    write(text)
        && NSPasteboard::generalPasteboard()
            .setString_forType(&NSString::from_str(""), &NSString::from_str(TRANSIENT))
}

/// Everything that was in the clipboard: each item, in every type it has.
pub struct Saved(Vec<Vec<(Retained<NSString>, Retained<NSData>)>>);

pub fn save() -> Option<Saved> {
    let Some(items) = NSPasteboard::generalPasteboard().pasteboardItems() else {
        return Some(Saved(Vec::new()));
    };
    let types = |item: Retained<NSPasteboardItem>| {
        item.types().iter().filter_map(|t| item.dataForType(&t).map(|d| (t, d))).collect()
    };
    Some(Saved(items.iter().map(types).collect()))
}

/// Puts back what `save` found, unless something else than `text` was copied since.
pub fn restore(saved: Saved, text: &str) {
    if read().as_deref() != Some(text) {
        return;
    }
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    let items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = saved
        .0
        .iter()
        .map(|types| {
            let item = NSPasteboardItem::new();
            for (kind, data) in types {
                item.setData_forType(data, kind);
            }
            // A clipboard manager has it already, if it belongs there.
            item.setString_forType(&NSString::from_str(""), &NSString::from_str(TRANSIENT));
            ProtocolObject::from_retained(item)
        })
        .collect();
    if !items.is_empty() {
        board.writeObjects(&NSArray::from_retained_slice(&items));
    }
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
