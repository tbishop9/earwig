<script lang="ts">
  import { formatBytes, formatDuration } from "../format";
  import { app } from "../stores.svelte";

  let busy = $state<string | null>(null);

  function when(iso: string) {
    const d = new Date(iso);
    return isNaN(+d) ? iso : d.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
  }

  async function run(dir: string, f: () => Promise<void>) {
    busy = dir;
    try {
      await f();
    } finally {
      busy = null;
    }
  }
</script>

<div class="flex flex-col gap-2 empty:hidden">
  {#each app.orphans as o (o.dir)}
    <div class="rounded-xl border border-warn/40 bg-warn/10 px-3 py-2.5">
      <p class="text-[12.5px] font-semibold">Unfinished recording from {when(o.meta.startedAt)}</p>
      <p class="text-[11px] text-muted">
        {#if o.backupSeconds > 0}
          {formatDuration(o.backupSeconds)} can be recovered from the crash backup.
        {:else}
          A partial MP3 ({formatBytes(o.partialBytes)}) was left behind.
        {/if}
      </p>
      <div class="mt-2 flex gap-2">
        <button class="btn !border-warn/50" disabled={busy !== null} onclick={() => run(o.dir, () => app.recover(o))}>
          {busy === o.dir ? "Recovering…" : "Recover take"}
        </button>
        <button class="rounded-lg px-3 text-[12px] text-muted hover:text-ink" disabled={busy !== null} onclick={() => run(o.dir, () => app.discard(o))}
          >Discard</button
        >
      </div>
    </div>
  {/each}

  {#if app.update}
    <div class="rounded-xl border border-copper/40 bg-copper/10 px-3 py-2.5">
      {#if app.update.phase === "available"}
        <div class="flex items-center gap-3">
          <p class="flex-1 text-[12.5px]"><span class="font-semibold">Earwig {app.update.version}</span> is available.</p>
          <button class="btn" onclick={() => app.installUpdate()}>Install &amp; restart</button>
          <button class="text-[12px] text-muted hover:text-ink" onclick={() => (app.update = null)}>Later</button>
        </div>
      {:else if app.update.phase === "downloading"}
        <p class="text-[12px]">Downloading {app.update.version}… {Math.round(app.update.progress * 100)}%</p>
        <div class="mt-1.5 h-1 overflow-hidden rounded bg-line">
          <div class="h-full bg-copper transition-[width]" style="width: {app.update.progress * 100}%"></div>
        </div>
      {:else if app.update.phase === "ready"}
        <p class="text-[12px]">Restarting…</p>
      {:else}
        <p class="text-[12px] text-rec">Update failed: {app.update.error}</p>
      {/if}
    </div>
  {/if}
</div>
