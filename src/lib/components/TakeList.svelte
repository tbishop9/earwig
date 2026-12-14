<script lang="ts">
  import { convertFileSrc } from "@tauri-apps/api/core";
  import { ask, open } from "@tauri-apps/plugin-dialog";
  import { engine, type Take } from "../engine";
  import { formatBytes, formatDuration, formatWhen } from "../format";
  import { app } from "../stores.svelte";
  import TranscriptionProgress from "./TranscriptionProgress.svelte";

  let playing = $state<string | null>(null);
  let renaming = $state<string | null>(null);
  let draft = $state("");
  let audio: HTMLAudioElement | undefined = $state();

  const recordingPath = $derived(app.status?.outputPath ?? null);
  const takes = $derived(app.takes.filter((t) => t.path !== recordingPath));

  function play(t: Take) {
    if (!audio) return;
    if (playing === t.path) {
      audio.pause();
      playing = null;
      return;
    }
    audio.src = convertFileSrc(t.path);
    audio.play().catch((e) => app.toast("error", `Can't play: ${e}`));
    playing = t.path;
  }

  function startRename(t: Take) {
    renaming = t.path;
    draft = t.name.replace(/\.mp3$/i, "");
  }

  async function commitRename(t: Take) {
    if (renaming !== t.path) return;
    renaming = null;
    const name = draft.trim();
    if (!name || name === t.name.replace(/\.mp3$/i, "")) return;
    try {
      if (playing === t.path) {
        audio?.pause();
        playing = null;
      }
      await engine.renameTake(t.path, name);
      await app.loadTakes();
    } catch (e) {
      app.toast("error", String(e));
    }
  }

  async function remove(t: Take) {
    const ok = await ask(`Move “${t.name}” and any saved transcript to the Recycle Bin?`, { title: "Delete recording", kind: "warning", okLabel: "Delete" });
    if (!ok) return;
    try {
      if (playing === t.path) {
        audio?.pause();
        audio?.removeAttribute("src");
        audio?.load();
        playing = null;
      }
      await engine.deleteTake(t.path);
      await app.loadTakes();
    } catch (e) {
      app.toast("error", String(e));
    }
  }

  async function importDialog() {
    const extensions = await engine.importExtensions();
    const picked = await open({ multiple: true, title: "Import recordings", filters: [{ name: "Audio", extensions }] });
    if (picked) app.importFiles(Array.isArray(picked) ? picked : [picked]);
  }

  async function copyPath(t: Take) {
    await navigator.clipboard.writeText(t.path);
    app.toast("info", "Path copied");
  }

  function focus(node: HTMLInputElement) {
    node.focus();
    node.select();
  }
</script>

<audio bind:this={audio} onended={() => (playing = null)} class="hidden"></audio>

