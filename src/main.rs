#![windows_subsystem = "windows"]
//! Parlo: press the mic key to dictate into the clipboard, press Ctrl+C+C to translate
//! the selection. It can also set a daily wallpaper. See README.md for how the pieces fit together.

#[cfg_attr(windows, path = "audio_windows.rs")]
#[cfg_attr(target_os = "macos", path = "audio_macos.rs")]
mod audio;
#[cfg_attr(windows, path = "clip_windows.rs")]
#[cfg_attr(target_os = "macos", path = "clip_macos.rs")]
mod clip;
mod config;
mod engine;
#[cfg_attr(windows, path = "input_windows.rs")]
#[cfg_attr(target_os = "macos", path = "input_macos.rs")]
mod input;
mod lang;
mod models;
mod ui;
mod update;
#[cfg(target_os = "macos")]
mod permissions;
mod wallpaper;
mod worker;

use audio::Recorder;
use config::{Config, Hotkey};
use engine::{CURRENT, Engine, Mt, SPEECH, Speech, TRANSLATE, Translate};
use futures::{StreamExt, channel::mpsc};
use gpui::{App, Global, WindowHandle};
use models::{Kind, Model};
use std::{
    collections::HashMap,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};
use wallpaper::{Job, WALLPAPER};

pub enum Event {
    Ready(Instant),
    MicKey,
    CancelDictation,
    Translate(String),
    Settings,
    Quit,
    HotkeyBound(bool),
    HotkeyCaptured(Option<Hotkey>),
    RecordError(String),
    /// What to show in the pill once a dictation is through.
    Transcript(Result<String, String>),
    Translation(u64, Mt),
    DownloadProgress(&'static str, u64),
    DownloadDone(&'static str, Result<bool, String>),
    UpdateChecked(Result<Option<String>, String>),
    WallpaperFailed(String),
}

static EVENTS: OnceLock<mpsc::UnboundedSender<Event>> = OnceLock::new();

/// Hands an event to the UI thread from any thread.
pub fn send(e: Event) {
    if let Some(tx) = EVENTS.get() {
        let _ = tx.unbounded_send(e);
    }
}

pub enum Pill {
    Hidden,
    Recording(Instant),
    Working,
    Done(String),
    Update(String),
    Problem(String),
}

pub struct Popup {
    pub source: String,
    pub from: String,
    pub to: String,
    pub output: String,
    pub finished: bool,
    /// Enter was pressed before the end: copy and close once it's all there.
    pub copy_when_done: bool,
    pub error: Option<String>,
}

pub struct Download {
    pub have: u64,
    pub cancel: Arc<AtomicBool>,
}

/// All app state. The windows only draw it, so they can open late or close early
/// without anything getting out of step.
pub struct Parlo {
    pub cfg: Config,
    pub recorder: Option<Recorder>,
    pub pill: Pill,
    pill_shown: u64,
    pub popup: Option<Popup>,
    pub settings: Option<WindowHandle<ui::settings::Settings>>,
    pub downloads: HashMap<&'static str, Download>,
    pub notice: Option<String>,
    pub hotkey_ok: bool,
    pub capturing: bool,
    pub autostart: bool,
    pub has_deepl_key: bool,
    pub update: update::State,
    last_used: Instant,
}
impl Global for Parlo {}

fn main() {
    let launched = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--worker", kind, model] => return worker::run(kind, model),
        ["--microphone", seconds] => return cli(|| cli_microphone(seconds)),
        ["--transcribe", wav] => return cli(|| cli_transcribe(wav)),
        ["--translate", to, text] => return cli(|| cli_translate(to, text)),
        ["--wallpaper"] => return cli(|| wallpaper::update(true)),
        ["--update"] => return cli(cli_update),
        ["--quit"] => return quit_running(),
        // Started by the version this one replaces, which is about to exit.
        ["--updated"] => {
            let start = Instant::now();
            while already_running() && start.elapsed() < Duration::from_secs(15) {
                std::thread::sleep(Duration::from_millis(50));
            }
            return run(launched);
        }
        _ => {}
    }
    if already_running() {
        #[cfg(windows)]
        return tell_running(input::WM_SHOW);
        #[cfg(not(windows))]
        return tell_running("show");
    }
    run(launched);
}

fn run(launched: Instant) {
    update::cleanup();
    let (tx, mut rx) = mpsc::unbounded();
    let _ = EVENTS.set(tx);
    let cfg = Config::load();
    // Before the UI toolkit starts, so the shortcuts work as early as possible.
    input::start(cfg.hotkey);

    let app = gpui_platform::application().with_quit_mode(gpui::QuitMode::Explicit);
    // A menu bar app: no Dock icon or menu bar of its own.
    #[cfg(target_os = "macos")]
    let app = app.with_windowing(gpui::WindowingRequest::Headless);
    #[cfg(target_os = "macos")]
    app.on_reopen(|cx| ui::settings::open(cx));
    app.run(move |cx| {
        #[cfg(target_os = "macos")]
        {
            // Lives as long as the app; dropping it would remove the icon.
            std::mem::forget(input::tray());
        }
        let first_run = !cfg.first_run_done;
        let no_model = models::get(&cfg.speech_model).is_none_or(|m| !m.installed());
        cx.set_global(Parlo {
            cfg,
            recorder: None,
            pill: Pill::Hidden,
            pill_shown: 0,
            popup: None,
            settings: None,
            downloads: HashMap::new(),
            notice: None,
            hotkey_ok: true,
            capturing: false,
            autostart: config::autostart(),
            has_deepl_key: config::deepl_key().is_some(),
            update: update::State::Idle,
            last_used: Instant::now(),
        });
        if first_run {
            let p = cx.global_mut::<Parlo>();
            p.cfg.first_run_done = true;
            p.cfg.save();
        }
        apply_keep_loaded(cx);
        prime_shaders(cx);
        keep_updated(cx);
        if cx.global::<Parlo>().cfg.daily_wallpaper {
            let _ = WALLPAPER.send(Job::Start);
        }
        #[cfg(target_os = "macos")]
        let blocked = !permissions::accessibility();
        #[cfg(not(target_os = "macos"))]
        let blocked = false;
        if first_run || no_model || blocked {
            ui::settings::open(cx);
        }
        cx.spawn(async move |cx| {
            while let Some(e) = rx.next().await {
                if let Event::Ready(at) = e {
                    log_startup(at - launched, launched.elapsed());
                    continue;
                }
                cx.update(|cx| handle(e, cx));
            }
        })
        .detach();
    });
}

fn handle(e: Event, cx: &mut App) {
    match e {
        Event::Ready(_) => {}
        Event::MicKey => toggle_dictation(cx),
        Event::CancelDictation => {
            // The mic key may have ended the recording just before Esc.
            if cx.global::<Parlo>().recorder.is_some() {
                cancel_dictation(cx);
            }
        }
        Event::Translate(text) => translate(text, cx),
        Event::Settings => ui::settings::open(cx),
        Event::Quit => cx.quit(),
        Event::HotkeyBound(ok) => cx.global_mut::<Parlo>().hotkey_ok = ok,
        Event::HotkeyCaptured(h) => {
            let p = cx.global_mut::<Parlo>();
            p.capturing = false;
            if let Some(h) = h {
                p.cfg.hotkey = h;
                p.cfg.save();
            }
            input::rebind(p.cfg.hotkey);
        }
        Event::RecordError(msg) => {
            // finish() reports the same failure if the key was already pressed again.
            if cx.global_mut::<Parlo>().recorder.take().is_some() {
                show_pill(Pill::Problem(msg), cx);
            }
        }
        Event::Transcript(result) => {
            // A new recording may already be running; don't cover its meter.
            if cx.global::<Parlo>().recorder.is_none() {
                let pill = match result {
                    Ok(message) => Pill::Done(message),
                    Err(e) => Pill::Problem(e),
                };
                show_pill(pill, cx);
            }
        }
        Event::Translation(id, msg) => {
            if CURRENT.load(SeqCst) == id
                && let Some(p) = &mut cx.global_mut::<Parlo>().popup
            {
                match msg {
                    Mt::Piece(s) => p.output += &s,
                    Mt::Done => {
                        p.finished = true;
                        if p.copy_when_done {
                            close_popup(true, cx);
                        }
                    }
                    Mt::Error(e) => {
                        p.finished = true;
                        p.error = Some(e);
                    }
                }
            }
        }
        Event::DownloadProgress(id, have) => {
            if let Some(d) = cx.global_mut::<Parlo>().downloads.get_mut(id) {
                d.have = have;
            }
        }
        Event::DownloadDone(id, result) => {
            let p = cx.global_mut::<Parlo>();
            p.downloads.remove(id);
            match result {
                Ok(true) => {
                    // Use it straight away if the chosen model isn't available.
                    let m = models::get(id).unwrap();
                    let chosen = p.chosen(m.kind);
                    if models::get(chosen).is_some_and(|c| !c.installed()) {
                        p.choose(m.kind, id);
                    }
                    p.notice = None;
                }
                Ok(false) => {}
                Err(e) => p.notice = Some(e),
            }
        }
        Event::UpdateChecked(result) => update_checked(result, cx),
        Event::WallpaperFailed(e) => cx.global_mut::<Parlo>().notice = Some(e),
    }
}

impl Parlo {
    pub fn chosen(&self, kind: Kind) -> &str {
        match kind {
            Kind::Speech => &self.cfg.speech_model,
            Kind::Translate => &self.cfg.translate_model,
        }
    }

