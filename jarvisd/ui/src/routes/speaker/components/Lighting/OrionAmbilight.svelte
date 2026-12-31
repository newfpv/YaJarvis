<script>
  import { untrack } from "svelte";
  import { api } from "#helpers/core.js";
  import { createAutosave } from "./orion-save.js";
  import { readValues, encode, normalizeHex } from "./orion-settings.js";

  let { values } = $props();
  const scenes = [
    ["candle", "Свеча", "Живое пламя, тёплый свет", "#ffb060,#943510"],
    ["breathe", "Дыхание", "Плавное свечение выбранным цветом", "#9960ff,#ffc8f4"],
    ["flow", "Поток", "Цвета зон медленно перетекают", "#ff7030,#8620c0,#00a8cb"],
    ["night", "Ночник", "Тусклый оранжевый свет", "#342145,#9772bf"],
    ["static", "Цвета зон", "12 ваших цветов без движения", "#00b887,#ffe59f,#ec6a6a"],
  ];
  const legacy = [["music", "Светомузыка"], ["off", "Выключено"]];
  const title = key => [...scenes, ...legacy].find(([id]) => id === (key === "palette" ? "static" : key))?.[1];

  let confirmed = $state.raw(untrack(() => readValues(values)));
  let current = $state.raw(untrack(() => confirmed));
  let scene = $derived(current.scene === "palette" ? "static" : current.scene);
  let background = $derived(scene === "music" ? current.idle_scene : scene);
  let tab = $state("Свет");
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

  const sources = [
    ["cover", "Обложка трека", "Цвета обложки, плавно под музыку"],
    ["warm", "Тёплый свет", "Янтарное свечение без резких вспышек"],
    ["palette", "Цвета зон", "12 ваших цветов из вкладки «Свет»"],
    ["custom", "Своя палитра", "1–6 цветов, выбранных вами"],
  ];
  let effectName = $derived(sources.find(([key]) => current.music_colors === key)?.[1]);

  function chooseSource(music_colors) {
    edit({ music_colors, music_shape: "legacy" });
  }
  let sourceColors = $derived({
    cover: "#673ac4,#f06174,#ffb842,#58d6de", warm: "#ff572b,#ffd488",
    palette: current.zones.join(","), custom: [...current.music_palette, current.music_palette.at(-1)].join(","),
  });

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

