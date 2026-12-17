//! Child-process side. Parlo starts itself as `parlo --worker speech|translate <model>`
//! and talks over stdin/stdout in frames of [tag][u32 length][bytes]. Keeping the
//! engines out of the main process means a driver crash can't take the app down, the
//! two engines' clashing ggml DLLs never meet, and exiting gives back all the memory.
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering::SeqCst},
        mpsc,
    },
};

pub fn write_frame(w: &mut impl Write, tag: u8, data: &[u8]) -> io::Result<()> {
    w.write_all(&[tag])?;
    w.write_all(&(data.len() as u32).to_le_bytes())?;
    w.write_all(data)?;
    w.flush()
}

pub fn read_frame(r: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head)?;
    let mut data = vec![0; u32::from_le_bytes(head[1..].try_into().unwrap()) as usize];
    r.read_exact(&mut data)?;
    Ok((head[0], data))
}

pub fn run(kind: &str, model: &str) {
    trace("start");
    let mut out = io::stdout().lock();
    let result = match kind {
        "speech" => speech(model, &mut out),
        _ => translate(model, &mut out),
    };
    if let Err(e) = result {
        let _ = write_frame(&mut out, b'E', e.as_bytes());
    }
}

/// Set PARLO_TRACE to see where an engine's start-up time goes.
fn trace(step: &str) {
    static START: std::sync::LazyLock<Option<std::time::Instant>> =
        std::sync::LazyLock::new(|| std::env::var_os("PARLO_TRACE").map(|_| std::time::Instant::now()));
    if let Some(t) = *START {
        eprintln!("{:6} ms  {step}", t.elapsed().as_millis());
    }
}

fn engine_dir(name: &str) -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.parent().unwrap_or(Path::new(".")).join(name)
}

#[cfg(windows)]
type Lib = libloading::os::windows::Library;
#[cfg(not(windows))]
type Lib = libloading::Library;

/// The library file for a name like "llama": llama.dll, or on macOS the dylib the
/// install script put there (libllama.1.dylib from llama.cpp, libtranscribe.dylib).
fn lib_file(dir: &Path, name: &str) -> String {
    if cfg!(windows) {
        return format!("{name}.dll");
    }
    let versioned = format!("lib{name}.1.dylib");
    if dir.join(&versioned).exists() { versioned } else { format!("lib{name}.dylib") }
}

#[cfg(not(windows))]
fn load(dir: &Path, name: &str) -> Result<Lib, String> {
    let dll = lib_file(dir, name);
    // The dylibs find each other through @loader_path, so an absolute path is enough.
    unsafe { Lib::new(dir.join(&dll)) }.map_err(|e| format!("Couldn't load {dll}: {e}"))
}

#[cfg(windows)]
fn load(dir: &Path, name: &str) -> Result<Lib, String> {
    use std::os::windows::ffi::OsStrExt;
    const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 8;
    let dll = &lib_file(dir, name);
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        // So the CPU backend finds the runtime DLLs that sit beside it.
        let _ = windows::Win32::System::LibraryLoader::SetDllDirectoryW(windows::core::PCWSTR(
            wide.as_ptr(),
        ));
        Lib::load_with_flags(dir.join(dll), LOAD_WITH_ALTERED_SEARCH_PATH)
            .map_err(|e| format!("Couldn't load {dll}: {e}"))
    }
}

macro_rules! sym {
    ($lib:expr, $name:literal, $t:ty) => {
        *unsafe { $lib.get::<$t>(concat!($name, "\0").as_bytes()) }.map_err(|e| e.to_string())?
    };
}

type P = *mut c_void;
type LogCb = unsafe extern "C" fn(c_int, *const c_char, P);
unsafe extern "C" fn quiet(_: c_int, _: *const c_char, _: P) {}

// ---------------------------------------------------------------- speech

// Layouts from transcribe.cpp v0.6.0, include/transcribe.h.
#[repr(C)]
struct TLoad {
    struct_size: u64,
    backend: u32,
    device: *const c_void,
    no_mmap: bool,
    metadata_only: bool,
}

