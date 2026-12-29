//! macOS only. The two permissions Parlo needs, and the ways to get them.
use objc2::{msg_send, runtime::AnyClass};
use objc2_foundation::{NSBundle, NSString};
use std::{ffi::c_void, process::Command};

type Ref = *const c_void;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrustedWithOptions(options: Ref) -> bool;
    static kAXTrustedCheckOptionPrompt: Ref;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDictionaryCreate(alloc: Ref, keys: *const Ref, values: *const Ref, n: isize, kcb: Ref, vcb: Ref) -> Ref;
    fn CFRelease(r: Ref);
    static kCFBooleanTrue: Ref;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
}

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mic {
    NotAsked,
    Denied,
    Allowed,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Permissions {
    pub accessibility: bool,
    pub microphone: Mic,
}

impl Permissions {
    pub fn now() -> Self {
        Self { accessibility: accessibility(), microphone: microphone() }
    }
}

/// Whether macOS lets Parlo see the keyboard and press Cmd+V.
pub fn accessibility() -> bool {
    unsafe { AXIsProcessTrustedWithOptions(std::ptr::null()) }
}

/// Shows the system prompt, which also puts Parlo in the Accessibility list.
pub fn ask_accessibility() {
    if accessibility() {
        return;
    }
    // Each build has a new signature. An entry made for an earlier one is still shown as on,
    // but no longer counts and blocks the prompt. Parlo isn't trusted, so nothing is lost.
    if let Some(id) = NSBundle::mainBundle().bundleIdentifier() {
        let _ = Command::new("/usr/bin/tccutil").args(["reset", "Accessibility", &id.to_string()]).output();
    }
    unsafe {
        let options = CFDictionaryCreate(
            std::ptr::null(),
            &raw const kAXTrustedCheckOptionPrompt,
            &raw const kCFBooleanTrue,
            1,
            &raw const kCFTypeDictionaryKeyCallBacks as Ref,
            &raw const kCFTypeDictionaryValueCallBacks as Ref,
        );
        AXIsProcessTrustedWithOptions(options);
        CFRelease(options);
    }
}

fn capture_device() -> &'static AnyClass {
    AnyClass::get(c"AVCaptureDevice").expect("AVFoundation is linked")
}

/// AVMediaTypeAudio.
fn audio() -> objc2::rc::Retained<NSString> {
    NSString::from_str("soun")
}

pub fn microphone() -> Mic {
    let status: isize = unsafe { msg_send![capture_device(), authorizationStatusForMediaType: &*audio()] };
    match status {
        0 => Mic::NotAsked,
        3 => Mic::Allowed,
        _ => Mic::Denied, // by the user, or by a profile
    }
}

/// macOS only shows its prompt once; after that only System Settings can change the answer.
pub fn ask_microphone() {
    if microphone() != Mic::NotAsked {
        return open_pane("Privacy_Microphone");
    }
    let done = block2::RcBlock::new(|_: objc2::runtime::Bool| {});
    unsafe {
        let _: () = msg_send![capture_device(), requestAccessForMediaType: &*audio(), completionHandler: &*done];
    }
}

pub fn open_accessibility() {
    open_pane("Privacy_Accessibility");
}

fn open_pane(pane: &str) {
    let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
    let _ = Command::new("/usr/bin/open").arg(url).status();
}