    pub fn choose(&mut self, kind: Kind, id: &str) {
        match kind {
            Kind::Speech => {
                self.cfg.speech_model = id.into();
                let _ = SPEECH.send(Speech::Unload);
            }
            Kind::Translate => {
                self.cfg.translate_model = id.into();
                let _ = TRANSLATE.send(Translate::Unload);
            }
        }
        self.cfg.save();
    }
}

/// Loads both models now if they are meant to stay ready.
pub fn apply_keep_loaded(cx: &App) {
    let cfg = &cx.global::<Parlo>().cfg;
    engine::KEEP.store(cfg.keep_loaded, SeqCst);
    if cfg.keep_loaded {
        let path = |id: &str| models::get(id).filter(|m| m.installed()).map(Model::path);
        if let Some(m) = path(&cfg.speech_model) {
            let _ = SPEECH.send(Speech::Warm(m));
        }
        if let Some(m) = path(&cfg.translate_model) {
            let _ = TRANSLATE.send(Translate::Warm(m));
        }
    }
}

/// After an update of Parlo or the GPU driver, the first run of each engine spends
/// several seconds compiling shaders. Do that in the background, once things are quiet.
fn prime_shaders(cx: &mut App) {
    let cfg = &cx.global::<Parlo>().cfg;
    let key = config::shader_key(&format!("{} {}", cfg.speech_model, cfg.translate_model));
    let file = config::data_dir().join("shaders.txt");
    if std::fs::read_to_string(&file).is_ok_and(|k| k == key) {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(10)).await;
        cx.update(|cx| {
            let cfg = &cx.global::<Parlo>().cfg;
            let path = |id: &str| models::get(id).filter(|m| m.installed()).map(Model::path);
            if let Some(m) = path(&cfg.speech_model) {
                let _ = SPEECH.send(Speech::Prime(m));
            }
            if let Some(m) = path(&cfg.translate_model) {
                let _ = TRANSLATE.send(Translate::Prime(m));
            }
        });
        let _ = std::fs::write(file, key);
    })
    .detach();
}

