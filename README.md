# Parlo

A small tray app for Windows and macOS (Apple silicon) with two shortcuts:

- **Mic key** (Win+Ctrl+., on a Mac ⌘⌃.): press to start dictating, press again to stop. The text lands in the clipboard.
  Turn on "Paste automatically" in Settings to have it pasted where you're typing as well.
- **Ctrl+C+C** (on a Mac ⌘C+C): translates the selected text in a popup. Enter copies it, Tab switches language, Esc closes.

On Windows it can also put Bing's image of the day on the desktop and lock screen: turn on "Daily wallpaper"
in Settings. This is off by default.

Speech and translation run on this computer's GPU. DeepL is available as an option with your own API key.

## Install or update

### macOS

```sh
./install.sh
```

Needs Rust and the Xcode command line tools. It builds the app, downloads the two engines (pinned
versions, checked by SHA-256) and installs `/Applications/Parlo.app`, which lives in the menu bar.
Models are downloaded from Settings, in the menu bar icon's menu.

On first launch macOS asks for two permissions: **Accessibility** (System Settings › Privacy &
Security › Accessibility), which the shortcuts need, and the microphone. The build is signed ad hoc,
so after each reinstall macOS forgets the Accessibility permission (which "Paste automatically" also needs): remove Parlo from that list and
turn it on again.

To uninstall: quit Parlo from its menu, then delete `/Applications/Parlo.app`,
`~/Library/Application Support/Parlo` (settings and models) and `~/Library/LaunchAgents/app.parlo.plist`.

### Windows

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
| `src/input_*.rs` | Mic hotkey, Ctrl+C+C keyboard hook, tray icon (Win32 / CGEventTap) |
| `src/audio_*.rs` | Microphone capture (WASAPI / Core Audio) |
| `src/clip_*.rs` | Clipboard |
| `src/engine.rs` | Starts, feeds and stops the engine processes; DeepL client |
| `src/worker.rs` | Runs inside those processes: transcribe.cpp and llama.cpp |
| `src/models.rs` | Model list and downloader |
| `src/wallpaper.rs` | Windows only. Bing image of the day: checks at start and every hour, applies new ones |
| `src/ui/` | GPUI windows: recording pill, translation popup, settings |

The resident process holds no model, which is what keeps sign-in quick. Each engine runs in its own
child process (`parlo --worker …`), started on first use and ended after 20 idle minutes, which
returns all of its memory. The speech model loads while you are still talking.

The GPU driver recompiles shaders after Parlo or the driver is updated, which takes several seconds.
Parlo notices and does it in the background shortly after starting.

`worker.rs` mirrors C struct layouts from transcribe.cpp 0.6.0 and llama.cpp b13327. When changing
either version in `install.ps1` or `install.sh`, check those structs against the new headers.

On macOS, gpui compiles its Metal shaders when Parlo starts (`runtime_shaders`), so building doesn't
need Xcode's separate Metal toolchain.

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

On macOS, run the same commands with `target/release/parlo` after `./install.sh` has put the engines
beside it. `say -o clip.wav --data-format=LEI16@16000 "some text"` makes a test recording.

```powershell
cargo test --release
parlo --transcribe clip.wav | cat      # 16 kHz mono WAV
parlo --translate fr "some text" | cat
parlo --wallpaper | cat                # Windows: applies today's Bing image once
parlo --microphone 5 | cat             # records 5 s, reports the level and the text
```

`cargo build --release --features loopback` makes a build that dictates what the PC is playing, to
test the whole path without talking.
