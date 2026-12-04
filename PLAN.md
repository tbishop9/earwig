# Earwig — Plan

*Records your microphone and everything coming out of your speakers, live-mixed into one file. A ground-up rewrite of Recorda.*

---

## 1. Goals

- **Same job as Recorda:** mic + system audio (WASAPI loopback) → one stereo MP3. No virtual cables, no drivers.
- **Fix the root cause of Recorda's timing bugs:** mix live on a single clock instead of writing two WAVs and aligning them after stop.
- **Crash-safe:** a crash, power cut or unplugged headset loses seconds, not the take.
- **Small, fast, good-looking:** ~10 MB installer, instant start, a UI that's pleasant to iterate on.
- **Leave the door open** for macOS/Linux later without committing to it now.

### Non-goals (v1)

- Multitrack editing, trimming, transcription. Earwig records; other tools edit.
- Cross-platform builds. Windows 10+ only for v1, but keep the audio backend behind a trait.

---

## 2. Stack

| Layer | Choice | Notes |
|---|---|---|
| App shell | **Tauri 2** | Plugins: `updater`, `global-shortcut`, `single-instance`, `dialog`, `opener`, `store`, `tray` |
| Audio capture | **Rust** + `wasapi` crate | Event-driven shared mode; loopback on the render endpoint |
| Ring buffers | `rtrb` | Lock-free SPSC: capture threads → mixer |
| Resampling | `rubato` | Handles mic/system sample-rate mismatch (44.1k vs 48k) |
| Encoding | `mp3lame-encoder` | Streamed encode; VBR ~V2 to match LAME STANDARD |
| Crash backup | Raw `.wav` / `.caf`-style append with periodic header fix-up (`hound`) | Optional, on by default |
| Frontend | **Svelte 5 + TypeScript + Vite + Tailwind 4** | |
| Meters | `<canvas>` fed by Tauri events at ~30–60 Hz | Peak + RMS, peak-hold |
| Logging | `tracing` + `tracing-appender` | Rolling log file; Diagnostics view tails it |
| Tests | `cargo test` (engine), Vitest (UI), headless engine CLI for soak tests | |
| CI/CD | GitHub Actions + `tauri-action` | Build, sign updater artifacts, publish release + `latest.json` |

---

## 3. Feature parity checklist (from Recorda)

- [ ] Choose microphone and playback (loopback) device; remember choices
- [ ] Follow Windows default device option
- [ ] Refresh device list (plus auto-refresh on device change notifications)
- [ ] Independent mic / system gain, adjustable **live** while recording
- [ ] Big record/stop button; elapsed timer
- [ ] Live meters for mic and system
- [ ] Mute mic while recording (system keeps recording; mic channel becomes silence, timeline intact)
- [ ] Output folder picker + "open folder"
- [ ] Output file name `YYYY-MM-DD_HHMMSS_recording.mp3`
- [ ] Atomic finalize: write `*.partial`, rename on success
- [ ] Device-lost handling during recording (Earwig keeps recording with silence on the lost source — see §4.4)
- [ ] Failed-export recovery (in Earwig: recover from the crash backup instead of "Retry export")
- [ ] Recent takes: play, reveal in Explorer, copy path, delete, reload
- [ ] Diagnostics / event log
- [ ] Shortcuts: `Ctrl+R` record/stop, `Ctrl+M` mute mic, `Ctrl+,` settings
- [ ] Auto-update from GitHub Releases
- [ ] Automated release on push to `main`
- [ ] Settings persisted in `%LOCALAPPDATA%\Earwig` and tolerant of corrupt files

### New in Earwig (post-parity, pick and choose)

- [ ] Tray icon with record/stop, and a global hotkey that works while unfocused
- [ ] Pause / resume
- [ ] Output format choice: MP3 or Opus; mixed stereo **or** split (mic left / system right) for later editing
- [ ] Silence-detect auto-stop (optional)
- [ ] Rename takes inline; tag/notes

---

## 4. Architecture

```
┌────────────── Rust (src-tauri) ───────────────────────────────────────┐
│                                                                       │
│  Mic capture thread ──► rtrb ──┐                                      │
│   (WASAPI event, QPC ts)       │     Mixer thread (fixed 10 ms blocks)│
│                                ├──►  resample → gain → mute → mix ──┬─┼─► Encoder thread ─► .mp3.partial
│  Loopback capture thread ─► rtrb ┘   gap-fill by timestamp          │ │
│   (WASAPI loopback, QPC ts)                                         ├─┼─► Backup writer ─► .wav (crash-safe)
│                                                                     │ │
│  Silent render keep-alive on output device                          └─┼─► Meter tap ─► Tauri event "meters"
│                                                                       │
│  Session state machine  ◄── Tauri commands (start/stop/mute/gain…)    │
│        │                                                              │
│        └──► Tauri events: "state", "meters", "log", "devices"         │
└───────────────────────────────────────────────────────────────────────┘
┌────────────── Svelte (src) ───────────────────────────────────────────┐
│  Stores mirror engine state; UI only sends commands and renders.      │
└───────────────────────────────────────────────────────────────────────┘
```

### 4.1 Timing (the main fix)

- Every captured packet carries its **QPC timestamp** (`IAudioCaptureClient::GetBuffer` gives `qpc_position`) and the `DATA_DISCONTINUITY` / `SILENT` flags.
- The mixer owns a **master timeline** in samples at the output rate (48 kHz). For each 10 ms block it pulls exactly that much from each source:
  - source behind its timeline position (gap, discontinuity, or loopback went quiet) → **insert silence**;
  - source ahead (drift) → resampler ratio nudged slightly (`rubato` async resampler), not samples dropped.
