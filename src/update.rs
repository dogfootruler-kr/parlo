//! Updates from this repository's GitHub releases. A new version is downloaded, checked
//! and unpacked in the background; installing it is then only a few renames and a restart.
use crate::{Event, config, engine, send};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/dogfootruler-kr/parlo/releases/latest";
const ASSET: &str = if cfg!(windows) { "parlo-windows-x64.zip" } else { "parlo-macos-arm64.tar.gz" };
/// What the archive must contain.
const PROGRAM: &str = if cfg!(windows) { "parlo.exe" } else { "Parlo.app" };

pub enum State {
    Idle,
    Busy,
    Current,
    /// This version is unpacked and only needs a restart.
    Ready(String),
    Failed(String),
}

/// What an update replaces: the folder parlo.exe is in, or Parlo.app. None for a
/// build run from cargo's target folder, which should stay as it is.
pub fn installed() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    if cfg!(windows) {
        let dir = exe.parent()?;
        (!dir.components().any(|c| c.as_os_str() == "target")).then(|| dir.into())
    } else {
        exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")).map(Into::into)
    }
}

/// On the same drive as the app, so files can be moved rather than copied.
fn work_dir(app: &Path) -> PathBuf {
    if cfg!(windows) { app.join("update") } else { config::data_dir().join("update") }
}

fn staged(app: &Path, version: &str) -> PathBuf {
    work_dir(app).join(format!("new-{version}"))
}

/// Looks for a newer version on its own thread, and gets it ready if there is one.
pub fn check() {
    std::thread::spawn(|| send(Event::UpdateChecked(prepare())));
}

/// Returns the version that is ready to install, or None when this one is the latest.
pub fn prepare() -> Result<Option<String>, String> {
    let app = installed().ok_or("This build runs from the target folder, so it isn't updated")?;
    let offline = |e: ureq::Error| format!("Couldn't check for updates: {e}");
    let release: serde_json::Value = engine::agent(Some(Duration::from_secs(60)))
        .get(LATEST)
        .call()
        .map_err(offline)?
        .body_mut()
        .read_json()
        .map_err(offline)?;
    let tag = release["tag_name"].as_str().unwrap_or_default();
    let latest = parse(tag).ok_or("Couldn't read the latest version's number")?;
    if Some(latest) <= parse(VERSION) {
        return Ok(None);
    }
    let version = format!("{}.{}.{}", latest.0, latest.1, latest.2);
    let ready = staged(&app, &version);
    if ready.join(PROGRAM).exists() {
        return Ok(Some(version)); // from an earlier run that was closed before installing
    }

    let asset = release["assets"].as_array().and_then(|a| a.iter().find(|a| a["name"] == ASSET));
    let (url, sha256) = asset
        .and_then(|a| Some((a["browser_download_url"].as_str()?, a["digest"].as_str()?.strip_prefix("sha256:")?)))
        .ok_or_else(|| format!("Parlo {version} has no download for this computer"))?;
    let write = |e: io::Error| format!("Couldn't save the update: {e}");
    let work = work_dir(&app);
    let _ = fs::remove_dir_all(&work);
    let part = work.join("unpacking");
    fs::create_dir_all(&part).map_err(write)?;
    let archive = work.join(ASSET);
    download(url, sha256, &archive)?;
    unpack(&archive, &part)?;
    let _ = fs::remove_file(&archive);
    if !part.join(PROGRAM).exists() {
        return Err(format!("The update has no {PROGRAM} in it"));
    }
    // Under its final name only once complete, so a half-unpacked one is never installed.
    fs::rename(&part, &ready).map_err(write)?;
    Ok(Some(version))
}

fn download(url: &str, sha256: &str, to: &Path) -> Result<(), String> {
    let failed = |e: &dyn std::fmt::Display| format!("Couldn't download the update: {e}");
    let mut res = engine::agent(Some(Duration::from_secs(30 * 60))).get(url).call().map_err(|e| failed(&e))?;
    let mut body = res.body_mut().with_config().limit(u64::MAX).reader();
    let mut out = fs::File::create(to).map_err(|e| failed(&e))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1 << 18];
    loop {
        let n = body.read(&mut buf).map_err(|e| failed(&e))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(|e| failed(&e))?;
    }
    let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if !got.eq_ignore_ascii_case(sha256) {
        return Err("The downloaded update was damaged".into());
    }
    Ok(())
}

/// Windows and macOS both come with a tar that reads these archives.
fn unpack(archive: &Path, to: &Path) -> Result<(), String> {
    #[cfg(windows)]
    let mut tar = {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let mut tar = Command::new(PathBuf::from(root).join("System32\\tar.exe"));
        std::os::windows::process::CommandExt::creation_flags(&mut tar, engine::CREATE_NO_WINDOW);
        tar
    };
    #[cfg(not(windows))]
    let mut tar = Command::new("/usr/bin/tar");
    tar.arg("-xf").arg(archive).arg("-C").arg(to);
    let status = tar.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("Couldn't unpack the update: {s}")),
        Err(e) => Err(format!("Couldn't unpack the update: {e}")),
    }
}

/// Puts a prepared version in place of this one. The running copy carries on from the
/// files that were moved aside; `cleanup` removes those at the next start.
pub fn install(version: &str) -> Result<(), String> {
    let failed = |e: io::Error| format!("Couldn't install the update: {e}");
    let app = installed().ok_or("This build isn't updated")?;
    let old = work_dir(&app).join("old");
    let _ = fs::remove_dir_all(&old);
    let moves = plan(&staged(&app, version), &app, &old).map_err(failed)?;
    swap(&moves).map_err(failed)
}

