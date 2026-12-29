use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs, path::PathBuf};
#[cfg(windows)]
use windows::{
    Win32::{Security::Credentials::*, System::Registry::*},
    core::{HSTRING, PWSTR, w},
};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Debug)]
pub struct Hotkey {
    /// MOD_ALT = 1, MOD_CONTROL = 2, MOD_SHIFT = 4, MOD_WIN = 8. On macOS: Option,
    /// Control, Shift, Command.
    pub mods: u32,
    /// A Windows virtual key, or a macOS key code.
    pub vk: u32,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub speech_model: String,
    pub translate_model: String,
    pub hotkey: Hotkey,
    /// Languages offered in the translation popup.
    pub languages: Vec<String>,
    /// Last target picked for each source language.
    pub targets: HashMap<String, String>,
    pub remove_fillers: bool,
    /// Press Ctrl+V (Cmd+V on macOS) once the dictated text is in the clipboard.
    pub auto_paste: bool,
    /// After pasting, leave the text in the clipboard rather than putting back what was there.
    pub keep_in_clipboard: bool,
    /// Load both models at sign-in and never let them go.
    pub keep_loaded: bool,
    /// Bing's image of the day on the desktop and lock screen.
    pub daily_wallpaper: bool,
    /// Look for new versions. Windows installs them by itself, macOS asks first.
    pub auto_update: bool,
    pub first_run_done: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            speech_model: "cohere-2".into(),
            translate_model: "hymt3-7b".into(),
            // What the keyboard's mic key sends: Win+Ctrl+. (on a Mac, Cmd+Ctrl+.)
            hotkey: Hotkey { mods: 2 | 8, vk: if cfg!(windows) { 0xBE } else { 47 } },
            languages: ["en", "fr", "ko"].map(String::from).to_vec(),
            targets: HashMap::new(),
            remove_fillers: true,
            auto_paste: false,
            keep_in_clipboard: true,
            keep_loaded: false,
            daily_wallpaper: false,
            auto_update: true,
            first_run_done: false,
        }
    }
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("PARLO_DATA").map(PathBuf::from).unwrap_or_else(|| {
        if cfg!(windows) {
            PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Parlo")
        } else {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join("Library/Application Support/Parlo")
        }
    });
    let _ = fs::create_dir_all(&base);
    base
}

impl Config {
    pub fn load() -> Self {
        fs::read(data_dir().join("settings.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Write-then-rename, so a crash can't leave a half-written file.
    pub fn save(&self) {
        let path = data_dir().join("settings.json");
        let tmp = path.with_extension("tmp");
        if let Ok(json) = serde_json::to_vec_pretty(self)
            && fs::write(&tmp, json).is_ok()
        {
            let _ = fs::rename(tmp, path);
        }
    }

    pub fn target_for(&self, source: &str) -> String {
        if let Some(t) = self.targets.get(source)
            && t != source
            && self.languages.contains(t)
        {
            return t.clone();
        }
        self.languages.iter().find(|l| *l != source).cloned().unwrap_or_else(|| "en".into())
    }
}

/// Changes whenever the GPU driver would have to recompile its shaders: it caches
/// them per program file and drops them on a driver update.
#[cfg(windows)]
pub fn shader_key(models: &str) -> String {
    let exe = std::env::current_exe().and_then(fs::metadata).ok();
    let built = exe.and_then(|m| m.modified().ok()).map(|t| format!("{t:?}")).unwrap_or_default();
    let mut key = format!("{built} {models}");
    for n in 0..4 {
        let path = HSTRING::from(format!(
            "SYSTEM\\CurrentControlSet\\Control\\Class\\{{4d36e968-e325-11ce-bfc1-08002be10318}}\\{n:04}"
        ));
        let mut buf = [0u16; 64];
        let mut len = size_of_val(&buf) as u32;
        let found = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &path,
                w!("DriverVersion"),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut len),
            )
        };
        if found.is_ok() {
            key += " ";
            key += String::from_utf16_lossy(&buf[..len as usize / 2]).trim_end_matches('\0');
        }
    }
    key
}

#[cfg(windows)]
const RUN_KEY: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

