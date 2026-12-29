//! Parent side of the engines: one thread each, owning at most one worker process
//! that starts on demand and is dropped after 20 idle minutes.
use crate::{
    lang,
    worker::{read_frame, write_frame},
};
use std::{
    io::{BufReader, BufWriter},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        LazyLock,
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    time::Duration,
};

/// Keeps workers alive however long they sit idle.
pub static KEEP: AtomicBool = AtomicBool::new(false);
const IDLE: Duration = Duration::from_secs(if cfg!(feature = "loopback") { 5 } else { 20 * 60 });
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn agent(timeout: Option<Duration>) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    // The system's own TLS and certificates.
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(timeout)
        .build()
        .into()
}

struct Worker {
    child: Child,
    input: BufWriter<ChildStdin>,
    output: BufReader<ChildStdout>,
    model: PathBuf,
}

impl Worker {
    fn spawn(kind: &str, model: &Path) -> Result<Self, String> {
        let fail = |e: std::io::Error| format!("Couldn't start the {kind} engine: {e}");
        let exe = std::env::current_exe().map_err(fail)?;
        let mut command = Command::new(exe);
        command
            .args(["--worker", kind])
            .arg(model)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
        let mut child = command.spawn().map_err(fail)?;
        Ok(Self {
            input: BufWriter::with_capacity(1 << 16, child.stdin.take().unwrap()),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
            model: model.into(),
        })
    }

    /// Next frame that isn't the "ready" notice.
    fn next(&mut self) -> Result<(u8, Vec<u8>), String> {
        loop {
            let f = read_frame(&mut self.output).map_err(|_| "The engine stopped".to_string())?;
            if f.0 != b'R' {
                return Ok(f);
            }
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ensure<'a>(
    slot: &'a mut Option<Worker>,
    kind: &str,
    model: &Path,
) -> Result<&'a mut Worker, String> {
    let alive = slot
        .as_mut()
        .is_some_and(|w| w.model == model && matches!(w.child.try_wait(), Ok(None)));
    if !alive {
        *slot = None; // free the old model's memory before loading the next
        *slot = Some(Worker::spawn(kind, model)?);
    }
    Ok(slot.as_mut().unwrap())
}

/// Starts a worker just long enough to fill the GPU driver's shader cache.
fn prime(slot: &mut Option<Worker>, kind: &str, model: &Path) {
    if slot.is_none() {
        if let Ok(w) = ensure(slot, kind, model) {
            let _ = read_frame(&mut w.output); // "ready" comes after the warm-up run
        }
        if !KEEP.load(SeqCst) {
            *slot = None;
        }
    }
}

/// Waits for work, letting go of the worker once it has sat idle.
fn next_job<T>(rx: &Receiver<T>, slot: &mut Option<Worker>) -> Option<T> {
    while slot.is_some() {
        match rx.recv_timeout(IDLE) {
            Ok(j) => return Some(j),
            Err(RecvTimeoutError::Timeout) if KEEP.load(SeqCst) => {}
            Err(RecvTimeoutError::Timeout) => *slot = None,
            Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
    rx.recv().ok()
}

// ---------------------------------------------------------------- speech

pub enum Speech {
    Warm(PathBuf),
    Prime(PathBuf),
    Run {
        model: PathBuf,
        audio: Box<dyn FnOnce() -> Result<Vec<f32>, String> + Send>,
        clean: bool,
        done: Box<dyn FnOnce(Result<String, String>) + Send>,
    },
    Unload,
}

pub static SPEECH: LazyLock<Sender<Speech>> = LazyLock::new(|| {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut slot = None;
        while let Some(job) = next_job(&rx, &mut slot) {
            match job {
                Speech::Warm(m) => {
                    let _ = ensure(&mut slot, "speech", &m);
                }
                Speech::Prime(m) => prime(&mut slot, "speech", &m),
                Speech::Unload => slot = None,
                Speech::Run { model, audio, clean, done } => done(audio().and_then(|pcm| {
                    // Under a quarter second is an accidental double press.
                    if pcm.len() < crate::audio::RATE / 4 {
                        return Ok(String::new());
                    }
                    // Even a quiet room is far louder than -70 dB.
                    if pcm.iter().all(|s| s.abs() < 3e-4) {
                        return Err("Your microphone is silent. Is it muted?".into());
                    }
                    let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
                    transcribe(&mut slot, &model, &bytes, clean).or_else(|_| {
                        // The GPU driver may have reset under an old worker: retry once.
                        slot = None;
                        transcribe(&mut slot, &model, &bytes, clean)
                    })
                })),
            }
        }
    });
    tx
});

fn transcribe(
    slot: &mut Option<Worker>,
    model: &Path,
    pcm: &[u8],
    clean: bool,
) -> Result<String, String> {
    let w = ensure(slot, "speech", model)?;
    // A failed write means the worker died; its last frame says why.
    let _ = write_frame(&mut w.input, if clean { b'C' } else { b'V' }, pcm);
    match w.next()? {
        (b'D', t) => Ok(String::from_utf8_lossy(&t).into_owned()),
        (_, e) => Err(String::from_utf8_lossy(&e).into_owned()),
    }
}

// ---------------------------------------------------------------- translation

pub enum Mt {
    Piece(String),
    Done,
    Error(String),
}

pub enum Engine {
    Local(PathBuf),
    DeepL(String),
}

pub enum Translate {
    Warm(PathBuf),
    Prime(PathBuf),
    Run { id: u64, engine: Engine, text: String, target: String, sink: Box<dyn Fn(Mt) + Send> },
    Unload,
}

/// Newest request. Anything older stops as soon as it notices.
pub static CURRENT: AtomicU64 = AtomicU64::new(0);

pub static TRANSLATE: LazyLock<Sender<Translate>> = LazyLock::new(|| {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut slot = None;
        while let Some(job) = next_job(&rx, &mut slot) {
            let (id, engine, text, target, sink) = match job {
                Translate::Run { id, engine, text, target, sink } => (id, engine, text, target, sink),
                Translate::Warm(m) => {
                    let _ = ensure(&mut slot, "translate", &m);
                    continue;
                }
                Translate::Prime(m) => {
                    prime(&mut slot, "translate", &m);
                    continue;
                }
                Translate::Unload => {
                    slot = None;
                    continue;
                }
            };
            if CURRENT.load(SeqCst) != id {
                continue;
            }
            let result = match engine {
                Engine::DeepL(key) => deepl(&key, &text, &target).map(|t| sink(Mt::Piece(t))),
                Engine::Local(model) => {
                    let mut started = false;
                    let go = |slot: &mut Option<Worker>, started: &mut bool| {
                        local(slot, &model, id, &text, &target, &sink, started)
                    };
                    match go(&mut slot, &mut started) {
                        // Retry once on a fresh worker, unless text is already on screen.
                        Err(_) if !started => {
                            slot = None;
                            go(&mut slot, &mut started)
                        }
                        r => r,
                    }
                }
            };
            sink(result.map_or_else(Mt::Error, |_| Mt::Done));
        }
    });
    tx
});

