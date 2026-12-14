//! Earwig app shell: Tauri commands, events, tray, global hotkey.
//! All audio work lives in `earwig-engine`; this layer only wires it to the UI.

mod import;
mod logging;
mod openrouter_key;
mod settings;
mod takes;
mod transcription;
mod tray;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use earwig_engine::meters::MeterReading;
use earwig_engine::recovery::{self, Orphan};
use earwig_engine::{Backend, DeviceInfo, EngineState, Recorder, SessionConfig, SessionStatus, TakeInfo};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, RunEvent, WindowEvent};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tauri_plugin_opener::OpenerExt;
use tracing::{error, info, warn};

use settings::Settings;

pub struct Paths {
    pub data_dir: PathBuf,
    pub sessions_dir: PathBuf,
    pub log_dir: PathBuf,
    pub settings_file: PathBuf,
    pub default_output: PathBuf,
}

pub struct AppState {
    recorder: Arc<Recorder>,
    settings: Mutex<Settings>,
    transcription_job: Mutex<Option<PathBuf>>,
    paths: Paths,
    _device_watch: Mutex<Option<Box<dyn Send>>>,
    quitting: std::sync::atomic::AtomicBool,
}

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    format!("{e:#}")
}

impl AppState {
    fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    fn session_config(&self) -> SessionConfig {
        let s = self.settings();
        SessionConfig {
            mic: if s.mic_enabled { s.mic_id.clone() } else { None },
            system: if s.system_enabled { s.system_id.clone() } else { None },
            follow_default_mic: s.mic_enabled && s.follow_default_mic,
            follow_default_system: s.system_enabled && s.follow_default_system,
            output_dir: s.output_dir.clone(),
            sessions_dir: self.paths.sessions_dir.clone(),
            file_name: None,
            mode: s.mode,
            mic_gain: s.mic_gain,
            sys_gain: s.sys_gain,
            mic_muted: false,
            backup: s.backup,
            vbr_quality: s.vbr_quality,
        }
    }

    fn update_settings(&self, f: impl FnOnce(&mut Settings)) -> Settings {
        let mut g = self.settings.lock().unwrap();
        f(&mut g);
        let s = g.clone().sanitize(&self.paths.default_output);
        *g = s.clone();
        if let Err(e) = settings::save(&self.paths.settings_file, &s) {
            warn!("couldn't save settings: {e}");
        }
        s
    }
}

// ------------------------------------------------------------------ recording

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Tick {
    meters: MeterReading,
    status: Option<SessionStatus>,
}

/// Start if idle, stop if recording. Runs off the calling thread.
fn toggle_recording(app: &AppHandle) {
    let state = app.state::<AppState>();
    match state.recorder.state() {
        EngineState::Idle | EngineState::Error { .. } => {
            let app = app.clone();
            std::thread::spawn(move || {
                let _ = start_inner(&app);
            });
        }
        EngineState::Recording | EngineState::Paused => {
            let app = app.clone();
            std::thread::spawn(move || {
                let _ = stop_inner(&app);
            });
        }
        _ => {}
    }
}

fn start_inner(app: &AppHandle) -> CmdResult<()> {
    let state = app.state::<AppState>();
    let cfg = state.session_config();
    state.recorder.start(&cfg).map_err(err)
}

fn stop_inner(app: &AppHandle) -> CmdResult<TakeInfo> {
    let state = app.state::<AppState>();
    match state.recorder.stop() {
        Ok(take) => {
            let _ = app.emit("take-saved", &take);
            Ok(take)
        }
        Err(e) => {
            let _ = app.emit("orphans-changed", ());
            Err(err(e))
        }
    }
}

#[tauri::command]
async fn start_recording(app: AppHandle) -> CmdResult<()> {
    tauri::async_runtime::spawn_blocking(move || start_inner(&app)).await.map_err(err)?
}

#[tauri::command]
async fn stop_recording(app: AppHandle) -> CmdResult<TakeInfo> {
    tauri::async_runtime::spawn_blocking(move || stop_inner(&app)).await.map_err(err)?
}

