<script lang="ts">
  import { app } from "../stores.svelte";
  import { formatDb, fromDb, toDb } from "../format";
  import Meter from "./Meter.svelte";

  let { which }: { which: "mic" | "sys" } = $props();

  const MIN_DB = -24;
  const MAX_DB = 12;

  const s = $derived(app.settings);
  const enabled = $derived(which === "mic" ? s?.micEnabled : s?.systemEnabled);
  const gain = $derived(which === "mic" ? (s?.micGain ?? 1) : (s?.sysGain ?? 1));
  const gainDb = $derived(Math.max(MIN_DB, Math.min(MAX_DB, toDb(gain))));
  const fill = $derived(((gainDb - MIN_DB) / (MAX_DB - MIN_DB)) * 100);
  const muted = $derived(which === "mic" && app.micMuted);
  const status = $derived(app.status ? (which === "mic" ? app.status.mic : app.status.system) : null);

  const deviceName = $derived.by(() => {
    if (!s) return "";
    if (!enabled) return "Off";
    const liveId = app.status ? (which === "mic" ? app.status.micDevice : app.status.systemDevice) : null;
    const follow = which === "mic" ? s.followDefaultMic : s.followDefaultSystem;
    const kind = which === "mic" ? "capture" : "render";
    const id = liveId ?? (follow ? app.devices.find((d) => d.kind === kind && d.isDefault)?.id : which === "mic" ? s.micId : s.systemId);
    const dev = app.devices.find((d) => d.id === id);
    const name = dev?.name ?? (id ? "Saved device not connected" : "No device found");
    return follow && !liveId ? `${name} · default` : name;
  });

  const deviceMissing = $derived(deviceName === "Saved device not connected" || deviceName === "No device found");

  function onInput(e: Event) {
    const db = Number((e.target as HTMLInputElement).value);
    app.setGain(which, Math.abs(db) < 0.25 ? 1 : fromDb(db));
  }
</script>

<section class="rounded-2xl border border-line bg-surface/80 px-4 pt-3 pb-2.5 {enabled ? '' : 'opacity-50'}">
  <header class="mb-2 flex items-center gap-2">
    <span class="grid size-6 place-items-center rounded-md bg-raised text-copper" aria-hidden="true">
      {#if which === "mic"}
        <svg viewBox="0 0 24 24" class="size-3.5" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round"
          ><rect x="9" y="3" width="6" height="11" rx="3" /><path d="M5 11a7 7 0 0 0 14 0M12 18v3" /></svg
        >
      {:else}
        <svg viewBox="0 0 24 24" class="size-3.5" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round"
          ><path d="M4 10v4h4l5 4V6L8 10H4z" /><path d="M16.5 8.5a5 5 0 0 1 0 7M19 6a8.5 8.5 0 0 1 0 12" /></svg
        >
      {/if}
    </span>
    <div class="min-w-0 flex-1">
      <div class="flex items-baseline gap-2">
        <h2 class="text-[13px] font-semibold tracking-wide">{which === "mic" ? "Microphone" : "System audio"}</h2>
        {#if status === "lost"}
          <span class="rounded bg-warn/15 px-1.5 text-[10px] font-semibold text-warn uppercase">disconnected</span>
        {:else if status === "waiting"}
          <span class="rounded bg-raised px-1.5 text-[10px] font-semibold text-muted uppercase">waiting</span>
        {/if}
      </div>
      <p class="truncate text-[11px] {deviceMissing ? 'text-warn' : 'text-muted'}" title={deviceName}>{deviceName}</p>
    </div>
    {#if which === "mic"}
      <button
        class="rounded-lg border px-2.5 py-1 text-[11px] font-semibold tracking-wide transition-colors {muted
          ? 'border-rec/60 bg-rec/15 text-rec'
          : 'border-line text-muted hover:border-copper/60 hover:text-ink'}"
        aria-pressed={muted}
        title="Mute microphone (Ctrl+M)"
        disabled={!enabled}
        onclick={() => app.toggleMute()}>{muted ? "MUTED" : "MUTE"}</button
      >
    {/if}
  </header>

  <Meter {which} {muted} />

  <div class="mt-1.5 flex items-center gap-3">
    <input
      class="gain flex-1"
      type="range"
      min={MIN_DB}
      max={MAX_DB}
      step="0.5"
      value={gainDb}
      style="--fill: {fill}%"
      aria-label="{which === 'mic' ? 'Microphone' : 'System'} gain"
      disabled={!enabled}
      oninput={onInput}
      ondblclick={() => app.setGain(which, 1)}
      title="Double-click to reset to 0 dB"
    />
    <span class="w-16 text-right font-mono text-[11px] text-muted tabular-nums">{formatDb(gainDb)}</span>
  </div>
  {#if status === "lost"}
    <p class="mt-1 text-[11px] text-warn">Recording silence on this source until the device comes back.</p>
  {/if}
</section>