{#snippet automatic()}
  {#if scene === "music"}
    <label>Сцена на паузе<select value={current.idle_scene} onchange={e => edit({ idle_scene: e.currentTarget.value })}>
      {#each [...scenes, legacy[1]] as [key, name]}<option value={key}>{name}</option>{/each}
    </select></label>
  {:else}
    <label>Светомузыка при воспроизведении
      <input type="checkbox" role="switch" checked={current.auto_music} onchange={e => edit({ auto_music: e.currentTarget.checked })}>
    </label>
  {/if}
  {#if scene === "off"}
    <small>Выберите фоновую сцену вместо режима «Выключено».</small>
  {:else if current.auto_music || scene === "music"}
    <small>На паузе вернётся сцена «{title(background)}»</small>
  {:else}
    <small>Во время музыки останется сцена «{title(background)}»</small>
  {/if}
{/snippet}

<div class="amb">
  <div class="row">
    <div class="grow">
      <strong>Задняя подсветка</strong>
      {#if saving}<small>Сохраняем…</small>{:else if !error}<small>Сохранено</small>{/if}
    </div>
    <label>{current.enabled ? "Вкл" : "Выкл"}
      <input type="checkbox" role="switch" aria-label="Включить подсветку" checked={current.enabled}
        onchange={e => edit(e.currentTarget.checked && scene === "off" ? { enabled: true, scene: "static" } : { enabled: e.currentTarget.checked })}>
    </label>
  </div>
  {#if error}
    <div class="row" role="alert">Не сохранено: {error}<button disabled={saving} onclick={queue.retry}>Повторить</button></div>
  {/if}
  <nav aria-label="Подсветка">
    {#each ["Свет", "Музыка", "Настройки"] as name}
      <button aria-pressed={tab === name} onclick={() => tab = name}>{name}</button>
    {/each}
  </nav>
  {#if tab === "Свет"}
    <section>
      <h3>Фоновая сцена</h3>
      <div class="grid">
        {#each scenes as [key, name, desc, colors]}
          <button class="card" aria-label={name} aria-pressed={scene === key} onclick={() => edit({ scene: key })}>
            <i style:background={`linear-gradient(100deg,${key === "static" || key === "flow" ? current.zones.join(",") : colors})`}></i>
            <strong>{name}</strong><small>{desc}</small>
          </button>
        {/each}
      </div>
    </section>
  {:else if tab === "Музыка"}
    <section>
      <h3>Светомузыка</h3>
      <h4>Готовые</h4>
      <div class="grid">
        {#each sources as [key, name, desc]}
          <button class="card" aria-label={name} aria-pressed={current.music_colors === key} onclick={() => chooseSource(key)}>
            <i style:background={`linear-gradient(100deg,${sourceColors[key]})`}></i>
            <strong>{name}</strong><small>{desc}</small>
          </button>
        {/each}
      </div>
    </section>
  {:else if tab === "Настройки"}
    <section>
      <h3>Подсветка</h3>
      <label>Яркость <input type="range" min="0" max="100" value={Math.round(current.brightness * 100)}
        oninput={e => edit({ brightness: e.currentTarget.valueAsNumber / 100 })}>{Math.round(current.brightness * 100)}%</label>
      <small>Для всех сцен: 0% — темно, 100% — полная яркость.</small>
      {@render automatic()}
    </section>
    {#if current.music_colors === "cover"}
      <section>
        <h3>Музыка · {effectName}</h3>
        <p>Если обложки нет, используются цвета зон.</p>
      </section>
    {/if}
    {#if current.music_colors === "custom"}
      <section>
        <h3>Своя палитра</h3>
        <small>От 1 до 6 цветов. Они меняют светомузыку «Своя палитра».</small>
        <div class="amb-presets">
          {#each current.music_palette as color, i}
            <span>
              <input type="color" value={color} aria-label={`Цвет ${i + 1}`}
                oninput={e => edit({ music_palette: current.music_palette.map((c, n) => n === i ? e.currentTarget.value : c) })}>
              {#if current.music_palette.length > 1}
                <button aria-label={`Убрать цвет ${i + 1}`} onclick={() => edit({ music_palette: current.music_palette.filter((_, n) => n !== i) })}>×</button>
              {/if}
            </span>
          {/each}
          {#if current.music_palette.length < 6}
            <button onclick={() => edit({ music_palette: [...current.music_palette, "#ffffff"] })}>+ Добавить цвет</button>
          {/if}
        </div>
      </section>
    {/if}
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
          <p class="amb-note">Полоса показана как задняя сторона колонки: зона 0 — верх, зона 11 — низ. Цвета зон используют сцена «Цвета зон», «Поток» и светомузыка «Цвета зон».</p>
        </div>
      </div>
    </details>
  {/if}
</div>

<style>
  button:disabled { opacity: .5; cursor: default; }
  .amb { min-width: 0; overflow-wrap: anywhere; font-size: 14px; }
  .row, label, nav, .amb-presets { display: flex; align-items: center; gap: 8px; }
  .row, .amb-presets { flex-wrap: wrap; }
  .row, label { min-height: 46px; justify-content: space-between; }
  .grow, input[type=range] { flex: 1; min-width: 70px; }
  h3 { font-size: 15px; margin: 0 0 10px; }
  h4 { font-size: 13px; margin: 0 0 8px; color: var(--fg2); font-weight: 600; }
  small, p, summary, .amb-strip-label { display: block; color: var(--fg2); font-size: 13px; white-space: pre-line; }
  summary { cursor: pointer; line-height: 44px; display: list-item; }
  button, select, input { font: inherit; color: inherit; min-width: 0; accent-color: var(--acc); }
  button, select, input[type=text] { min-height: 42px; border-radius: 12px; background: var(--raise2); padding: 7px 10px; border: 1px solid transparent; }
  button, select { cursor: pointer; }
  button:hover, select:hover { border-color: var(--fg2); }
  button[aria-pressed=true] { border-color: var(--acc); color: var(--acc-ink); background: var(--acc-soft); }
  input[type=checkbox] { width: 23px; height: 23px; }
  input[type=color] { width: 44px; height: 42px; padding: 0; border: 0; background: none; cursor: pointer; }
  input[type=text] { width: 100px; }
  nav { padding: 4px; background: var(--bg); border-radius: 15px; margin: 10px 0; gap: 3px; }
  nav button { flex: auto; font-size: 13px; font-weight: 600; background: transparent; padding: 6px 2px; }
  section { border-bottom: 1px solid var(--line2); padding: 10px 0 14px; }
  .grid { display: grid; grid-template-columns: repeat(auto-fit,minmax(190px,1fr)); gap: 6px; }
  .grid button { padding: 9px 3px; }
  button.card { display: flex; flex-direction: column; align-items: stretch; gap: 2px; text-align: left; padding: 9px; }
  button.card i { margin: 0 0 6px; }
  button.card strong { font-size: 13px; font-weight: 600; line-height: 1.2; }
  button.card small { font-size: 11.5px; line-height: 1.25; white-space: normal; }
  i { display: block; height: 18px; border-radius: 8px; margin: 0 6px 8px; }
  .amb-editor { display: grid; grid-template-columns: 58px minmax(0, 1fr); gap: 14px; }
  .amb-strip-wrap { text-align: center; }
  .amb-strip { display: grid; gap: 3px; }
  .amb-z { min-height: 32px; border-radius: 6px; padding: 0; color: white; text-shadow: 0 1px 3px black; }
  .amb-z.sel { outline: 2px solid var(--fg); color: white; }
  .amb-tools .row { justify-content: flex-start; margin-bottom: 8px; }
  [role=alert] { color: var(--bad); }
</style>
