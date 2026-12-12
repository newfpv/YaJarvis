<script>
  import { onMount } from "svelte";
  import { api, toast } from "#helpers/core.js";

  const id = "max-display-preview";
  const faces = [
    ["classic", "Классика"], ["mochi", "Mochi"], ["bubu", "Bubu"], ["niko", "Niko"],
    ["lumi", "Lumi"], ["nova", "Nova"], ["orbit", "Orbit"], ["retro", "Retro"], ["aura", "Aura"],
  ];
  const thumbnails = import.meta.glob("./max-faces/*.png", { eager: true, import: "default", query: "?url" });
  let settings = $state(null);
  let busy = $state(false);
  let error = $state("");

  onMount(async () => {
    try {
      const state = await api("GET", "/api/plugins");
      settings = state.installed.find((plugin) => plugin.id === id)?.values ?? {};
    } catch (failure) {
      error = String(failure);
    }
  });

  async function save(change) {
    busy = true;
    error = "";
    try {
      await api("POST", "/api/plugins/" + id + "/settings", change);
      settings = { ...settings, ...change };
      toast("Индикация сохранена");
    } catch (failure) {
      error = String(failure);
    } finally {
      busy = false;
    }
  }

  async function showGif(event) {
    const input = event.currentTarget;
    const file = input.files?.[0];
    if (!file) return;
    busy = true;
    error = "";
    try {
      const response = await fetch("/api/max/display", {
        method: "POST",
        headers: { "Content-Type": "image/gif", "X-Jarvis": "1" },
        body: file,
      });
      const result = await response.json();
      if (!response.ok) throw new Error(result.error || "Макс не подтвердил показ GIF");
      toast(result.message);
    } catch (failure) {
      error = String(failure);
    } finally {
      input.value = "";
      busy = false;
    }
  }

  let selected = $derived(settings?.skin ?? "classic");
</script>

{#if settings}
  <div class="controls">
    <label>
      <input type="checkbox" checked={(settings.screen ?? settings.auto_display) !== false} disabled={busy}
        onchange={(event) => save({ screen: event.currentTarget.checked })}>
      Лицо на табло
    </label>
    <label>
      <input type="checkbox" checked={settings.ring !== false} disabled={busy}
        onchange={(event) => save({ ring: event.currentTarget.checked })}>
      Кольцо диалога
    </label>
    <label class="brightness">
      Яркость лица
      <input type="range" min="10" max="100" step="5" value={settings.brightness ?? 100} disabled={busy}
        onchange={(event) => save({ brightness: event.currentTarget.valueAsNumber })}>
      <output>{settings.brightness ?? 100}%</output>
    </label>
    <fieldset class="faces">
      <legend>Лицо Джарвиса</legend>
      <div class="face-grid">
        {#each faces as [key, name] (key)}
          <button type="button" class="face-option" aria-pressed={selected === key}
            disabled={busy} onclick={() => save({ skin: key })}>
            <img src={thumbnails[`./max-faces/${key}.png`]} width="150" height="96" alt="">
            <span>{name}</span>
          </button>
        {/each}
      </div>
    </fieldset>
    <label>
      Показать GIF 25 × 16 до 24 КБ
      <input type="file" accept="image/gif,.gif" disabled={busy} onchange={showGif}>
    </label>
  </div>
{/if}
{#if error}<p role="alert">{error}</p>{/if}

<style>
  .controls { display: grid; gap: 0.75rem; }
  label { display: flex; align-items: center; gap: 0.5rem; }
  .brightness { flex-wrap: wrap; }
  .faces { min-width: 0; border: 0; padding: 0; margin: 0.3rem 0 0; }
  legend { margin-bottom: 0.5rem; }
  .face-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(100px, 1fr)); gap: 0.45rem; }
  .face-option { display: grid; gap: 0.25rem; padding: 0.3rem; border: 1px solid currentColor;
    border-radius: 0.5rem; background: transparent; color: inherit; cursor: pointer; }
  .face-option[aria-pressed="true"] { border-color: var(--accent, #ff9550); box-shadow: inset 0 0 0 1px var(--accent, #ff9550); }
  .face-option img { display: block; width: 100%; height: auto; border-radius: 0.25rem; }
</style>