<div class="flex items-center justify-between px-1 pb-2">
  <p class="text-[13px] text-muted">
    {#if app.imports.length}
      Importing {app.imports.length} file{app.imports.length === 1 ? "" : "s"}…
    {:else}
      {app.takes.length} recording{app.takes.length === 1 ? "" : "s"} in folder
    {/if}
  </p>
  <div class="flex gap-1">
    <button
      class="rounded-md px-2 py-1 text-[13px] text-muted hover:bg-raised hover:text-ink disabled:opacity-40"
      title="Import audio files, or drop them on this window"
      onclick={importDialog}>Import…</button
    >
    <button class="rounded-md px-2 py-1 text-[13px] text-muted hover:bg-raised hover:text-ink" onclick={() => app.loadTakes()}>Reload</button>
    <button class="rounded-md px-2 py-1 text-[13px] text-muted hover:bg-raised hover:text-ink" onclick={() => engine.openOutputFolder()}>Open folder</button>
  </div>
</div>

{#if app.imports.length}
  <ul class="mb-1 flex flex-col gap-1" aria-label="Importing">
    {#each app.imports as item (item.id)}
      <li class="flex items-center gap-2 rounded-xl border border-copper/40 bg-copper/8 px-2 py-1.5">
        <span class="grid size-8 shrink-0 place-items-center rounded-full border border-line text-copper">
          <svg viewBox="0 0 24 24" class="size-3.5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"
            ><path d="M12 4v11m-4-4 4 4 4-4M5 20h14" /></svg
          >
        </span>
        <div class="min-w-0 flex-1">
          <p class="truncate text-sm font-medium" title={item.name}>{item.name}</p>
          <div class="mt-1 flex items-center gap-2">
            <progress class="block h-1.5 min-w-0 flex-1 accent-copper" max="100" value={item.fraction === null ? undefined : item.fraction * 100} aria-label="Import progress"></progress>
            <span class="w-24 shrink-0 text-right font-mono text-xs text-muted tabular-nums">
              {#if item.fraction === null}Waiting…{:else if item.fraction >= 0.995}Finishing…{:else}{Math.floor(item.fraction * 100)}%{/if}
            </span>
          </div>
        </div>
      </li>
    {/each}
  </ul>
{/if}

{#if takes.length === 0 && app.imports.length === 0}
  <div class="grid place-items-center gap-2 py-6 text-center">
    <svg viewBox="0 0 24 24" class="size-8 text-faint" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"
      ><path d="M9 18V6l10-2v12" /><circle cx="6" cy="18" r="3" /><circle cx="16" cy="16" r="3" /></svg
    >
    <p class="text-sm text-muted">No recordings yet.</p>
    <p class="text-[13px] text-muted">Press the red button or Ctrl+R, or drop audio files here to transcribe them.</p>
  </div>
{:else}
  <ul class="flex flex-col gap-1">
    {#each takes as t (t.path)}
      <li
        class="group flex items-center gap-2 rounded-xl border px-2 py-1 transition-colors {app.lastSaved === t.path
          ? 'border-copper/50 bg-copper/8'
          : 'border-transparent hover:border-line hover:bg-surface'}"
      >
        <button
          class="grid size-8 shrink-0 place-items-center rounded-full border border-line text-ink hover:border-copper hover:text-copper"
          aria-label={playing === t.path ? "Pause" : "Play"}
          onclick={() => play(t)}
        >
          {#if playing === t.path}
            <svg viewBox="0 0 24 24" class="size-3.5" fill="currentColor"><rect x="6" y="5" width="4" height="14" rx="1" /><rect x="14" y="5" width="4" height="14" rx="1" /></svg>
          {:else}
            <svg viewBox="0 0 24 24" class="ml-0.5 size-3.5" fill="currentColor"><path d="M7 5v14l12-7z" /></svg>
          {/if}
        </button>
        <div class="min-w-0 flex-1">
          {#if renaming === t.path}
            <input
              class="field w-full py-0.5"
              bind:value={draft}
              use:focus
              onkeydown={(e) => {
                if (e.key === "Enter") commitRename(t);
                if (e.key === "Escape") renaming = null;
              }}
              onblur={() => commitRename(t)}
            />
          {:else}
            <button class="block max-w-full truncate text-left text-sm font-medium" title="Double-click to rename" ondblclick={() => startRename(t)}
              >{t.name.replace(/\.mp3$/i, "")}</button
            >
          {/if}
          <p class="font-mono text-xs text-muted">
            {formatWhen(t.modified)} · {formatDuration(t.duration)} · {formatBytes(t.size)}
          </p>
          {#if app.transcribingPath === t.path}
            <TranscriptionProgress status={app.transcriptionProgress} duration={t.duration} compact />
          {/if}
        </div>
        <div class="flex shrink-0 gap-0.5 opacity-60 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100">
          <button
            class="iconbtn {t.hasTranscript || app.transcribingPath === t.path ? '!text-copper' : ''}"
            title={app.transcribingPath === t.path ? "Transcribing…" : t.hasTranscript ? "View transcript" : "Transcribe…"}
            aria-label={app.transcribingPath === t.path ? "Transcribing…" : t.hasTranscript ? "View transcript" : "Transcribe…"}
            onclick={() => { audio?.pause(); playing = null; app.transcriptTake = t; }}
          >
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M5 3h10l4 4v14H5zM14 3v5h5M8 12h8m-8 4h6" /></svg>
          </button>
          <button class="iconbtn disabled:opacity-40" title="Rename" aria-label="Rename" disabled={app.transcribingPath === t.path} onclick={() => startRename(t)}>
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M4 20h4L19 9l-4-4L4 16v4zM14 6l4 4" /></svg>
          </button>
          <button class="iconbtn" title="Show in Explorer" aria-label="Show in Explorer" onclick={() => engine.revealTake(t.path)}>
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" /></svg>
          </button>
          <button class="iconbtn" title="Copy path" aria-label="Copy path" onclick={() => copyPath(t)}>
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><rect x="8" y="8" width="12" height="12" rx="2" /><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2" /></svg>
          </button>
          <button class="iconbtn hover:!text-rec disabled:opacity-40" title="Delete" aria-label="Delete" disabled={app.transcribingPath === t.path} onclick={() => remove(t)}>
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M4 7h16M10 11v6M14 11v6M6 7l1 12a2 2 0 0 0 2 2h6a2 2 0 0 0 2-2l1-12M9 7V4h6v3" /></svg>
          </button>
        </div>
      </li>
    {/each}
  </ul>
{/if}

<style>
  :global(.iconbtn) {
    display: grid;
    place-items: center;
    width: 28px;
    height: 28px;
    border-radius: 8px;
    color: var(--c-muted);
  }
  :global(.iconbtn:hover) {
    background: var(--c-raised);
    color: var(--c-ink);
  }
  :global(.iconbtn svg) {
    width: 15px;
    height: 15px;
  }
</style>
