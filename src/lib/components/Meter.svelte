<script lang="ts">
  // Canvas level meter: RMS bar, peak line and a decaying peak-hold tick.
  // Reads app.meters on every animation frame (not reactive by design).
  import { onMount } from "svelte";
  import { app } from "../stores.svelte";
  import { meterPosition, toDb } from "../format";

  let { which, muted = false }: { which: "mic" | "sys"; muted?: boolean } = $props();

  let canvas: HTMLCanvasElement;
  const FLOOR = -60;

  onMount(() => {
    const ctx = canvas.getContext("2d")!;
    let raf = 0;
    let rms = 0;
    let peak = 0;
    let hold = 0;
    let holdAt = 0;
    let last = performance.now();

    const css = (name: string) => getComputedStyle(document.documentElement).getPropertyValue(name).trim();

    const draw = (now: number) => {
      const dt = Math.min(0.1, (now - last) / 1000);
      last = now;
      const m = app.meters;
      const inRms = meterPosition(toDb(which === "mic" ? m.micRms : m.sysRms), FLOOR);
      const inPeak = meterPosition(toDb(which === "mic" ? m.micPeak : m.sysPeak), FLOOR);
      // Fast attack, ~20 dB/s release.
      const fall = (20 / -FLOOR) * dt;
      rms = inRms > rms ? inRms : Math.max(inRms, rms - fall);
      peak = inPeak > peak ? inPeak : Math.max(inPeak, peak - fall * 1.5);
      if (peak >= hold) {
        hold = peak;
        holdAt = now;
      } else if (now - holdAt > 1200) {
        hold = Math.max(peak, hold - fall);
      }

      const dpr = window.devicePixelRatio || 1;
      const w = canvas.clientWidth;
      const h = canvas.clientHeight;
      if (canvas.width !== Math.round(w * dpr) || canvas.height !== Math.round(h * dpr)) {
        canvas.width = Math.round(w * dpr);
        canvas.height = Math.round(h * dpr);
      }
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, w, h);

      ctx.fillStyle = css("--meter-bg");
      ctx.beginPath();
      ctx.roundRect(0, 0, w, h, 4);
      ctx.fill();

      const grad = ctx.createLinearGradient(0, 0, w, 0);
      const ok = css("--c-ok");
      const warn = css("--c-warn");
      const rec = css("--c-rec");
      grad.addColorStop(0, ok);
      grad.addColorStop(meterPosition(-18, FLOOR), ok);
      grad.addColorStop(meterPosition(-9, FLOOR), warn);
      grad.addColorStop(meterPosition(-2, FLOOR), rec);
      grad.addColorStop(1, rec);

      ctx.globalAlpha = muted ? 0.25 : 1;
      // Peak (thin, dim) under RMS (solid).
      ctx.fillStyle = grad;
      ctx.globalAlpha = (muted ? 0.25 : 1) * 0.35;
      ctx.fillRect(0, 0, w * peak, h);
      ctx.globalAlpha = muted ? 0.25 : 1;
      ctx.fillRect(0, 0, w * rms, h);

      // Segment gaps for a hardware feel.
      ctx.fillStyle = css("--meter-bg");
      for (let x = 4; x < w; x += 5) ctx.fillRect(x, 0, 1, h);

      if (hold > 0.01) {
        ctx.fillStyle = hold > meterPosition(-2, FLOOR) ? rec : css("--c-ink");
        ctx.fillRect(Math.min(w - 2, w * hold), 0, 2, h);
      }
      ctx.globalAlpha = 1;
      raf = requestAnimationFrame(draw);
    };
    raf = requestAnimationFrame(draw);
    return () => cancelAnimationFrame(raf);
  });
</script>

<div class="relative">
  <canvas bind:this={canvas} class="block h-3 w-full" aria-hidden="true"></canvas>
  <div class="relative mt-0.5 h-3 font-mono text-[11px] leading-none text-muted" aria-hidden="true">
    <span class="absolute left-0">−60</span>
    {#each [-40, -24, -12, -6] as db}
      <span class="absolute -translate-x-1/2" style="left: {meterPosition(db, FLOOR) * 100}%">{db}</span>
    {/each}
    <span class="absolute right-0">0</span>
  </div>
</div>
