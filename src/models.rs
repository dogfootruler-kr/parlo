use crate::{Event, config::data_dir, send};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Speech,
    Translate,
}

pub struct Model {
    pub id: &'static str,
    pub kind: Kind,
    pub name: &'static str,
    pub recommended: bool,
    pub about: &'static str,
    pub stats: &'static str,
    repo: &'static str,
    /// Pinned commit, so the file can't change under us.
    rev: &'static str,
    file: &'static str,
    pub size: u64,
    sha256: &'static str,
}

/// Figures were measured on this PC (RTX 5070): 80 FLEURS recordings per language,
/// language auto-detected. Korean is character error rate, the others word error rate.
pub const MODELS: &[Model] = &[
    Model {
        id: "cohere-2",
        kind: Kind::Speech,
        name: "Cohere Transcribe 2",
        recommended: true,
        about: "Most accurate in Korean, French and English. 14 languages.",
        stats: "Errors: KO 2.5%  FR 3.2%  EN 3.3%   ·   about 0.15 s",
        repo: "handy-computer/cohere-transcribe-2.0-gguf",
        rev: "c5ee570b152bafdede71a08da15a10526d889209",
        file: "cohere-transcribe-2.0-Q4_K_M.gguf",
        size: 1_404_711_296,
        sha256: "27ce7f9d9a69bf00353e8d69a17a4a79f070fad993a3e836ab76514589da8890",
    },
    Model {
        id: "cohere-2-nano",
        kind: Kind::Speech,
        name: "Cohere Transcribe 2 Nano",
        recommended: false,
        about: "Smallest and fastest, still ahead of Whisper. 14 languages.",
        stats: "Errors: KO 3.0%  FR 4.7%  EN 4.7%   ·   about 0.09 s",
        repo: "handy-computer/cohere-transcribe-2.0-nano-gguf",
        rev: "e964315c3683c5c767418452ccce0819f455ac11",
        file: "cohere-transcribe-2.0-nano-Q8_0.gguf",
        size: 527_797_280,
        sha256: "2afb16bce03e75f2c25aefc3dbc0eaba8734a98a6ddb3bba50147d6b6fcbcd89",
    },
    Model {
        id: "qwen3-asr",
        kind: Kind::Speech,
        name: "Qwen3-ASR 1.7B",
        recommended: false,
        about: "Accurate with wider coverage. 30 languages.",
        stats: "Errors: KO 3.0%  FR 4.0%  EN 4.1%   ·   about 0.3 s",
        repo: "handy-computer/Qwen3-ASR-1.7B-gguf",
        rev: "0e0a596e3959c3f3f2ab7d443a5b6f0f4a4bba6f",
        file: "Qwen3-ASR-1.7B-Q5_K_M.gguf",
        size: 1_517_290_464,
        sha256: "034c557fe92ff8fcd9a9c041cbdaad347be0a86a58d3a348f63cf3f0180879d0",
    },
    Model {
        id: "whisper-turbo",
        kind: Kind::Speech,
        name: "Whisper large-v3-turbo",
        recommended: false,
        about: "Widest coverage, 99 languages. Can invent words in silence.",
        stats: "Errors: KO 3.7%  FR 6.1%  EN 5.3%   ·   about 0.17 s",
        repo: "handy-computer/whisper-large-v3-turbo-gguf",
        rev: "18ada752005f5fddef499256f9a458d0b37a203a",
        file: "whisper-large-v3-turbo-Q8_0.gguf",
        size: 886_381_728,
        sha256: "257aa7ec9121c22c167d5e2c49e3e76b4ba0e6e27ebc13074eba0a80f8190220",
    },
    Model {
        id: "hymt3-7b",
        kind: Kind::Translate,
        name: "Hy-MT3 7B",
        recommended: true,
        about: "Natural and accurate. Runs on this PC, with 6 GB of video memory while in use.",
        stats: "A long sentence in about 0.4 s   ·   3.6 s to load after a break",
        repo: "tencent/Hy-MT3-7B-GGUF",
        rev: "4447cb3fa166b0a9b7219fe942a7fa979ac46423",
        file: "Hy-MT3-7B-Q4_K_M.gguf",
        size: 5_145_531_232,
        sha256: "e08a5098918c6615e1a84fbe714637237bfdc832e17761bdde4bb65878eb17c9",
    },
    Model {
        id: "hymt3-1.8b",
        kind: Kind::Translate,
        name: "Hy-MT3 1.8B",
        recommended: false,
        about: "Lighter, with 2 GB of video memory. Makes more mistakes in tone and word choice.",
        stats: "A long sentence in about 0.15 s   ·   1.7 s to load after a break",
        repo: "tencent/Hy-MT3-1.8B-GGUF",
        rev: "02969629feae5b30a9c084179517a5de188f8862",
        file: "Hy-MT3-1.8B-Q4_K_M.gguf",
        size: 1_348_432_160,
        sha256: "bae6e591103654ff43ef0de7d1492f6e6df1f955505f6bb2cc52e86fc399a942",
    },
];