#[tauri::command]
fn pause_recording(state: tauri::State<AppState>) -> CmdResult<()> {
    state.recorder.pause().map_err(err)
}

#[tauri::command]
fn resume_recording(state: tauri::State<AppState>) -> CmdResult<()> {
    state.recorder.resume().map_err(err)
}

#[tauri::command]
fn dismiss_error(state: tauri::State<AppState>) -> CmdResult<()> {
    state.recorder.dismiss().map_err(err)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    state: EngineState,
    status: Option<SessionStatus>,
}

#[tauri::command]
fn get_state(state: tauri::State<AppState>) -> Snapshot {
    Snapshot { state: state.recorder.state(), status: state.recorder.status() }
}

/// Live mix change. Gains persist; mute is per-take.
#[tauri::command]
fn set_mix(
    state: tauri::State<AppState>,
    mic_gain: Option<f32>,
    sys_gain: Option<f32>,
    mic_muted: Option<bool>,
) -> Settings {
    state.recorder.set_mix(mic_gain, sys_gain, mic_muted);
    if mic_gain.is_some() || sys_gain.is_some() {
        state.update_settings(|s| {
            if let Some(g) = mic_gain {
                s.mic_gain = g;
            }
            if let Some(g) = sys_gain {
                s.sys_gain = g;
            }
        })
    } else {
        state.settings()
    }
}

// ------------------------------------------------------------------ devices & settings

#[tauri::command]
async fn get_devices(state: tauri::State<'_, AppState>) -> CmdResult<Vec<DeviceInfo>> {
    let backend = state.recorder.backend().clone();
    tauri::async_runtime::spawn_blocking(move || backend.devices()).await.map_err(err)?.map_err(err)
}

#[tauri::command]
fn get_settings(state: tauri::State<AppState>) -> Settings {
    state.settings()
}

#[tauri::command]
fn save_settings(app: AppHandle, state: tauri::State<AppState>, settings: Settings) -> Settings {
    let old = state.settings();
    let new = state.update_settings(|s| {
        let window = s.window;
        let transcription = s.transcription.clone();
        *s = settings;
        s.window = window;
        s.transcription = transcription;
    });
    if old.global_hotkey != new.global_hotkey || old.global_hotkey_enabled != new.global_hotkey_enabled {
        register_hotkey(&app, &new);
    }
    new
}

#[tauri::command]
fn save_transcription_settings(
    state: tauri::State<AppState>,
    transcription: settings::TranscriptionSettings,
) -> CmdResult<settings::TranscriptionSettings> {
    let mut current = state.settings.lock().unwrap();
    let mut next = current.clone();
    next.transcription = transcription;
    let next = next.sanitize(&state.paths.default_output);
    let language = &next.transcription.language;
    if !language.is_empty() && (language.len() != 2 || !language.bytes().all(|c| c.is_ascii_lowercase())) {
        return Err("Enter a two-letter language code, or leave it blank to detect the language".into());
    }
    settings::save(&state.paths.settings_file, &next).map_err(err)?;
    let result = next.transcription.clone();
    *current = next;
    Ok(result)
}

#[tauri::command]
fn has_openrouter_key() -> CmdResult<bool> {
    openrouter_key::read().map(|key| key.is_some()).map_err(err)
}

#[tauri::command]
fn set_openrouter_key(key: String) -> CmdResult<()> {
    openrouter_key::set(&key).map_err(err)
}

fn register_hotkey(app: &AppHandle, s: &Settings) {
    let gs = app.global_shortcut();
    let _ = gs.unregister_all();
    if s.global_hotkey_enabled && !s.global_hotkey.is_empty() {
        match gs.register(s.global_hotkey.as_str()) {
            Ok(()) => info!(hotkey = %s.global_hotkey, "global hotkey registered"),
            Err(e) => warn!(hotkey = %s.global_hotkey, "couldn't register global hotkey: {e}"),
        }
    }
}