pub fn start_download(m: &'static Model, cx: &mut App) {
    let cancel = Arc::new(AtomicBool::new(false));
    let p = cx.global_mut::<Parlo>();
    p.notice = None;
    p.downloads.insert(m.id, Download { have: 0, cancel: cancel.clone() });
    models::download(m, cancel);
}

// ---------------------------------------------------------------- updates

const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// As long as the engines are kept, so a restart never costs a loaded model.
const QUIET: Duration = Duration::from_secs(20 * 60);

/// Looks for a new version shortly after starting and then every few hours. On Windows
/// it is installed once Parlo hasn't been used for a while. On macOS it waits for a click
/// in Settings.
fn keep_updated(cx: &mut App) {
    if update::installed().is_none() {
        return;
    }
    cx.spawn(async move |cx| {
        let mut checked: Option<Instant> = None;
        loop {
            cx.background_executor().timer(Duration::from_secs(60)).await;
            cx.update(|cx| {
                let p = cx.global::<Parlo>();
                if !p.cfg.auto_update {
                    return;
                }
                if matches!(p.update, update::State::Ready(_)) {
                    if cfg!(windows) && is_quiet(cx) {
                        install_update(cx);
                    }
                } else if checked.is_none_or(|c| c.elapsed() > CHECK_EVERY) {
                    checked = Some(Instant::now());
                    check_for_update(cx);
                }
            });
        }
    })
    .detach();
}

