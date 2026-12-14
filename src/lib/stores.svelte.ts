// App state mirrored from the engine. The UI only sends intents and renders.
import { check, type Update } from "@tauri-apps/plugin-updater";
import { relaunch } from "@tauri-apps/plugin-process";
import {
  engine,
  events,
  type DeviceInfo,
  type EngineState,
  type LogLine,
  type MeterReading,
  type Orphan,
  type SessionStatus,
  type Settings,
  type Take,
  type TranscriptionProgress,
} from "./engine";

export type Tab = "takes" | "setup" | "log";

export interface Toast {
  id: number;
  kind: "info" | "error" | "success";
  text: string;
  action?: { label: string; run: () => void };
}

export interface PendingImport {
  id: number;
  name: string;
  /** 0–1 once started; null while waiting behind other files. */
  fraction: number | null;
}

export interface UpdateState {
  version: string;
  notes: string;
  phase: "available" | "downloading" | "ready" | "error";
  progress: number;
  error?: string;
}

const LOG_LIMIT = 1000;

class AppStore {
  engineState = $state<EngineState>({ state: "idle" });
  status = $state<SessionStatus | null>(null);
  /** Updated ~30×/s; deliberately not reactive (canvas meters poll it). */
  meters: MeterReading = { micPeak: 0, micRms: 0, sysPeak: 0, sysRms: 0 };
  settings = $state<Settings | null>(null);
  devices = $state<DeviceInfo[]>([]);
  takes = $state<Take[]>([]);
  transcriptTake = $state<Take | null>(null);
  transcribingPath = $state<string | null>(null);
  transcriptionProgress = $state<TranscriptionProgress | null>(null);
  orphans = $state<Orphan[]>([]);
  logs = $state<LogLine[]>([]);
  toasts = $state<Toast[]>([]);
  lastSaved = $state<string | null>(null);
  /** Dropped files still being copied or converted, in order. */
  imports = $state<PendingImport[]>([]);
  private importId = 0;
  tab = $state<Tab>("takes");
  micMuted = $state(false);
  update = $state<UpdateState | null>(null);
  version = $state("");
  private pendingUpdate: Update | null = null;
  private toastId = 0;

  get kind() {
    return this.engineState.state;
  }
  get isRecording() {
    return this.kind === "recording" || this.kind === "paused";
  }
  get isBusy() {
    return this.kind === "arming" || this.kind === "finalizing";
  }

  async init() {
    await Promise.all([
      events.state((s) => this.onState(s)),
      events.tick((t) => {
        this.meters = t.meters;
        this.status = t.status;
        if (t.status) this.micMuted = t.status.micMuted;
      }),
      events.devices(() => this.loadDevices()),
      events.takeSaved((t) => {
        this.lastSaved = t.path;
        const name = t.path.split(/[\\/]/).pop();
        this.toast("success", `Saved ${name}`, { label: "Show", run: () => engine.revealTake(t.path) });
        this.loadTakes();
      }),
      events.orphansChanged(() => this.loadOrphans()),
      events.autoStopped((m) => this.toast("info", `Stopped after ${m} minute${m === 1 ? "" : "s"} of silence.`)),
      events.log((l) => {
        this.logs.push(l);
        if (this.logs.length > LOG_LIMIT) this.logs.splice(0, this.logs.length - LOG_LIMIT);
      }),
    ]);
    const [snap, settings, logs, info] = await Promise.all([
      engine.getState(),
      engine.getSettings(),
      engine.log(),
      engine.appInfo(),
    ]);
    this.engineState = snap.state;
    this.status = snap.status;
    this.settings = settings;
    this.logs = logs;
    this.version = info.version;
    applyTheme(settings.theme);
    await Promise.all([this.loadDevices(), this.loadTakes(), this.loadOrphans()]);
    if (settings.autoUpdate) this.checkForUpdate(false);
  }

  private onState(s: EngineState) {
    const prev = this.kind;
    this.engineState = s;
    if (s.state === "idle" || s.state === "error") {
      this.status = null;
      this.meters = { micPeak: 0, micRms: 0, sysPeak: 0, sysRms: 0 };
      if (prev === "finalizing" || s.state === "error") this.loadOrphans();
    }
  }

  toast(kind: Toast["kind"], text: string, action?: Toast["action"]) {
    const id = ++this.toastId;
    this.toasts.push({ id, kind, text, action });
    setTimeout(() => this.dismissToast(id), kind === "error" ? 9000 : 5000);
  }
  dismissToast(id: number) {
    const i = this.toasts.findIndex((t) => t.id === id);
    if (i >= 0) this.toasts.splice(i, 1);
  }

  private deviceRequest = 0;

  async loadDevices() {
    const request = ++this.deviceRequest;
    try {
      const devices = await engine.devices();
      if (request === this.deviceRequest) this.devices = devices;
    } catch (e) {
      if (request === this.deviceRequest) this.toast("error", `Couldn't list devices: ${e}`);
    }
  }
  async loadTakes() {
    try {
      this.takes = await engine.takes();
    } catch (e) {
      this.toast("error", `Couldn't list recordings: ${e}`);
    }
  }
  async loadOrphans() {
    this.orphans = await engine.orphans().catch(() => []);
  }

