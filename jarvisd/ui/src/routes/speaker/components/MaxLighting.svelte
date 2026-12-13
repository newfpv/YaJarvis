<script>
  import { onMount } from "svelte";
  import { api, toast } from "#helpers/core.js";

  const id = "max-display-preview";
  const patterns = ["Пульсация", "Комета", "Две волны", "Фоновый свет"];
  const colors = [
    ["Переливание", "conic-gradient(#ff5070,#ffd355,#48dc9c,#47cafa,#a17aff,#ff5070)"],
    ["Голубой", "#37c3ff"], ["Фиолетовый", "#a175ff"], ["Розовый", "#ff629c"],
    ["Красный", "#ff4740"], ["Янтарный", "#ffab39"], ["Зелёный", "#31d692"], ["Белый", "#fff"],
  ];
  const faces = [
    ["classic", "Классика"], ["mochi", "Mochi"], ["bubu", "Bubu"], ["niko", "Niko"],
    ["lumi", "Lumi"], ["nova", "Nova"], ["orbit", "Orbit"], ["retro", "Retro"], ["aura", "Aura"],
  ];
  const thumbnails = import.meta.glob("./max-faces/*.png", { eager: true, import: "default", query: "?url" });
  let settings = $state(null);
  let busy = $state(false);
  let error = $state("");

  let revision = 0;
  async function refresh() {
    if (busy || document.hidden) return;
    const request = ++revision;
    try {
      const state = await api("GET", "/api/plugins");
      if (request !== revision) return;
      settings = state.installed.find((plugin) => plugin.id === id)?.values ?? {};
    } catch (failure) {
      if (!settings) error = String(failure);
    }
  }
  onMount(() => {
    refresh();
    const timer = setInterval(refresh, 5000);
    return () => clearInterval(timer);
  });

  async function save(change) {
    revision++;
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
    <fieldset class="music">
      <legend>Под музыку</legend>
      <label>
        <input type="checkbox" checked={settings.music_ring !== false} disabled={busy}
          onchange={(event) => save({ music_ring: event.currentTarget.checked })}>
        Подсветка кольца
      </label>
      {#if settings.music_ring !== false}
        <label>
          Рисунок
          <select value={settings.music_pattern ?? "Пульсация"} disabled={busy}
            onchange={(event) => save({ music_pattern: event.currentTarget.value })}>
            {#each patterns as pattern (pattern)}
              <option value={pattern}>{pattern}</option>
            {/each}
          </select>
        </label>
        <div class="palette">
          {#each colors as [name, swatch]}
            <button type="button" disabled={busy} aria-pressed={(settings.music_color ?? "Переливание") === name}
              onclick={() => save({ music_color: name })}>
              <span style:background={swatch}></span>{name}
            </button>
          {/each}
        </div>
        <label class="brightness">
          Яркость кольца
          <input type="range" min="10" max="100" step="1" value={settings.music_brightness ?? 65} disabled={busy}
            onchange={(event) => save({ music_brightness: event.currentTarget.valueAsNumber })}>
          <output>{settings.music_brightness ?? 65}%</output>
        </label>
        <label>
          <input type="checkbox" checked={settings.music_flash === true} disabled={busy}
            onchange={(event) => save({ music_flash: event.currentTarget.checked })}>
          Белые вспышки на сильных ударах
        </label>
      {/if}
      <label>
        <input type="checkbox" checked={settings.music_dance !== false} disabled={busy}
          onchange={(event) => save({ music_dance: event.currentTarget.checked })}>
        Танец лица при вызове
      </label>
    </fieldset>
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
    <label class="gif-upload">
      Показать GIF 25 × 16 до 24 КБ
      <input type="file" accept="image/gif,.gif" disabled={busy} onchange={showGif}>
    </label>
  </div>
{/if}
{#if error}<p role="alert">{error}</p>{/if}

<style>
  .controls { display: grid; grid-template-columns: minmax(0, 1fr); gap: 0.75rem; min-width: 0; }
  label { display: flex; align-items: center; gap: 0.5rem; min-width: 0; }
  label select { min-width: 0; max-width: 100%; }
  .brightness { display: grid; grid-template-columns: minmax(0, 1fr) auto; }
  .brightness input { grid-column: 1; width: 100%; min-width: 0; margin: 0; }
  .brightness output { grid-column: 2; grid-row: 2; }
  .gif-upload { display: grid; grid-template-columns: minmax(0, 1fr); }
  .gif-upload input { width: 100%; min-width: 0; max-width: 100%; }
  .music { display: grid; grid-template-columns: minmax(0, 1fr); box-sizing: border-box;
    gap: .8rem; min-width: 0; padding: .8rem; margin: .25rem 0;
    border: 1px solid #8885; border-radius: .85rem; }
  .palette { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 8.5rem), 1fr)); gap: .4rem; }
  .palette button { display: flex; align-items: center; gap: .4rem; padding: .65rem .45rem; min-width: 0;
    background: transparent; color: inherit; border: 1px solid #8885; border-radius: .65rem; cursor: pointer; }
  .palette span { width: 1rem; height: 1rem; border-radius: 50%; flex-shrink: 0; }
  .palette button[aria-pressed="true"] { border-color: var(--accent, #ff9550); background: #ff955016; }
  .faces { min-width: 0; border: 0; padding: 0; margin: 0.3rem 0 0; }
  legend { margin-bottom: 0.5rem; }
  .face-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 100px), 1fr)); gap: 0.45rem; }
  .face-option { display: grid; grid-template-columns: minmax(0, 1fr); gap: 0.25rem; padding: 0.3rem; min-width: 0;
    border: 1px solid currentColor;
    border-radius: 0.5rem; background: transparent; color: inherit; cursor: pointer; }
  .face-option[aria-pressed="true"] { border-color: var(--accent, #ff9550); box-shadow: inset 0 0 0 1px var(--accent, #ff9550); }
  .face-option img { display: block; width: 100%; height: auto; border-radius: 0.25rem; }
</style>
