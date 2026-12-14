# Earwig

Records your microphone **and** everything coming out of your speakers, live-mixed into one MP3. No virtual cables, no drivers. Windows 10/11.

A ground-up rewrite of Recorda: instead of writing two WAVs and lining them up after you press stop, Earwig mixes both sources live on a single clock, so they stay in sync for hours, and a crash loses seconds rather than the take.

## Using it

- **Ctrl+R** starts/stops, **Ctrl+P** pauses, **Ctrl+M** mutes the mic, **Ctrl+,** opens Setup.
- **Ctrl+Alt+R** (configurable) starts/stops from anywhere, even when Earwig is in the tray.
- Gain sliders and mute work live while recording. Double-click a slider to reset to 0 dB.
- Files go to `Documents\Earwig` by default, named `YYYY-MM-DD_HHMMSS_recording.mp3`.
- Recordings tab: play, rename (double-click the name), show in Explorer, copy path, delete (to the Recycle Bin).
- Drop audio files on the window (or use **Import…**) to bring outside recordings in for transcription. MP3s are copied; WAV, M4A/AAC, FLAC, OGG/Vorbis, AIFF and CAF are converted to MP3. The originals are left untouched.
- **Windows default** devices follow changes, even mid-recording. If a device is unplugged mid-take, that source records silence and recording carries on. When the device comes back it is picked up again.
- If Earwig or Windows crashes mid-take, the next launch offers **Recover take**.
- Layout: mixed stereo, or split (mic left / system right) for editing later.
- Optional auto-stop after N minutes of silence.

Settings and logs live in `%LOCALAPPDATA%\Earwig` (`settings.json`, `logs\`, and `sessions\` for in-flight crash backups). On first run, Earwig imports Recorda's output folder, devices and gains.

### Transcription

Add your OpenRouter API key under **Setup → Transcription**. Earwig stores the key in Windows Credential Manager. You can change the model, language, default recording context, and speaker detection there.

Select **Transcribe…** on a saved recording, then add any names or terms you expect to hear. Nemotron 3.5 Transcribe and MAI-Transcribe 2.5 use comma-separated or line-separated terms as spelling hints. Earwig sends free-text context as a prompt for other models that support prompting.

With Nemotron 3.5 Transcribe (the default for new setups) or MAI-Transcribe 2.5, Earwig tries a full MP3 upload for recordings up to an hour. It creates a smaller temporary MP3 when needed. Longer recordings go as the fewest equal MP3 parts of up to 55 minutes, so 63 minutes is two parts of about 32. If OpenRouter rejects the size, duration, or format, or the request times out, Earwig uses parts of up to three minutes instead. Whole-recording results let you name each detected speaker once.

Choose **Run in background** to close the transcript dialog and follow progress in Recordings. Keep Earwig running until the transcript is saved. If a request fails, retry with the same settings and context to reuse saved audio parts.

When a recording is sent in parts, each part repeats the last 15 seconds of the one before. Earwig matches who is talking in that shared audio to keep each speaker's label the same across parts, and shows the repeated speech once. A voice that can't be matched, for example because nobody spoke in the shared audio, gets a new label; give it the same name to merge it. Transcripts made before this change still use **Apply to all parts** and **Review speaker assignments by part**. Earwig writes `recording.transcript.md` next to `recording.mp3` and keeps `recording.mp3.transcript.json` for context, names, and retry progress.

## How it works

```
Mic capture thread ──► lock-free ring ─┐
  (WASAPI event, QPC timestamps)       │   Mixer (10 ms blocks on one 48 kHz timeline)
                                       ├─► align by timestamp → resample → gain/mute → mix
Loopback capture thread ─► lock-free ring ┘          │
  (+ silent keep-alive render stream)                ├─► LAME VBR encoder → .mp3.partial → rename
                                                     ├─► crash backup WAV (header fixed every 1 s)
                                                     └─► meters → UI
```

- Each packet carries its QPC capture timestamp. The mixer knows which input frame *should* be playing at each block's time. It corrects big errors (a late start, a gap) by inserting or dropping input, and clock drift by nudging the resampler ratio (±0.5 %). It never drops samples to handle drift.
- Loopback only delivers packets while something is playing, so Earwig plays silence on the output device for the whole session. Timestamp gap-fill is the backup.
- Capture threads run at MMCSS "Pro Audio" priority and only copy into ring buffers: no allocation, no locks, no logging.

| Crate | What |
|---|---|
| `crates/earwig-engine` | Platform-agnostic core: rings, mixer, encoder, backup, recovery, state machine |
| `crates/earwig-wasapi` | Windows backend: capture, loopback, keep-alive, device notifications |
| `crates/earwig-cli` | Headless tool: `devices`, `record`, `watch`, `recover` (for soak tests) |
| `src-tauri` | Tauri 2 shell: commands, events, tray, hotkey, settings, logs |
| `src` | Svelte 5 + Tailwind 4 UI |

## Developing

Needs Node 22+, Rust stable (MSVC) and the VS C++ Build Tools.

```powershell
npm install
npm run tauri dev          # run the app
cargo test --workspace     # engine tests incl. simulated drift/gap sync tests
npm test                   # UI unit tests
npm run check              # svelte-check
```

> Run cargo from PowerShell, not Git Bash: Git Bash's `/usr/bin/link` shadows MSVC's `link.exe`.

Headless soak test with status every 30 s:

```powershell
cargo run --release -p earwig-cli -- record --seconds 3600 --out out --status-every 30
cargo run --release -p earwig-cli -- devices
```

## Releases

Every push to `main` (except docs-only changes) bumps the minor version (`v1.N`) and builds the NSIS installer, plus a standalone `Earwig-portable.exe` (no install; no auto-update). It signs the updater artifacts with `TAURI_SIGNING_PRIVATE_KEY` and publishes a GitHub release with `latest.json`. The app checks `releases/latest/download/latest.json` on launch.

Download the latest installer or portable exe from [Releases](https://github.com/tbishop9/earwig/releases/latest).