#[cfg(windows)]
pub fn autostart() -> bool {
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, w!("Parlo"), RRF_RT_REG_SZ, None, None, None).is_ok()
    }
}

#[cfg(windows)]
pub fn set_autostart(on: bool) {
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let value = HSTRING::from(format!("\"{}\"", exe.display()));
            let bytes = (value.len() + 1) * 2;
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                w!("Parlo"),
                REG_SZ.0,
                Some(value.as_ptr().cast()),
                bytes as u32,
            );
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("Parlo"));
        }
    }
}

// The DeepL key lives in Windows Credential Manager, not in settings.json.
#[cfg(windows)]
const CRED: windows::core::PCWSTR = w!("Parlo/DeepL");

#[cfg(windows)]
pub fn deepl_key() -> Option<String> {
    unsafe {
        let mut p = std::ptr::null_mut();
        CredReadW(CRED, CRED_TYPE_GENERIC, None, &mut p).ok()?;
        let c = &*p;
        let blob = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
        let key = String::from_utf8(blob.to_vec()).ok();
        CredFree(p.cast());
        key.filter(|k| !k.is_empty())
    }
}

#[cfg(windows)]
pub fn set_deepl_key(key: Option<&str>) {
    unsafe {
        let Some(key) = key else {
            let _ = CredDeleteW(CRED, CRED_TYPE_GENERIC, None);
            return;
        };
        let mut blob = key.as_bytes().to_vec();
        let mut user: Vec<u16> = "Parlo\0".encode_utf16().collect();
        let cred = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(CRED.0 as *mut _),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(user.as_mut_ptr()),
            ..Default::default()
        };
        let _ = CredWriteW(&cred, 0);
    }
}

// ---------------------------------------------------------------- macOS

/// Metal caches compiled shaders per program and drops them on a system update.
#[cfg(target_os = "macos")]
pub fn shader_key(models: &str) -> String {
    let exe = std::env::current_exe().and_then(fs::metadata).ok();
    let built = exe.and_then(|m| m.modified().ok()).map(|t| format!("{t:?}")).unwrap_or_default();
    let os = fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist").unwrap_or_default();
    let build = os.split("<key>ProductBuildVersion</key>").nth(1).and_then(|r| r.split(['>', '<']).nth(2));
    format!("{built} {models} {}", build.unwrap_or_default())
}

#[cfg(target_os = "macos")]
const AGENT: &str = "app.parlo";

#[cfg(target_os = "macos")]
fn agent_plist() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
        .join(format!("Library/LaunchAgents/{AGENT}.plist"))
}

/// Starting at sign-in is a launch agent that opens Parlo.app.
#[cfg(target_os = "macos")]
pub fn autostart() -> bool {
    agent_plist().exists()
}

#[cfg(target_os = "macos")]
pub fn set_autostart(on: bool) {
    let path = agent_plist();
    if !on {
        let _ = fs::remove_file(path);
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    // Open the app bundle when there is one, so macOS treats it as the app.
    let app = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app"));
    let args = match app {
        Some(app) => format!("<string>/usr/bin/open</string><string>{}</string>", xml(&app.to_string_lossy())),
        None => format!("<string>{}</string>", xml(&exe.to_string_lossy())),
    };
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{AGENT}</string>
  <key>ProgramArguments</key><array>{args}</array>
  <key>RunAtLoad</key><true/>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
</dict>
</plist>
"#
    );
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(path, plist);
}

#[cfg(target_os = "macos")]
fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

// The DeepL key lives in the login keychain, not in settings.json.
#[cfg(target_os = "macos")]
const SERVICE: &str = "Parlo/DeepL";

#[cfg(target_os = "macos")]
pub fn deepl_key() -> Option<String> {
    let bytes = security_framework::passwords::get_generic_password(SERVICE, "Parlo").ok()?;
    String::from_utf8(bytes).ok().filter(|k| !k.is_empty())
}

#[cfg(target_os = "macos")]
pub fn set_deepl_key(key: Option<&str>) {
    use security_framework::passwords::{delete_generic_password, set_generic_password};
    match key {
        Some(k) => drop(set_generic_password(SERVICE, "Parlo", k.as_bytes())),
        None => drop(delete_generic_password(SERVICE, "Parlo")),
    }
}