  // ---- intents

  async toggleRecord() {
    if (this.isBusy) return;
    try {
      if (this.isRecording) {
        await engine.stop();
      } else {
        if (this.kind === "error") await engine.dismissError().catch(() => {});
        await engine.start();
        if (this.micMuted) await engine.setMix({ micMuted: true });
      }
    } catch {
      // Errors surface via the engine-state event.
    }
  }

  async togglePause() {
    try {
      if (this.kind === "recording") await engine.pause();
      else if (this.kind === "paused") await engine.resume();
    } catch (e) {
      this.toast("error", String(e));
    }
  }

  async toggleMute() {
    this.micMuted = !this.micMuted;
    if (this.isRecording) await engine.setMix({ micMuted: this.micMuted });
  }

  async setGain(which: "mic" | "sys", linear: number) {
    if (!this.settings) return;
    if (which === "mic") this.settings.micGain = linear;
    else this.settings.sysGain = linear;
    await engine.setMix(which === "mic" ? { micGain: linear } : { sysGain: linear });
  }

  async saveSettings(patch: Partial<Settings>) {
    if (!this.settings) return;
    const next = { ...$state.snapshot(this.settings), ...patch } as Settings;
    const dirChanged = next.outputDir !== this.settings.outputDir;
    this.settings = await engine.saveSettings(next);
    applyTheme(this.settings.theme);
    if (dirChanged) this.loadTakes();
  }

  async importFiles(paths: string[]) {
    if (paths.length === 0) return;
    this.tab = "takes";
    const ids = paths.map((p) => {
      const id = ++this.importId;
      this.imports.push({ id, name: p.split(/[\\/]/).pop() ?? p, fraction: null });
      return id;
    });
    const drop = (id: number) => {
      const i = this.imports.findIndex((x) => x.id === id);
      if (i >= 0) this.imports.splice(i, 1);
    };
    try {
      const { imported, failed } = await engine.importTakes(paths, (e) => {
        const id = ids[e.index];
        if (e.kind === "progress") {
          const item = this.imports.find((x) => x.id === id);
          if (item) item.fraction = e.fraction;
        } else {
          drop(id);
          if (e.kind === "done") {
            this.lastSaved = e.path;
            this.loadTakes();
          }
        }
      });
      await this.loadTakes();
      if (imported.length) {
        this.lastSaved = imported[imported.length - 1];
        const take = imported.length === 1 ? this.takes.find((t) => t.path === imported[0]) : undefined;
        const text = imported.length === 1 ? `Imported ${imported[0].split(/[\\/]/).pop()}` : `Imported ${imported.length} recordings`;
        this.toast("success", text, take ? { label: "Transcribe…", run: () => (this.transcriptTake = take) } : undefined);
      }
      for (const f of failed) this.toast("error", `Couldn't import ${f.name}: ${f.error}`);
    } catch (e) {
      this.toast("error", `Import failed: ${e}`);
    } finally {
      ids.forEach(drop);
    }
  }

  async recover(o: Orphan) {
    try {
      const p = await engine.recoverOrphan(o.dir);
      this.lastSaved = p;
      this.toast("success", `Recovered ${p.split(/[\\/]/).pop()}`, { label: "Show", run: () => engine.revealTake(p) });
    } catch (e) {
      this.toast("error", `Recovery failed: ${e}`);
    }
    await Promise.all([this.loadOrphans(), this.loadTakes()]);
  }

  async discard(o: Orphan) {
    try {
      await engine.discardOrphan(o.dir);
    } catch (e) {
      this.toast("error", String(e));
    }
    await this.loadOrphans();
  }

  // ---- updates

  async checkForUpdate(manual: boolean) {
    try {
      const u = await check();
      if (u) {
        this.pendingUpdate = u;
        this.update = { version: u.version, notes: u.body ?? "", phase: "available", progress: 0 };
      } else if (manual) {
        this.toast("info", "Earwig is up to date.");
      }
    } catch (e) {
      if (manual) this.toast("error", `Update check failed: ${e}`);
    }
  }

  async installUpdate() {
    const u = this.pendingUpdate;
    if (!u || !this.update) return;
    if (this.isRecording) {
      this.toast("info", "Finish recording first — the update restarts Earwig.");
      return;
    }
    this.update.phase = "downloading";
    let total = 0;
    let got = 0;
    try {
      await u.downloadAndInstall((ev) => {
        if (ev.event === "Started") total = ev.data.contentLength ?? 0;
        if (ev.event === "Progress") {
          got += ev.data.chunkLength;
          if (this.update && total) this.update.progress = got / total;
        }
      });
      this.update.phase = "ready";
      await relaunch();
    } catch (e) {
      this.update.phase = "error";
      this.update.error = String(e);
    }
  }
}

export function applyTheme(theme: Settings["theme"]) {
  const root = document.documentElement;
  if (theme === "system") delete root.dataset.theme;
  else root.dataset.theme = theme;
}

export const app = new AppStore();