fn is_quiet(cx: &mut App) -> bool {
    let p = cx.global::<Parlo>();
    p.recorder.is_none()
        && matches!(p.pill, Pill::Hidden)
        && p.popup.is_none()
        && p.downloads.is_empty()
        && p.last_used.elapsed() > QUIET
        && !settings_open(cx)
}

fn settings_open(cx: &mut App) -> bool {
    cx.global::<Parlo>().settings.is_some_and(|h| h.update(cx, |_, _, _| ()).is_ok())
}

pub fn check_for_update(cx: &mut App) {
    let p = cx.global_mut::<Parlo>();
    if !matches!(p.update, update::State::Busy) {
        p.update = update::State::Busy;
        update::check();
    }
}

fn update_checked(result: Result<Option<String>, String>, cx: &mut App) {
    let p = cx.global_mut::<Parlo>();
    p.update = match result {
        Ok(Some(version)) => update::State::Ready(version),
        Ok(None) => update::State::Current,
        Err(e) => update::State::Failed(e),
    };
    if cfg!(target_os = "macos")
        && let update::State::Ready(version) = &p.update
        && matches!(p.pill, Pill::Hidden)
    {
        let text = format!("Parlo {version} is ready to install in Settings");
        if !settings_open(cx) {
            show_pill(Pill::Update(text), cx);
        }
    }
}

pub fn install_update(cx: &mut App) {
    let p = cx.global_mut::<Parlo>();
    let update::State::Ready(version) = &p.update else { return };
    match update::install(version).and_then(|_| update::relaunch()) {
        Ok(()) => quit_running(),
        Err(e) => p.update = update::State::Failed(e),
    }
}

// ---------------------------------------------------------------- dictation

/// How long an app gets to read the clipboard after Ctrl+V. Too short, and a slow one
/// pastes what was in there before.
const PASTE_TIME: Duration = Duration::from_millis(800);

fn toggle_dictation(cx: &mut App) {
    let p = cx.global_mut::<Parlo>();
    p.last_used = Instant::now();
    let model = models::get(&p.cfg.speech_model).filter(|m| m.installed());
    let Some(model) = model else {
        p.notice = Some("Download a speech model to start dictating.".into());
        return ui::settings::open(cx);
    };
    let Some(recorder) = p.recorder.take() else {
        // Without the permission macOS records silence rather than failing.
        #[cfg(target_os = "macos")]
        match permissions::microphone() {
            permissions::Mic::Allowed => {}
            permissions::Mic::NotAsked => {
                permissions::ask_microphone();
                return show_pill(Pill::Problem("Allow the microphone, then try again".into()), cx);
            }
            permissions::Mic::Denied => {
                show_pill(Pill::Problem("Parlo isn’t allowed to use the microphone".into()), cx);
                return ui::settings::open(cx);
            }
        }
        // Record first, then load the model while the user is talking.
        p.recorder = Some(Recorder::start(|e| send(Event::RecordError(e))));
        let _ = SPEECH.send(Speech::Warm(model.path()));
        return show_pill(Pill::Recording(Instant::now()), cx);
    };
    let paste_into = p.cfg.auto_paste.then(input::foreground);
    let keep = p.cfg.keep_in_clipboard;
    let _ = SPEECH.send(Speech::Run {
        model: model.path(),
        audio: Box::new(move || recorder.finish()),
        clean: p.cfg.remove_fillers,
        done: Box::new(move |result| {
            let text = match result {
                Ok(t) if t.is_empty() => return send(Event::Transcript(Err("Didn't catch any speech".into()))),
                Ok(t) => t,
                Err(e) => return send(Event::Transcript(Err(e))),
            };
            let before = if paste_into.is_some() && !keep { clip::save() } else { None };
            let written = if before.is_some() { clip::write_private(&text) } else { clip::write(&text) };
            if !written {
                return send(Event::Transcript(Err("Another app is blocking the clipboard".into())));
            }
            let copied = Event::Transcript(Ok(format!("Copied: {text}")));
            let Some(window) = paste_into else { return send(copied) };
            let Some(before) = before else {
                send(copied);
                input::paste(window);
                return;
            };
            // Without a paste the clipboard is the only place the text is, so leave it there.
            if !input::paste(window) {
                return send(copied);
            }
            send(Event::Transcript(Ok(format!("Pasted: {text}"))));
            // The app reads the clipboard in its own time, and nothing tells when it has.
            std::thread::sleep(PASTE_TIME);
            clip::restore(before, &text);
        }),
    });
    show_pill(Pill::Working, cx);
}

