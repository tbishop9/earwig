<script lang="ts">
  import { tick } from "svelte";
  import { convertFileSrc } from "@tauri-apps/api/core";
  import { engine, type SpeakerSample, type Transcript } from "../engine";
  import { formatElapsed } from "../format";
  import { app } from "../stores.svelte";

  let dialog: HTMLDialogElement;
  let player: HTMLAudioElement | undefined = $state();
  let data = $state<Transcript | null>(null);
  let context = $state("");
  let names = $state<Record<string, string>>({});
  let error = $state("");
  let hasKey = $state<boolean | null>(null);
  let loading = $state(false);
  let saving = $state(false);
  let savedChunks = $state(0);
  let activeSample = $state<SpeakerSample | null>(null);
  let loadVersion = 0;

  const take = $derived(app.transcriptTake);
  const settings = $derived(app.settings?.transcription);
  const working = $derived(app.transcribingPath !== null && app.transcribingPath === take?.path);
  const azure = $derived(settings?.model.startsWith("microsoft/mai-transcribe-2") || settings?.model === "microsoft/azure-llm-speech");
  const multipleParts = $derived((data?.speakers.at(-1)?.part ?? 0) > 1);
  const editedNames = $derived(data?.speakers.some((speaker) => names[speaker.id]?.trim() !== speaker.name) ?? false);

  $effect(() => {
    const path = take?.path;
    if (!path) return;
    dialog.showModal();
    void load(path);
  });

  function populate(result: Transcript) {
    data = result;
    context = result.context;
    names = Object.fromEntries(result.speakers.map((speaker) => [speaker.id, speaker.name]));
  }

  async function load(path: string) {
    const version = ++loadVersion;
    loading = true;
    error = "";
    data = null;
    hasKey = null;
    const [document, key] = await Promise.allSettled([engine.getTranscript(path), engine.hasOpenRouterKey()]);
    if (take?.path !== path || version !== loadVersion) return;
    loading = false;
    if (document.status === "fulfilled") populate(document.value);
    else error = String(document.reason);
    if (key.status === "fulfilled") hasKey = key.value;
    else if (!error) error = String(key.reason);
  }

  function close() {
    stopSample();
    dialog.close();
    app.transcriptTake = null;
  }

  async function openSetup() {
    close();
    app.tab = "setup";
    await tick();
    document.getElementById("transcription-settings")?.scrollIntoView({ block: "start" });
  }

  async function transcribe(event: SubmitEvent) {
    event.preventDefault();
    if (!take || !hasKey || app.transcribingPath || !data || saving) return;
    const { path } = take;
    stopSample();
    error = "";
    savedChunks = 0;
    app.transcribingPath = path;
    try {
      const result = await engine.transcribeTake(path, context, (count) => (savedChunks = count));
      if (take?.path === path) {
        ++loadVersion;
        loading = false;
        hasKey = true;
        populate(result);
      }
      app.toast("success", "Transcript saved", {
        label: "Show",
        run: () => { if (result.markdownPath) void engine.revealTake(result.markdownPath); },
      });
    } catch (failure) {
      if (take?.path === path) {
        await load(path);
        if (take?.path === path) error = String(failure);
      } else {
        app.toast("error", String(failure));
      }
    } finally {
      app.transcribingPath = null;
      void app.loadTakes();
    }
  }

  async function saveNames() {
    if (!take || working || saving) return;
    const { path } = take;
    saving = true;
    error = "";
    try {
      const result = await engine.saveSpeakerNames(path, $state.snapshot(names));
      if (take?.path !== path) return;
      data = result;
      names = Object.fromEntries(result.speakers.map((speaker) => [speaker.id, speaker.name]));
      app.toast("success", "Markdown transcript saved");
      void app.loadTakes();
    } catch (failure) {
      if (take?.path === path) error = String(failure);
    } finally {
      saving = false;
    }
  }

  async function copyTranscript() {
    if (!data?.text) return;
    try {
      await navigator.clipboard.writeText(data.text);
      app.toast("success", "Transcript copied");
    } catch (failure) {
      error = String(failure);
    }
  }

  function stopSample() {
    player?.pause();
    activeSample = null;
  }

  async function playSample(speaker: SpeakerSample) {
    if (activeSample?.id === speaker.id) {
      stopSample();
      return;
    }
    if (!player) return;
    player.currentTime = speaker.start;
    activeSample = speaker;
    try {
      await player.play();
    } catch (failure) {
      if (activeSample?.id === speaker.id) {
        stopSample();
        error = `Couldn't play the sample. ${failure}`;
      }
    }
  }
</script>

<dialog
  bind:this={dialog}
  aria-labelledby="transcript-title"
  class="m-auto max-h-[90vh] w-[calc(100%-2rem)] max-w-xl overflow-hidden rounded-2xl border border-line bg-surface p-0 text-ink shadow-2xl backdrop:bg-black/60"
  oncancel={(event) => { event.preventDefault(); close(); }}
