<script>
  import SettingSelect from "#components/SettingSelect.svelte";
  import { canRoundSensor, formatNumber, isNumericSensor } from "./model.js";
  import {
    KINDS, KIND_LABEL, LIGHT_PRESETS, POWER, TYPED, catOf, details, domain, effectsOf,
    hasBrightness, hasColor, hasColorTemp, hasEffects, hexToRgb, iconOf, isOn,
    kindOf, lightBubbleStyle, rgbToHex, shortName, stateText, svg,
  } from "./model.js";

  /** e — карточка из /panel; null закрывает окно. */
  /** siblings — другие сущности того же устройства HA, controls — его каналы/клавиши, device — {name, model} для заголовка группы. */
  let { unit, categories, categoryId, categoryBusy, oncategory, oncreate,
    e, areas, haUrl, busy = false, siblings = [], controls = [], device = null, canSplit = false, automatic = false, split = false, onclose, onsave, onsplit, onpress, onselect = () => {} } = $props();

  let dialog;
  let name = $state("");
  let shownId = "";
  let savedName = "";
  let pendingName;
  let revision = 0;

  $effect(() => {
    if (!dialog) return;
    if (e && !dialog.open) dialog.showModal();
    if (!e && dialog.open) dialog.close();
  });
  // Поле имени заполняем при открытии другой карточки, а не на каждом живом обновлении.
  $effect(() => {
    if (e && e.entity_id !== shownId) {
      revision++;
      shownId = e.entity_id;
      name = e.custom_name || "";
      savedName = name;
    }
    if (!e) {
      shownId = "";
      savedName = "";
    }
  });

  let d = $derived(e ? domain(e) : "");
  let on = $derived(e ? isOn(e) : false);
  let typed = $derived(TYPED.includes(d));
  let numericSensor = $derived(isNumericSensor(e));
  let canRound = $derived(canRoundSensor(e));
  let unitSuffix = $derived(e?.attributes?.unit_of_measurement ? ` ${e.attributes.unit_of_measurement}` : "");
  let roundPreview = $derived.by(() => {
    if (!numericSensor) return "";
    const rounded = formatNumber(e.state, true);
    const exact = formatNumber(e.state, e.display_precision === 0);
    return rounded !== exact ? `В панели и голосом: ${rounded}${unitSuffix} вместо ${exact}${unitSuffix}` : "";
  });
  let bright = $state(0);
  let colorHex = $state("#ffc46b");
  let minKelvin = $derived(e?.attributes?.min_color_temp_kelvin || 2000);
  let maxKelvin = $derived(e?.attributes?.max_color_temp_kelvin || 6500);
  let kelvin = $state(3500);
  let effect = $state("");
  $effect(() => {
    if (!e) return;
    bright = e.attributes?.brightness != null ? Math.round(e.attributes.brightness / 2.55) : 100;
    colorHex = rgbToHex(e.attributes?.rgb_color);
    const k = e.attributes?.color_temp_kelvin;
    kelvin = k != null ? Math.max(minKelvin, Math.min(maxKelvin, Math.round(k))) : Math.round((minKelvin + maxKelvin) / 2);
    effect = e.attributes?.effect || "";
  });
  let target = $derived(e?.attributes?.temperature);

  function closeRgb(a, b) {
    return Array.isArray(a) && a.length === 3
      && Math.abs(a[0] - b[0]) <= 6 && Math.abs(a[1] - b[1]) <= 6 && Math.abs(a[2] - b[2]) <= 6;
  }

  function applyHex(hex) {
    colorHex = hex;
    const rgb = hexToRgb(hex);
    if (rgb) onpress("turn_on", { rgb_color: rgb });
  }

  let otherSiblings = $derived.by(() => {
    if (controls.length < 2) return siblings;
    const ids = new Set(controls.map((c) => c.entity_id));
    return siblings.filter((x) => !ids.has(x.entity_id));
  });

  // Enter, blur and a channel click can all request the same edit.
  async function saveName() {
    if (!e) return false;
    const id = e.entity_id;
    const version = revision;
    if (pendingName?.version === version && !(await pendingName.result)) return false;
    if (e?.entity_id !== id || revision !== version) return false;
    const v = name.trim();
    if (v === savedName) return true;
    if (pendingName?.version === version) return pendingName.result;
    const result = onsave({ name: v });
    pendingName = { version, result };
    const saved = await result;
    if (pendingName?.result === result) pendingName = null;
    if (!saved || e?.entity_id !== id || revision !== version) return false;
    savedName = v;
    return true;
  }

  async function switchTo(id) {
    if (!e || id === e.entity_id) return;
    const currentId = e.entity_id;
    if (await saveName() && e?.entity_id === currentId) onselect(id);
  }

  function tabKey(ev) {
    const buttons = [...ev.currentTarget.parentElement.querySelectorAll('[role="tab"]')];
    const index = buttons.indexOf(ev.currentTarget);
    const next = { ArrowRight: index + 1, ArrowLeft: index - 1, Home: 0, End: buttons.length - 1 }[ev.key];
    if (next == null) return;
    ev.preventDefault();
    const button = buttons[(next + buttons.length) % buttons.length];
    button.focus();
    button.click();
  }