pub fn cancel_dictation(cx: &mut App) {
    cx.global_mut::<Parlo>().recorder = None;
    show_pill(Pill::Hidden, cx);
}

fn show_pill(pill: Pill, cx: &mut App) {
    let p = cx.global_mut::<Parlo>();
    let was_hidden = matches!(p.pill, Pill::Hidden);
    let linger = match pill {
        Pill::Done(_) => Some(1600),
        Pill::Update(_) | Pill::Problem(_) => Some(3500),
        _ => None,
    };
    let visible = !matches!(pill, Pill::Hidden);
    input::esc_cancels(matches!(pill, Pill::Recording(_)));
    p.pill = pill;
    p.pill_shown += 1;
    let shown = p.pill_shown;
    if was_hidden && visible {
        ui::pill::open(cx);
    }
    if let Some(ms) = linger {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_millis(ms)).await;
            cx.update(|cx| {
                if cx.global::<Parlo>().pill_shown == shown {
                    cx.global_mut::<Parlo>().pill = Pill::Hidden;
                }
            });
        })
        .detach();
    }
}

// ---------------------------------------------------------------- translation

pub const DEEPL: &str = "deepl";

fn translate(text: String, cx: &mut App) {
    let p = cx.global_mut::<Parlo>();
    p.last_used = Instant::now();
    let ready = match p.cfg.translate_model.as_str() {
        DEEPL => p.has_deepl_key,
        id => models::get(id).is_some_and(Model::installed),
    };
    if !ready {
        p.notice = Some("Download a translation model, or add a DeepL key.".into());
        return ui::settings::open(cx);
    }
    let from = lang::detect(&text, &p.cfg.languages);
    let to = p.cfg.target_for(&from);
    let was_open = p.popup.is_some();
    p.popup = Some(Popup {
        source: text.trim().to_string(),
        from,
        to,
        output: String::new(),
        finished: false,
        copy_when_done: false,
        error: None,
    });
    run_translation(cx);
    if !was_open {
        ui::popup::open(cx);
    }
}

/// Picks another target language for the open popup, and remembers it.
pub fn retarget(to: String, cx: &mut App) {
    let p = cx.global_mut::<Parlo>();
    let Some(popup) = &mut p.popup else { return };
    if popup.to == to {
        return;
    }
    popup.to = to.clone();
    popup.output.clear();
    popup.finished = false;
    popup.error = None;
    p.cfg.targets.insert(popup.from.clone(), to);
    p.cfg.save();
    run_translation(cx);
}

fn run_translation(cx: &mut App) {
    let p = cx.global::<Parlo>();
    let Some(popup) = &p.popup else { return };
    let engine = match p.cfg.translate_model.as_str() {
        DEEPL => Engine::DeepL(config::deepl_key().unwrap_or_default()),
        id => Engine::Local(models::get(id).unwrap_or(&models::MODELS[4]).path()),
    };
    let id = CURRENT.fetch_add(1, SeqCst) + 1;
    let _ = TRANSLATE.send(Translate::Run {
        id,
        engine,
        text: popup.source.clone(),
        target: popup.to.clone(),
        sink: Box::new(move |m| send(Event::Translation(id, m))),
    });
}