>
  {#if take}
    <div class="flex max-h-[90vh] flex-col">
      <header class="flex items-start justify-between gap-3 border-b border-line px-4 py-3">
        <div class="min-w-0">
          <h2 id="transcript-title" class="text-base font-bold">Recording transcript</h2>
          <p class="truncate text-[12px] text-muted" title={take.name}>{take.name}</p>
        </div>
        <button class="btn" onclick={close}>Close</button>
      </header>

      <div class="flex min-h-0 flex-col gap-4 overflow-y-auto px-4 py-3">
        {#if loading}
          <p class="text-[12px] text-muted" role="status">Loading transcript…</p>
        {/if}
        {#if error}<p class="selectable rounded-lg bg-rec/10 px-3 py-2 text-[12px] text-rec" role="alert">{error}</p>{/if}
        {#if data}
          <form class="flex flex-col gap-2" onsubmit={transcribe}>
            <label class="flex flex-col gap-1 text-[12px] font-semibold">
              Recording context
              <textarea
                class="field w-full resize-y font-normal"
                rows="3"
                maxlength="6000"
                placeholder={azure ? "Jim, Priya, Metroid Electrical, KPISys" : "Project handover with Jim and Priya. Expected spellings include KPISys."}
                disabled={working}
                bind:value={context}
              ></textarea>
            </label>
            <p class="text-[11px] text-muted">
              {azure ? "Enter names and terms separated by commas or new lines. Assign names to detected speakers after transcription." : "Add speaker names, project terms, and other context for the model."}
            </p>
            {#if working}
              <p class="text-[12px] text-copper" role="status">
                {savedChunks ? `Transcribing · ${savedChunks} audio ${savedChunks === 1 ? "part" : "parts"} saved` : "Preparing and transcribing audio…"}
              </p>
            {:else if hasKey === false}
              <div class="flex items-center justify-between gap-2">
                <p class="text-[11px] text-muted">Add an OpenRouter API key to transcribe.</p>
                <button class="btn shrink-0" type="button" onclick={openSetup}>Open Setup</button>
              </div>
            {:else}
              <div class="flex items-center justify-between gap-2">
                <p class="text-[11px] text-muted">Sends this recording to OpenRouter.</p>
                <button class="btn shrink-0 !border-copper disabled:opacity-50" type="submit" disabled={!hasKey || app.transcribingPath !== null || saving}>
                  {data.pending ? "Retry transcription" : data.text !== null ? "Transcribe again" : "Transcribe"}
                </button>
              </div>
              {#if data.savedChunks > 0}<p class="text-[11px] text-muted">{data.savedChunks} saved audio parts. Retry with the same settings and context to resume.</p>{/if}
            {/if}
          </form>

          {#if data.speakers.length}
            <section class="flex flex-col gap-2 border-t border-line pt-3" aria-labelledby="speaker-title">
              <h3 id="speaker-title" class="text-[13px] font-bold">Speaker names</h3>
              {#if multipleParts}<p class="text-[11px] text-muted">Speaker labels are detected per audio part. Use the same name wherever you hear the same person.</p>{/if}
              <audio
                bind:this={player}
                src={convertFileSrc(take.path)}
                preload="none"
                ontimeupdate={() => { if (activeSample && player && player.currentTime >= activeSample.end) stopSample(); }}
                onended={stopSample}
                class="hidden"
              ></audio>
              {#each data.speakers as speaker (speaker.id)}
                <div class="flex items-end gap-2">
                  <label class="flex min-w-0 flex-1 flex-col gap-1 text-[11px] text-muted">
                    {multipleParts ? `Part ${speaker.part} · ` : ""}{speaker.label}
                    <input class="field w-full" bind:value={names[speaker.id]} maxlength="80" placeholder="Enter name" disabled={working || saving} />
                  </label>
                  <button class="btn shrink-0" title={speaker.text} onclick={() => playSample(speaker)}>
                    {activeSample?.id === speaker.id ? "Pause" : `Play ${formatElapsed(speaker.start)}`}
                  </button>
                </div>
              {/each}
              <button class="btn self-end disabled:opacity-50" disabled={working || saving || (!editedNames && !!data.markdownPath)} onclick={saveNames}>Save speaker names</button>
            </section>
          {/if}

          {#if data.text !== null}
            <section class="flex flex-col gap-2 border-t border-line pt-3" aria-labelledby="transcript-text-title">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <h3 id="transcript-text-title" class="text-[13px] font-bold">Transcript</h3>
                <div class="flex gap-1.5">
                  <button class="btn" onclick={copyTranscript} disabled={!data.text}>Copy</button>
                  {#if data.markdownPath}
                    <button class="btn" onclick={() => engine.revealTake(data!.markdownPath!).catch((failure) => (error = String(failure)))}>Show Markdown</button>
                  {:else if !data.speakers.length}
                    <button class="btn disabled:opacity-50" onclick={saveNames} disabled={saving || working}>Save Markdown</button>
                  {/if}
                </div>
              </div>
              <p class="text-[11px] text-muted">{data.model}{data.cost !== null ? ` · US$${data.cost.toFixed(4)}` : ""}</p>
              {#if data.speakerLabels && data.text && !data.speakers.length}
                <p class="text-[11px] text-muted">The model returned text without speaker labels.</p>
              {/if}
              <p class="selectable rounded-lg border border-line bg-bg p-3 text-[13px] leading-relaxed break-words whitespace-pre-wrap">{data.text || "No speech detected."}</p>
            </section>
          {/if}
        {/if}
      </div>
    </div>
  {/if}
</dialog>
