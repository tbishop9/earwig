//! Settings persisted to `%LOCALAPPDATA%\Earwig\settings.json`.
//! Missing fields take defaults; a corrupt file is set aside and replaced by
//! defaults — settings never block recording.

use std::fs;
use std::path::{Path, PathBuf};

use earwig_engine::OutputMode;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub mic_enabled: bool,
    pub mic_id: Option<String>,
    pub follow_default_mic: bool,
    pub system_enabled: bool,
    pub system_id: Option<String>,
    pub follow_default_system: bool,
    pub mic_gain: f32,
    pub sys_gain: f32,
    pub output_dir: PathBuf,
    pub mode: OutputMode,
    pub backup: bool,
    /// LAME VBR quality, 0 (best) … 9.
    pub vbr_quality: f32,
    pub global_hotkey_enabled: bool,
    pub global_hotkey: String,
    pub close_to_tray: bool,
    /// Stop automatically after this many minutes of silence (0 = never).
    pub auto_stop_silence_minutes: u32,
    /// "system" | "dark" | "light"
    pub theme: String,
    pub auto_update: bool,
    pub transcription: TranscriptionSettings,
    pub window: Option<WindowBounds>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct TranscriptionSettings {
    pub model: String,
    pub language: String,
    pub default_context: String,
    pub speaker_labels: bool,
}

impl Default for TranscriptionSettings {
    fn default() -> Self {
        Self {
            model: crate::transcription::NEMOTRON_MODEL.into(),
            language: String::new(),
            default_context: String::new(),
            speaker_labels: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mic_enabled: true,
            mic_id: None,
            follow_default_mic: true,
            system_enabled: true,
            system_id: None,
            follow_default_system: true,
            mic_gain: 1.0,
            sys_gain: 1.0,
            output_dir: PathBuf::new(),
            mode: OutputMode::Mixed,
            backup: true,
            vbr_quality: 2.0,
            global_hotkey_enabled: true,
            global_hotkey: "CommandOrControl+Alt+R".into(),
            close_to_tray: false,
            auto_stop_silence_minutes: 0,
            theme: "system".into(),
            auto_update: true,
            transcription: TranscriptionSettings::default(),
            window: None,
        }
    }
}

impl Settings {
    /// Clamp values into sane ranges after loading or receiving from the UI.
    pub fn sanitize(mut self, default_output: &Path) -> Self {
        self.mic_gain = finite_or(self.mic_gain, 1.0).clamp(0.0, 4.0);
        self.sys_gain = finite_or(self.sys_gain, 1.0).clamp(0.0, 4.0);
        self.vbr_quality = finite_or(self.vbr_quality, 2.0).clamp(0.0, 9.0);
        self.auto_stop_silence_minutes = self.auto_stop_silence_minutes.min(24 * 60);
        if self.output_dir.as_os_str().is_empty() {
            self.output_dir = default_output.to_path_buf();
        }
        if !matches!(self.theme.as_str(), "system" | "dark" | "light") {
            self.theme = "system".into();
        }
        self.mic_id = self.mic_id.filter(|s| !s.is_empty());
        self.system_id = self.system_id.filter(|s| !s.is_empty());
        self.transcription.model = self.transcription.model.trim().into();
        if self.transcription.model.is_empty() {
            self.transcription.model = TranscriptionSettings::default().model;
        }
        self.transcription.language = self.transcription.language.trim().to_ascii_lowercase();
        self
    }
}

fn finite_or(v: f32, d: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        d
    }
}

/// Recorda's settings, for a one-time import.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "PascalCase")]
struct RecordaSettings {
    output_folder: Option<String>,
    microphone_device_id: Option<String>,
    output_device_id: Option<String>,
    microphone_gain: Option<f64>,
    system_gain: Option<f64>,
}

pub fn load(path: &Path, default_output: &Path) -> Settings {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Settings>(&bytes) {
            Ok(s) => s.sanitize(default_output),
            Err(e) => {
                let aside = path.with_extension(format!("corrupt-{}.json", chrono::Local::now().format("%Y%m%d%H%M%S")));
                warn!("settings unreadable ({e}); moved to {} and using defaults", aside.display());
                let _ = fs::rename(path, aside);
                Settings::default().sanitize(default_output)
            }
        },
        Err(_) => import_recorda().unwrap_or_default().sanitize(default_output),
    }
}

fn import_recorda() -> Option<Settings> {
    let p = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Recorda").join("settings.json");
    let r: RecordaSettings = serde_json::from_slice(&fs::read(&p).ok()?).ok()?;
    info!("importing settings from Recorda");
    let mut s = Settings::default();
    if let Some(dir) = r.output_folder.filter(|d| !d.is_empty()) {
        s.output_dir = PathBuf::from(dir);
    }
    if let Some(id) = r.microphone_device_id.filter(|d| !d.is_empty()) {
        s.mic_id = Some(id);
        s.follow_default_mic = false;
    }
    if let Some(id) = r.output_device_id.filter(|d| !d.is_empty()) {
        s.system_id = Some(id);
        s.follow_default_system = false;
    }
    if let Some(g) = r.microphone_gain {
        s.mic_gain = g as f32;
    }
    if let Some(g) = r.system_gain {
        s.sys_gain = g as f32;
    }
    Some(s)
}

pub fn save(path: &Path, s: &Settings) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(s)?)?;
    fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tolerant_load() {
        let dir = std::env::temp_dir().join(format!("earwig-settings-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        let out = dir.join("out");

        fs::write(&p, br#"{"micGain": 2.5, "unknownField": 1, "theme": "neon"}"#).unwrap();
        let s = load(&p, &out);
        assert_eq!(s.mic_gain, 2.5);
        assert_eq!(s.theme, "system");
        assert_eq!(s.output_dir, out);

        fs::write(&p, b"{not json").unwrap();
        let s = load(&p, &out);
        assert_eq!(s.mic_gain, 1.0);
        assert!(!p.exists(), "corrupt file moved aside");

        save(&p, &s).unwrap();
        assert_eq!(load(&p, &out), s);
        fs::remove_dir_all(dir).ok();
    }
}
