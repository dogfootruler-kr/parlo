//! Microphone capture through WASAPI. Windows resamples to the 16 kHz mono
//! float the speech models expect, so no audio library is needed.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::CloseHandle,
    Media::Audio::*,
    System::{Com::*, Threading::*},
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
            let result = unsafe { capture(&s, &l) };
            match result {
                Ok(pcm) => Ok(pcm),
                Err(e) => {
                    // 0x80070490: no capture device. 0x80070005: blocked in Privacy settings.
                    let msg = match e.code().0 as u32 {
                        0x8007_0490 => "No microphone found".to_string(),
                        0x8007_0005 => "Windows is blocking microphone access".to_string(),
                        _ => format!("Microphone error: {}", e.message()),
                    };
                    on_error(msg.clone());
                    Err(msg)
                }
            }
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

unsafe fn capture(stop: &AtomicBool, level: &AtomicU32) -> windows::core::Result<Vec<f32>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        // Tests listen to what the PC is playing, so they don't need someone to talk.
        let (source, loopback) =
            if cfg!(any(test, feature = "loopback")) { (eRender, AUDCLNT_STREAMFLAGS_LOOPBACK) } else { (eCapture, 0) };
        let device = devices.GetDefaultAudioEndpoint(source, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let format = WAVEFORMATEX {
            wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
            nChannels: 1,
            nSamplesPerSec: RATE as u32,
            nAvgBytesPerSec: RATE as u32 * 4,
            nBlockAlign: 4,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
                | loopback,
            2_000_000, // 200 ms
            0,
            &format,
            None,
        )?;
        let event = CreateEventW(None, false, false, None)?;
        client.SetEventHandle(event)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;

        let mut pcm: Vec<f32> = Vec::with_capacity(RATE * 60);
        let mut stopping: Option<Instant> = None;
        let result = loop {
            WaitForSingleObject(event, 50);
            if let Err(e) = drain(&capture, &mut pcm, level) {
                break Err(e); // unplugged mid-recording
            }
            // People press the key on their last syllable: keep a short tail.
            if stop.load(Relaxed) {
                let since = *stopping.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_millis(120) {
                    break Ok(());
                }
            }
        };
        let _ = client.Stop();
        let _ = CloseHandle(event);
        // Losing the microphone shouldn't lose what was already said.
        match result {
            Err(e) if pcm.len() < RATE / 2 => Err(e),
            _ => Ok(pcm),
        }
    }
}

unsafe fn drain(
    capture: &IAudioCaptureClient,
    pcm: &mut Vec<f32>,
    level: &AtomicU32,
) -> windows::core::Result<()> {
    unsafe {
        while capture.GetNextPacketSize()? > 0 {
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
            capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            let n = frames as usize;
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                pcm.resize(pcm.len() + n, 0.0);
                level.store(0, Relaxed);
            } else {
                let s = std::slice::from_raw_parts(data as *const f32, n);
                let rms = (s.iter().map(|x| x * x).sum::<f32>() / n.max(1) as f32).sqrt();
                level.store(rms.to_bits(), Relaxed);
                pcm.extend_from_slice(s);
            }
            capture.ReleaseBuffer(frames)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Set PARLO_PLAY to a WAV file: plays it with ffplay, records it through the real
    /// capture path and writes PARLO_PLAY.captured.wav, ready for `parlo --transcribe`.
    #[test]
    #[ignore = "plays sound"]
    fn captures_what_is_playing() {
        let wav = std::env::var("PARLO_PLAY").unwrap();
        let recorder = Recorder::start(|e| panic!("{e}"));
        let args = ["-nodisp", "-autoexit", "-loglevel", "quiet", &wav];
        std::process::Command::new("ffplay").args(args).status().unwrap();
        assert!(recorder.level() >= 0.0);
        let pcm = recorder.finish().unwrap();
        assert!(pcm.iter().any(|s| s.abs() > 1e-3), "captured only silence");
        let data: Vec<u8> = pcm.iter().flat_map(|s| ((s * 32767.0) as i16).to_le_bytes()).collect();
        let mut out = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
        out.extend((RATE as u32).to_le_bytes());
        out.extend((RATE as u32 * 2).to_le_bytes());
        out.extend(b"\x02\0\x10\0data");
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        std::fs::write(format!("{wav}.captured.wav"), out).unwrap();
    }
}