#[tauri::command]
fn open_output_folder(app: AppHandle, state: tauri::State<AppState>) -> CmdResult<()> {
    let dir = state.settings().output_dir;
    std::fs::create_dir_all(&dir).map_err(err)?;
    app.opener().open_path(dir.to_string_lossy(), None::<&str>).map_err(err)
}

#[tauri::command]
fn open_log_folder(app: AppHandle, state: tauri::State<AppState>) -> CmdResult<()> {
    app.opener().open_path(state.paths.log_dir.to_string_lossy(), None::<&str>).map_err(err)
}

// ------------------------------------------------------------------ takes

fn in_output_dir(state: &AppState, path: &Path) -> CmdResult<PathBuf> {
    let dir = state.settings().output_dir;
    let canon_dir = dunce(&dir);
    let canon = dunce(path);
    if canon.parent() != Some(canon_dir.as_path()) {
        return Err("That file isn't in the output folder".into());
    }
    Ok(canon)
}

fn dunce(p: &Path) -> PathBuf {
    let c = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = c.to_string_lossy();
    PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s).to_string())
}

#[tauri::command]
async fn list_takes(state: tauri::State<'_, AppState>) -> CmdResult<Vec<takes::Take>> {
    let dir = state.settings().output_dir;
    tauri::async_runtime::spawn_blocking(move || takes::list(&dir, 200)).await.map_err(err)
}

#[tauri::command]
fn reveal_take(app: AppHandle, state: tauri::State<AppState>, path: PathBuf) -> CmdResult<()> {
    let p = in_output_dir(&state, &path)?;
    app.opener().reveal_item_in_dir(p).map_err(err)
}

#[tauri::command]
fn open_take(app: AppHandle, state: tauri::State<AppState>, path: PathBuf) -> CmdResult<()> {
    let p = in_output_dir(&state, &path)?;
    app.opener().open_path(p.to_string_lossy(), None::<&str>).map_err(err)
}

#[tauri::command]
fn delete_take(state: tauri::State<AppState>, path: PathBuf) -> CmdResult<()> {
    let job = state.transcription_job.lock().unwrap();
    let p = finished_take(&state, &path)?;
    check_transcription_job(job.as_deref(), &p)?;
    takes::delete(&p).map_err(err)
}

#[tauri::command]
fn rename_take(state: tauri::State<AppState>, path: PathBuf, name: String) -> CmdResult<PathBuf> {
    let job = state.transcription_job.lock().unwrap();
    let p = finished_take(&state, &path)?;
    check_transcription_job(job.as_deref(), &p)?;
    takes::rename(&p, &name).map_err(err)
}

fn finished_take(state: &AppState, path: &Path) -> CmdResult<PathBuf> {
    let path = in_output_dir(state, path)?;
    if state.recorder.status().is_some_and(|s| dunce(&s.output_path) == path) {
        return Err("That take is still recording".into());
    }
    if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("mp3")) || !path.is_file() {
        return Err("Choose a saved MP3 recording".into());
    }
    Ok(path)
}

fn check_transcription_job(job: Option<&Path>, path: &Path) -> CmdResult<()> {
    if job == Some(path) {
        return Err("Wait for this recording's transcription to finish".into());
    }
    Ok(())
}

struct TranscriptionJob<'a>(&'a Mutex<Option<PathBuf>>);

impl Drop for TranscriptionJob<'_> {
    fn drop(&mut self) {
        *self.0.lock().unwrap() = None;
    }
}

#[tauri::command]
fn get_transcript(state: tauri::State<AppState>, path: PathBuf) -> CmdResult<transcription::Transcript> {
    let path = finished_take(&state, &path)?;
    transcription::read(&path, &state.settings().transcription).map_err(err)
}

#[tauri::command]
fn save_speaker_names(
    state: tauri::State<AppState>,
    path: PathBuf,
    names: std::collections::BTreeMap<String, String>,
) -> CmdResult<transcription::Transcript> {
    let job = state.transcription_job.lock().unwrap();
    let path = finished_take(&state, &path)?;
    check_transcription_job(job.as_deref(), &path)?;
    transcription::save_speaker_names(&path, &state.settings().transcription, names).map_err(err)
}