pub fn get(id: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.id == id)
}

impl Model {
    pub fn path(&self) -> PathBuf {
        let dir = data_dir().join("models");
        let _ = fs::create_dir_all(&dir);
        dir.join(self.file)
    }

    pub fn installed(&self) -> bool {
        fs::metadata(self.path()).is_ok_and(|m| m.len() == self.size)
    }

    pub fn remove(&self) {
        let _ = fs::remove_file(self.path());
    }
}

/// Downloads on its own thread, resuming a partial file, and only puts the model
/// in place once its checksum matches.
pub fn download(m: &'static Model, cancel: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let result = fetch(m, &cancel);
        send(Event::DownloadDone(m.id, result));
    });
}

/// Ok(false) means it was cancelled.
fn fetch(m: &'static Model, cancel: &AtomicBool) -> Result<bool, String> {
    let part = m.path().with_extension("part");
    let io = |e: std::io::Error| format!("Couldn't write the model: {e}");
    let mut hash = Sha256::new();
    let mut have = 0u64;
    if let Ok(mut f) = fs::File::open(&part) {
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf).map_err(io)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            have += n as u64;
        }
    }
    if have > m.size {
        let _ = fs::remove_file(&part);
        hash = Sha256::new();
        have = 0;
    }
    if have < m.size {
        let url = format!("https://huggingface.co/{}/resolve/{}/{}", m.repo, m.rev, m.file);
        let agent = crate::engine::agent(None);
        let mut req = agent.get(&url);
        if have > 0 {
            req = req.header("Range", format!("bytes={have}-"));
        }
        let mut res = req.call().map_err(|e| format!("Download failed: {e}"))?;
        if have > 0 && res.status().as_u16() != 206 {
            hash = Sha256::new();
            have = 0;
        }
        let mut options = fs::OpenOptions::new();
        if have > 0 {
            options.append(true);
        } else {
            options.write(true).create(true).truncate(true);
        }
        let mut out = options.open(&part).map_err(io)?;
        let mut body = res.body_mut().with_config().limit(u64::MAX).reader();
        let mut buf = vec![0u8; 1 << 18];
        let mut last = Instant::now();
        loop {
            if cancel.load(Relaxed) {
                return Ok(false); // the partial file stays, so it can resume
            }
            let n = body.read(&mut buf).map_err(|e| format!("Download interrupted: {e}"))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).map_err(io)?;
            hash.update(&buf[..n]);
            have += n as u64;
            if last.elapsed() > Duration::from_millis(150) {
                last = Instant::now();
                send(Event::DownloadProgress(m.id, have));
            }
        }
        out.sync_all().map_err(io)?;
    }
    if have < m.size {
        return Err("Download interrupted. Press Download to resume.".into());
    }
    let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != m.sha256 {
        let _ = fs::remove_file(&part);
        return Err("The downloaded file was damaged. Please try again.".into());
    }
    fs::rename(&part, m.path()).map_err(io)?;
    Ok(true)
}