/// Starts the installed version, which waits for this one to exit.
pub fn relaunch() -> Result<(), String> {
    let app = installed().ok_or("This build isn't updated")?;
    #[cfg(windows)]
    let mut command = Command::new(app.join(PROGRAM));
    #[cfg(not(windows))]
    let mut command = {
        // The new signature makes the old Accessibility entry useless but still listed as
        // on. Clearing it lets macOS ask again.
        let _ = Command::new("/usr/bin/tccutil").args(["reset", "Accessibility", "app.parlo"]).status();
        let mut open = Command::new("/usr/bin/open");
        open.arg("-n").arg(app).arg("--args");
        open
    };
    command.arg("--updated").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    command.spawn().map(drop).map_err(|e| format!("The update is installed, but Parlo couldn't restart: {e}"))
}

/// Deletes the previous version. Its engines may need a moment to exit first.
pub fn cleanup() {
    let Some(old) = installed().map(|app| work_dir(&app).join("old")).filter(|o| o.exists()) else { return };
    std::thread::spawn(move || {
        for _ in 0..20 {
            if fs::remove_dir_all(&old).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

type Move = (PathBuf, PathBuf);

/// File by file, because Windows can move a file in use but not the folder it is in.
/// Engine files the new version no longer has are moved out too.
#[cfg(windows)]
fn plan(new: &Path, app: &Path, old: &Path) -> io::Result<Vec<Move>> {
    let (mut out, mut into) = (Vec::new(), Vec::new());
    for entry in fs::read_dir(new)? {
        let (from, name) = entry.map(|e| (e.path(), e.file_name()))?;
        let to = app.join(&name);
        if !from.is_dir() {
            if to.exists() {
                out.push((to.clone(), old.join(&name)));
            }
            into.push((from, to));
            continue;
        }
        if to.is_dir() {
            for f in fs::read_dir(&to)? {
                let f = f?;
                out.push((f.path(), old.join(&name).join(f.file_name())));
            }
        }
        for f in fs::read_dir(&from)? {
            let f = f?;
            into.push((f.path(), to.join(f.file_name())));
        }
    }
    out.extend(into);
    Ok(out)
}

#[cfg(not(windows))]
fn plan(new: &Path, app: &Path, old: &Path) -> io::Result<Vec<Move>> {
    Ok(vec![(app.into(), old.join(PROGRAM)), (new.join(PROGRAM), app.into())])
}

/// Does all the moves, or puts everything back.
fn swap(moves: &[Move]) -> io::Result<()> {
    for (i, (from, to)) in moves.iter().enumerate() {
        let made = to.parent().map_or(Ok(()), fs::create_dir_all);
        if let Err(e) = made.and_then(|_| fs::rename(from, to)) {
            for (from, to) in moves[..i].iter().rev() {
                let _ = fs::rename(to, from);
            }
            return Err(e);
        }
    }
    Ok(())
}

fn parse(version: &str) -> Option<(u32, u32, u32)> {
    let mut n = version.strip_prefix('v').unwrap_or(version).split('.').map(|n| n.parse().ok());
    let parsed = (n.next()??, n.next()??, n.next()??);
    n.next().is_none().then_some(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions_as_numbers() {
        assert!(parse("v0.10.0") > parse("0.9.9"));
        assert_eq!(parse("v1.2.3"), parse("1.2.3"));
        assert!(parse(VERSION).is_some());
        for bad in ["", "v1.2", "1.2.3.4", "1.2.x", "../1.2.3"] {
            assert_eq!(parse(bad), None);
        }
    }

    fn put(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("parlo-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[cfg(windows)]
    #[test]
    fn replaces_the_app_and_drops_stale_engine_files() {
        let dir = scratch("swap");
        let (app, new, old) = (dir.clone(), dir.join("update/new"), dir.join("update/old"));
        put(app.join("parlo.exe"), "old");
        put(app.join("speech/a.dll"), "old");
        put(app.join("speech/stale.dll"), "old");
        put(new.join("parlo.exe"), "new");
        put(new.join("speech/a.dll"), "new");
        put(new.join("speech/b.dll"), "new");
        swap(&plan(&new, &app, &old).unwrap()).unwrap();
        let read = |p: &str| fs::read_to_string(app.join(p)).ok();
        assert_eq!(read("parlo.exe").as_deref(), Some("new"));
        assert_eq!(read("speech/a.dll").as_deref(), Some("new"));
        assert_eq!(read("speech/b.dll").as_deref(), Some("new"));
        assert_eq!(read("speech/stale.dll"), None);
        assert_eq!(read("update/old/parlo.exe").as_deref(), Some("old"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn puts_everything_back_when_a_move_fails() {
        let dir = scratch("undo");
        put(dir.join("app"), "old");
        put(dir.join("new"), "new");
        let moves = [
            (dir.join("app"), dir.join("old/app")),
            (dir.join("new"), dir.join("app")),
            (dir.join("missing"), dir.join("elsewhere")),
        ];
        assert!(swap(&moves).is_err());
        assert_eq!(fs::read_to_string(dir.join("app")).unwrap(), "old");
        assert_eq!(fs::read_to_string(dir.join("new")).unwrap(), "new");
        fs::remove_dir_all(dir).unwrap();
    }
}
