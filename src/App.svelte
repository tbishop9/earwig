<script lang="ts">
  import { onMount } from "svelte";
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import { getCurrentWebview } from "@tauri-apps/api/webview";
  import { app, type Tab } from "./lib/stores.svelte";
  import { formatElapsed } from "./lib/format";
  import { engine } from "./lib/engine";
  import RecordButton from "./lib/components/RecordButton.svelte";
  import ChannelStrip from "./lib/components/ChannelStrip.svelte";
  import TakeList from "./lib/components/TakeList.svelte";
  import Setup from "./lib/components/Setup.svelte";
  import Diagnostics from "./lib/components/Diagnostics.svelte";
  import Banners from "./lib/components/Banners.svelte";
  import Toasts from "./lib/components/Toasts.svelte";
  import TranscriptDialog from "./lib/components/TranscriptDialog.svelte";

  let ready = $state(false);
  /** Supported audio files are being dragged over the window. */
  let dropping = $state(false);
  let importable = (_: string) => false;

  onMount(() => {
    engine.importExtensions().then((exts) => {
      importable = (p) => exts.includes(p.split(".").pop()?.toLowerCase() ?? "");
    });
    const unlisten = getCurrentWebview().onDragDropEvent(({ payload }) => {
      if (payload.type === "enter") dropping = payload.paths.some((p) => importable(p));
      else if (payload.type === "leave") dropping = false;
      else if (payload.type === "drop") {
        dropping = false;
        const files = payload.paths.filter((p) => importable(p));
        if (files.length) app.importFiles(files);
        else if (payload.paths.length) app.toast("error", "Drop audio files (MP3, WAV, M4A, FLAC, OGG…) to import them.");
      }
    });

    app
      .init()
      .catch((e) => app.toast("error", `Startup problem: ${e}`))
      .finally(() => {
        ready = true;
        getCurrentWindow().show();
      });
    return () => {
      unlisten.then((f) => f());
    };
  });

  const elapsed = $derived(app.status?.elapsed ?? 0);
  const fileName = $derived(app.status?.outputPath.split(/[\\/]/).pop() ?? "");

  const caption = $derived.by(() => {
    switch (app.kind) {
      case "arming":
        return "Starting…";
      case "recording":
        return fileName;
      case "paused":
        return "Paused — " + fileName;
      case "finalizing":
        return "Saving…";
      case "error":
        return "Couldn’t record — see the message below";
      default:
        return "Ready";
    }
  });

  $effect(() => {
    const t = app.kind === "recording" ? `● ${formatElapsed(elapsed)} — Earwig` : app.kind === "paused" ? `❚❚ ${formatElapsed(elapsed)} — Earwig` : "Earwig";
    getCurrentWindow().setTitle(t).catch(() => {});
  });

  function onKey(e: KeyboardEvent) {
    // Block WebView reload / devtools-ish keys in all builds.
    if (e.key === "F5" || (e.ctrlKey && e.key.toLowerCase() === "r" && e.shiftKey)) {
      e.preventDefault();
      return;
    }
    if (!e.ctrlKey || e.altKey) return;
    const k = e.key.toLowerCase();
    if (k === "r") {
      e.preventDefault();
      app.toggleRecord();
    } else if (k === "m") {
      e.preventDefault();
      app.toggleMute();
    } else if (k === "p") {
      e.preventDefault();
      app.togglePause();
    } else if (k === ",") {
      e.preventDefault();
      app.tab = "setup";
    }
  }

  const tabs: { id: Tab; label: string }[] = [
    { id: "takes", label: "Recordings" },
    { id: "setup", label: "Setup" },
    { id: "log", label: "Diagnostics" },
  ];
</script>

<svelte:window onfocus={() => ready && app.loadDevices()} onkeydown={onKey} oncontextmenu={(e) => import.meta.env.PROD && e.preventDefault()} />