#[tauri::command]
async fn transcribe_take(
    app: AppHandle,
    path: PathBuf,
    context: String,
    progress: tauri::ipc::Channel<transcription::Progress>,
) -> CmdResult<transcription::Transcript> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let path = {
            let mut job = state.transcription_job.lock().unwrap();
            if job.is_some() {
                return Err("A recording is already being transcribed".into());
            }
            let path = finished_take(&state, &path)?;
            *job = Some(path.clone());
            path
        };
        let _job = TranscriptionJob(&state.transcription_job);
        let settings = state.settings().transcription;
        let key = openrouter_key::read().map_err(err)?
            .ok_or_else(|| "Add an OpenRouter API key in Setup before transcribing".to_string())?;
        transcription::run(&path, &settings, context, &key, |count| {
            let _ = progress.send(count);
        }).map_err(err)
    }).await.map_err(err)?
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ImportResult {
    imported: Vec<PathBuf>,
    failed: Vec<ImportFailure>,
}

#[derive(Serialize)]
struct ImportFailure {
    name: String,
    error: String,
}

/// Per-file updates while `import_takes` runs; `index` is into its `paths`.
#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum ImportEvent {
    Progress { index: usize, fraction: f32 },
    Done { index: usize, path: PathBuf },
    Failed { index: usize, error: String },
}

/// Copy or convert outside audio files into the output folder, one at a time.
#[tauri::command]
async fn import_takes(
    app: AppHandle,
    paths: Vec<PathBuf>,
    events: tauri::ipc::Channel<ImportEvent>,
) -> CmdResult<ImportResult> {
    tauri::async_runtime::spawn_blocking(move || {
        let s = app.state::<AppState>().settings();
        let mut result = ImportResult { imported: vec![], failed: vec![] };
        for (index, path) in paths.into_iter().enumerate() {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let mut last = -1i32;
            let imported = import::import(&path, &s.output_dir, s.vbr_quality, |fraction| {
                // One message per percent is plenty.
                let percent = (fraction * 100.0) as i32;
                if percent != last {
                    last = percent;
                    let _ = events.send(ImportEvent::Progress { index, fraction });
                }
            });
            match imported {
                Ok(p) => {
                    info!("Imported {} as {}", path.display(), p.display());
                    let _ = events.send(ImportEvent::Done { index, path: p.clone() });
                    result.imported.push(p);
                }
                Err(e) => {
                    warn!("Couldn't import {}: {e:#}", path.display());
                    let error = format!("{e:#}");
                    let _ = events.send(ImportEvent::Failed { index, error: error.clone() });
                    result.failed.push(ImportFailure { name, error });
                }
            }
        }
        result
    })
    .await
    .map_err(err)
}

#[tauri::command]
fn import_extensions() -> Vec<&'static str> {
    import::EXTENSIONS.to_vec()
}

// ------------------------------------------------------------------ recovery

#[tauri::command]
fn list_orphans(state: tauri::State<AppState>) -> Vec<Orphan> {
    recovery::find_orphans(&state.paths.sessions_dir)
}

fn find_orphan(state: &AppState, dir: &Path) -> CmdResult<Orphan> {
    recovery::find_orphans(&state.paths.sessions_dir)
        .into_iter()
        .find(|o| o.dir == dir)
        .ok_or_else(|| "That recording is no longer available".to_string())
}

#[tauri::command]
async fn recover_orphan(app: AppHandle, dir: PathBuf) -> CmdResult<PathBuf> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let o = find_orphan(&state, &dir)?;
        let p = recovery::recover(&o).map_err(err)?;
        info!(path = %p.display(), "recovered take");
        Ok(p)
    })
    .await
    .map_err(err)?
}