</script>

<dialog bind:this={dialog} class="sheet" aria-labelledby="dev-title" onclose={onclose}
  onclick={(ev) => { if (ev.target === dialog) dialog.close(); }}>
  {#if e}
    <div class="inner">
      <header>
        <span class="bubble" class:on data-cat={catOf(e)} style={lightBubbleStyle(e)}>{@html svg(iconOf(e))}</span>
        <div class="ttl">
          <h2 id="dev-title">{e.name}</h2>
          <p>{stateText(e)}{#if details(e)} · {details(e)}{/if}{#if e.area} · {e.area}{/if}</p>
        </div>
        <button type="button" class="btn ghost close" aria-label="Закрыть" onclick={() => dialog.close()}>{@html svg("x")}</button>
      </header>

      {#if controls.length > 1}
        <div class="gang-tabs" role="tablist" aria-label="Клавиши и каналы устройства">
          {#each controls as c (c.entity_id)}
            {@const active = c.entity_id === e.entity_id}
            {@const con = isOn(c)}
            <button type="button" class="gang-tab" class:on={active} class:muted={c.excluded}
              role="tab" aria-selected={active} title={c.name}
              tabindex={active || !controls.some(x => x.entity_id === e.entity_id) ? 0 : -1} onkeydown={tabKey}
              onclick={() => switchTo(c.entity_id)}>
              <span class="gt-dot" class:lit={con}></span>
              <span class="gt-name">{shortName(c, device?.name)}</span>
              {#if c.excluded}<span class="gt-off" title="Джарвис не видит">{@html svg("eyeOff", "ti")}</span>{/if}
            </button>
          {/each}
        </div>
      {/if}

      {#if e.state !== "unavailable"}
        <section class="ctl">
          {#if POWER.includes(d)}
            <button type="button" class="power" class:on disabled={busy} onclick={() => onpress(on ? "turn_off" : "turn_on")}>
              {@html svg("bolt")}<span>{on ? "Выключить" : "Включить"}</span>
            </button>
          {/if}
          {#if hasBrightness(e)}
            <label class="range">
              <span>Яркость <b>{bright}%</b></span>
              <input type="range" min="1" max="100" bind:value={bright} disabled={busy}
                onchange={() => onpress("turn_on", { brightness_pct: bright })}>
            </label>
          {/if}
          {#if hasColor(e)}
            <div class="color-ctl">
              <div class="color-head">
                <span>Цвет</span>
                <label class="color-pick" class:disabled={busy}>
                  <input type="color" value={colorHex} disabled={busy} aria-label="Выбрать цвет лампы"
                    oninput={(ev) => { colorHex = ev.currentTarget.value; }}
                    onchange={(ev) => applyHex(ev.currentTarget.value)}>
                  <span class="swatch-cur" style={`background:${colorHex}`}></span>
                  <code>{colorHex.toUpperCase()}</code>
                </label>
              </div>
              <div class="swatches" role="group" aria-label="Быстрые цвета">
                {#each LIGHT_PRESETS as p (p.name)}
                  <button type="button" class="swatch" class:on={closeRgb(e.attributes?.rgb_color, p.rgb)}
                    title={p.name} aria-label={p.name} disabled={busy}
                    style={`--sw: rgb(${p.rgb[0]} ${p.rgb[1]} ${p.rgb[2]})`}
                    onclick={() => { colorHex = rgbToHex(p.rgb); onpress("turn_on", { rgb_color: p.rgb }); }}></button>
                {/each}
              </div>
            </div>
          {/if}
          {#if hasColorTemp(e)}
            <div class="kelvin-ctl">
              <label class="range">
                <span>Температура <b>{kelvin} K</b></span>
                <input type="range" class="kelvin-range" min={minKelvin} max={maxKelvin} step="50" bind:value={kelvin} disabled={busy}
                  onchange={() => onpress("turn_on", { color_temp_kelvin: kelvin })}>
              </label>
              <div class="row">
                {#each [["Тёплый", 2700], ["Нейтральный", 4000], ["Холодный", 6000]] as [label, presetK] (label)}
                  {@const clamped = Math.max(minKelvin, Math.min(maxKelvin, presetK))}
                  <button type="button" class="btn sm ghost" disabled={busy}
                    onclick={() => { kelvin = clamped; onpress("turn_on", { color_temp_kelvin: clamped }); }}>{label}</button>
                {/each}
              </div>
            </div>
          {/if}
          {#if hasEffects(e)}
            <div class="f">
              <label for="dev-effect">Эффект</label>
              <select id="dev-effect" value={effect} disabled={busy}
                onchange={(ev) => {
                  const val = ev.currentTarget.value;
                  if (val) { effect = val; onpress("turn_on", { effect: val }); }
                }}>
                {#if !effect}<option value="">Выбери эффект…</option>{/if}
                {#each effectsOf(e) as eff (eff)}
                  <option value={eff}>{eff}</option>
                {/each}
              </select>
            </div>
          {/if}
          {#if (d === "climate" || d === "water_heater") && target != null}
            <div class="temp">
              <span>Поддерживать</span>
              <button type="button" class="btn" disabled={busy} aria-label="Холоднее" onclick={() => onpress("set_temperature", { temperature: target - 0.5 })}>−</button>
              <b>{target}°</b>
              <button type="button" class="btn" disabled={busy} aria-label="Теплее" onclick={() => onpress("set_temperature", { temperature: target + 0.5 })}>+</button>
            </div>
          {/if}
          {#if d === "cover"}
            <div class="row">
              <button type="button" class="btn" disabled={busy} onclick={() => onpress("open_cover")}>Открыть</button>
              <button type="button" class="btn" disabled={busy} onclick={() => onpress("stop_cover")}>Стоп</button>
              <button type="button" class="btn" disabled={busy} onclick={() => onpress("close_cover")}>Закрыть</button>
            </div>
          {:else if d === "vacuum"}
            <div class="row">
              <button type="button" class="btn" disabled={busy} onclick={() => onpress("start")}>Убирать</button>
              <button type="button" class="btn" disabled={busy} onclick={() => onpress("pause")}>Пауза</button>
              <button type="button" class="btn" disabled={busy} onclick={() => onpress("return_to_base")}>На базу</button>
              <button type="button" class="btn ghost" disabled={busy} onclick={() => onpress("locate")}>Где ты?</button>
            </div>
          {:else if d === "lock"}
            <button type="button" class="btn" disabled={busy} onclick={() => onpress(e.state === "locked" ? "unlock" : "lock")}>{e.state === "locked" ? "Отпереть" : "Запереть"}</button>
          {:else if d === "button" || d === "input_button"}
            <button type="button" class="btn" disabled={busy} onclick={() => onpress("press")}>Нажать</button>
          {:else if d === "scene" || d === "script"}
            <button type="button" class="btn" disabled={busy} onclick={() => onpress("turn_on")}>Запустить</button>
          {:else if d === "automation"}
            <button type="button" class="power" class:on disabled={busy} onclick={() => onpress(on ? "turn_off" : "turn_on")}>
              {@html svg("bolt")}<span>{on ? "Выключить" : "Включить"}</span>
            </button>
            <button type="button" class="btn" disabled={busy} onclick={() => onpress("trigger")}>Запустить сейчас</button>
          {/if}
        </section>
      {/if}

      <section class="cfg">
        <h3>Как это понимает Джарвис</h3>

        <label class="sw vis">
          <input type="checkbox" checked={!e.excluded} onchange={(ev) => onsave({ hidden: !ev.currentTarget.checked })}>
          <span class="tr"></span>
          <span><b>{e.excluded ? "Джарвис не видит это устройство" : "Джарвис видит и управляет голосом"}</b>
            <small>Скрытое не попадёт ни в «включи свет», ни в ответы модели</small></span>
        </label>

        {#if canRound}
          <label class="sw vis">
            <input type="checkbox" checked={Boolean(e.round)} disabled={busy}
              onchange={(ev) => onsave({ round: ev.currentTarget.checked })}>
            <span class="tr"></span>
            <span><b>Округлять до целых</b>
              <small>{roundPreview || "Показывать и озвучивать целое число без десятых"}</small></span>
          </label>
        {/if}

        <div class="f">
          <label for="dev-name">Как называть голосом</label>
          <div class="with-btn">
            <input id="dev-name" type="text" maxlength="60" bind:value={name} placeholder={e.ha_name}
              onkeydown={(ev) => { if (ev.key === "Enter") saveName(); }} onblur={saveName}>
            {#if e.custom_name}<button type="button" class="btn ghost sm" onclick={() => { name = ""; void saveName(); }}>Как в HA</button>{/if}
          </div>
          <small class="hint">Например: «Джарвис, включи {name.trim() || e.name}». В Home Assistant: «{e.ha_name}».</small>
        </div>

        <div class="f">
          <label for="dev-room">Комната</label>
          <select id="dev-room" value={e.room || ""} onchange={(ev) => onsave({ room: ev.currentTarget.value })}>
            <option value="">{e.ha_area ? `Как в HA: ${e.ha_area}` : "Как в HA: без комнаты"}</option>
            {#each areas as a (a)}<option value={a}>{a}</option>{/each}
          </select>
        </div>

        {#if typed}
          <div class="f">
            <span class="lbl">Тип</span>
            <SettingSelect label="Тип устройства" value={e.kind || ""} disabled={busy}
              options={[["", "Авто · " + (KIND_LABEL[e.auto_kind] || "не свет")], ...KINDS.map(([id, label]) => [id, label])]}
              onchange={(kind) => onsave({ kind })} />
            {#if e.kind}<small class="hint">{KINDS.find(([id]) => id === e.kind)?.[2] || ""}</small>{/if}
          </div>
        {/if}
        {#if canSplit}
          <label class="sw vis">
            <input type="checkbox" checked={split} disabled={busy}
              onchange={(ev) => { const next = ev.currentTarget.checked; ev.currentTarget.checked = split; onsplit(next); }}>
            <span class="tr"></span>
            <span><b>Отдельные карточки</b>
              <small>{automatic ? "Сейчас каналы разделены автоматически. Можно сбросить сохранённый выбор." : "Показывать каждый видимый канал отдельно"}</small>
            </span>
          </label>
        {/if}
      </section>

      {#if unit}
        <section class="cfg">
          <div class="f">
            <label for="dev-category">Категория карточки</label>
            <div class="with-btn">
              <select id="dev-category" value={categoryId} disabled={categoryBusy}
                onchange={(ev) => {
                  const id = ev.currentTarget.value;
                  ev.currentTarget.value = categoryId;
                  oncategory({ op: "assign", key: unit.key, id });
                }}>
                <option value="">Авто · {categories.find((c) => c.id === unit.cat)?.label}</option>
                {#each categories as c (c.id)}<option value={c.id}>{c.label}</option>{/each}
              </select>
              <button type="button" class="btn ghost sm" aria-label="Создать категорию" title="Создать категорию"
                disabled={categoryBusy} onclick={() => oncreate(unit.key)}>{@html svg("plus", "ti")}</button>
            </div>
            <small class="hint">{unit.members.length > 1 ? "Для всей карточки. " : ""}Влияет только на расположение в панели.</small>
          </div>
        </section>
      {/if}

      {#if otherSiblings.length}
        <section class="sib">
          <h3>Ещё в этом устройстве{#if device?.name} · {device.name}{/if}</h3>
          {#if device?.model}<small class="hint">{device.model}</small>{/if}
          <div class="sib-list">
            {#each otherSiblings as x (x.entity_id)}
              {@const xk = kindOf(x)}
              <button type="button" class="sib-row" class:muted={x.excluded} onclick={() => switchTo(x.entity_id)}>
                <span class="sib-ic">{@html svg(iconOf(x))}</span>
                <span class="sib-n">{x.name}</span>
                {#if TYPED.includes(domain(x))}
                  <span class="sib-kind" class:main={xk === "main_light"} class:light={xk === "light"}>{KIND_LABEL[xk] || "Не свет"}</span>
                {/if}
                <span class="sib-s">{stateText(x)}</span>
              </button>
            {/each}
          </div>
        </section>
      {/if}

      <footer>
        <code>{e.entity_id}</code>
        {#if haUrl}<a href={`${haUrl}/history?entity_id=${encodeURIComponent(e.entity_id)}`} target="_blank" rel="noopener">{@html svg("ext", "ti")}Открыть в Home Assistant</a>{/if}
      </footer>
    </div>
  {/if}
</dialog>

<style>
  .sheet { box-sizing: border-box; margin: 0 0 0 auto; height: 100dvh; max-height: 100dvh; width: min(440px, 100vw); max-width: 100vw; padding: 0;
    border: 0; border-left: 1px solid var(--line2); background: var(--bg); color: var(--fg); }
  .sheet[open] { animation: slide .26s var(--ease); }
  .sheet::backdrop { background: rgb(5 5 8 / .6); backdrop-filter: blur(2px); }
  @keyframes slide { from { transform: translateX(40px); opacity: 0; } }
  .inner { display: flex; flex-direction: column; gap: 24px; padding: 20px 20px 28px; min-height: 100%; box-sizing: border-box; }
  header { display: flex; gap: 14px; align-items: center; }
  .ttl { flex: 1; min-width: 0; }
  h2 { margin: 0; font-size: 20px; line-height: 26px; overflow-wrap: anywhere; }
  .ttl p { margin: 2px 0 0; color: var(--fg2); font-size: 13px; }
  .close { width: 36px; padding: 0; flex: none; }
  .close :global(.i) { width: 18px; height: 18px; }
  .gang-tabs { display: flex; flex-wrap: wrap; gap: 6px; padding: 4px; border-radius: 12px; background: var(--card); border: 1px solid var(--line); }
  .gang-tab { flex: 1 1 110px; min-width: 0; display: inline-flex; align-items: center; justify-content: center; gap: 6px; min-height: 34px;
    padding: 6px 10px; border-radius: 9px; border: 1px solid transparent; background: none; color: var(--fg2); font: inherit;
    font-size: 13px; font-weight: 500; cursor: pointer; transition: background-color .14s var(--ease), color .14s var(--ease), border-color .14s var(--ease); }
  .gang-tab:hover { color: var(--fg); background: var(--raise); }
  .gang-tab.on { background: var(--raise2); border-color: var(--line3); color: var(--fg); font-weight: 600; }
  .gang-tab.muted { opacity: .65; }
  .gt-dot { width: 7px; height: 7px; border-radius: 50%; flex: none; background: var(--line3); }
  .gt-dot.lit { background: var(--acc); box-shadow: 0 0 8px color-mix(in srgb, var(--acc) 70%, transparent); }
  .gt-name { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .gt-off { display: inline-grid; place-items: center; color: var(--fg3); flex: none; }
  .gt-off :global(.ti) { width: 13px; height: 13px; }
  .bubble { display: grid; place-items: center; flex: none; width: 52px; height: 52px; border-radius: 16px; background: var(--raise); color: var(--fg2); }
  .bubble :global(.i) { width: 26px; height: 26px; }
  .bubble.on { background: var(--acc); color: var(--on-acc); }
  .bubble.on[data-cat="light"] { background: #ffc46b; color: #3a2400; box-shadow: 0 0 22px #ffc46b55; }
  .bubble.on[data-cat="climate"] { background: #6bc3ff; color: #062236; }
  .ctl { display: grid; gap: 14px; padding: 16px; border-radius: 16px; background: var(--card); border: 1px solid var(--line); }
  .ctl:empty { display: none; }
  .power { display: flex; align-items: center; justify-content: center; gap: 10px; height: 52px; border-radius: 14px; border: 1px solid var(--line2);
    background: var(--raise); color: var(--fg); font: inherit; font-weight: 600; cursor: pointer; transition: background-color .16s var(--ease); }
  .power :global(.i) { width: 20px; height: 20px; }
  .power.on { background: var(--acc); border-color: var(--acc); color: var(--on-acc); }
  .power:disabled { opacity: .6; }
  .range { display: grid; gap: 8px; font-size: 13px; color: var(--fg2); }
  .range > span { display: flex; justify-content: space-between; align-items: baseline; }
  .range input { accent-color: var(--acc); width: 100%; }
  .color-ctl, .kelvin-ctl { display: grid; gap: 8px; }
  .color-head { display: flex; align-items: center; justify-content: space-between; gap: 8px; font-size: 13px; color: var(--fg2); }
  .color-pick { position: relative; display: inline-flex; align-items: center; gap: 8px; padding: 4px 10px 4px 6px;
    border-radius: 999px; border: 1px solid var(--line2); background: var(--raise); cursor: pointer; }
  .color-pick.disabled { opacity: .6; pointer-events: none; }
  .color-pick input[type="color"] { position: absolute; inset: 0; width: 100%; height: 100%; opacity: 0; cursor: pointer; }
  .swatch-cur { width: 18px; height: 18px; border-radius: 50%; border: 1px solid color-mix(in srgb,var(--fg) 24%,transparent); flex: none; }
  .color-pick code { font-size: 11px; color: var(--fg2); }
  .swatches { display: flex; flex-wrap: wrap; gap: 8px; }
  .swatch { width: 26px; height: 26px; padding: 0; border-radius: 50%; background: var(--sw); border: 2px solid color-mix(in srgb,var(--fg) 18%,transparent);
    cursor: pointer; transition: transform .12s var(--ease), border-color .12s var(--ease); }
  .swatch:hover { transform: scale(1.1); border-color: var(--fg); }
  .swatch.on { border-color: var(--fg); box-shadow: 0 0 0 2px var(--card), 0 0 0 4px var(--fg); }
  .swatch:disabled { opacity: .5; cursor: default; transform: none; }
  .kelvin-range { accent-color: #ffd59e; background: linear-gradient(90deg, #ff9d42, #fff4e0 55%, #b9dcff); border-radius: 999px; height: 6px; }
  .temp { display: flex; align-items: center; gap: 10px; color: var(--fg2); font-size: 13px; }
  .temp span { flex: 1; }
  .temp b { min-width: 56px; text-align: center; font-size: 20px; color: var(--fg); }
  .temp .btn { width: 40px; padding: 0; font-size: 18px; }
  .row { display: flex; flex-wrap: wrap; gap: 8px; }
  .cfg { display: grid; gap: 18px; }
  h3 { margin: 0; font-size: 13px; font-weight: 600; color: var(--fg2); }
  .vis { align-items: flex-start; padding: 14px; border-radius: 14px; background: var(--card); border: 1px solid var(--line); }
  .vis > span:last-child { display: grid; gap: 2px; }
  .vis small, .hint { color: var(--fg3); font-size: 12px; }
  .with-btn { display: flex; gap: 8px; align-items: center; }
  .with-btn select, .with-btn input { flex: 1; min-width: 0; }
  .sib { display: grid; gap: 8px; }
  .sib-list { display: grid; gap: 4px; }
  .sib-row { display: flex; align-items: center; gap: 10px; padding: 8px 10px; border-radius: 10px;
    border: 1px solid var(--line); background: var(--card); color: var(--fg); font: inherit; font-size: 13px; text-align: left; cursor: pointer; }
  .sib-row:hover { border-color: var(--line3); }
  .sib-row.muted { opacity: .6; }
  .sib-ic { display: grid; place-items: center; color: var(--fg3); flex: none; }
  .sib-ic :global(.i) { width: 18px; height: 18px; }
  .sib-n { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .sib-kind { font-size: 11px; padding: 1px 7px; border-radius: 999px; background: var(--raise); color: var(--fg3); white-space: nowrap; }
  .sib-kind.main { background: var(--acc-soft); color: var(--acc-ink); }
  .sib-kind.light { color: var(--fg2); }
  .sib-s { color: var(--fg3); font-size: 12px; white-space: nowrap; }
  footer { margin-top: auto; display: grid; gap: 8px; font-size: 12px; color: var(--fg3); }
  footer code { overflow-wrap: anywhere; }
  footer a { display: inline-flex; align-items: center; gap: 6px; color: var(--fg2); }
  footer :global(.ti) { width: 14px; height: 14px; }
  @media (prefers-reduced-motion: reduce) { .sheet[open] { animation: none; } }
</style>
