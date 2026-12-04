<script lang="ts">
  import { engine } from "../engine";
  import { app } from "../stores.svelte";

  let list: HTMLDivElement | undefined = $state();
  let follow = $state(true);
  let level = $state<"all" | "info" | "warn">("info");

  const rank: Record<string, number> = { TRACE: 0, DEBUG: 1, INFO: 2, WARN: 3, ERROR: 4 };
  const min = $derived(level === "all" ? 0 : level === "info" ? 2 : 3);
  const lines = $derived(app.logs.filter((l) => (rank[l.level] ?? 2) >= min));

  $effect(() => {
    lines.length;
    if (follow && list) queueMicrotask(() => list && (list.scrollTop = list.scrollHeight));
  });

  function onScroll() {
    if (!list) return;
    follow = list.scrollHeight - list.scrollTop - list.clientHeight < 24;
  }

  async function copy() {
    await navigator.clipboard.writeText(lines.map((l) => `${l.time} ${l.level} ${l.target}: ${l.message}`).join("\n"));
    app.toast("info", "Log copied");
  }

  const color: Record<string, string> = { ERROR: "text-rec", WARN: "text-warn", INFO: "text-ok", DEBUG: "text-muted", TRACE: "text-faint" };
</script>

<div class="flex h-full flex-col gap-2 px-1 pb-2">
  {#if app.status}
    <div class="grid grid-cols-2 gap-2 font-mono text-[10.5px]">
      <div class="rounded-lg bg-raised px-2 py-1.5">
        <p class="text-faint">MIC</p>
        <p>{app.status.mic} · offset {app.status.micOffsetMs.toFixed(2)} ms</p>
      </div>
      <div class="rounded-lg bg-raised px-2 py-1.5">
        <p class="text-faint">SYSTEM</p>
        <p>{app.status.system} · offset {app.status.systemOffsetMs.toFixed(2)} ms</p>
      </div>
    </div>
  {/if}
  <div class="flex items-center gap-2">
    <select class="field py-1 text-[11px]" bind:value={level} aria-label="Log level">
      <option value="info">Info and above</option>
      <option value="warn">Warnings only</option>
      <option value="all">Everything</option>
    </select>
    <span class="flex-1"></span>
    <button class="btn" onclick={copy}>Copy</button>
    <button class="btn" onclick={() => engine.openLogFolder()}>Log folder</button>
  </div>
  <div
    bind:this={list}
    onscroll={onScroll}
    class="selectable min-h-0 flex-1 overflow-auto rounded-xl border border-line bg-bg p-2 font-mono text-[10.5px] leading-[1.55]"
  >
    {#each lines as l}
      <div class="break-words whitespace-pre-wrap">
        <span class="text-faint">{l.time}</span>
        <span class={color[l.level] ?? ""}>{l.level.padEnd(5)}</span>
        <span>{l.message}</span>
      </div>
    {:else}
      <p class="text-faint">Nothing logged yet.</p>
    {/each}
  </div>
</div>
