<script lang="ts">
  import { app } from "../stores.svelte";
</script>

<div class="pointer-events-none fixed inset-x-3 bottom-3 z-40 flex flex-col items-center gap-2" aria-live="polite">
  {#each app.toasts as t (t.id)}
    <div
      class="pointer-events-auto flex max-w-full items-center gap-3 rounded-xl border bg-raised px-3.5 py-2 text-[12px] shadow-xl shadow-black/30 {t.kind ===
      'error'
        ? 'border-rec/50'
        : t.kind === 'success'
          ? 'border-ok/40'
          : 'border-line'}"
      style="animation: toast-in 0.18s ease-out"
    >
      <span
        class="size-2 shrink-0 rounded-full {t.kind === 'error' ? 'bg-rec' : t.kind === 'success' ? 'bg-ok' : 'bg-copper'}"
      ></span>
      <span class="min-w-0 break-words">{t.text}</span>
      {#if t.action}
        <button
          class="shrink-0 font-semibold text-copper hover:text-copper-hi"
          onclick={() => {
            t.action?.run();
            app.dismissToast(t.id);
          }}>{t.action.label}</button
        >
      {/if}
      <button class="shrink-0 text-faint hover:text-ink" aria-label="Dismiss" onclick={() => app.dismissToast(t.id)}>✕</button>
    </div>
  {/each}
</div>
