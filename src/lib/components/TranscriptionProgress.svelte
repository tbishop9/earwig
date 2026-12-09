<script lang="ts">
  import type { TranscriptionProgress } from "../engine";
  import { formatElapsed } from "../format";

  let { status, duration, compact = false }: {
    status: TranscriptionProgress | null;
    duration: number | null;
    compact?: boolean;
  } = $props();

  const total = $derived(duration && duration > 0 ? duration : null);
  const seconds = $derived(status?.savedSeconds ?? 0);
  const percent = $derived(status?.finishing ? 100 : total && !status?.wholeRecording ? Math.min(99, Math.floor(seconds / total * 100)) : undefined);
  const label = $derived(status?.finishing ? "Saving transcript…" : status?.wholeRecording ? "Transcribing full recording…" : status ? "Transcribing audio parts…" : "Preparing audio…");
</script>

<div class="flex flex-col gap-1 {compact ? 'mt-1 max-w-40' : ''}">
  <p role="status" class="flex items-center justify-between gap-2 text-copper {compact ? 'text-[10px]' : 'text-[12px] font-semibold'}">
    <span>{label}</span>
    {#if percent !== undefined}<span class="font-mono tabular-nums">{percent}%</span>{/if}
  </p>
  <progress class="block h-1.5 w-full accent-copper" max="100" value={percent || undefined} aria-label="Transcription progress"></progress>
  {#if !compact && status && !status.finishing && !status.wholeRecording}
    <p class="text-[11px] text-muted">
      {#if total}{formatElapsed(Math.min(seconds, total))} of {formatElapsed(total)} transcribed
      {:else}{status.savedParts} audio {status.savedParts === 1 ? "part" : "parts"} saved{/if}
    </p>
  {/if}
</div>