- **Loopback keep-alive:** open a shared-mode render stream on the output device that plays silence for the whole session, so loopback keeps delivering packets even when nothing is playing. Timestamp gap-fill is the backup.
- Result: no post-stop alignment, no pad calculations, no merge step.

### 4.2 Session state machine

`Idle → Arming → Recording ⇄ Paused → Finalizing → Idle`, plus `Error { recoverable }`.
Lives in Rust; all transitions validated there. The UI only renders the current state and sends intents. This replaces Recorda's 886-line code-behind.

### 4.3 Crash safety

- Encoder writes `…_recording.mp3.partial`; finalize = flush LAME + rename.
- Backup writer appends raw float PCM to `session.wav` in a session temp dir, rewriting the header every few seconds.
- On launch, scan for orphaned session dirs → offer "Recover take" (encode backup → MP3), then delete.
- On normal success: delete backup.

### 4.4 Device changes

- Register `IMMNotificationClient`; push `devices` event to UI on add/remove/default change.
- If an active device disappears mid-session: that source becomes silence, UI shows a warning, recording **continues** (user decides to stop). If "follow default" is on, try to re-open on the new default and resume that source.

### 4.5 Threads and real-time rules

- Capture threads: MMCSS "Pro Audio" priority, no allocation, no locks, no logging on hot path. They only copy into ring buffers.
- Mixer/encoder/backup run on normal threads; meter values published via atomics and sampled by a UI timer.

### 4.6 Settings

`tauri-plugin-store` → `%LOCALAPPDATA%\Earwig\settings.json`: device IDs (+ follow-default flags), gains, output folder, format, window bounds, hotkeys. Unknown/corrupt → defaults, never block recording.

---

## 5. Repo layout

```
earwig/
├── PLAN.md
├── README.md
├── package.json / vite.config.ts / svelte.config.js
├── src/                       # Svelte UI
│   ├── lib/
│   │   ├── engine.ts          # typed wrappers over invoke()/listen()
│   │   ├── stores.ts
│   │   └── components/        # RecordButton, Meter, DevicePicker, TakeList, Diagnostics…
│   └── routes/ or App.svelte
├── src-tauri/
│   ├── Cargo.toml             # workspace
│   ├── tauri.conf.json
│   └── src/                   # thin app layer: commands, events, tray, updater
└── crates/
    ├── earwig-engine/         # platform-agnostic: mixer, timeline, state machine, encoder, backup
    ├── earwig-wasapi/         # Windows capture/loopback/keep-alive/notifications (impl of engine traits)
    └── earwig-cli/            # headless: list devices, record N seconds, soak test
```

The engine knows nothing about Tauri. `earwig-cli` lets us test capture/mix/encode without the UI and run long soak tests.

---

## 6. Milestones

### M0 — Scaffold (½ day)
- `git init`, Tauri 2 + Svelte + Tailwind template, Cargo workspace with the three crates.
- CI: lint (`clippy`, `svelte-check`), test, build on `windows-latest`.

### M1 — Engine, headless (the hard part)
- Device enumeration (capture + render), default device detection.
- Mic and loopback capture threads with QPC timestamps into `rtrb`.
- Loopback keep-alive render stream.
- Mixer: fixed-block timeline, gap fill, `rubato` resampling, gain, mute.
- Streaming MP3 encoder + `.partial` → rename.
- `earwig-cli record --seconds 60 --mic <id> --out <dir>`.
- **Exit criteria:** 60-minute soak with intermittent system audio (play/pause every few minutes) and a mic at a different sample rate → mic and system stay in sync to within ±10 ms at the end (verify with a clap/beep test file).

### M2 — Robustness
- Crash backup + recovery on launch.
- Device change notifications; device-lost mid-session behaviour.
- `tracing` logs to rolling file.
- **Exit criteria:** kill the process mid-take → relaunch recovers a playable MP3; unplug USB mic mid-take → recording continues with silence on mic.

### M3 — UI (parity)
- Main view: record button, timer, two meters, mute, live gain sliders.
- Setup panel: devices (+ refresh, follow default), output folder, format.
- Recent takes list with play/reveal/copy/delete.
- Diagnostics view tailing the log.
- Keyboard shortcuts.
- Design pass: dark-first, distinctive look (earwig/bug motif in icon), light theme too.

### M4 — Ship
- Tray icon + global hotkey.
- `tauri-plugin-updater` against GitHub Releases; signing key in repo secrets.
- Release workflow: on push to `main`, bump minor version (same scheme as Recorda: `v1.N`), `tauri-action` builds NSIS installer + updater artifacts, publishes release.
- README.

### M5 — Extras (as wanted)
- Pause/resume, Opus output, split-channel mode, auto-stop on silence, rename/notes on takes.

---

## 7. Risks and open questions

| Risk / question | Plan |
|---|---|
| `wasapi` crate gaps (loopback flags, QPC, notification client) | Fall back to `windows` crate COM calls directly inside `earwig-wasapi` |
| LAME licensing (LGPL) | Link dynamically or keep the encoder in a separate crate; revisit if distributing commercially |
| Bluetooth headsets switching to hands-free profile when mic opens | Document; warn in UI when output device format changes mid-session |
| Exclusive-mode apps blocking loopback | Detect `AUDCLNT_E_DEVICE_IN_USE`, surface a clear error |
| Should Recorda users' settings migrate? | Optional one-time import from `%LOCALAPPDATA%\Recorda\settings.json` |
| Code signing for SmartScreen | Unsigned for now; consider Azure Trusted Signing later |
| GitHub repo name/owner | Decide before M4 (updater endpoint depends on it) |