<div class="flex h-full flex-col">
  <!-- Header -->
  <header class="flex items-center gap-2.5 px-4 pt-3">
    <svg viewBox="0 0 64 64" class="size-6" aria-hidden="true">
      <g fill="var(--c-copper)">
        <ellipse cx="32" cy="15" rx="5" ry="4.4" />
        <rect x="27" y="20" width="10" height="7" rx="3" />
        <rect x="25.5" y="28" width="13" height="11" rx="4" />
        <rect x="26.5" y="40" width="11" height="4.5" rx="2.2" />
        <rect x="27.5" y="45.5" width="9" height="4" rx="2" />
      </g>
      <g stroke="var(--c-copper)" stroke-width="2.6" fill="none" stroke-linecap="round">
        <path d="M30 13c-2-5-6-7-11-7.5M34 13c2-5 6-7 11-7.5" stroke-width="1.6" />
        <path d="M29.5 49c-7 3-7.5 11 0 11.5M34.5 49c7 3 7.5 11 0 11.5" />
      </g>
      <circle cx="32" cy="55" r="3" fill="var(--c-rec)" />
    </svg>
    <h1 class="text-lg font-bold tracking-tight">Earwig</h1>
    <span class="flex-1"></span>
    {#if app.kind === "recording"}
      <span class="flex items-center gap-1.5 rounded-full bg-rec/15 px-2.5 py-0.5 text-xs font-bold tracking-[0.14em] text-rec">
        <span class="size-1.5 rounded-full bg-rec" style="animation: pulse-ring 1.2s ease-out infinite"></span>REC
      </span>
    {:else if app.kind === "paused"}
      <span class="rounded-full bg-warn/15 px-2.5 py-0.5 text-xs font-bold tracking-[0.14em] text-warn">PAUSED</span>
    {/if}
  </header>

  <!-- Transport -->
  <section class="flex flex-col items-center px-4 pt-2 pb-2.5">
    <div class="relative flex items-center justify-center">
      <RecordButton />
      {#if app.isRecording}
        <button
          class="absolute -right-16 grid size-11 place-items-center rounded-full border border-line bg-surface text-ink transition-colors hover:border-copper hover:text-copper"
          aria-label={app.kind === "paused" ? "Resume (Ctrl+P)" : "Pause (Ctrl+P)"}
          title={app.kind === "paused" ? "Resume (Ctrl+P)" : "Pause (Ctrl+P)"}
          onclick={() => app.togglePause()}
        >
          {#if app.kind === "paused"}
            <svg viewBox="0 0 24 24" class="ml-0.5 size-4" fill="currentColor"><path d="M7 5v14l12-7z" /></svg>
          {:else}
            <svg viewBox="0 0 24 24" class="size-4" fill="currentColor"><rect x="6" y="5" width="4" height="14" rx="1" /><rect x="14" y="5" width="4" height="14" rx="1" /></svg>
          {/if}
        </button>
      {/if}
    </div>
    <p
      class="mt-2 font-mono text-[40px] leading-none font-semibold tracking-tight tabular-nums [@media(max-height:700px)]:text-[32px] {app.kind === 'recording'
        ? 'text-ink'
        : app.kind === 'paused'
          ? 'text-warn'
          : 'text-muted'}"
      aria-live="off"
    >
      {formatElapsed(elapsed)}
    </p>
    <p class="mt-1 max-w-full truncate text-sm text-muted" title={caption}>{caption}</p>
    {#if app.engineState.state === "error"}
      <div class="mt-2 w-full rounded-xl border border-rec/40 bg-rec/10 px-3 py-2 text-sm">
        <p class="selectable break-words">{app.engineState.message}</p>
        <button class="mt-1 text-[13px] font-semibold text-muted hover:text-ink" onclick={() => engine.dismissError()}
          >Dismiss</button
        >
      </div>
    {/if}
    {#if app.status?.writeError}
      <p class="mt-2 rounded-lg bg-rec/10 px-3 py-1.5 text-[13px] text-rec">Disk problem: {app.status.writeError}</p>
    {/if}
  </section>

  <!-- Channels -->
  {#if app.settings}
    <div class="flex flex-col gap-1.5 px-4">
      <ChannelStrip which="mic" />
      <ChannelStrip which="sys" />
    </div>
  {/if}

  <!-- Lower panel -->
  <div class="relative mt-2 flex min-h-0 flex-1 flex-col border-t border-line bg-surface/60">
    {#if dropping}
      <div class="pointer-events-none absolute inset-2 z-30 grid place-items-center rounded-xl border-2 border-dashed border-copper bg-bg/85 text-center">
        <div>
          <p class="text-base font-semibold text-copper">Drop to import</p>
          <p class="mt-1 text-[13px] text-muted">Copied to your recordings folder, ready to transcribe</p>
        </div>
      </div>
    {/if}
    <div class="px-4"><Banners /></div>
    <div class="flex gap-1 px-4 pt-1" role="tablist">
      {#each tabs as t}
        <button
          role="tab"
          aria-selected={app.tab === t.id}
          class="relative rounded-lg px-2.5 py-1 text-sm font-semibold transition-colors {app.tab === t.id ? 'text-ink' : 'text-muted hover:text-ink'}"
          onclick={() => (app.tab = t.id)}
        >
          {t.label}
          {#if app.tab === t.id}
            <span class="absolute inset-x-2.5 -bottom-px h-0.5 rounded bg-copper"></span>
          {/if}
        </button>
      {/each}
    </div>
    <div class="min-h-0 flex-1 overflow-x-hidden overflow-y-auto px-3 pt-2">
      {#if !ready || !app.settings}
        <p class="p-3 text-sm text-muted">Loading…</p>
      {:else if app.tab === "takes"}
        <TakeList />
      {:else if app.tab === "setup"}
        <Setup />
      {:else}
        <Diagnostics />
      {/if}
    </div>
  </div>
</div>

<Toasts />
<TranscriptDialog />
