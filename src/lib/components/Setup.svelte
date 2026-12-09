<script lang="ts">
  import { open } from "@tauri-apps/plugin-dialog";
  import { engine, type DeviceKind, type Settings } from "../engine";
  import { accelerator, prettyAccelerator } from "../format";
  import { app } from "../stores.svelte";
  import TranscriptionSetup from "./TranscriptionSetup.svelte";

  const s = $derived(app.settings!);
  const locked = $derived(app.isRecording || app.isBusy);
  let capturing = $state(false);

  const DEFAULT = "__default__";
  const OFF = "__off__";

  function devicesOf(kind: DeviceKind) {
    return app.devices.filter((d) => d.kind === kind);
  }

  function selection(kind: DeviceKind): string {
    const enabled = kind === "capture" ? s.micEnabled : s.systemEnabled;
    const follow = kind === "capture" ? s.followDefaultMic : s.followDefaultSystem;
    const id = kind === "capture" ? s.micId : s.systemId;
    if (!enabled) return OFF;
    if (follow || !id) return DEFAULT;
    return id;
  }

  function pick(kind: DeviceKind, value: string) {
    const patch: Partial<Settings> =
      kind === "capture"
        ? { micEnabled: value !== OFF, followDefaultMic: value === DEFAULT, micId: value === DEFAULT || value === OFF ? s.micId : value }
        : {
            systemEnabled: value !== OFF,
            followDefaultSystem: value === DEFAULT,
            systemId: value === DEFAULT || value === OFF ? s.systemId : value,
          };
    app.saveSettings(patch);
  }

  function defaultName(kind: DeviceKind) {
    return devicesOf(kind).find((d) => d.isDefault)?.name ?? "none";
  }

  function missing(kind: DeviceKind) {
    const sel = selection(kind);
    return sel !== OFF && sel !== DEFAULT && !app.devices.some((d) => d.id === sel);
  }

  async function chooseFolder() {
    const dir = await open({ directory: true, defaultPath: s.outputDir, title: "Choose where recordings are saved" });
    if (typeof dir === "string") app.saveSettings({ outputDir: dir });
  }

  function onHotkey(e: KeyboardEvent) {
    if (!capturing) return;
    e.preventDefault();
    e.stopPropagation();
    if (e.key === "Escape") {
      capturing = false;
      return;
    }
    const acc = accelerator(e);
    if (acc) {
      capturing = false;
      app.saveSettings({ globalHotkey: acc, globalHotkeyEnabled: true });
    }
  }

  const qualities = [
    { v: 0, label: "Best (V0, ~245 kbps)" },
    { v: 2, label: "Standard (V2, ~190 kbps)" },
    { v: 4, label: "Smaller (V4, ~165 kbps)" },
    { v: 6, label: "Speech (V6, ~115 kbps)" },
  ];
</script>

<svelte:window onkeydown={onHotkey} />

