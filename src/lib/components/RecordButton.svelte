<script lang="ts">
  import { app } from "../stores.svelte";

  const label = $derived(
    app.kind === "recording" || app.kind === "paused"
      ? "Stop recording (Ctrl+R)"
      : app.kind === "arming"
        ? "Starting…"
        : app.kind === "finalizing"
          ? "Saving…"
          : "Start recording (Ctrl+R)",
  );
</script>

<button
  class="group relative grid size-28 place-items-center rounded-full transition-transform duration-150 active:scale-95 disabled:cursor-wait [@media(max-height:700px)]:size-20"
  aria-label={label}
  title={label}
  disabled={app.isBusy}
  onclick={() => app.toggleRecord()}
>
  {#if app.kind === "recording"}
    <span class="absolute inset-0 rounded-full border-2 border-rec" style="animation: pulse-ring 1.6s ease-out infinite"></span>
  {/if}
  <span
    class="absolute inset-0 rounded-full border border-line bg-gradient-to-b from-raised to-surface shadow-[inset_0_1px_0_rgb(255_255_255/0.06),0_10px_30px_-10px_rgb(0_0_0/0.6)]"
  ></span>
  <span
    class="absolute inset-[7px] rounded-full border-2 transition-colors {app.isRecording
      ? 'border-rec/70'
      : 'border-copper/40 group-hover:border-copper/80'}"
  ></span>

  {#if app.isBusy}
    <span
      class="relative size-10 rounded-full border-[3px] border-copper/30 border-t-copper"
      style="animation: spin 0.8s linear infinite"
    ></span>
  {:else if app.isRecording}
    <span
      class="relative size-10 rounded-[10px] bg-rec shadow-[0_0_24px_-2px_var(--c-rec)] transition-all {app.kind === 'paused'
        ? 'opacity-60'
        : ''}"
    ></span>
  {:else}
    <span
      class="relative size-14 rounded-full bg-gradient-to-b from-[#ff7462] to-rec shadow-[0_0_28px_-6px_var(--c-rec)] transition-transform group-hover:scale-105 [@media(max-height:700px)]:size-11"
    ></span>
  {/if}
</button>
