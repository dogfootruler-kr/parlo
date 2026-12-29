//! Puts Bing's image of the day on the desktop and the lock screen.

use crate::{Event, config::data_dir, engine, send};
use std::{
    fs,
    path::Path,
    sync::{
        LazyLock,
        mpsc::{RecvTimeoutError, Sender, channel},
    },
    time::Duration,
};
pub enum Job {
    /// Look for a new image now, then every hour.
    Start,
    /// The switch was just turned on: apply the image even if it isn't new, and report problems.
    TurnOn,
    Stop,
}

/// The thread only exists once the feature has been used.
pub static WALLPAPER: LazyLock<Sender<Job>> = LazyLock::new(|| {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut wait = None;
        loop {
            let job = match wait {
                Some(t) => rx.recv_timeout(t),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            let turned_on = match job {
                Ok(Job::Stop) => {
                    wait = None;
                    continue;
                }
                Ok(Job::TurnOn) => true,
                Ok(Job::Start) | Err(RecvTimeoutError::Timeout) => false,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let result = update(turned_on);
            // At sign-in the network is often not up yet, so try again soon.
            wait = Some(Duration::from_secs(if result.is_ok() { 60 * 60 } else { 60 }));
            if turned_on && let Err(e) = result {
                send(Event::WallpaperFailed(e));
            }
        }
    });
    tx
});

/// Applies today's image. Unless `force` is set, an image that was already applied is
/// left alone, so a wallpaper picked by hand stays until Bing has a new one.
pub fn update(force: bool) -> Result<(), String> {
    let offline = |e: ureq::Error| format!("Couldn't get today's Bing image: {e}");
    let agent = engine::agent(Some(Duration::from_secs(60)));
    let list: serde_json::Value = agent
        .get("https://www.bing.com/HPImageArchive.aspx?format=js&idx=0&n=1&mkt=en-US")
        .call()
        .map_err(offline)?
        .body_mut()
        .read_json()
        .map_err(offline)?;
    let image = &list["images"][0];
    let unexpected = || "Bing's answer had no image in it".to_string();
    let urlbase = image["urlbase"].as_str().ok_or_else(unexpected)?;
    let name = file_name(urlbase).ok_or_else(unexpected)?;
    let url = if cfg!(target_os = "macos") {
        // The usual 1920x1080 looks soft on a Retina screen.
        format!("{urlbase}_UHD.jpg&w=3840&h=2160&rs=1&c=4")
    } else {
        image["url"].as_str().ok_or_else(unexpected)?.to_string()
    };

    let dir = data_dir().join("wallpaper");
    let path = dir.join(name);
    let known = path.exists();
    if known && !force {
        return Ok(());
    }
    if !known {
        let bytes = agent
            .get(format!("https://www.bing.com{url}"))
            .call()
            .map_err(offline)?
            .body_mut()
            .read_to_vec()
            .map_err(offline)?;
        if !bytes.starts_with(&[0xFF, 0xD8]) {
            return Err(unexpected());
        }
        let write = |e: std::io::Error| format!("Couldn't save the wallpaper: {e}");
        let part = path.with_extension("part");
        fs::create_dir_all(&dir).map_err(write)?;
        fs::write(&part, bytes).map_err(write)?;
        fs::rename(&part, &path).map_err(write)?;
    }
    if let Err(e) = set_desktop(&path) {
        let _ = fs::remove_file(&path); // so the next try doesn't take it as applied
        return Err(format!("Couldn't change the wallpaper: {e}"));
    }
    // Nothing uses the earlier files any more: Windows keeps its own copy for the lock screen.
    for old in fs::read_dir(&dir).into_iter().flatten().flatten() {
        if old.path() != path {
            let _ = fs::remove_file(old.path());
        }
    }
    set_lock_screen(&path)
}

/// "/th?id=OHR.Name_EN-US123" becomes "OHR.Name_EN-US123.jpg".
fn file_name(urlbase: &str) -> Option<String> {
    let id = urlbase.split_once("id=")?.1.split('&').next()?;
    let safe = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    (!id.is_empty() && id.chars().all(safe)).then(|| format!("{id}.jpg"))
}

#[cfg(windows)]
fn set_desktop(path: &Path) -> Result<(), String> {
    use windows::{Win32::UI::WindowsAndMessaging::*, core::HSTRING};
    let path = HSTRING::from(path);
    unsafe {
        SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            Some(path.as_ptr() as *mut _),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
    }
    .map_err(|e| e.to_string())
}

/// On every screen.
#[cfg(target_os = "macos")]
fn set_desktop(path: &Path) -> Result<(), String> {
    use objc2_app_kit::{NSScreen, NSWorkspace};
    use objc2_foundation::{NSDictionary, NSString, NSURL};
    let path = path.to_str().ok_or("its path isn't valid text")?;
    dispatch2::run_on_main(|mtm| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        let workspace = NSWorkspace::sharedWorkspace();
        for screen in NSScreen::screens(mtm) {
            unsafe { workspace.setDesktopImageURL_forScreen_options_error(&url, &screen, &NSDictionary::new()) }
                .map_err(|e| e.localizedDescription().to_string())?;
        }
        Ok(())
    })
}

#[cfg(windows)]
fn set_lock_screen(path: &Path) -> Result<(), String> {
    use windows::{Storage::StorageFile, System::UserProfile::LockScreen, core::HSTRING};
    let set = || {
        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path))?.join()?;
        LockScreen::SetImageFileAsync(&file)?.join()
    };
    set().map_err(|e: windows::core::Error| format!("Couldn't change the lock screen: {e}"))
}

/// macOS shows the desktop picture there by itself.
#[cfg(target_os = "macos")]
fn set_lock_screen(_: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::file_name;

    #[test]
    fn names_files_after_the_image() {
        let name = file_name("/th?id=OHR.GwaliorTemple_EN-US3688152393");
        assert_eq!(name.as_deref(), Some("OHR.GwaliorTemple_EN-US3688152393.jpg"));
        assert_eq!(file_name("/th?id=..\\evil"), None);
        assert_eq!(file_name("/th"), None);
    }
}