fn local(
    slot: &mut Option<Worker>,
    model: &Path,
    id: u64,
    text: &str,
    target: &str,
    sink: &dyn Fn(Mt),
    started: &mut bool,
) -> Result<(), String> {
    let w = ensure(slot, "translate", model)?;
    for (part, gap) in split(text, 1500) {
        let request = format!("{}\0{part}", lang::name(target));
        let _ = write_frame(&mut w.input, b'T', request.as_bytes());
        let mut cancelled = false;
        loop {
            match w.next()? {
                (b'P', p) => {
                    *started = true;
                    if CURRENT.load(SeqCst) == id {
                        sink(Mt::Piece(String::from_utf8_lossy(&p).into_owned()));
                    } else if !cancelled {
                        cancelled = true;
                        let _ = write_frame(&mut w.input, b'X', &[]);
                    }
                }
                (b'D', _) => break,
                (_, e) => return Err(String::from_utf8_lossy(&e).into_owned()),
            }
        }
        if CURRENT.load(SeqCst) != id {
            return Ok(());
        }
        if !gap.is_empty() {
            sink(Mt::Piece(gap.to_string()));
        }
    }
    Ok(())
}

/// Splits long text into pieces the model handles well, preferring paragraph, then
/// line, then sentence, then word breaks. Returns (piece, whitespace that followed it).
fn split(text: &str, max: usize) -> Vec<(&str, &str)> {
    let mut rest = text.trim();
    let mut out = Vec::new();
    while !rest.is_empty() {
        let Some((limit, _)) = rest.char_indices().nth(max) else {
            out.push((rest, ""));
            break;
        };
        let head = &rest[..limit];
        let floor = head.char_indices().nth(max / 3).map_or(0, |c| c.0);
        let cut = ["\n\n", "\r\n\r\n", "\n", ". ", "? ", "! ", "。", " "]
            .iter()
            .find_map(|s| head.rfind(s).map(|i| i + s.len()).filter(|i| *i > floor))
            .unwrap_or(limit);
        let piece = rest[..cut].trim_end();
        let next = rest[cut..].trim_start();
        out.push((piece, &rest[piece.len()..rest.len() - next.len()]));
        rest = next;
    }
    out
}

fn deepl(key: &str, text: &str, target: &str) -> Result<String, String> {
    static AGENT: LazyLock<ureq::Agent> =
        LazyLock::new(|| agent(Some(Duration::from_secs(20))));
    let host = if key.ends_with(":fx") { "api-free.deepl.com" } else { "api.deepl.com" };
    let body = serde_json::json!({ "text": [text], "target_lang": lang::deepl(target) });
    let mut res = AGENT
        .post(format!("https://{host}/v2/translate"))
        .header("Authorization", format!("DeepL-Auth-Key {key}"))
        .send_json(body)
        .map_err(|e| match e {
            ureq::Error::StatusCode(403) => "DeepL rejected the API key".to_string(),
            ureq::Error::StatusCode(456) => "Your DeepL quota is used up".to_string(),
            ureq::Error::StatusCode(429) => "DeepL is busy, try again in a moment".to_string(),
            e => format!("Couldn't reach DeepL: {e}"),
        })?;
    let v: serde_json::Value = res.body_mut().read_json().map_err(|e| e.to_string())?;
    v["translations"][0]["text"]
        .as_str()
        .map(String::from)
        .ok_or_else(|| "DeepL sent an unexpected reply".into())
}

#[cfg(test)]
mod tests {
    use super::{deepl, split};

    #[test]
    #[ignore = "needs internet"]
    fn deepl_rejects_a_bad_key() {
        let reply = deepl("00000000-1111-2222-3333-444444444444:fx", "Good morning", "fr");
        assert_eq!(reply.unwrap_err(), "DeepL rejected the API key");
    }

    #[test]
    fn split_loses_nothing() {
        let t = "First one. Second one!\n\nThird 안녕하세요 paragraph here. ".repeat(40);
        let parts = split(&t, 100);
        assert!(parts.len() > 5 && parts.iter().all(|p| p.0.chars().count() <= 100));
        let joined: String = parts.iter().map(|p| format!("{}{}", p.0, p.1)).collect();
        assert_eq!(joined, t.trim());
        assert_eq!(split(&"가".repeat(250), 100).len(), 3);
        assert!(split("  ", 100).is_empty());
    }
}