#[repr(C)]
struct TRun {
    struct_size: u64,
    task: u32,
    timestamps: u32,
    pnc: u32,
    itn: u32,
    diarize: u32,
    language: *const c_char,
    target_language: *const c_char,
    keep_special_tags: bool,
    family: *const c_void,
    spec_k_drafts: i32,
    vocabulary: *const *const c_char,
    n_vocabulary: i32,
    prompt: *const c_char,
    prefix: *const c_char,
    transcript_style: u32,
}
const _: () = assert!(size_of::<TLoad>() == 32 && size_of::<TRun>() == 112);
const OUTPUT_TRUNCATED: u32 = 18;
const OUTPUT_REPETITION: u32 = 19;
const INPUT_TOO_SHORT: u32 = 21;

fn speech(model: &str, out: &mut impl Write) -> Result<(), String> {
    let dir = engine_dir("speech");
    let lib = load(&dir, "transcribe")?;
    let log_set = sym!(lib, "transcribe_log_set", unsafe extern "C" fn(LogCb, P));
    let init = sym!(lib, "transcribe_init_backends", unsafe extern "C" fn(*const c_char) -> u32);
    let load_init = sym!(lib, "transcribe_model_load_params_init", unsafe extern "C" fn(*mut TLoad));
    let run_init = sym!(lib, "transcribe_run_params_init", unsafe extern "C" fn(*mut TRun));
    let open = sym!(
        lib,
        "transcribe_open",
        unsafe extern "C" fn(*const c_char, *const TLoad, *const c_void, *mut P) -> u32
    );
    let run =
        sym!(lib, "transcribe_run", unsafe extern "C" fn(P, *const f32, c_int, *const TRun) -> u32);
    let text = sym!(lib, "transcribe_full_text", unsafe extern "C" fn(P) -> *const c_char);
    let why = sym!(lib, "transcribe_status_string", unsafe extern "C" fn(c_int) -> *const c_char);
    let describe =
        |s: u32| unsafe { CStr::from_ptr(why(s as c_int)) }.to_string_lossy().into_owned();

    unsafe {
        log_set(quiet, std::ptr::null_mut());
        let cdir = CString::new(dir.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        let s = init(cdir.as_ptr());
        if s != 0 {
            return Err(format!("Speech engine failed to start: {}", describe(s)));
        }
        trace("backends");
        let mut lp: TLoad = std::mem::zeroed();
        load_init(&mut lp);
        let path = CString::new(model).map_err(|e| e.to_string())?;
        let mut session: P = std::ptr::null_mut();
        let s = open(path.as_ptr(), &lp, std::ptr::null(), &mut session);
        if s != 0 {
            return Err(format!("Couldn't load the speech model: {}", describe(s)));
        }
        trace("model loaded");
        let mut rp: TRun = std::mem::zeroed();
        run_init(&mut rp);
        // One throwaway run compiles the GPU shaders while the user is still talking.
        let warm: Vec<f32> = (0..16_000).map(|i| (i as f32 * 0.17).sin() * 1e-3).collect();
        run(session, warm.as_ptr(), warm.len() as c_int, &rp);
        trace("warm-up run");
        write_frame(out, b'R', &[]).map_err(|e| e.to_string())?;

        let mut input = io::stdin().lock();
        while let Ok((tag, data)) = read_frame(&mut input) {
            let pcm: Vec<f32> =
                data.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
            rp.transcript_style = if tag == b'C' { 2 } else { 0 };
            let reply = match run(session, pcm.as_ptr(), pcm.len() as c_int, &rp) {
                0 | OUTPUT_TRUNCATED | OUTPUT_REPETITION => {
                    let p = text(session);
                    let t = if p.is_null() { "".into() } else { CStr::from_ptr(p).to_string_lossy() };
                    write_frame(out, b'D', t.trim().as_bytes())
                }
                INPUT_TOO_SHORT => write_frame(out, b'D', b""),
                s => write_frame(out, b'E', describe(s).as_bytes()),
            };
            if reply.is_err() {
                break;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- translation

// Layouts from llama.cpp b13327, include/llama.h. They are passed by value, so the
// DLL has to be exactly that build; install.ps1 and install.sh pin it.
#[repr(C)]
#[derive(Clone, Copy)]
struct LModel {
    devices: *const c_void,
    tensor_buft_overrides: *const c_void,
    n_gpu_layers: i32,
    split_mode: i32,
    load_mode: i32,
    lazy_mode: i32,
    main_gpu: i32,
    tensor_split: *const f32,
    progress_callback: *const c_void,
    progress_user_data: *const c_void,
    kv_overrides: *const c_void,
    flags: [bool; 6],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LCtx {
    n_ctx: u32,
    n_batch: u32,
    n_ubatch: u32,
    n_seq_max: u32,
    n_rs_seq: u32,
    n_outputs_max: u32,
    n_outputs_max_per_seq: u32,
    n_threads: i32,
    n_threads_batch: i32,
    ctx_type: i32,
    rope_scaling_type: i32,
    pooling_type: i32,
    attention_type: i32,
    flash_attn_type: i32,
    rope_yarn: [f32; 6],
    yarn_orig_ctx: u32,
    cb_eval: *const c_void,
    cb_eval_user_data: *const c_void,
    type_k: i32,
    type_v: i32,
    moe_cache_size: usize,
    moe_cache_cpu_share: f32,
    abort_callback: *const c_void,
    abort_callback_data: *const c_void,
    flags: [bool; 6],
    samplers: *const c_void,
    n_samplers: usize,
    ctx_other: *const c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LBatch {
    n_tokens: i32,
    token: *mut i32,
    embd: *mut f32,
    pos: *mut i32,
    n_seq_id: *mut i32,
    seq_id: *mut *mut i32,
    logits: *mut i8,
}

const N_CTX: u32 = 4096;
const N_BATCH: usize = 2048;

fn translate(model: &str, out: &mut impl Write) -> Result<(), String> {
    let dir = engine_dir("translate");
    let lib = load(&dir, "llama")?;
    let ggml = load(&dir, "ggml")?;
    let load_all =
        sym!(ggml, "ggml_backend_load_all_from_path", unsafe extern "C" fn(*const c_char));
    let log_set = sym!(lib, "llama_log_set", unsafe extern "C" fn(LogCb, P));
    let backend_init = sym!(lib, "llama_backend_init", unsafe extern "C" fn());
    let model_defaults = sym!(lib, "llama_model_default_params", unsafe extern "C" fn() -> LModel);
    let ctx_defaults = sym!(lib, "llama_context_default_params", unsafe extern "C" fn() -> LCtx);
    let load_model =
        sym!(lib, "llama_model_load_from_file", unsafe extern "C" fn(*const c_char, LModel) -> P);
    let new_ctx = sym!(lib, "llama_init_from_model", unsafe extern "C" fn(P, LCtx) -> P);
    let get_vocab = sym!(lib, "llama_model_get_vocab", unsafe extern "C" fn(P) -> P);
    let n_vocab = sym!(lib, "llama_vocab_n_tokens", unsafe extern "C" fn(P) -> i32);
    let template = sym!(
        lib,
        "llama_model_chat_template",
        unsafe extern "C" fn(P, *const c_char) -> *const c_char
    );
    let tokenize = sym!(
        lib,
        "llama_tokenize",
        unsafe extern "C" fn(P, *const c_char, i32, *mut i32, i32, bool, bool) -> i32
    );
    let to_piece = sym!(
        lib,
        "llama_token_to_piece",
        unsafe extern "C" fn(P, i32, *mut c_char, i32, i32, bool) -> i32
    );
    let is_eog = sym!(lib, "llama_vocab_is_eog", unsafe extern "C" fn(P, i32) -> bool);
    let batch = sym!(lib, "llama_batch_get_one", unsafe extern "C" fn(*mut i32, i32) -> LBatch);
    let decode = sym!(lib, "llama_decode", unsafe extern "C" fn(P, LBatch) -> i32);
    let logits = sym!(lib, "llama_get_logits_ith", unsafe extern "C" fn(P, i32) -> *const f32);
    let memory = sym!(lib, "llama_get_memory", unsafe extern "C" fn(P) -> P);
    let clear = sym!(lib, "llama_memory_clear", unsafe extern "C" fn(P, bool));

    unsafe {
        log_set(quiet, std::ptr::null_mut());
        let cdir = CString::new(dir.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        load_all(cdir.as_ptr());
        backend_init();
        trace("backends");
        let path = CString::new(model).map_err(|e| e.to_string())?;
        let m = load_model(path.as_ptr(), model_defaults());
        if m.is_null() {
            return Err("Couldn't load the translation model. Video memory may be full.".into());
        }
        trace("model loaded");
        let mut cp = ctx_defaults();
        cp.n_ctx = N_CTX;
        cp.n_batch = N_BATCH as u32;
        let ctx = new_ctx(m, cp);
        if ctx.is_null() {
            return Err("Not enough memory to run the translation model.".into());
        }
        trace("context");
        let vocab = get_vocab(m);
        let vocab_size = n_vocab(vocab) as usize;
        let t = template(m, std::ptr::null());
        let t = if t.is_null() { "".into() } else { CStr::from_ptr(t).to_string_lossy() };
        // The 1.8B and 7B models use different chat markers.
        let (pre, post) = if t.contains("hy_User") {
            ("<｜hy_begin▁of▁sentence｜><｜hy_User｜>", "<｜hy_Assistant｜>")
        } else {
            ("<|startoftext|>", "<|extra_0|>")
        };
        let tok = |s: &str, special: bool| -> Vec<i32> {
            let mut v = vec![0i32; s.len() + 8];
            let (n, cap) = (s.len() as i32, v.len() as i32);
            let n = tokenize(vocab, s.as_ptr().cast(), n, v.as_mut_ptr(), cap, false, special);
            v.truncate(n.max(0) as usize);
            v
        };
        // Compile the shaders for both the prompt and single-token shapes.
        for n in [32, 1] {
            let mut w: Vec<i32> = tok("hello ", false).into_iter().cycle().take(n).collect();
            decode(ctx, batch(w.as_mut_ptr(), n as i32));
            logits(ctx, -1); // waits for the GPU
            trace("warm-up run");
        }
        write_frame(out, b'R', &[]).map_err(|e| e.to_string())?;

        // A reader thread, so a cancel or a newer request interrupts generation.
        let latest = Arc::new(AtomicU32::new(0));
        let (tx, rx) = mpsc::channel::<(u32, Vec<u8>)>();
        let l = latest.clone();
        std::thread::spawn(move || {
            let mut input = io::stdin().lock();
            while let Ok((tag, data)) = read_frame(&mut input) {
                let id = l.fetch_add(1, SeqCst) + 1;
                if tag == b'T' && tx.send((id, data)).is_err() {
                    break;
                }
            }
        });

        for (id, data) in rx {
            let data = String::from_utf8_lossy(&data).into_owned();
            let (lang, text) = data.split_once('\0').unwrap_or(("English", &data));
            // Tokenised apart from the markers, so selected text can't forge them.
            let mut prompt = tok(pre, true);
            prompt.extend(tok(
                &format!(
                    "Translate the following text into {lang}. Note that you should only output \
                     the translated result without any additional explanation:\n\n{text}"
                ),
                false,
            ));
            prompt.extend(tok(post, true));
            let room = (N_CTX as usize).saturating_sub(prompt.len() + 8);
            if room < 64 {
                write_frame(out, b'E', b"That text is too long").map_err(|e| e.to_string())?;
                continue;
            }
            let limit = room.min(prompt.len() * 3 + 64);
            clear(memory(ctx), false);

            let mut failed = false;
            for chunk in prompt.chunks_mut(N_BATCH) {
                failed |= decode(ctx, batch(chunk.as_mut_ptr(), chunk.len() as i32)) != 0;
            }
            let mut pending: Vec<u8> = Vec::new();
            for _ in 0..limit {
                if failed || latest.load(SeqCst) != id {
                    break;
                }
                let row = std::slice::from_raw_parts(logits(ctx, -1), vocab_size);
                let best = (0..vocab_size).max_by(|a, b| row[*a].total_cmp(&row[*b])).unwrap();
                let mut next = best as i32;
                if is_eog(vocab, next) {
                    break;
                }
                let mut buf = [0u8; 256];
                let n = to_piece(vocab, next, buf.as_mut_ptr().cast(), 256, 0, false);
                pending.extend_from_slice(&buf[..n.max(0) as usize]);
                // A Korean character can span tokens: only send whole ones.
                let whole = match std::str::from_utf8(&pending) {
                    Ok(s) => s.len(),
                    Err(e) => e.valid_up_to(),
                };
                if whole > 0 {
                    write_frame(out, b'P', &pending[..whole]).map_err(|e| e.to_string())?;
                    pending.drain(..whole);
                }
                failed = decode(ctx, batch(&mut next, 1)) != 0;
            }
            let (tag, msg) = if failed { (b'E', "Translation failed on the GPU") } else { (b'D', "") };
            write_frame(out, tag, msg.as_bytes()).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
