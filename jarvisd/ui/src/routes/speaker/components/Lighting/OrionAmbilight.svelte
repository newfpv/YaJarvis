<script>
  import { onMount, untrack } from "svelte";
  import { ask } from "#helpers/ask.js";
  import { api } from "#helpers/core.js";
  import { createPreview } from "./orion-preview.js";
  import OrionEditor from "./OrionEditor.svelte";
  import { createOrionActions } from "./orion-actions.js";
  import { createAutosave } from "./orion-save.js";
  import { parsePreset, SHAPES, MOTIONS, animation, activate, readValues, encode, normalizeHex, gradientZones, presetZones, fmtSpeed } from "./orion-settings.js";

  import OrionReaction from "./OrionReaction.svelte";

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
  const PRESETS = [
    { name: "Закат", stops: ["#ffb347", "#ff5e62", "#8e2de2"] },
    { name: "Океан", stops: ["#00c6ff", "#0072ff", "#0a1a5c"] },
    { name: "Лес", stops: ["#9be15d", "#00e3ae", "#0b3d2e"] },
    { name: "Ночь", stops: ["#1b2a4a", "#3a2a6a", "#6a3a8a"] },
  ];

  let confirmed = $state.raw(untrack(() => readValues(values)));
  let current = $state.raw(untrack(() => confirmed));
  let scene = $derived(current.scene === "palette" ? "static" : current.scene);
  let background = $derived(scene === "music" ? current.idle_scene : scene);
  let tab = $state("Свет");
  let saving = $state(false), error = $state("");
  let status = $state(""), diagnostic = $state("");
  let statusBusy = false;

  async function refreshStatus() {
    if (statusBusy || document.hidden) return;
    statusBusy = true;
    try {
      status = await rpc.send("status");
      diagnostic = "";
    } catch (e) {
      status = "";
      diagnostic = e.message;
    } finally { statusBusy = false; }
  }
  const rpc = createOrionActions(api);
  let settingsRead;
  let mounted = false;

  function snapshot(result) {
    if (typeof result?.values?.enabled !== "boolean") throw new Error("Настройки подсветки недоступны");
    return readValues(result.values);
  }
  const queue = createAutosave(async patch => {
    const result = await api("POST", "/api/ambilight/settings", encode(patch));
    confirmed = snapshot(result);
  }, (busy, message) => {
    if (busy) settingsRead?.abort();
    saving = busy;
    error = message;
    if (!busy) {
      current = queue.merge(confirmed);
      if (!message && mounted) void refreshStatus();
    }
  });

  async function refreshSettings() {
    if (saving || settingsRead || document.hidden) return;
    const request = settingsRead = new AbortController();

    const timeout = setTimeout(() => request.abort(), 4500);
    try {
      const result = await api("GET", "/api/ambilight", undefined, { signal: request.signal });
      // Discard reads that crossed a write, even if a transport ignored abort.
      if (!mounted || request.signal.aborted) return;
      confirmed = snapshot(result);
      current = queue.merge(confirmed);
    } catch { /* Keep the last snapshot; the next poll can recover. */ }
    finally {
      clearTimeout(timeout);
      settingsRead = undefined;
    }
  }

  onMount(() => {
    mounted = true;
    function refresh() {
      void refreshStatus();
      void refreshSettings();
    }
    void refreshStatus(); // Lighting already fetched the initial settings.
    const timer = setInterval(refresh, 5000);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      mounted = false;
      settingsRead?.abort();
      clearInterval(timer);
      document.removeEventListener("visibilitychange", refresh);
    };
  });

  function edit(patch) {
    current = readValues({ ...current, ...patch });
    void queue.edit(Object.fromEntries(Object.keys(patch).map(key => [key, current[key]])));
  }

  const MUSIC_PRESETS = [
    { name: "Тепло", colors: ["#ff5a2a", "#ffb02a"] },
    { name: "Неон", colors: ["#ff00cc", "#00e5ff"] },
    { name: "Закат", colors: ["#ff5e62", "#8e2de2"] },
    { name: "Океан", colors: ["#00c6ff", "#0072ff"] },
  ];

  const sources = [
    ["cover", "Обложка трека", "Цвета обложки, плавно под музыку"],
    ["warm", "Тёплый свет", "Янтарное свечение без резких вспышек"],
    ["palette", "Цвета зон", "12 ваших цветов из вкладки «Свет»"],
    ["custom", "Своя палитра", "1–6 цветов, выбранных вами"],
  ];
  const builtins = [
    ["Неон", "Голубой и розовый, мягкая пульсация", "alternating", "flash", ["#00d9ff", "#ff25a8"]],
    ["Закат", "Оранжевый к фиолетовому, плавное течение", "gradient", "flow", ["#ffb347", "#ff5e62", "#8e2de2"]],
    ["Пульс", "Фиолетовая волна в такт музыке", "symmetry", "wave", ["#35006d", "#ab44ff", "#e4b7ff"]],
    ["Радуга", "Плавный перелив радуги", "rainbow", "flow", ["#ff0080", "#0000ff"]],
  ].map(([name, desc, music_shape, music_motion, music_anim_colors]) => ({
    name, desc, settings: animation({ music_shape, music_motion, music_anim_colors }),
  }));
  const signature = settings => JSON.stringify(animation(settings));
  let standard = $derived(current.music_shape === "legacy");
  let active = $derived(builtins.find(item => signature(item.settings) === signature(current)));
  let effectName = $derived(standard ? sources.find(([key]) => current.music_colors === key)?.[1]
    : namedEffect || active?.name || `${SHAPES.find(([key]) => key === current.music_shape)[1]} · ${MOTIONS.find(([key]) => key === current.music_motion)[1]}`);

  function chooseSource(music_colors) {
    edit({ music_colors, music_shape: "legacy" });
  }
  let names = $state.raw([]), busy = $state(false), message = $state("");
  let chosen = $state.raw(null), origin = $state.raw(null);
  let namedEffect = $derived(chosen?.signature === signature(current) ? chosen.name : "");
  let canBrowse = $derived(tab === "Музыка");
  let presetName = $state("");
  let draft = $state.raw(untrack(() => standard ? builtins[1].settings : animation(current)));
  let trialBrightness = $state(null);
  let settings = $derived({ ...draft, brightness: trialBrightness ?? current.brightness, gamma: current.gamma });

  function editorSettings(brightness = current.brightness) {
    return encode({ ...animation(draft), brightness });
  }
  function use(settings, name = "") {
    chosen = name ? { name, signature: signature(settings) } : null;
    edit(activate(settings));
  }
  function openEditor(settings, name = "") {
    draft = animation(settings);
    if (draft.music_shape === "legacy") draft = { ...draft, music_shape: "gradient" };
    origin = name ? { name, signature: signature(settings) } : null;
    presetName = name;
    message = "";
    tab = "Редактор";
  }
  function changeDraft(patch) {
    draft = animation({ ...draft, ...patch });
    message = "";
  }
  function validate(name) {
    if (!name || new TextEncoder().encode(name).length > 80 || /[\x00-\x1f\x7f-\x9f]/.test(name)) {
      throw new Error("Укажите имя до 80 байт без управляющих символов");
    }
    if (names.includes(name)) throw new Error("Это имя уже занято. Укажите новое имя.");
  }
  async function library(task) {
    if (busy) return;
    busy = true;
    message = "";
    try { await task(); }
    catch (e) { message = `Ошибка: ${e.message}`; }
    finally { busy = false; }
  }
  async function list() {
    names = await rpc.list();
    swatches = new Map();
    menu = "";
  }
  $effect(() => {
    if (canBrowse) untrack(() => library(list));
  });
  // Read only visible cards, one at a time. Never use cached colors to activate a preset.
  let swatches = $state.raw(new Map());
  let pending = Promise.resolve();
  function lazyPalette(node, name) {
    let cancelled = false;
    const observer = new IntersectionObserver(([entry]) => {
      if (!entry.isIntersecting) return;
      observer.disconnect();
      pending = pending.then(async () => {
        if (cancelled || !canBrowse) return;
        const item = animation(await rpc.load(name));
        if (!cancelled) swatches = new Map(swatches).set(name, item);
      }).catch(() => {}); // The card stays usable if its thumbnail fails.
    });
    observer.observe(node);
    return { destroy() { cancelled = true; observer.disconnect(); } };
  }
  let menu = $state(""), newName = $state("");
  function palette(item) {
    if (!item) return "var(--line2),var(--raise)";
    if (item.music_shape === "rainbow") return "#f00,#ff0,#0f0,#0ff,#00f,#f0f";
    if (item.music_shape === "solid" && !["flow", "spectrum"].includes(item.music_motion)) {
      return [item.music_anim_colors[0],item.music_anim_colors[0]].join(",");
    }
    return item.music_anim_colors.join(",");
  }
  let sourceColors = $derived({
    cover: "#673ac4,#f06174,#ffb842,#58d6de", warm: "#ff572b,#ffd488",
    palette: current.zones.join(","), custom: [...current.music_palette, current.music_palette.at(-1)].join(","),
  });
  let fileInput = $state();
  function importDraft() {
    const file = fileInput.files[0];
    fileInput.value = "";
    if (!file || trial || starting) return;
    void library(async () => {
      if (file.size > 16384) throw new Error("Файл больше 16 КБ");
      let preset;
      try { preset = parsePreset(await file.text()); }
      catch { throw new Error("Не удалось прочитать анимацию из JSON"); }
      if (tab !== "Редактор" || trial || starting) return;
      openEditor(preset.settings);
      presetName = preset.name;
      message = "Файл загружен в черновик. Настройки колонки не изменились.";
    });
  }
  function exportDraft() {
    const name = presetName.trim();
    const text = JSON.stringify({ name, settings: animation(draft) }, null, 2);
    const link = document.createElement("a");
    link.download = `${name || "orion"}.json`;
    link.href = URL.createObjectURL(new Blob([text], { type: "application/json" }));
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 1000);
  }
  function savePreset() {
    const name = presetName.trim();
    const snapshot = editorSettings();
    void library(async () => {
      validate(name);
      await rpc.send("preset-save", { name, settings: snapshot });
      origin = { name, signature: signature(snapshot) };
      message = `«${name}» сохранён. Настройки колонки не изменились.`;
      if (canBrowse) await list();
    });
  }
  function load(name, operation) {
    void library(async () => {
      const item = animation(await rpc.load(name));
      if (tab !== "Музыка") return;
      if (operation === "use") use(item, name);
      else openEditor(item, operation === "copy" ? "" : name);
    });
  }
  function rename(name) {
    const next = newName.trim();
    if (!next || next === name) return;
    void library(async () => {
      validate(next);
      await rpc.send("preset-rename", { name, new_name: next });
      if (chosen?.name === name) chosen = { ...chosen, name: next };
      if (origin?.name === name) origin = { ...origin, name: next };
      if (presetName === name) presetName = next;
      await list();
    });
  }
  async function remove(name) {
    if (!await ask(`Удалить эффект «${name}»?`)) return;
    void library(async () => {
      await rpc.send("preset-delete", { name });
      if (chosen?.name === name) chosen = null;
      if (origin?.name === name) origin = null;
      await list();
    });
  }

  const preview = createPreview(rpc.send, (state, value) => {
    if (state === "error") {
      trial = "";
      trialBrightness = null;
      trialStatus = `Предпросмотр прерван: ${value.message}`;
    } else {
      trial = value;
      trialStatus = value === "music" ? "Колонка приняла пробу с музыкой" : "Колонка приняла пробу без музыки";
    }
  });
  let allowed = $derived(confirmed.enabled && confirmed.scene !== "off" && current.enabled && scene !== "off" && tab === "Редактор");
  let trial = $state(""), trialStatus = $state(""), starting = $state(false);
  let session = 0, lastPayload = "";
  async function stop() {
    const token = ++session;
    trial = "";
    trialBrightness = null;
    trialStatus = "";
    try { await preview.stop(); }
    catch (e) {
      if (token === session) trialStatus = `Не удалось остановить: ${e.message}. Проба завершится автоматически.`;
    }
  }
  async function start(mode) {
    if (starting || !allowed) return;
    starting = true;
    const stopped = stop();
    const token = session;
    try {
      await stopped;
      if (token !== session || !allowed) return;
      trialStatus = "Запускаем пробу…";
      trialBrightness = current.brightness;
      const payload = editorSettings(trialBrightness);
      lastPayload = JSON.stringify(payload);
      const uuid = globalThis.crypto?.randomUUID?.() || `editor-${Date.now()}-${Math.random().toString(36).slice(2)}`;
      await preview.start(uuid, mode, payload);
    } catch (e) {
      if (token === session) {
        trialBrightness = null;
        trialStatus = `Ошибка предпросмотра: ${e.message}`;
      }
    } finally { starting = false; }
  }
  $effect(() => {
    if (!allowed && (trial || starting)) void stop();
    if (!trial) return;
    const next = editorSettings(trialBrightness);
    if (JSON.stringify(next) !== lastPayload) {
      lastPayload = JSON.stringify(next);
      preview.update(next);
    }
  });
  $effect(() => {
    window.addEventListener("pagehide", stop);
    return () => {
      window.removeEventListener("pagehide", stop);
      void stop();
    };
  });

  let meter = $state.raw(null);
  let reading = false;
  $effect(() => {
    if (trial !== "music") { meter = null; return; }
    meter = { available: false };
    let cancelled = false;
    async function poll() {
      if (reading || document.hidden) return;
      reading = true;
      try {
        const sample = JSON.parse(await rpc.send("music-meter"));
        if (!cancelled) meter = sample?.available ? sample : { available: false };
      } catch {
        if (!cancelled) meter = { available: false };
      } finally { reading = false; }
    }
    void poll();
    const timer = setInterval(poll, 250);
    return () => { cancelled = true; clearInterval(timer); };
  });

  let selectedZone = $state(0), zoneColor = $state(""), zoneHex = $state("");
  let zoneDirty = false;
  let fieldDraft = $state({});
  let gradFrom = $state("#ff7030"), gradTo = $state("#6020c0"), zoneNote = $state("");
  let selectedColor = $derived(current.zones[selectedZone]);
  $effect(() => {
    const color = selectedColor;
    if (!zoneDirty) zoneHex = zoneColor = color;
  });
  $effect(() => {
    if (tab !== "Настройки") fieldDraft = {};
    else if (background !== "breathe") delete fieldDraft.color;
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

  function fillAll() {
    const color = normalizeHex(zoneHex, zoneColor);
    edit({ zones: Array(12).fill(color) });
    zoneDirty = false;
    zoneColor = color;
    zoneHex = color;
    zoneNote = `Все зоны: ${color}`;
  }

  function applyGradient() {
    const from = normalizeHex(gradFrom, "#ff7030");
    const to = normalizeHex(gradTo, "#6020c0");
    zoneDirty = false;
    const zones = gradientZones(from, to);
    edit({ zones });
    zoneHex = zoneColor = zones[selectedZone];
    zoneNote = "Градиент залит в зоны";
  }

  function applyPreset(preset) {
    zoneDirty = false;
    const zones = presetZones(preset.stops);
    edit({ zones });
    zoneHex = zoneColor = zones[selectedZone];
    zoneNote = `Пресет «${preset.name}»`;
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

{#snippet operations(name, builtin)}
  {@const id = `${builtin ? "builtin" : "saved"}:${name}`}
  {@const renaming = menu === `rename:${id}`}
  <button class="more" aria-label={`Действия: ${name}`} aria-expanded={menu === id || renaming}
    onclick={() => menu = menu === id || renaming ? "" : id}>⋯</button>
  {#if renaming}
    <div class="operations">
      <input aria-label="Новое имя эффекта" type="text" disabled={busy} bind:value={newName}
        onkeydown={e => {
          if (e.key === "Escape") menu = "";
          if (e.key === "Enter" && !e.isComposing) { e.preventDefault(); rename(name); }
        }}>
      <button disabled={busy || !newName.trim() || newName.trim() === name} onclick={() => rename(name)}>Сохранить</button>
      <button disabled={busy} onclick={() => menu = ""}>Отмена</button>
    </div>
  {:else if menu === id}
    <div class="operations">
      <button disabled={busy} onclick={() => { menu = ""; builtin ? openEditor(builtin) : load(name, "edit"); }}>Изменить</button>
      {#if !builtin}
        <button disabled={busy} onclick={() => { menu = ""; load(name, "copy"); }}>Копия</button>
        <button disabled={busy} onclick={() => { newName = name; menu = `rename:${id}`; }}>Переименовать</button>
        <button disabled={busy} onclick={() => { menu = ""; remove(name); }}>Удалить</button>
      {/if}
    </div>
  {/if}
{/snippet}

<div class="amb">
  <div class="row">
    <div class="grow">
      <strong>{status.split("\n")[0] || "Статус недоступен"}</strong>
      {#if saving}<small>Сохраняем…</small>{:else if !error}<small>Сохранено</small>{/if}
    </div>
    <label class="power">
      <input type="checkbox" role="switch" aria-label="Включить подсветку" checked={current.enabled}
        onchange={e => edit(e.currentTarget.checked && scene === "off" ? { enabled: true, scene: "static" } : { enabled: e.currentTarget.checked })}>
    </label>
  </div>
  {#if error}
    <div class="row" role="alert">Не сохранено: {error}<button disabled={saving} onclick={queue.retry}>Повторить</button></div>
  {/if}
  <nav aria-label="Подсветка">
    {#each ["Свет", "Музыка", "Редактор", "Настройки"] as name}
      <button aria-pressed={tab === name} onclick={() => { menu = ""; tab = name; }}>{name}</button>
    {/each}
  </nav>
  {#if tab === "Свет"}
    <section>
      <h3>Фоновая сцена</h3>
      <div class="grid">
        {#each scenes as [key, name, desc, colors]}
          <button class="effect" aria-label={name} aria-pressed={scene === key} onclick={() => edit({ scene: key })}>
            <i style:background={`linear-gradient(100deg,${key === "static" || key === "flow" ? current.zones.join(",") : key === "breathe" ? `#16141e,${current.color}` : colors})`}></i>
            <strong>{name}</strong><small>{desc}</small>
          </button>
        {/each}
      </div>
    </section>
  {:else if tab === "Музыка"}
    <section>
      <h3>Готовые эффекты</h3>
      <div class="grid">
        {#each sources as [key, name, desc]}
          <button class="effect" aria-label={name} aria-pressed={standard && current.music_colors === key} onclick={() => chooseSource(key)}>
            <i style:background={`linear-gradient(100deg,${sourceColors[key]})`}></i>
            <strong>{name}</strong><small>{desc}</small>
          </button>
        {/each}
        {#each builtins as item}
          <div class="card-effect">
            <button class="effect" disabled={busy} aria-label={item.name} aria-pressed={!namedEffect && active === item} onclick={() => use(item.settings)}>
              <i style:background={`linear-gradient(100deg,${palette(item.settings)})`}></i>
              <strong>{item.name}</strong><small>{item.desc}</small>
            </button>
            {@render operations(item.name, item.settings)}
          </div>
        {/each}
      </div>
    </section>
    <section class="library">
      <div class="library-head">
        <div>
          <h3>Мои эффекты</h3>
          {#if !names.length && !message}<small>{busy ? "Загружаем…" : "Здесь появятся сохранённые анимации"}</small>{/if}
        </div>
        <button class="create" onclick={() => openEditor({ music_shape: "gradient", music_motion: "flow" })}>+ Создать анимацию</button>
      </div>
      <div class="grid">
        {#key names}
          {#each names as name (name)}
            <div class="card-effect" use:lazyPalette={name}>
              <button class="effect" disabled={busy} aria-label={name} aria-pressed={namedEffect === name} onclick={() => load(name, "use")}>
                <i style:background={`linear-gradient(100deg,${palette(swatches.get(name))})`}></i>
                <strong>{name}</strong><small>Ваша анимация</small>
              </button>
              {@render operations(name, null)}
            </div>
          {/each}
        {/key}
      </div>
      {#if message}<p role="status">{message}</p><button disabled={busy} onclick={() => library(list)}>Обновить список</button>{/if}
    </section>
  {:else if tab === "Настройки"}
    <section>
      <h3>Подсветка</h3>
      <label>Яркость <input type="range" min="0" max="100" value={Math.round(current.brightness * 100)}
        oninput={e => edit({ brightness: e.currentTarget.valueAsNumber / 100 })}>{Math.round(current.brightness * 100)}%</label>
      <small>Для всех сцен: 0% — темно, 100% — полная яркость.</small>
      {@render automatic()}
    </section>
    <section>
      <h3>Музыка · {effectName}</h3>
      {#if !standard}
        <small>Меняется активная анимация, не черновик и не сохранённая копия.</small>
        <OrionReaction settings={current} onchange={edit} />
      {:else}
        <small>Выберите анимацию во вкладке «Музыка», чтобы настроить скорость и реакцию.</small>
      {/if}
      {#if standard && current.music_colors === "cover"}<p>Если обложки нет, используются цвета зон.</p>{/if}
    </section>
    {#if standard && current.music_colors === "custom"}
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
        <div class="row"><span class="amb-label">Быстрые палитры</span></div>
        <div class="amb-presets">
          {#each MUSIC_PRESETS as preset}
            <button aria-label={`Палитра ${preset.name}`} onclick={() => edit({ music_palette: preset.colors })}>{preset.name}</button>
          {/each}
        </div>
      </section>
    {/if}
    <section>
      <h3>Фон · {title(background)}</h3>
      {#if ["candle", "breathe", "flow"].includes(background)}
        <label>Скорость фона <input type="range" min="5" max="400" step="5" value={Math.round(current.speed * 100)}
          oninput={e => edit({ speed: e.currentTarget.valueAsNumber / 100 })}>{fmtSpeed(current.speed)}</label>
        <small>×0,05 — медленно, ×1 — обычно, ×4 — вчетверо быстрее.</small>
      {/if}
      {#if background === "breathe"}
        <div class="row">
          <label>Цвет дыхания<input type="color" value={current.color} oninput={e => edit({ color: e.currentTarget.value })}></label>
          <input type="text" maxlength="7" aria-label="Цвет дыхания #RRGGBB" value={fieldDraft.color ?? current.color}
            oninput={e => fieldDraft.color = e.currentTarget.value} onblur={() => delete fieldDraft.color}
            onchange={e => { const color = normalizeHex(e.currentTarget.value, current.color); e.currentTarget.value = color; edit({ color }); }}>
        </div>
      {/if}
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
          <div class="row">
            <span class="amb-label">Готовые</span>
            <div class="amb-presets">
              {#each PRESETS as preset (preset.name)}
                <button class="amb-chip" type="button" onclick={() => applyPreset(preset)}>{preset.name}</button>
              {/each}
            </div>
          </div>
          <div class="row">
            <span class="amb-label">Залить все</span>
            <button class="btn sm" type="button" onclick={fillAll}>Все зоны этим цветом</button>
          </div>
          <div class="row">
            <span class="amb-label">Градиент</span>
            <input class="amb-color" type="color" value={gradFrom} aria-label="Первый цвет градиента"
              oninput={(event) => { gradFrom = event.currentTarget.value; }}>
            <span class="amb-hint">→</span>
            <input class="amb-color" type="color" value={gradTo} aria-label="Второй цвет градиента"
              oninput={(event) => { gradTo = event.currentTarget.value; }}>
            <button class="btn sm" type="button" onclick={applyGradient}>Залить градиентом</button>
          </div>
          {#if zoneNote}<p class="amb-zone-note">{zoneNote}</p>{/if}
          <p class="amb-note">Полоса показана как задняя сторона колонки: зона 0 — верх, зона 11 — низ. Цвета зон используют сцена «Цвета зон», «Поток» и светомузыка «Цвета зон».</p>
        </div>
      </div>
    </details>

    <section>
      <h3>Дополнительно</h3>
      <label>Гамма<input type="range" min="1" max="3" step="0.1" value={current.gamma} oninput={e => edit({ gamma: e.currentTarget.valueAsNumber })}>{current.gamma}</label>
      <small>1 — полутона светлее, 3 — темнее. Максимальная яркость не меняется.</small>
      {#each [["fps", "Частота кадров", 20, 30], ["seed", "Вариант мерцания свечи", 0, 100002]] as [key, name, min, max]}
        <label>{name}<input type="number" {min} {max} value={fieldDraft[key] ?? current[key]}
          oninput={e => fieldDraft[key] = e.currentTarget.value} onblur={() => delete fieldDraft[key]}
          onchange={e => { if (e.currentTarget.value) edit({ [key]: e.currentTarget.valueAsNumber }); e.currentTarget.value = current[key]; }}></label>
        <small>{key === "fps" ? "20 кадров/с — ниже нагрузка, 30 кадров/с — плавнее движение." : "Число от 0 до 100002 задаёт рисунок мерцания, не его силу."}</small>
      {/each}
    </section>
    <section>
      <h3>Диагностика</h3>
      <p>{diagnostic || status || "Статус недоступен"}</p>
    </section>
  {:else}
    <div class="row"><strong>Черновик</strong><button onclick={() => tab = "Музыка"}>К эффектам</button></div>
    <OrionEditor {settings} onchange={changeDraft} {meter} />
    <label>Имя эффекта<input class="name" type="text" placeholder="Новое имя" bind:value={presetName}></label>
    <small>Сохранение создаёт новый эффект и не меняет свет. Для изменённой версии укажите новое имя.</small>
    <div class="row">
      <input hidden type="file" accept=".json,application/json" bind:this={fileInput} onchange={importDraft}>
      <button disabled={busy || starting || !!trial} onclick={() => fileInput.click()}>Импорт JSON</button>
      <button onclick={exportDraft}>Экспорт JSON</button>
    </div>
    {#if !current.enabled}<small>Для пробы включите подсветку.</small>
    {:else if scene === "off"}<small>Для пробы выберите фоновую сцену во вкладке «Свет».</small>{/if}
    <footer>
      <small role="status">{trialStatus || "Проверить на колонке · без сохранения"}</small>
      <div class="row">
        <button aria-pressed={trial === "music"} disabled={!allowed || starting || saving || !!error} onclick={() => start("music")}>С музыкой</button>
        <button aria-pressed={trial === "silent"} disabled={!allowed || starting || saving || !!error} onclick={() => start("silent")}>Без музыки</button>
        <button disabled={!trial && !starting} onclick={stop}>Стоп</button>
      </div>
      {#if message}<small role="status">{message}</small>{/if}
      <div class="row">
        <button disabled={busy || !presetName.trim()} onclick={savePreset}>В мои эффекты</button>
        <button class="primary" disabled={busy} onclick={() => { use(draft, origin?.signature === signature(draft) ? origin.name : ""); tab = "Музыка"; }}>Для музыки</button>
      </div>
    </footer>
  {/if}
</div>

<style>
  .card-effect { position: relative; min-width: 0; display: flex; flex-direction: column; }
  .card-effect .more {
    position: absolute; right: 2px; top: 42px; width: 40px; min-height: 40px;
    background: transparent; padding: 0; color: var(--fg2); font-size: 20px; line-height: 1;
  }
  .more:hover, .more[aria-expanded=true] { color: var(--fg); background: var(--raise2); border-color: var(--line); }
  .operations { display: grid; gap: 4px; font-size: 12px; margin-top: 6px; }
  .operations button { padding-inline: 4px; }
  .operations input { min-width: 0; width: 100%; }
  .name { flex: 1; }
  footer { position: sticky; bottom: 0; z-index: 2; background: var(--card); padding: 8px 0; }
  footer button { flex: auto; }
  button.primary { background: var(--acc); color: var(--on-acc); font-weight: 700; }
  button:disabled { opacity: .5; cursor: default; }
  .amb { min-width: 0; overflow-wrap: anywhere; font-size: 14px; padding: 14px clamp(10px, 2vw, 18px); container-type: inline-size; }
  .row, label, nav, .amb-presets { display: flex; align-items: center; gap: 8px; }
  .row, .amb-presets { flex-wrap: wrap; }
  .row, label { min-height: 46px; justify-content: space-between; }
  .grow, input[type=range] { flex: 1; min-width: 70px; }
  h3 { font-size: 15px; margin: 0 0 10px; }
  small, p, summary, .amb-strip-label { display: block; color: var(--fg2); font-size: 13px; white-space: pre-line; }
  summary { cursor: pointer; line-height: 44px; display: list-item; }
  button, select, input { font: inherit; color: inherit; min-width: 0; accent-color: var(--acc); }
  button, select, input[type=text], input[type=number] { min-height: 42px; border-radius: 12px; background: var(--raise2); padding: 7px 10px; border: 1px solid transparent; }
  button, select { cursor: pointer; }
  button:hover, select:hover { border-color: var(--fg2); }
  button[aria-pressed=true] { border-color: var(--acc); color: var(--acc-ink); background: var(--acc-soft); }
  input[type=checkbox] { width: 23px; height: 23px; }
  input[type=color] { width: 44px; height: 42px; padding: 0; border: 0; background: none; cursor: pointer; }
  input[type=text], input[type=number] { width: 100px; }
  .power input {
    appearance: none; width: 44px; height: 26px; border-radius: 20px; background: var(--fg2);
    padding: 3px; margin: 0; cursor: pointer;
  }
  .power input::before { content: ""; display: block; width: 20px; height: 20px; border-radius: 50%; background: white; }
  .power input:checked { background: var(--acc); }
  .power input:checked::before { transform: translateX(18px); }
  .amb :is(button,input):focus-visible { outline: 2px solid var(--acc); outline-offset: 2px; }
  nav { padding: 4px; background: var(--bg); border-radius: 13px; margin: 12px 0 4px; gap: 3px; }
  nav button { flex: 1; min-height: 38px; border-radius: 10px; font-size: 13px; font-weight: 600; background: transparent; padding: 6px 2px; color: var(--fg2); }
  section { padding: 16px 0; }
  section + section { border-top: 1px solid var(--line2); }
  section:last-child { padding-bottom: 2px; }
  .grid { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 10px; }
  section:not(.library) .grid:not(:has(.operations)) { grid-auto-rows: 1fr; }
  .grid:has(.operations) { align-items: start; }
  button.effect {
    display: flex; flex-direction: column; align-items: stretch; flex: 1;
    padding: 10px 10px 12px; border-color: var(--line); background: var(--raise);
    text-align: left; color: var(--fg); gap: 4px;
  }
  .effect:hover { border-color: var(--fg2); }
  .effect[aria-pressed=true] { background: var(--acc-soft); border-color: var(--acc); }
  .effect i { position: relative; height: 32px; border-radius: 7px; margin: 0 0 6px; }
  .effect[aria-pressed=true] i::after {
    content: "✓"; position: absolute; right: 6px; top: 6px; width: 20px; border-radius: 50%;
    background: #fff; color: #14141a; font: bold 14px/20px sans-serif; text-align: center;
  }
  .effect strong { font-size: 14px; line-height: 20px; font-weight: 600; }
  .card-effect strong { padding-right: 30px; }
  .effect small { font-size: 12px; line-height: 1.4; white-space: normal; }
  .library-head { display: flex; align-items: center; justify-content: space-between; gap: 12px; flex-wrap: wrap; }
  .library-head h3 { margin: 0; }
  .library-head small { margin-top: 4px; }
  .library .grid:not(:empty) { margin-top: 12px; }
  .create { color: var(--acc-ink); background: var(--acc-soft); font-weight: 600; padding-inline: 14px; }
  @container (max-width: 669px) {
    .grid { grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 8px; }
  }
  @container (max-width: 400px) {
    nav { gap: 2px; }
    nav button { flex: auto; font-size: 12px; }
    .create { width: 100%; }
  }
  @container (max-width: 264px) {
    .grid { grid-template-columns: 1fr; }
    nav { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); }
    button.effect { display: grid; grid-template-columns: 42px 1fr; gap: 3px 10px; padding: 10px; }
    .effect i { grid-row: span 2; height: auto; margin: 0; }
    .card-effect .more { top: 1px; }
    .card-effect small { padding-right: 22px; }
  }
  i { display: block; height: 18px; border-radius: 8px; margin: 0 6px 8px; }
  .amb-editor { display: grid; grid-template-columns: 58px minmax(0, 1fr); gap: 14px; }
  .amb-strip-wrap { text-align: center; }
  .amb-strip { display: grid; gap: 3px; }
  .amb-z { min-height: 32px; border-radius: 6px; padding: 0; color: white; text-shadow: 0 1px 3px black; }
  .amb-z.sel { outline: 2px solid var(--fg); color: white; }
  .amb-tools .row { justify-content: flex-start; margin-bottom: 8px; }
  [role=alert] { color: var(--bad); }
</style>