#[tauri::command]
fn discard_orphan(state: tauri::State<AppState>, dir: PathBuf) -> CmdResult<()> {
    let o = find_orphan(&state, &dir)?;
    recovery::discard(&o).map_err(err)
}

// ------------------------------------------------------------------ diagnostics

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    version: String,
    log_dir: PathBuf,
    data_dir: PathBuf,
}

#[tauri::command]
fn app_info(app: AppHandle, state: tauri::State<AppState>) -> AppInfo {
    AppInfo {
        version: app.package_info().version.to_string(),
        log_dir: state.paths.log_dir.clone(),
        data_dir: state.paths.data_dir.clone(),
    }
}

#[tauri::command]
fn get_log() -> Vec<logging::LogLine> {
    logging::tail()
}

#[tauri::command]
fn show_main_window(app: AppHandle) {
    show_window(&app);
}

pub(crate) fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

// ------------------------------------------------------------------ setup

fn paths(app: &AppHandle) -> Paths {
    let data_dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| app.path().local_data_dir().ok())
        .unwrap_or_else(std::env::temp_dir)
        .join("Earwig");
    let default_output = app
        .path()
        .document_dir()
        .unwrap_or_else(|_| data_dir.clone())
        .join("Earwig");
    Paths {
        sessions_dir: data_dir.join("sessions"),
        log_dir: data_dir.join("logs"),
        settings_file: data_dir.join("settings.json"),
        default_output,
        data_dir,
    }
}

#[cfg(windows)]
fn make_backend() -> Arc<dyn Backend> {
    Arc::new(earwig_wasapi::WasapiBackend::new())
}

#[cfg(not(windows))]
fn make_backend() -> Arc<dyn Backend> {
    unimplemented!("Earwig v1 supports Windows only")
}

fn restore_window(app: &AppHandle, s: &Settings) {
    let (Some(w), Some(b)) = (app.get_webview_window("main"), s.window) else { return };
    if b.width < 300 || b.height < 300 {
        return;
    }
    let _ = w.set_size(PhysicalSize::new(b.width, b.height));
    // Only restore the position if it's on a connected monitor.
    let on_screen = w.available_monitors().unwrap_or_default().iter().any(|m| {
        let p = m.position();
        let sz = m.size();
        b.x + 50 >= p.x && b.y >= p.y && b.x + 50 < p.x + sz.width as i32 && b.y + 50 < p.y + sz.height as i32
    });
    if on_screen {
        let _ = w.set_position(PhysicalPosition::new(b.x, b.y));
    }
}

fn save_window(app: &AppHandle) {
    let Some(w) = app.get_webview_window("main") else { return };
    if w.is_minimized().unwrap_or(false) || w.is_maximized().unwrap_or(false) || !w.is_visible().unwrap_or(true) {
        return;
    }
    if let (Ok(p), Ok(s)) = (w.outer_position(), w.inner_size()) {
        let state = app.state::<AppState>();
        state.update_settings(|st| {
            st.window = Some(settings::WindowBounds { x: p.x, y: p.y, width: s.width, height: s.height })
        });
    }
}