pub fn close_popup(copy: bool, cx: &mut App) {
    if copy
        && let Some(p) = &mut cx.global_mut::<Parlo>().popup
        && !p.finished
    {
        p.copy_when_done = true;
        return;
    }
    CURRENT.fetch_add(1, SeqCst); // stops any translation still running
    if let Some(popup) = cx.global_mut::<Parlo>().popup.take()
        && copy
        && !popup.output.is_empty()
    {
        clip::write(&popup.output);
    }
    // Give the keyboard back to the app the text came from.
    #[cfg(target_os = "macos")]
    if !settings_open(cx) {
        cx.hide();
    }
}

// ---------------------------------------------------------------- process plumbing

#[cfg(windows)]
fn already_running() -> bool {
    use windows::{
        Win32::{Foundation::*, System::Threading::CreateMutexW},
        core::w,
    };
    unsafe {
        // The handle is left open on purpose: it marks this instance until exit.
        let mutex = CreateMutexW(None, false, w!("Local\\ParloSingleInstance"));
        let taken = GetLastError() == ERROR_ALREADY_EXISTS;
        if taken && let Ok(m) = mutex {
            let _ = CloseHandle(m); // or it would outlive the copy that owns it
        }
        taken
    }
}

#[cfg(windows)]
fn tell_running(msg: u32) {
    use windows::Win32::{Foundation::*, UI::WindowsAndMessaging::*};
    unsafe {
        if let Ok(hwnd) = FindWindowW(input::CLASS, None) {
            // Lets the running copy bring its window to the front.
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(not(windows))]
fn socket() -> std::path::PathBuf {
    config::data_dir().join("parlo.sock")
}

/// A socket in the data folder marks the running copy, and takes "show" and "quit".
#[cfg(not(windows))]
fn already_running() -> bool {
    use std::{io::BufRead, os::unix::net::*};
    if UnixStream::connect(socket()).is_ok() {
        return true;
    }
    let _ = std::fs::remove_file(socket()); // left by a crash
    let Ok(listener) = UnixListener::bind(socket()) else { return false };
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut line = String::new();
            let _ = std::io::BufReader::new(stream).read_line(&mut line);
            match line.trim() {
                "show" => send(Event::Settings),
                "quit" => send(Event::Quit),
                _ => {}
            }
        }
    });
    false
}

#[cfg(not(windows))]
fn tell_running(msg: &str) {
    use std::io::Write;
    if let Ok(mut s) = std::os::unix::net::UnixStream::connect(socket()) {
        let _ = writeln!(s, "{msg}");
    }
}

/// Ends the running copy, which may be this one, and takes its tray icon away.
fn quit_running() {
    #[cfg(windows)]
    tell_running(windows::Win32::UI::WindowsAndMessaging::WM_CLOSE);
    #[cfg(not(windows))]
    tell_running("quit");
}

/// Keeps the last launch time, so slow starts can be noticed.
fn log_startup(shortcuts: Duration, ui: Duration) {
    let line = format!(
        "shortcuts and tray ready after {} ms, windows ready after {} ms\n",
        shortcuts.as_millis(),
        ui.as_millis()
    );
    let _ = std::fs::write(config::data_dir().join("startup.log"), line);
}

// ---------------------------------------------------------------- command line
// `parlo --update` installs the latest release without restarting a running copy.
// `parlo --wallpaper` applies today's image once.
// `parlo --transcribe file.wav` and `parlo --translate fr "text"` run the same engines
// without the UI, for scripts and for testing. Pipe the output: it's a windowed app.