<div class="flex flex-col gap-4 px-1 pb-3">
  {#if locked}
    <p class="rounded-lg bg-raised px-3 py-2 text-[13px] text-muted">Device and format changes apply to the next recording.</p>
  {/if}

  <fieldset class="group-set">
    <legend>Sources</legend>
    {#each [{ kind: "capture" as const, label: "Microphone" }, { kind: "render" as const, label: "System audio from" }] as src}
      <label class="row">
        <span>{src.label}</span>
        <select class="field flex-1" value={selection(src.kind)} onchange={(e) => pick(src.kind, (e.target as HTMLSelectElement).value)}>
          <option value={DEFAULT}>Windows default — {defaultName(src.kind)}</option>
          {#each devicesOf(src.kind) as d (d.id)}
            <option value={d.id}>{d.name}</option>
          {/each}
          {#if missing(src.kind)}
            <option value={selection(src.kind)}>Unavailable device</option>
          {/if}
          <option value={OFF}>Off — don't record</option>
        </select>
      </label>
    {/each}
    <div class="flex items-center justify-between gap-2">
      <p class="text-[13px] text-muted">“Windows default” follows changes, even mid-recording.</p>
      <button class="btn shrink-0" onclick={() => app.loadDevices()}>Refresh</button>
    </div>
  </fieldset>

  <fieldset class="group-set">
    <legend>Output</legend>
    <div class="row">
      <span>Folder</span>
      <p class="selectable flex-1 truncate rounded-lg border border-line bg-bg px-2.5 py-1.5 font-mono text-[13px]" title={s.outputDir}>{s.outputDir}</p>
    </div>
    <div class="flex justify-end gap-2">
      <button class="btn" onclick={chooseFolder}>Change…</button>
      <button class="btn" onclick={() => engine.openOutputFolder()}>Open</button>
    </div>
    <label class="row">
      <span>Layout</span>
      <select class="field flex-1" value={s.mode} onchange={(e) => app.saveSettings({ mode: (e.target as HTMLSelectElement).value as Settings["mode"] })}>
        <option value="mixed">Mixed stereo</option>
        <option value="split">Split — mic left, system right</option>
      </select>
    </label>
    <label class="row">
      <span>MP3 quality</span>
      <select class="field flex-1" value={String(s.vbrQuality)} onchange={(e) => app.saveSettings({ vbrQuality: Number((e.target as HTMLSelectElement).value) })}>
        {#each qualities as q}
          <option value={String(q.v)}>{q.label}</option>
        {/each}
      </select>
    </label>
    <label class="row">
      <span>Auto-stop</span>
      <select
        class="field flex-1"
        value={String(s.autoStopSilenceMinutes)}
        onchange={(e) => app.saveSettings({ autoStopSilenceMinutes: Number((e.target as HTMLSelectElement).value) })}
      >
        <option value="0">Never</option>
        {#each [2, 5, 10, 30, 60] as m}
          <option value={String(m)}>After {m} minutes of silence</option>
        {/each}
      </select>
    </label>
    <label class="toggle">
      <input type="checkbox" checked={s.backup} onchange={(e) => app.saveSettings({ backup: (e.target as HTMLInputElement).checked })} />
      <span>
        Crash backup
        <small>Keeps a lossless copy while recording so a crash or power cut loses seconds, not the take.</small>
      </span>
    </label>
  </fieldset>

  <fieldset id="transcription-settings" class="group-set">
    <legend>Transcription</legend>
    <TranscriptionSetup />
  </fieldset>

  <fieldset class="group-set">
    <legend>Shortcuts</legend>
    <label class="toggle">
      <input
        type="checkbox"
        checked={s.globalHotkeyEnabled}
        onchange={(e) => app.saveSettings({ globalHotkeyEnabled: (e.target as HTMLInputElement).checked })}
      />
      <span>
        Global record/stop hotkey
        <small>Works while Earwig is in the background.</small>
      </span>
    </label>
    <div class="row">
      <span>Hotkey</span>
      <button class="field flex-1 text-left font-mono {capturing ? '!border-copper text-copper' : ''}" onclick={() => (capturing = !capturing)}>
        {capturing ? "Press a key combination… (Esc to cancel)" : prettyAccelerator(s.globalHotkey)}
      </button>
    </div>
    <p class="text-[13px] text-muted">In the window: Ctrl+R record/stop · Ctrl+P pause · Ctrl+M mute mic · Ctrl+, settings</p>
  </fieldset>

  <fieldset class="group-set">
    <legend>App</legend>
    <label class="row">
      <span>Theme</span>
      <select class="field flex-1" value={s.theme} onchange={(e) => app.saveSettings({ theme: (e.target as HTMLSelectElement).value as Settings["theme"] })}>
        <option value="system">Match Windows</option>
        <option value="dark">Dark</option>
        <option value="light">Light</option>
      </select>
    </label>
    <label class="toggle">
      <input type="checkbox" checked={s.closeToTray} onchange={(e) => app.saveSettings({ closeToTray: (e.target as HTMLInputElement).checked })} />
      <span>
        Keep running in the tray when closed
        <small>While recording, closing the window always keeps recording in the tray.</small>
      </span>
    </label>
    <label class="toggle">
      <input type="checkbox" checked={s.autoUpdate} onchange={(e) => app.saveSettings({ autoUpdate: (e.target as HTMLInputElement).checked })} />
      <span>Check for updates on launch</span>
    </label>
    <div class="flex items-center justify-between gap-2">
      <p class="font-mono text-[13px] text-muted">Earwig v{app.version}</p>
      <button class="btn" onclick={() => app.checkForUpdate(true)}>Check for updates</button>
    </div>
  </fieldset>
</div>

<style>
  .group-set {
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 8px;
    border-top: 1px solid var(--c-line);
    padding-top: 8px;
  }
  legend {
    font-size: 12px;
    font-weight: 700;
    letter-spacing: 0.12em;
    text-transform: uppercase;
    color: var(--c-copper);
    padding-right: 8px;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 14px;
  }
  .row > span:first-child {
    width: 118px;
    flex-shrink: 0;
    color: var(--c-muted);
  }
  .toggle {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    font-size: 14px;
    cursor: pointer;
  }
  .toggle input {
    margin-top: 3px;
    accent-color: var(--c-copper);
    width: 15px;
    height: 15px;
  }
  .toggle small {
    display: block;
    color: var(--c-muted);
    font-size: 13px;
    margin-top: 1px;
  }
  :global(.btn) {
    border: 1px solid var(--c-line);
    border-radius: 8px;
    padding: 4px 10px;
    font-size: 14px;
    line-height: 20px;
    font-weight: 600;
    color: var(--c-ink);
    background: var(--c-raised);
  }
  :global(.btn:hover) {
    border-color: var(--c-copper);
  }
</style>