fn spawn_ticker(app: AppHandle) {
    std::thread::Builder::new()
        .name("earwig-ticker".into())
        .spawn(move || {
            let mut last_tray = Instant::now();
            let mut was_active = false;
            let mut last_sound = Instant::now();
            // -50 dBFS: below this on both sources counts as silence.
            const SILENCE: f32 = 0.003_16;
            loop {
                std::thread::sleep(Duration::from_millis(33));
                let state = app.state::<AppState>();
                let st = state.recorder.state();
                let active = matches!(st, EngineState::Recording | EngineState::Paused);
                if active {
                    let tick = Tick { meters: state.recorder.meters(), status: state.recorder.status() };
                    let m = &tick.meters;
                    if !was_active || st == EngineState::Paused || m.mic_peak > SILENCE || m.sys_peak > SILENCE {
                        last_sound = Instant::now();
                    }
                    let limit = state.settings().auto_stop_silence_minutes;
                    if limit > 0 && last_sound.elapsed() >= Duration::from_secs(limit as u64 * 60) {
                        info!(minutes = limit, "stopping after silence");
                        last_sound = Instant::now();
                        let _ = app.emit("auto-stopped", limit);
                        toggle_recording(&app);
                    }
                    if last_tray.elapsed() >= Duration::from_millis(500) {
                        last_tray = Instant::now();
                        tray::update(&app, &st, tick.status.as_ref().map(|s| s.elapsed));
                    }
                    let _ = app.emit("tick", tick);
                } else if was_active {
                    let _ = app.emit("tick", Tick { meters: MeterReading::default(), status: None });
                    tray::update(&app, &st, None);
                }
                was_active = active;
            }
        })
        .expect("spawn ticker");
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_window(app)))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        toggle_recording(app);
                    }
                })
                .build(),
        )
        .setup(|app| {
            let handle = app.handle().clone();
            let paths = paths(&handle);
            let guard = logging::init(&paths.log_dir);
            // Keep the log writer alive for the app's lifetime.
            std::mem::forget(guard);
            logging::attach(handle.clone());
            info!(version = %handle.package_info().version, "Earwig starting");

            let settings = settings::load(&paths.settings_file, &paths.default_output);
            let backend = make_backend();
            let emitter = handle.clone();
            let recorder = Arc::new(Recorder::new(backend.clone(), move |s| {
                let _ = emitter.emit("engine-state", s);
                tray::update(&emitter, s, None);
            }));
            let dev_emitter = handle.clone();
            let watch = backend
                .watch(Box::new(move |e| {
                    let _ = dev_emitter.emit("devices-changed", e);
                }))
                .map_err(|e| warn!("device notifications unavailable: {e:#}"))
                .ok();

            restore_window(&handle, &settings);
            register_hotkey(&handle, &settings);
            app.manage(AppState {
                recorder,
                settings: Mutex::new(settings),
                transcription_job: Mutex::new(None),
                paths,
                _device_watch: Mutex::new(watch),
                quitting: false.into(),
            });
            tray::create(&handle)?;
            spawn_ticker(handle.clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let state = app.state::<AppState>();
                if state.quitting.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                save_window(app);
                let busy = state.recorder.state().is_active();
                if busy || state.settings().close_to_tray {
                    api.prevent_close();
                    let _ = window.hide();
                    if busy {
                        info!("window hidden; still recording (use the tray icon to stop)");
                    }
                } else {
                    quit(app);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            start_recording,
            stop_recording,
            pause_recording,
            resume_recording,
            dismiss_error,
            get_state,
            set_mix,
            get_devices,
            get_settings,
            save_settings,
            save_transcription_settings,
            has_openrouter_key,
            set_openrouter_key,
            open_output_folder,
            open_log_folder,
            list_takes,
            reveal_take,
            open_take,
            delete_take,
            rename_take,
            get_transcript,
            save_speaker_names,
            transcribe_take,
            import_takes,
            import_extensions,
            list_orphans,
            recover_orphan,
            discard_orphan,
            app_info,
            get_log,
            show_main_window,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Earwig");

    app.run(|app, event| {
        if let RunEvent::ExitRequested { api, code, .. } = event {
            // Never exit with a take in flight: finalize first.
            let state = app.state::<AppState>();
            if code.is_none() && state.recorder.state().is_active() && !state.quitting.load(std::sync::atomic::Ordering::Relaxed) {
                api.prevent_exit();
            }
        }
    });
}

/// Finalize any take, then exit.
pub(crate) fn quit(app: &AppHandle) {
    let state = app.state::<AppState>();
    state.quitting.store(true, std::sync::atomic::Ordering::Relaxed);
    if matches!(state.recorder.state(), EngineState::Recording | EngineState::Paused) {
        info!("finalizing take before exit");
        if let Err(e) = state.recorder.stop() {
            error!("finalize on exit failed: {e:#}");
        }
    }
    app.exit(0);
}