fn cli(f: impl FnOnce() -> Result<(), String>) {
    if let Err(e) = f() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn cli_update() -> Result<(), String> {
    match update::prepare()? {
        Some(version) => {
            update::install(&version)?;
            println!("Updated from {} to {version}. Restart Parlo to use it.", update::VERSION);
        }
        None => println!("Parlo {} is up to date", update::VERSION),
    }
    Ok(())
}

/// `parlo --microphone 5`: records, then reports the level and what was heard.
fn cli_microphone(seconds: &str) -> Result<(), String> {
    let seconds = seconds.parse::<f32>().map_err(|e| e.to_string())?;
    let recorder = Recorder::start(|_| {});
    std::thread::sleep(Duration::from_secs_f32(seconds));
    let pcm = recorder.finish()?;
    let rms = (pcm.iter().map(|x| x * x).sum::<f32>() / pcm.len().max(1) as f32).sqrt();
    let peak = pcm.iter().fold(0f32, |m, x| m.max(x.abs()));
    println!(
        "{:.2} s captured, average {:.1} dB, peak {:.1} dB",
        pcm.len() as f32 / audio::RATE as f32,
        20.0 * rms.max(1e-9).log10(),
        20.0 * peak.max(1e-9).log10()
    );
    transcribe_and_print(pcm)
}

fn cli_transcribe(path: &str) -> Result<(), String> {
    transcribe_and_print(read_wav(&std::fs::read(path).map_err(|e| e.to_string())?)?)
}

fn transcribe_and_print(pcm: Vec<f32>) -> Result<(), String> {
    let cfg = Config::load();
    let model = models::get(&cfg.speech_model).ok_or("no speech model")?;
    // Twice: the first figure includes loading the model, the second doesn't.
    for label in ["cold", "warm"] {
        let pcm = pcm.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let start = Instant::now();
        let _ = SPEECH.send(Speech::Run {
            model: model.path(),
            audio: Box::new(move || Ok(pcm)),
            clean: cfg.remove_fillers,
            done: Box::new(move |r| drop(tx.send(r))),
        });
        let text = rx.recv().map_err(|e| e.to_string())??;
        println!("[{label} {} ms] {text}", start.elapsed().as_millis());
    }
    let _ = SPEECH.send(Speech::Unload);
    Ok(())
}

fn cli_translate(to: &str, text: &str) -> Result<(), String> {
    let cfg = Config::load();
    println!("detected: {}", lang::detect(text, &cfg.languages));
    for label in ["cold", "warm"] {
        let engine = match cfg.translate_model.as_str() {
            DEEPL => Engine::DeepL(config::deepl_key().ok_or("no DeepL key")?),
            id => Engine::Local(models::get(id).ok_or("no translation model")?.path()),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let start = Instant::now();
        let id = CURRENT.fetch_add(1, SeqCst) + 1;
        let _ = TRANSLATE.send(Translate::Run {
            id,
            engine,
            text: text.into(),
            target: to.into(),
            sink: Box::new(move |m| drop(tx.send(m))),
        });
        let (mut out, mut first) = (String::new(), None);
        for m in rx {
            match m {
                Mt::Piece(s) => {
                    first.get_or_insert(start.elapsed().as_millis());
                    out += &s;
                }
                Mt::Done => break,
                Mt::Error(e) => return Err(e),
            }
        }
        let first = first.unwrap_or_default();
        println!("[{label} first {first} ms, all {} ms] {out}", start.elapsed().as_millis());
    }
    let _ = TRANSLATE.send(Translate::Unload);
    Ok(())
}

/// Reads 16 kHz mono WAV, 16-bit or float.
fn read_wav(b: &[u8]) -> Result<Vec<f32>, String> {
    let u16_at = |i: usize| b.get(i..i + 2).map(|x| u16::from_le_bytes([x[0], x[1]]));
    let u32_at = |i: usize| b.get(i..i + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()));
    let (mut at, mut float) = (12, false);
    while let (Some(id), Some(len)) = (b.get(at..at + 4), u32_at(at + 4)) {
        let body = at + 8;
        if id == b"fmt " {
            if u16_at(body + 2) != Some(1) || u32_at(body + 4) != Some(audio::RATE as u32) {
                return Err("the file must be 16 kHz mono WAV".into());
            }
            float = u16_at(body + 14) == Some(32);
        } else if id == b"data" {
            let data = &b[body..b.len().min(body + len as usize)];
            return Ok(if float {
                data.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect()
            } else {
                data.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect()
            });
        }
        at = body + len as usize + (len as usize & 1);
    }
    Err("not a WAV file".into())
}
