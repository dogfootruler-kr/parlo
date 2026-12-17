# Parlo

A small Windows tray app with two shortcuts:

- **Mic key** (Win+Ctrl+.): press to start dictating, press again to stop. The text lands in the clipboard.
  Turn on "Paste automatically" in Settings to have it pasted where you're typing as well.
- **Ctrl+C+C**: translates the selected text in a popup. Enter copies it, Tab switches language, Esc closes.

Speech and translation run on this PC's GPU. DeepL is available as an option with your own API key.

## Install or update

```powershell
./install.ps1
```

Needs Rust and the Visual Studio C++ build tools. It builds the app, downloads the two engines
(pinned versions, checked by SHA-256) and installs to `%LOCALAPPDATA%\Programs\Parlo`. Models are
downloaded from Settings. Left-click the tray icon to open it.

To uninstall: quit Parlo, turn off "Start when I sign in", then delete `%LOCALAPPDATA%\Programs\Parlo`,
`%LOCALAPPDATA%\Parlo` (settings and models) and the Start menu shortcut.

## How it works

| File | Job |
| --- | --- |
| `src/main.rs` | App state and what each event does |
| `src/input.rs` | Mic hotkey, Ctrl+C+C keyboard hook, tray icon |
| `src/audio.rs` | Microphone capture (WASAPI) |
| `src/engine.rs` | Starts, feeds and stops the engine processes; DeepL client |
| `src/worker.rs` | Runs inside those processes: transcribe.cpp and llama.cpp |
| `src/models.rs` | Model list and downloader |
| `src/ui/` | GPUI windows: recording pill, translation popup, settings |

The resident process holds no model, which is what keeps sign-in quick. Each engine runs in its own
child process (`parlo --worker …`), started on first use and ended after 20 idle minutes, which
returns all of its memory. The speech model loads while you are still talking.

The GPU driver recompiles shaders after Parlo or the driver is updated, which takes several seconds.
Parlo notices and does it in the background shortly after starting.

`worker.rs` mirrors C struct layouts from transcribe.cpp 0.6.0 and llama.cpp b13327. When changing
either version in `install.ps1`, check those structs against the new headers.

## Choosing the models

Measured on an RTX 5070 with 80 FLEURS test recordings per language, language auto-detected.
Korean is character error rate, French and English are word error rate.

| Speech model | Korean | French | English | Typical time |
| --- | --- | --- | --- | --- |
| **Cohere Transcribe 2** | 2.5% | 3.2% | 3.3% | 0.15 s |
| Cohere Transcribe 2 Nano | 3.0% | 4.7% | 4.7% | 0.09 s |
| Qwen3-ASR 1.7B | 3.0% | 4.0% | 4.1% | 0.3 s |
| Whisper large-v3-turbo | 3.7% | 6.1% | 5.3% | 0.17 s |

For translation, Hy-MT3 7B beat the 1.8B in all five directions tested (chrF, 60 sentences each) and
got tone and everyday words right where the 1.8B slipped.

## Testing

```powershell
cargo test --release
parlo --transcribe clip.wav | cat      # 16 kHz mono WAV
parlo --translate fr "some text" | cat
parlo --microphone 5 | cat             # records 5 s, reports the level and the text
```

`cargo build --release --features loopback` makes a build that dictates what the PC is playing, to
test the whole path without talking.
