//! Microphone capture through Core Audio (via cpal). The device runs at its own rate
//! and channel count, so the recording is mixed to mono and resampled to the 16 kHz
//! the speech models expect once it ends.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    thread::JoinHandle,
    time::Duration,
};

pub const RATE: usize = 16_000;

pub struct Recorder {
    stop: Arc<AtomicBool>,
    level: Arc<AtomicU32>,
    thread: Option<JoinHandle<Result<Vec<f32>, String>>>,
}

impl Recorder {
    pub fn start(on_error: impl FnOnce(String) + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let level = Arc::new(AtomicU32::new(0));
        let (s, l) = (stop.clone(), level.clone());
        let thread = std::thread::spawn(move || {
            let result = capture(&s, &l);
            if let Err(e) = &result {
                on_error(e.clone());
            }
            result
        });
        Self { stop, level, thread: Some(thread) }
    }

    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Relaxed))
    }

    /// Blocks for the short tail, so call it off the UI thread.
    pub fn finish(mut self) -> Result<Vec<f32>, String> {
        self.stop.store(true, Relaxed);
        self.thread.take().unwrap().join().unwrap_or_else(|_| Err("Recording failed".into()))
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

fn capture(stop: &AtomicBool, level: &Arc<AtomicU32>) -> Result<Vec<f32>, String> {
    let device = cpal::default_host().default_input_device().ok_or("No microphone found")?;
    let config = device.default_input_config().map_err(|e| format!("Microphone error: {e}"))?;
    let channels = config.channels() as usize;
    let rate = config.sample_rate().0 as usize;
    let mono: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::with_capacity(rate * 60)));
    let failed: Arc<Mutex<Option<String>>> = Arc::default();

    let (buf, lvl) = (mono.clone(), level.clone());
    let push = move |data: &mut dyn Iterator<Item = f32>| {
        let frames: Vec<f32> = {
            let all: Vec<f32> = data.collect();
            all.chunks(channels).map(|c| c.iter().sum::<f32>() / channels as f32).collect()
        };
        if frames.is_empty() {
            return;
        }
        let rms = (frames.iter().map(|x| x * x).sum::<f32>() / frames.len() as f32).sqrt();
        lvl.store(rms.to_bits(), Relaxed);
        buf.lock().unwrap().extend_from_slice(&frames);
    };
    let fail = failed.clone();
    let on_err = move |e: cpal::StreamError| *fail.lock().unwrap() = Some(format!("Microphone error: {e}"));
    let cfg = config.config();
    use cpal::SampleFormat as F;
    let stream = match config.sample_format() {
        F::F32 => device.build_input_stream(&cfg, move |d: &[f32], _: &_| push(&mut d.iter().copied()), on_err, None),
        F::I16 => device.build_input_stream(
            &cfg,
            move |d: &[i16], _: &_| push(&mut d.iter().map(|s| *s as f32 / 32768.0)),
            on_err,
            None,
        ),
        F::I32 => device.build_input_stream(
            &cfg,
            move |d: &[i32], _: &_| push(&mut d.iter().map(|s| *s as f32 / 2_147_483_648.0)),
            on_err,
            None,
        ),
        f => return Err(format!("Unsupported microphone format {f}")),
    }
    .map_err(|e| format!("Microphone error: {e}"))?;
    stream.play().map_err(|e| format!("Microphone error: {e}"))?;

    let mut stopping = None;
    let result = loop {
        std::thread::sleep(Duration::from_millis(20));
        if let Some(e) = failed.lock().unwrap().take() {
            break Err(e); // unplugged mid-recording
        }
        // People press the key on their last syllable: keep a short tail.
        if stop.load(Relaxed) {
            let since = *stopping.get_or_insert_with(std::time::Instant::now);
            if since.elapsed() >= Duration::from_millis(120) {
                break Ok(());
            }
        }
    };
    drop(stream);
    let pcm = resample(&mono.lock().unwrap(), rate);
    // Losing the microphone shouldn't lose what was already said.
    match result {
        Err(e) if pcm.len() < RATE / 2 => Err(e),
        _ => Ok(pcm),
    }
}

/// Windowed-sinc resampling to 16 kHz, low-passed below the new Nyquist rate.
fn resample(x: &[f32], from: usize) -> Vec<f32> {
    if from == RATE {
        return x.to_vec();
    }
    const HALF: isize = 24;
    let ratio = from as f64 / RATE as f64;
    let cutoff = 0.92 / ratio.max(1.0); // fraction of the source Nyquist rate
    let n = (x.len() as f64 / ratio) as usize;
    let sinc = |t: f64| if t.abs() < 1e-9 { 1.0 } else { (std::f64::consts::PI * t).sin() / (std::f64::consts::PI * t) };
    (0..n)
        .map(|i| {
            let centre = i as f64 * ratio;
            let base = centre.floor() as isize;
            let (mut acc, mut norm) = (0.0f64, 0.0f64);
            for k in base - HALF + 1..=base + HALF {
                let d = k as f64 - centre;
                let w = 0.5 + 0.5 * (std::f64::consts::PI * d / HALF as f64).cos(); // Hann
                let h = cutoff * sinc(cutoff * d) * w;
                norm += h;
                if k >= 0 && (k as usize) < x.len() {
                    acc += x[k as usize] as f64 * h;
                }
            }
            (acc / norm) as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_keeps_a_tone() {
        let tone: Vec<f32> = (0..48_000).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin()).collect();
        let out = resample(&tone, 48_000);
        assert_eq!(out.len(), 16_000);
        let rms = (out[100..15_900].iter().map(|x| x * x).sum::<f32>() / 15_800.0).sqrt();
        assert!((rms - 0.707).abs() < 0.02, "{rms}");
    }
}
