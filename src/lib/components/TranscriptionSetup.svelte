<script lang="ts">
  import { onMount } from "svelte";
  import { engine } from "../engine";
  import { app } from "../stores.svelte";

  let settings = $state({ ...app.settings!.transcription });
  let apiKey = $state("");
  let keySaved = $state<boolean | null>(null);
  let savingKey = $state(false);
  let savingSettings = $state(false);
  let keyError = $state("");
  let settingsError = $state("");

  onMount(() => {
    engine.hasOpenRouterKey().then((saved) => (keySaved = saved)).catch((error) => (keyError = String(error)));
  });

  async function saveKey(remove = false) {
    savingKey = true;
    keyError = "";
    try {
      await engine.setOpenRouterKey(remove ? "" : apiKey.trim());
      keySaved = !remove;
      apiKey = "";
      app.toast("success", remove ? "OpenRouter key removed" : "OpenRouter key saved");
    } catch (error) {
      keyError = String(error);
    } finally {
      savingKey = false;
    }
  }

  async function saveSettings(event: SubmitEvent) {
    event.preventDefault();
    savingSettings = true;
    settingsError = "";
    try {
      const saved = await engine.saveTranscriptionSettings($state.snapshot(settings));
      app.settings!.transcription = saved;
      settings = { ...saved };
      app.toast("success", "Transcription settings saved");
    } catch (error) {
      settingsError = String(error);
    } finally {
      savingSettings = false;
    }
  }
</script>

<form class="flex flex-col gap-2.5" onsubmit={(event) => { event.preventDefault(); if (apiKey.trim() && !savingKey) saveKey(); }}>
  <label class="flex flex-col gap-1 text-[12px] text-muted">
    OpenRouter API key
    <input
      class="field w-full font-mono"
      type="password"
      placeholder={keySaved ? "Key saved in Windows Credential Manager" : "sk-or-…"}
      autocomplete="off"
      spellcheck="false"
      maxlength="512"
      disabled={savingKey}
      bind:value={apiKey}
    />
  </label>
  {#if keyError}<p role="alert" class="selectable text-[12px] text-rec">{keyError}</p>{/if}
  <div class="flex justify-end gap-2">
    {#if keySaved}
      <button class="btn disabled:opacity-50" type="button" disabled={savingKey} onclick={() => saveKey(true)}>Remove key</button>
    {/if}
    <button class="btn disabled:opacity-50" type="submit" disabled={savingKey || !apiKey.trim()}>{keySaved ? "Replace key" : "Save key"}</button>
  </div>
</form>

<form class="flex flex-col gap-2.5" onsubmit={saveSettings}>
  <label class="flex flex-col gap-1 text-[12px] text-muted">
    Transcription model
    <input class="field w-full font-mono" list="transcription-models" bind:value={settings.model} spellcheck="false" autocomplete="off" required disabled={savingSettings} />
  </label>
  <datalist id="transcription-models">
    <option value="nvidia/nemotron-3.5-transcribe">Nemotron 3.5 Transcribe</option>
    <option value="microsoft/mai-transcribe-2.5">MAI-Transcribe 2.5</option>
  </datalist>
  <label class="flex flex-col gap-1 text-[12px] text-muted">
    Language code
    <input class="field w-full" bind:value={settings.language} placeholder="Auto-detect (or enter en, fr, …)" maxlength="2" disabled={savingSettings} />
  </label>
  <label class="flex flex-col gap-1 text-[12px] text-muted">
    Default recording context
    <textarea class="field w-full resize-y" rows="2" maxlength="6000" bind:value={settings.defaultContext} disabled={savingSettings} placeholder="Names, project terms, and unusual spellings"></textarea>
  </label>
  <label class="flex items-start gap-2.5 text-[12px]">
    <input type="checkbox" class="mt-0.5 accent-copper" bind:checked={settings.speakerLabels} disabled={savingSettings} />
    <span>Detect speaker turns <small class="block text-[11px] text-muted">Supported by Nemotron 3.5 Transcribe and MAI-Transcribe 2.5.</small></span>
  </label>
  {#if settingsError}<p role="alert" class="selectable text-[12px] text-rec">{settingsError}</p>{/if}
  <button class="btn self-end disabled:opacity-50" type="submit" disabled={savingSettings}>Save transcription settings</button>
</form>
