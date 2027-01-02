<script>
  import { untrack } from "svelte";
  import { api } from "#helpers/core.js";
  import { createAutosave } from "./orion-save.js";
  import { readValues, encode, normalizeHex } from "./orion-settings.js";

  let { values } = $props();
  let confirmed = $state.raw(untrack(() => readValues(values)));
  let current = $state.raw(untrack(() => confirmed));
  let saving = $state(false), error = $state("");

  function snapshot(result) {
    if (typeof result?.values?.enabled !== "boolean") throw new Error("Настройки подсветки недоступны");
    return readValues(result.values);
  }
  const queue = createAutosave(async patch => {
    const result = await api("POST", "/api/ambilight/settings", encode(patch));
    confirmed = snapshot(result);
  }, (busy, message) => {
    saving = busy;
    error = message;
    if (!busy) current = queue.merge(confirmed);
  });

  function edit(patch) {
    current = readValues({ ...current, ...patch });
    void queue.edit(Object.fromEntries(Object.keys(patch).map(key => [key, current[key]])));
  }

  let selectedZone = $state(0), zoneColor = $state(""), zoneHex = $state("");
  let zoneDirty = false;
  let zoneNote = $state("");
  let selectedColor = $derived(current.zones[selectedZone]);
  $effect(() => {
    const color = selectedColor;
    if (!zoneDirty) zoneHex = zoneColor = color;
  });
  function applyZone() {
    const color = normalizeHex(zoneHex, zoneColor);
    const next = [...current.zones];
    next[selectedZone] = color;
    edit({ zones: next });
    zoneDirty = false;
    zoneColor = color;
    zoneHex = color;
    zoneNote = `Зона ${selectedZone}: ${color}`;
  }
</script>

<div class="amb">
  <div class="row">
    <div class="grow">
      <strong>Задняя подсветка</strong>
      {#if saving}<small>Сохраняем…</small>{:else if !error}<small>Сохранено</small>{/if}
    </div>
    <label>{current.enabled ? "Вкл" : "Выкл"}
      <input type="checkbox" role="switch" aria-label="Включить подсветку" checked={current.enabled}
        onchange={e => edit(e.currentTarget.checked ? { enabled: true, scene: current.scene === "off" ? "static" : current.scene } : { enabled: false })}>
    </label>
  </div>
  {#if error}
    <div class="row" role="alert">Не сохранено: {error}<button disabled={saving} onclick={queue.retry}>Повторить</button></div>
  {/if}
  <section>
    <label>Сцена
      <select value={current.scene} onchange={e => edit({ scene: e.currentTarget.value })}>
        {#each [["static","Цвета зон"],["spectrum","Спектр"],["music","Переливы под музыку"],["aurora","Сияние"],["sunset","Закат"],["warm","Тёплый"],["flow","Смена цветов зон"],["night","Ночник"],["breathe","Дыхание"],["candle","Свеча"],["palette","Палитра"]] as scene}
          <option value={scene[0]}>{scene[1]}</option>
        {/each}
      </select>
    </label>
    {#if ["music","flow","breathe","candle"].includes(current.scene)}
      <label>Скорость <input type="range" min="5" max="400" step="5" value={Math.round(current.speed * 100)}
        oninput={e => edit({ speed: e.currentTarget.valueAsNumber / 100 })}>{Math.round(current.speed * 100)}%</label>
    {/if}
  </section>
  {#if current.enabled && current.scene !== "static"}
    <button onclick={() => edit({ scene: "static" })}>Включить цвета зон</button>
  {/if}
  <section>
    <label>Яркость <input type="range" min="0" max="100" value={Math.round(current.brightness * 100)}
      oninput={e => edit({ brightness: e.currentTarget.valueAsNumber / 100 })}>{Math.round(current.brightness * 100)}%</label>
    <small>0% — темно, 100% — полная яркость.</small>
  </section>
  <details>
    <summary>Цвета зон</summary>
    <div class="amb-editor">
      <div class="amb-strip-wrap">
        <div class="amb-strip-label">верх</div>
        <div class="amb-strip" role="group" aria-label="Зоны подсветки">
          {#each current.zones as color, index (index)}
            <button type="button" class="amb-z" class:sel={selectedZone === index}
              style:background={color} title={"Зона " + index} aria-label={"Зона " + index}
              aria-pressed={selectedZone === index}
              onclick={() => { zoneDirty = false; selectedZone = index; zoneColor = current.zones[index]; zoneHex = current.zones[index]; zoneNote = ""; }}>
              {index}
            </button>
          {/each}
        </div>
        <div class="amb-strip-label">низ</div>
      </div>
      <div class="amb-tools">
        <div class="row">
          <label for="amb-zone-color">Цвет зоны</label>
          <input id="amb-zone-color" class="amb-color" type="color" value={zoneColor}
            oninput={(event) => { zoneDirty = true; zoneColor = event.currentTarget.value; zoneHex = zoneColor; }}>
          <input class="amb-hex" type="text" maxlength="7" value={zoneHex} aria-label="Цвет зоны #RRGGBB"
            oninput={(event) => {
              zoneDirty = true;
              zoneHex = event.currentTarget.value;
              const text = zoneHex.trim();
              if (/^#[0-9a-fA-F]{6}$/.test(text)) zoneColor = text.toLowerCase();
            }}
            onkeydown={(event) => { if (event.key === "Enter") { event.preventDefault(); applyZone(); } }}>
          <button class="btn sm" type="button" onclick={applyZone}>Покрасить зону</button>
        </div>
        {#if zoneNote}<p class="amb-zone-note">{zoneNote}</p>{/if}
        <p class="amb-note">Полоса показана как задняя сторона колонки: зона 0 — верх, зона 11 — низ.</p>
      </div>
    </div>
  </details>
</div>

<style>
  button:disabled { opacity: .5; cursor: default; }
  .amb { min-width: 0; overflow-wrap: anywhere; font-size: 14px; }
  .row, label { display: flex; align-items: center; gap: 8px; }
  .row { flex-wrap: wrap; }
  .row, label { min-height: 46px; justify-content: space-between; }
  .grow, input[type=range] { flex: 1; min-width: 70px; }
  small, p, summary, .amb-strip-label { display: block; color: var(--fg2); font-size: 13px; white-space: pre-line; }
  summary { cursor: pointer; line-height: 44px; display: list-item; }
  button, input { font: inherit; color: inherit; min-width: 0; accent-color: var(--acc); }
  button, input[type=text] { min-height: 42px; border-radius: 12px; background: var(--raise2); padding: 7px 10px; border: 1px solid transparent; }
  button { cursor: pointer; }
  button:hover { border-color: var(--fg2); }
  input[type=checkbox] { width: 23px; height: 23px; }
  input[type=color] { width: 44px; height: 42px; padding: 0; border: 0; background: none; cursor: pointer; }
  input[type=text] { width: 100px; }
  section { border-bottom: 1px solid var(--line2); padding: 10px 0 14px; }
  .amb-editor { display: grid; grid-template-columns: 58px minmax(0, 1fr); gap: 14px; }
  .amb-strip-wrap { text-align: center; }
  .amb-strip { display: grid; gap: 3px; }
  .amb-z { min-height: 32px; border-radius: 6px; padding: 0; color: white; text-shadow: 0 1px 3px black; }
  .amb-z.sel { outline: 2px solid var(--fg); color: white; }
  .amb-tools .row { justify-content: flex-start; margin-bottom: 8px; }
  [role=alert] { color: var(--bad); }
</style>
