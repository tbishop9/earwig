//! A recording session: opens sources, runs mixer / writer / supervisor
//! threads, and finalizes the take. [`Recorder`] wraps it in the validated
//! state machine that the app talks to.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context};
use crossbeam_channel::{bounded, Receiver, Sender};
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

use crate::backend::{Backend, DeviceKind, RunningStream};
use crate::backup::BackupWriter;
use crate::encoder::Mp3Encoder;
use crate::meters::{MeterReading, Meters};
use crate::mixer::{MixControl, MixerCore, TrackStats};
use crate::naming;
use crate::recovery::{SessionDir, SessionMeta};
use crate::source::{self, SourceFeed, SourceShared};
use crate::state::{EngineState, Intent, OutputMode};
use crate::{BLOCK_FRAMES, OUTPUT_RATE, TICKS_PER_SEC};

/// How far behind real time the mixer renders, so late packets still land.
const LATENCY: i64 = TICKS_PER_SEC * 15 / 100; // 150 ms
const BLOCK_TICKS: i64 = TICKS_PER_SEC / 100;
const CHECKPOINT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionConfig {
    /// Capture device id; `None` = no mic (unless following default).
    pub mic: Option<String>,
    /// Render device id to loop back; `None` = no system audio (unless following default).
    pub system: Option<String>,
    pub follow_default_mic: bool,
    pub follow_default_system: bool,
    pub output_dir: PathBuf,
    pub sessions_dir: PathBuf,
    /// Override the file name (default `YYYY-MM-DD_HHMMSS_recording.mp3`).
    pub file_name: Option<String>,
    pub mode: OutputMode,
    pub mic_gain: f32,
    pub sys_gain: f32,
    pub mic_muted: bool,
    pub backup: bool,
    /// LAME VBR quality (0 best … 9 smallest). 2 ≈ `-V2`.
    pub vbr_quality: f32,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            mic: None,
            system: None,
            follow_default_mic: true,
            follow_default_system: true,
            output_dir: PathBuf::from("."),
            sessions_dir: std::env::temp_dir().join("earwig-sessions"),
            file_name: None,
            mode: OutputMode::Mixed,
            mic_gain: 1.0,
            sys_gain: 1.0,
            mic_muted: false,
            backup: true,
            vbr_quality: 2.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceStatus {
    /// Not recording this source.
    Off,
    Ok,
    /// Waiting for a default device or for audio packets.
    Waiting,
    /// Device went away; recording silence on this source.
    Lost,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStatus {
    pub elapsed: f64,
    pub paused: bool,
    pub mic_muted: bool,
    pub mic: SourceStatus,
    pub system: SourceStatus,
    pub mic_device: Option<String>,
    pub system_device: Option<String>,
    pub output_path: PathBuf,
    /// Current alignment error per source in ms (diagnostics).
    pub mic_offset_ms: f64,
    pub system_offset_ms: f64,
    pub write_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TakeInfo {
    pub path: PathBuf,
    pub seconds: f64,
}

struct Live {
    device_id: String,
    stream: Box<dyn RunningStream>,
    keepalive: Option<Box<dyn RunningStream>>,
    shared: Arc<SourceShared>,
    lost_logged: bool,
}

impl Live {
    fn stop(&mut self) {
        self.stream.stop();
        if let Some(k) = self.keepalive.as_mut() {
            k.stop();
        }
    }
}

#[derive(Default)]
struct Lives {
    mic: Option<Live>,
    sys: Option<Live>,
}

impl Lives {
    fn get(&mut self, kind: DeviceKind) -> &mut Option<Live> {
        match kind {
            DeviceKind::Capture => &mut self.mic,
            DeviceKind::Render => &mut self.sys,
        }
    }
}

struct Shared {
    control: Arc<MixControl>,
    meters: Arc<Meters>,
    recorded_frames: AtomicU64,
    stop_at: AtomicI64,
    quit: AtomicBool,
    write_error: Mutex<Option<String>>,
    lives: Mutex<Lives>,
    mic_stats: Arc<TrackStats>,
    sys_stats: Arc<TrackStats>,
}

pub struct Session {
    backend: Arc<dyn Backend>,
    shared: Arc<Shared>,
    output_path: PathBuf,
    mixer: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<io::Result<PathBuf>>>,
    supervisor: Option<JoinHandle<()>>,
    follow_default: (bool, bool),
}

fn open_source(
    backend: &dyn Backend,
    kind: DeviceKind,
    id: &str,
) -> anyhow::Result<(Live, SourceFeed)> {
    let pending = backend.open_capture(kind, id)?;
    let fmt = pending.format();
    let (sink, feed) = source::channel(fmt.rate, 10);
    let shared = sink.shared().clone();
    let keepalive = if kind == DeviceKind::Render {
        match backend.open_keepalive(id) {
            Ok(k) => Some(k),
            Err(e) => {
                warn!("keep-alive on {id} failed (loopback may pause during silence): {e:#}");
                None
            }
        }
    } else {
        None
    };
    let stream = pending.start(sink)?;
    info!(?kind, id, rate = fmt.rate, channels = fmt.channels, "source opened");
    Ok((
        Live { device_id: id.to_string(), stream, keepalive, shared, lost_logged: false },
        feed,
    ))
}

fn resolve(backend: &dyn Backend, id: &Option<String>, follow: bool, kind: DeviceKind) -> anyhow::Result<Option<String>> {
    if follow {
        return backend.default_device(kind);
    }
    Ok(id.clone().filter(|s| !s.is_empty()))
}

impl Session {
    pub fn start(backend: Arc<dyn Backend>, cfg: &SessionConfig) -> anyhow::Result<Session> {
        let mic_id = resolve(&*backend, &cfg.mic, cfg.follow_default_mic, DeviceKind::Capture)?;
        let sys_id = resolve(&*backend, &cfg.system, cfg.follow_default_system, DeviceKind::Render)?;
        if mic_id.is_none() && sys_id.is_none() {
            return Err(anyhow!("No microphone or playback device selected."));
        }

        let mut lives = Lives::default();
        let mut mic_feed = None;
        let mut sys_feed = None;
        if let Some(id) = &mic_id {
            let (live, feed) = open_source(&*backend, DeviceKind::Capture, id)
                .context("Couldn't open the microphone. Pick another one in Setup, or turn it off")?;
            lives.mic = Some(live);
            mic_feed = Some(feed);
        }
        if let Some(id) = &sys_id {
            let (live, feed) = open_source(&*backend, DeviceKind::Render, id)
                .context("Couldn't capture system audio. Pick another playback device in Setup, or turn it off")?;
            lives.sys = Some(live);
            sys_feed = Some(feed);
        }

        std::fs::create_dir_all(&cfg.output_dir).context("Couldn't create the output folder")?;
        std::fs::create_dir_all(&cfg.sessions_dir).context("Couldn't create the session folder")?;
        let now_local = chrono::Local::now();
        let name = match &cfg.file_name {
            Some(n) if !n.trim().is_empty() => {
                let n = naming::sanitize(n);
                if n.to_lowercase().ends_with(".mp3") { n } else { format!("{n}.mp3") }
            }
            _ => naming::take_file_name(now_local, "mp3"),
        };
        let output_path = naming::unique_path(&cfg.output_dir, &name);
        let meta = SessionMeta {
            id: format!("{}-{}", now_local.format("%Y%m%d-%H%M%S"), std::process::id()),
            output_path: output_path.clone(),
            started_at: now_local.to_rfc3339(),
            mode: cfg.mode,
            backup: cfg.backup,
        };
        let sdir = SessionDir::create(&cfg.sessions_dir, &meta).context("Couldn't create the session folder")?;
        let encoder = Mp3Encoder::create(&output_path, OUTPUT_RATE, 2, cfg.vbr_quality)
            .with_context(|| format!("Couldn't create {}", output_path.display()))?;
        let backup = if cfg.backup {
            Some(BackupWriter::create(&sdir.backup_path(), OUTPUT_RATE, 2).context("Couldn't create the crash backup")?)
        } else {
            None
        };

        let control = Arc::new(MixControl::new(cfg.mic_gain, cfg.sys_gain));
        control.mic_muted.store(cfg.mic_muted, Ordering::Relaxed);
        let meters = Arc::new(Meters::default());
        let t0 = backend.now();
        let core = MixerCore::new(mic_feed, sys_feed, cfg.mode, control.clone(), meters.clone(), t0);
        let shared = Arc::new(Shared {
            control,
            meters,
            recorded_frames: AtomicU64::new(0),
            stop_at: AtomicI64::new(i64::MAX),
            quit: AtomicBool::new(false),
            write_error: Mutex::new(None),
            lives: Mutex::new(lives),
            mic_stats: core.mic.stats.clone(),
            sys_stats: core.sys.stats.clone(),
        });

        let (block_tx, block_rx) = bounded::<Vec<f32>>(3000);
        let (cmd_tx, cmd_rx) = bounded::<(DeviceKind, SourceFeed)>(8);

        let writer = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("earwig-writer".into())
                .spawn(move || writer_thread(block_rx, encoder, backup, sdir, shared))?
        };
        let mixer = {
            let shared = shared.clone();
            let backend = backend.clone();
            std::thread::Builder::new()
                .name("earwig-mixer".into())
                .spawn(move || mixer_thread(core, backend, shared, block_tx, cmd_rx))?
        };
        let follow_default = (cfg.follow_default_mic, cfg.follow_default_system);
        let supervisor = {
            let shared = shared.clone();
            let backend = backend.clone();
            std::thread::Builder::new()
                .name("earwig-supervisor".into())
                .spawn(move || supervisor_thread(backend, shared, cmd_tx, follow_default))?
        };

        info!(path = %output_path.display(), "recording started");
        Ok(Session {
            backend,
            shared,
            output_path,
            mixer: Some(mixer),
            writer: Some(writer),
            supervisor: Some(supervisor),
            follow_default,
        })
    }

    pub fn control(&self) -> &MixControl {
        &self.shared.control
    }

    pub fn meters(&self) -> MeterReading {
        self.shared.meters.take()
    }

    pub fn output_path(&self) -> &PathBuf {
        &self.output_path
    }

    pub fn status(&self) -> SessionStatus {
        let now = self.backend.now();
        let lives = self.shared.lives.lock().unwrap();
        let st = |l: &Option<Live>, follow_default| match l {
            None if follow_default => SourceStatus::Waiting,
            None => SourceStatus::Off,
            Some(l) if l.shared.lost.load(Ordering::Relaxed) => SourceStatus::Lost,
            Some(l) => {
                let last = l.shared.last_packet.load(Ordering::Relaxed);
                if last == 0 || now - last > TICKS_PER_SEC { SourceStatus::Waiting } else { SourceStatus::Ok }
            }
        };
        let c = &self.shared.control;
        SessionStatus {
            elapsed: self.shared.recorded_frames.load(Ordering::Relaxed) as f64 / OUTPUT_RATE as f64,
            paused: c.paused.load(Ordering::Relaxed),
            mic_muted: c.mic_muted.load(Ordering::Relaxed),
            mic: st(&lives.mic, self.follow_default.0),
            system: st(&lives.sys, self.follow_default.1),
            mic_device: lives.mic.as_ref().map(|l| l.device_id.clone()),
            system_device: lives.sys.as_ref().map(|l| l.device_id.clone()),
            output_path: self.output_path.clone(),
            mic_offset_ms: self.shared.mic_stats.error_us.load(Ordering::Relaxed) as f64 / 1000.0,
            system_offset_ms: self.shared.sys_stats.error_us.load(Ordering::Relaxed) as f64 / 1000.0,
            write_error: self.shared.write_error.lock().unwrap().clone(),
        }
    }

    /// Stop recording and finalize the file.
    pub fn stop(mut self) -> anyhow::Result<TakeInfo> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> anyhow::Result<TakeInfo> {
        self.shared.stop_at.store(self.backend.now(), Ordering::Release);
        if let Some(m) = self.mixer.take() {
            let _ = m.join();
        }
        self.shared.quit.store(true, Ordering::Release);
        if let Some(s) = self.supervisor.take() {
            let _ = s.join();
        }
        {
            let mut lives = self.shared.lives.lock().unwrap();
            let Lives { mic, sys } = &mut *lives;
            for l in [mic.as_mut(), sys.as_mut()].into_iter().flatten() {
                l.stop();
            }
        }
        let seconds = self.shared.recorded_frames.load(Ordering::Relaxed) as f64 / OUTPUT_RATE as f64;
        let res = match self.writer.take() {
            Some(w) => w.join().map_err(|_| anyhow!("writer thread panicked"))?,
            None => return Err(anyhow!("session already stopped")),
        };
        let path = res.context("Couldn't finish writing the recording; it can be recovered on next launch")?;
        info!(path = %path.display(), seconds, "recording finished");
        Ok(TakeInfo { path, seconds })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.writer.is_some() {
            let _ = self.shutdown();
        }
    }
}

fn mixer_thread(
    mut core: MixerCore,
    backend: Arc<dyn Backend>,
    shared: Arc<Shared>,
    tx: Sender<Vec<f32>>,
    cmds: Receiver<(DeviceKind, SourceFeed)>,
) {
    let mut block = Vec::with_capacity(BLOCK_FRAMES * 2);
    loop {
        while let Ok((kind, feed)) = cmds.try_recv() {
            match kind {
                DeviceKind::Capture => core.mic.replace(Some(feed)),
                DeviceKind::Render => core.sys.replace(Some(feed)),
            }
        }
        let now = backend.now();
        let stop_at = shared.stop_at.load(Ordering::Acquire);
        let horizon = (now - LATENCY).min(stop_at);
        if horizon - core.block_time() > 2 * TICKS_PER_SEC {
            warn!(
                behind_ms = (horizon - core.block_time()) / 10_000,
                "mixer fell behind (system sleep?); skipping ahead"
            );
            core.skip_to(horizon - BLOCK_TICKS);
        }
        while core.block_time() + BLOCK_TICKS <= horizon {
            core.render_block(&mut block);
            if !shared.control.paused.load(Ordering::Relaxed) {
                if tx.send(block.clone()).is_err() {
                    error!("writer gone; mixer stopping");
                    return;
                }
                shared.recorded_frames.fetch_add(BLOCK_FRAMES as u64, Ordering::Relaxed);
            }
        }
        if stop_at != i64::MAX && core.block_time() + BLOCK_TICKS > stop_at {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn writer_thread(
    rx: Receiver<Vec<f32>>,
    mut encoder: Mp3Encoder,
    mut backup: Option<BackupWriter>,
    sdir: SessionDir,
    shared: Arc<Shared>,
) -> io::Result<PathBuf> {
    let mut last = Instant::now();
    let mut failed: Option<io::Error> = None;
    for block in rx {
        if failed.is_some() {
            continue; // keep draining so the mixer never blocks
        }
        let r = (|| {
            if let Some(b) = backup.as_mut() {
                b.write(&block)?;
            }
            encoder.encode(&block)?;
            if last.elapsed() >= CHECKPOINT {
                last = Instant::now();
                if let Some(b) = backup.as_mut() {
                    b.checkpoint()?;
                }
                encoder.flush()?;
            }
            Ok::<_, io::Error>(())
        })();
        if let Err(e) = r {
            error!("write failed: {e}");
            *shared.write_error.lock().unwrap() = Some(e.to_string());
            failed = Some(e);
        }
    }
    if let Some(e) = failed {
        // Leave the session dir for recovery.
        if let Some(b) = backup {
            let _ = b.finish();
        }
        // Release the lock but keep the directory: it's now an orphan the
        // app can offer to recover.
        drop(sdir);
        return Err(e);
    }
    if let Some(b) = backup {
        b.finish()?;
    }
    let path = encoder.finish()?;
    if let Err(e) = sdir.remove() {
        warn!("couldn't remove session dir: {e}");
    }
    Ok(path)
}

fn supervisor_thread(
    backend: Arc<dyn Backend>,
    shared: Arc<Shared>,
    cmds: Sender<(DeviceKind, SourceFeed)>,
    follow: (bool, bool),
) {
    const RETRY: Duration = Duration::from_secs(2);
    let (device_changed, changes) = bounded(1);
    let change_signal = device_changed.clone();
    // Keep checking on a timer if notifications are unavailable or a driver misses one.
    let _watch = match backend.watch(Box::new(move |_| {
        let _ = change_signal.try_send(());
    })) {
        Ok(watch) => Some(watch),
        Err(e) => {
            warn!("recording device notifications unavailable: {e:#}");
            None
        }
    };
    let mut last_default_check = Instant::now();
    let mut sources = [(DeviceKind::Capture, follow.0, None), (DeviceKind::Render, follow.1, None)];
    while !shared.quit.load(Ordering::Acquire) {
        let notified = changes.recv_timeout(Duration::from_millis(250)).is_ok();
        if shared.quit.load(Ordering::Acquire) {
            break;
        }
        let check_defaults = notified || last_default_check.elapsed() >= Duration::from_secs(1);
        if check_defaults {
            last_default_check = Instant::now();
        }
        for (kind, follow, last_failure) in &mut sources {
            let (kind, follow) = (*kind, *follow);
            let (current, lost) = {
                let mut lives = shared.lives.lock().unwrap();
                match lives.get(kind).as_mut() {
                    Some(live) => {
                        let lost = live.shared.lost.load(Ordering::Relaxed);
                        if lost && !live.lost_logged {
                            live.lost_logged = true;
                            warn!(?kind, device = %live.device_id, "device lost; recording silence on this source");
                        }
                        (Some(live.device_id.clone()), lost)
                    }
                    None => (None, false),
                }
            };
            let target = if follow && check_defaults {
                backend.default_device(kind).ok().flatten()
            } else if follow {
                continue;
            } else if lost {
                current.clone() // e.g. USB mic re-plugged keeps its endpoint id
            } else {
                None
            };
            let Some(target) = target else { continue };
            if !lost && current.as_deref() == Some(target.as_str()) {
                continue;
            }
            if last_failure.as_ref().is_some_and(|(id, at): &(String, Instant)| id == &target && at.elapsed() < RETRY) {
                continue;
            }
            match open_source(&*backend, kind, &target) {
                Ok((live, feed)) => {
                    if cmds.send((kind, feed)).is_err() {
                        return;
                    }
                    let old = shared.lives.lock().unwrap().get(kind).replace(live);
                    if let Some(mut old) = old {
                        old.stop();
                    }
                    *last_failure = None;
                    info!(?kind, device = %target, "source re-opened");
                }
                Err(e) => {
                    warn!(?kind, device = %target, "couldn't open device: {e:#}");
                    *last_failure = Some((target, Instant::now()));
                }
            }
        }
    }
}

/// The app-facing recorder: state machine + at most one live session.
pub struct Recorder {
    backend: Arc<dyn Backend>,
    inner: Mutex<RecorderInner>,
    listener: Box<dyn Fn(&EngineState) + Send + Sync>,
}

struct RecorderInner {
    state: EngineState,
    session: Option<Session>,
}

impl Recorder {
    pub fn new(backend: Arc<dyn Backend>, listener: impl Fn(&EngineState) + Send + Sync + 'static) -> Self {
        Self {
            backend,
            inner: Mutex::new(RecorderInner { state: EngineState::Idle, session: None }),
            listener: Box::new(listener),
        }
    }

    pub fn backend(&self) -> &Arc<dyn Backend> {
        &self.backend
    }

    pub fn state(&self) -> EngineState {
        self.inner.lock().unwrap().state.clone()
    }

    fn apply(&self, inner: &mut RecorderInner, intent: Intent) -> anyhow::Result<()> {
        inner.state = inner.state.apply(intent)?;
        (self.listener)(&inner.state);
        Ok(())
    }

    pub fn start(&self, cfg: &SessionConfig) -> anyhow::Result<()> {
        let mut inner = self.inner.lock().unwrap();
        self.apply(&mut inner, Intent::Start)?;
        match Session::start(self.backend.clone(), cfg) {
            Ok(s) => {
                inner.session = Some(s);
                self.apply(&mut inner, Intent::Armed)
            }
            Err(e) => {
                error!("start failed: {e:#}");
                self.apply(&mut inner, Intent::Fail { message: format!("{e:#}"), recoverable: true })?;
                Err(e)
            }
        }
    }

    pub fn stop(&self) -> anyhow::Result<TakeInfo> {
        let session = {
            let mut inner = self.inner.lock().unwrap();
            self.apply(&mut inner, Intent::Stop)?;
            inner.session.take()
        };
        let result = match session {
            Some(s) => s.stop(),
            None => Err(anyhow!("no session")),
        };
        let mut inner = self.inner.lock().unwrap();
        match &result {
            Ok(_) => self.apply(&mut inner, Intent::Finalized)?,
            Err(e) => self.apply(&mut inner, Intent::Fail { message: format!("{e:#}"), recoverable: true })?,
        }
        result
    }

    pub fn pause(&self) -> anyhow::Result<()> {
        let mut inner = self.inner.lock().unwrap();
        self.apply(&mut inner, Intent::Pause)?;
        if let Some(s) = &inner.session {
            s.control().paused.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    pub fn resume(&self) -> anyhow::Result<()> {
        let mut inner = self.inner.lock().unwrap();
        self.apply(&mut inner, Intent::Resume)?;
        if let Some(s) = &inner.session {
            s.control().paused.store(false, Ordering::Relaxed);
        }
        Ok(())
    }

    pub fn dismiss(&self) -> anyhow::Result<()> {
        let mut inner = self.inner.lock().unwrap();
        self.apply(&mut inner, Intent::Dismiss)
    }

    /// Apply live mix controls (no-op when idle).
    pub fn set_mix(&self, mic_gain: Option<f32>, sys_gain: Option<f32>, mic_muted: Option<bool>) {
        let inner = self.inner.lock().unwrap();
        if let Some(s) = &inner.session {
            let c = s.control();
            if let Some(g) = mic_gain {
                c.set_mic_gain(g);
            }
            if let Some(g) = sys_gain {
                c.set_sys_gain(g);
            }
            if let Some(m) = mic_muted {
                c.mic_muted.store(m, Ordering::Relaxed);
            }
        }
    }

    pub fn status(&self) -> Option<SessionStatus> {
        self.inner.lock().unwrap().session.as_ref().map(|s| s.status())
    }

    pub fn meters(&self) -> MeterReading {
        self.inner.lock().unwrap().session.as_ref().map(|s| s.meters()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{DeviceCallback, DeviceEvent, DeviceInfo, PendingCapture, StreamFormat};
    use crate::source::SourceSink;

    struct TestBackend {
        start: Instant,
        output: Mutex<Option<String>>,
        device_callback: Mutex<Option<DeviceCallback>>,
    }

    impl Backend for TestBackend {
        fn devices(&self) -> anyhow::Result<Vec<DeviceInfo>> {
            Ok(Vec::new())
        }

        fn default_device(&self, kind: DeviceKind) -> anyhow::Result<Option<String>> {
            Ok(match kind {
                DeviceKind::Capture => Some("mic".into()),
                DeviceKind::Render => self.output.lock().unwrap().clone(),
            })
        }

        fn now(&self) -> i64 {
            (self.start.elapsed().as_nanos() / 100) as i64
        }

        fn open_capture(&self, _: DeviceKind, _: &str) -> anyhow::Result<Box<dyn PendingCapture>> {
            Ok(Box::new(TestStream))
        }

        fn open_keepalive(&self, _: &str) -> anyhow::Result<Box<dyn RunningStream>> {
            Ok(Box::new(TestStream))
        }

        fn watch(&self, callback: DeviceCallback) -> anyhow::Result<Box<dyn Send>> {
            *self.device_callback.lock().unwrap() = Some(callback);
            Ok(Box::new(()))
        }
    }

    struct TestStream;

    impl PendingCapture for TestStream {
        fn format(&self) -> StreamFormat {
            StreamFormat { rate: OUTPUT_RATE, channels: 1 }
        }

        fn start(self: Box<Self>, _: SourceSink) -> anyhow::Result<Box<dyn RunningStream>> {
            Ok(self)
        }
    }

    impl RunningStream for TestStream {
        fn stop(&mut self) {}
    }

    #[test]
    fn follows_default_output_connected_after_recording_starts() {
        let backend = Arc::new(TestBackend {
            start: Instant::now(),
            output: Mutex::new(None),
            device_callback: Mutex::new(None),
        });
        let dir = std::env::temp_dir().join(format!("earwig-hotplug-{}", std::process::id()));
        let cfg = SessionConfig {
            output_dir: dir.clone(),
            sessions_dir: dir.join("sessions"),
            backup: false,
            ..Default::default()
        };
        let session = Session::start(backend.clone(), &cfg).unwrap();
        assert_eq!(session.status().system, SourceStatus::Waiting);
        assert_eq!(session.status().system_device, None);

        for device in ["speakers", "headphones"] {
            *backend.output.lock().unwrap() = Some(device.into());
            // Let polling find the initial output, then notify the supervisor of the switch.
            if device == "headphones" {
                let callback = backend.device_callback.lock().unwrap();
                callback.as_ref().unwrap()(DeviceEvent::DefaultChanged {
                    kind: DeviceKind::Render,
                    id: Some(device.into()),
                });
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while session.status().system_device.as_deref() != Some(device) {
                assert!(Instant::now() < deadline, "system audio did not switch to {device}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        assert_eq!(session.status().mic_device.as_deref(), Some("mic"));
        let take = session.stop().unwrap();
        assert!(take.path.is_file());
        std::fs::remove_file(take.path).unwrap();
        std::fs::remove_dir(cfg.sessions_dir).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
