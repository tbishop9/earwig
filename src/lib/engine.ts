// Typed wrappers over Tauri invoke()/listen(). The UI never talks to Tauri directly.
import { Channel, invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type DeviceKind = "capture" | "render";
export interface DeviceInfo {
  id: string;
  name: string;
  kind: DeviceKind;
  isDefault: boolean;
}

export type EngineState =
  | { state: "idle" }
  | { state: "arming" }
  | { state: "recording" }
  | { state: "paused" }
  | { state: "finalizing" }
  | { state: "error"; message: string; recoverable: boolean };

export type SourceStatus = "off" | "ok" | "waiting" | "lost";

export interface SessionStatus {
  elapsed: number;
  paused: boolean;
  micMuted: boolean;
  mic: SourceStatus;
  system: SourceStatus;
  micDevice: string | null;
  systemDevice: string | null;
  outputPath: string;
  micOffsetMs: number;
  systemOffsetMs: number;
  writeError: string | null;
}

export interface MeterReading {
  micPeak: number;
  micRms: number;
  sysPeak: number;
  sysRms: number;
}

export interface Tick {
  meters: MeterReading;
  status: SessionStatus | null;
}

export type OutputMode = "mixed" | "split";

export interface Settings {
  micEnabled: boolean;
  micId: string | null;
  followDefaultMic: boolean;
  systemEnabled: boolean;
  systemId: string | null;
  followDefaultSystem: boolean;
  micGain: number;
  sysGain: number;
  outputDir: string;
  mode: OutputMode;
  backup: boolean;
  vbrQuality: number;
  globalHotkeyEnabled: boolean;
  globalHotkey: string;
  closeToTray: boolean;
  autoStopSilenceMinutes: number;
  theme: "system" | "dark" | "light";
  autoUpdate: boolean;
  transcription: TranscriptionSettings;
  window: unknown;
}

export interface TranscriptionSettings {
  model: string;
  language: string;
  defaultContext: string;
  speakerLabels: boolean;
}

export interface SpeakerSample {
  id: string;
  part: number;
  label: string;
  name: string;
  start: number;
  end: number;
  text: string;
}

export interface Transcript {
  context: string;
  text: string | null;
  model: string | null;
  cost: number | null;
  savedChunks: number;
  pending: boolean;
  speakerLabels: boolean;
  /** Speakers were matched across parts; each appears once. */
  linkedSpeakers: boolean;
  speakers: SpeakerSample[];
  markdownPath: string | null;
}

export interface TranscriptionProgress {
  savedParts: number;
  savedSeconds: number;
  finishing: boolean;
  wholeRecording: boolean;
}

export interface Take {
  path: string;
  name: string;
  size: number;
  modified: number;
  duration: number | null;
  hasTranscript: boolean;
}

export interface ImportResult {
  imported: string[];
  failed: { name: string; error: string }[];
}

export type ImportEvent =
  | { kind: "progress"; index: number; fraction: number }
  | { kind: "done"; index: number; path: string }
  | { kind: "failed"; index: number; error: string };

export interface TakeInfo {
  path: string;
  seconds: number;
}

export interface Orphan {
  dir: string;
  meta: { id: string; outputPath: string; startedAt: string; mode: OutputMode; backup: boolean };
  backupSeconds: number;
  partialBytes: number;
}

export interface LogLine {
  time: string;
  level: string;
  target: string;
  message: string;
}

export interface AppInfo {
  version: string;
  logDir: string;
  dataDir: string;
}

export const engine = {
  start: () => invoke<void>("start_recording"),
  stop: () => invoke<TakeInfo>("stop_recording"),
  pause: () => invoke<void>("pause_recording"),
  resume: () => invoke<void>("resume_recording"),
  dismissError: () => invoke<void>("dismiss_error"),
  getState: () => invoke<{ state: EngineState; status: SessionStatus | null }>("get_state"),
  setMix: (mix: { micGain?: number; sysGain?: number; micMuted?: boolean }) =>
    invoke<Settings>("set_mix", mix),
  devices: () => invoke<DeviceInfo[]>("get_devices"),
  getSettings: () => invoke<Settings>("get_settings"),
  saveSettings: (settings: Settings) => invoke<Settings>("save_settings", { settings }),
  saveTranscriptionSettings: (transcription: TranscriptionSettings) =>
    invoke<TranscriptionSettings>("save_transcription_settings", { transcription }),
  hasOpenRouterKey: () => invoke<boolean>("has_openrouter_key"),
  setOpenRouterKey: (key: string) => invoke<void>("set_openrouter_key", { key }),
  openOutputFolder: () => invoke<void>("open_output_folder"),
  openLogFolder: () => invoke<void>("open_log_folder"),
  takes: () => invoke<Take[]>("list_takes"),
  revealTake: (path: string) => invoke<void>("reveal_take", { path }),
  openTake: (path: string) => invoke<void>("open_take", { path }),
  deleteTake: (path: string) => invoke<void>("delete_take", { path }),
  renameTake: (path: string, name: string) => invoke<string>("rename_take", { path, name }),
  getTranscript: (path: string) => invoke<Transcript>("get_transcript", { path }),
  transcribeTake: (path: string, context: string, onProgress: (status: TranscriptionProgress) => void) => {
    const progress = new Channel<TranscriptionProgress>(onProgress);
    return invoke<Transcript>("transcribe_take", { path, context, progress });
  },
  saveSpeakerNames: (path: string, names: Record<string, string>) =>
    invoke<Transcript>("save_speaker_names", { path, names }),
  importTakes: (paths: string[], onEvent: (e: ImportEvent) => void) => {
    const events = new Channel<ImportEvent>(onEvent);
    return invoke<ImportResult>("import_takes", { paths, events });
  },
  importExtensions: () => invoke<string[]>("import_extensions"),
  orphans: () => invoke<Orphan[]>("list_orphans"),
  recoverOrphan: (dir: string) => invoke<string>("recover_orphan", { dir }),
  discardOrphan: (dir: string) => invoke<void>("discard_orphan", { dir }),
  appInfo: () => invoke<AppInfo>("app_info"),
  log: () => invoke<LogLine[]>("get_log"),
  showWindow: () => invoke<void>("show_main_window"),
};

export const events = {
  state: (cb: (s: EngineState) => void): Promise<UnlistenFn> => listen<EngineState>("engine-state", (e) => cb(e.payload)),
  tick: (cb: (t: Tick) => void): Promise<UnlistenFn> => listen<Tick>("tick", (e) => cb(e.payload)),
  devices: (cb: () => void): Promise<UnlistenFn> => listen("devices-changed", () => cb()),
  takeSaved: (cb: (t: TakeInfo) => void): Promise<UnlistenFn> => listen<TakeInfo>("take-saved", (e) => cb(e.payload)),
  orphansChanged: (cb: () => void): Promise<UnlistenFn> => listen("orphans-changed", () => cb()),
  log: (cb: (l: LogLine) => void): Promise<UnlistenFn> => listen<LogLine>("log", (e) => cb(e.payload)),
  autoStopped: (cb: (minutes: number) => void): Promise<UnlistenFn> => listen<number>("auto-stopped", (e) => cb(e.payload)),
};
