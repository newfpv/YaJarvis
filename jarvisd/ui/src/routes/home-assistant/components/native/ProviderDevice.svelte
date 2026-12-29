<script>
  import { untrack } from "svelte";
  import { svg } from "../model.js";
  import ProviderTelemetry from "./ProviderTelemetry.svelte";
  import { asRgb, stateLabel, kelvin, observeState, observedTime } from "./provider-model.js";

  let { device, providerId = "", telemetryAvailable = false, locked = false, unavailable = false, busy = false, active = false, queued = false, confirmedAt = 0, observedAt = null, notice = null, control } = $props();
  const PALETTE = [
    ["#fff4dd", "Тёплый белый"], ["#f0f7ff", "Холодный белый"], ["#ffb35a", "Янтарный"],
    ["#ff4545", "Красный"], ["#ff7b99", "Розовый"], ["#c568e8", "Сиреневый"],
    ["#7658e8", "Фиолетовый"], ["#3d86ff", "Синий"], ["#39cfde", "Бирюзовый"],
    ["#42d19e", "Мятный"], ["#57cc51", "Зелёный"], ["#ffdf4a", "Жёлтый"],
    ["#ff853a", "Оранжевый"], ["#9ee66b", "Лаймовый"], ["#69bfff", "Голубой"],
    ["#b58bf5", "Лавандовый"], ["#ffe1f0", "Пастельный розовый"],
  ];
  let expanded = $state(false);
  const detailsId = $props.id();
  let caps = $derived(device.capabilities || {});
  let state = $derived(device.state || {});
  let rgb = $derived(ready ? asRgb(state.rgb) : null);
  let ready = $derived(!locked && !unavailable && device.status === "ready");
  let canWrite = $derived(!locked && !unavailable && ["ready", "stale"].includes(device.status));
  let disabled = $derived(!canWrite || busy);
  let dimDraft = $state(null);
  let tempDraft = $state(null);
  let dim = $derived(dimDraft ?? (ready ? state.brightness : null) ?? observed.brightness?.value ?? 50);
  let tempBounds = $derived(caps.temperature_mired || null);
  let temp = $derived(tempDraft ?? (ready ? state.temperature_mired : null) ?? observed.temperature_mired?.value ?? (tempBounds ? Math.round((tempBounds[0] + tempBounds[1]) / 2) : 0));
  let running = $derived(device.effect?.running === true);
  // Component lifetime is the exact mounted provider/card identity. Never seed this
  // memory from stale/unreachable data or persist it across missing cards/reloads.
  let observed = $state.raw({});
  let identity = "", wasReady = false, lastConfirmation = 0;
  $effect(() => {
    const nextIdentity = JSON.stringify([providerId, device.id, device.name, device.kind]);
    const usable = ready && !running;
    const force = nextIdentity !== identity || !wasReady || confirmedAt !== lastConfirmation;
    const prior = nextIdentity !== identity ? {} : untrack(() => observed);
    const freshControl = confirmedAt > 0 && confirmedAt !== lastConfirmation ? confirmedAt : null;
    const at = Number.isFinite(observedAt) ? Math.max(observedAt, freshControl ?? 0) : freshControl;
    if (usable) observed = observeState(prior, state, at, force, Number.isFinite(observedAt));
    else if (nextIdentity !== identity) observed = {};
    identity = nextIdentity; wasReady = usable; lastConfirmation = confirmedAt;
  });
  const last = (field) => observed[field];

  function commitDim(ev) {
    const percent = Number(ev.currentTarget.value);
    dimDraft = null;
    if (!disabled && (!ready || percent !== state.brightness)) void control({ type: "brightness", percent });
  }
  function commitTemp(ev) {
    const mired = Number(ev.currentTarget.value);
    tempDraft = null;
    if (!disabled && (!ready || mired !== state.temperature_mired)) void control({ type: "temperature", mired });
  }
</script>

<article class="card" class:lit={ready && state.on === true} aria-busy={active || queued}>
  <div class="top">
    <span class="bubble">{@html svg(device.kind === "socket" ? "plug" : "bulb")}</span>
    {#if caps.power}
      {#if ready && (state.on === true || state.on === false)}
        <button type="button" class="power" class:enabled={ready && state.on === true} disabled={disabled}
          aria-label={"Питание: " + device.name} role="switch" aria-checked={state.on}
          onclick={() => control({ type: "power", on: !state.on })}>
          <span aria-hidden="true" class="knob"></span>
        </button>
      {:else}
        <div class="unknown-power" role="group" aria-label={"Питание: " + device.name}>
          <button type="button" class="btn sm" disabled={disabled} onclick={() => control({ type: "power", on: true })}>Вкл.</button>
          <button type="button" class="btn sm ghost" disabled={disabled} onclick={() => control({ type: "power", on: false })}>Выкл.</button>
        </div>
      {/if}
    {/if}
  </div>

  <h3 class="name"><button type="button" class="expand" aria-expanded={expanded} aria-controls={detailsId}
    aria-label={(expanded ? "Свернуть: " : "Раскрыть: ") + device.name} onclick={() => expanded = !expanded}>
    <span>{device.name}</span><svg class:rotated={expanded} viewBox="0 0 24 24" width="19" height="19" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="m7 10 5 5 5-5" /></svg>
  </button></h3>
  {#if !(ready && running && state.on == null)}
    <p class="state-line">{stateLabel(device, locked, unavailable)}</p>
  {/if}

  {#if ready && state.on != null && last("on")}<p class="last-observed">{Number.isFinite(last("on").at) ? "Подтверждено: " + observedTime(last("on").at) : "Время подтверждения неизвестно"}</p>
  {:else if last("on")}<p class="last-observed">Последнее: {last("on").value ? "Вкл." : "Выкл."} · {Number.isFinite(last("on").at) ? observedTime(last("on").at) : "время неизвестно"}</p>{/if}
  {#if active}<p class="processing" role="status">Отправляем команду…</p>
  {:else if queued}<p class="processing" role="status">Команда в очереди…</p>{/if}
  {#if notice && !(running && notice.scene && !notice.error)}<p class:fail={notice.error} class="notice" role={notice.error ? "alert" : "status"}>{notice.message}</p>{/if}

  {#if running}
    <div class="effect-foot compact-effect">
      <span class="effect-status" role="status">{device.effect?.message || "Схема выполняется"}</span>
      <button type="button" class="btn sm ghost" disabled={busy || locked} onclick={() => control({ type: "effect_stop" })}>Остановить</button>
    </div>
  {/if}
  <div class="details" id={detailsId} hidden={!expanded}>
  {#if expanded}
  {#if caps.brightness}
    <label class="field">
      <span class="label"><span>Яркость</span><strong>{dimDraft != null || (ready && state.brightness != null) ? `${dim}%` : last("brightness") ? `Последнее: ${last("brightness").value}%` : "—"}</strong></span>
      <input type="range" min="1" max="100" value={dim} disabled={disabled} aria-label={"Яркость: " + device.name}
        oninput={(ev) => dimDraft = Number(ev.currentTarget.value)} onchange={commitDim} onblur={() => dimDraft = null}>
    </label>
  {/if}

  {#if caps.rgb}
    <div class="field">
      <div class="label"><span>Цвет</span><strong>{rgb ? rgb.toUpperCase() : last("rgb") ? `Последнее: ${last("rgb").value.toUpperCase()}` : "—"}</strong></div>
      <div class="palette" role="group" aria-label={"Палитра: " + device.name}>
        {#each PALETTE as [hex, name] (hex)}
          <button type="button" class="color-tile" class:selected={rgb === hex} data-swatch={hex}
            title={name} aria-label={name + ": " + device.name} aria-pressed={rgb === hex} disabled={disabled}
            onclick={() => control({ type: "rgb", hex })}></button>
        {/each}
        <label class="color-tile picker" title="Свой цвет">
          <span aria-hidden="true">+</span>
          <input type="color" value={rgb || "#ffb35a"} aria-label={"Свой цвет: " + device.name} disabled={disabled}
            onchange={(ev) => control({ type: "rgb", hex: ev.currentTarget.value })}>
        </label>
      </div>
    </div>
  {/if}

  {#if tempBounds}
    <label class="field">
      <span class="label"><span>Температура белого</span><strong>{tempDraft != null || (ready && state.temperature_mired != null) ? kelvin(temp) : last("temperature_mired") ? `Последнее: ${kelvin(last("temperature_mired").value)}` : "—"}</strong></span>
      <input type="range" min={tempBounds[0]} max={tempBounds[1]} value={temp} disabled={disabled} aria-label={"Температура белого: " + device.name}
        oninput={(ev) => tempDraft = Number(ev.currentTarget.value)} onchange={commitTemp} onblur={() => tempDraft = null}>
      <span class="extents"><span>Холоднее</span><span>Теплее</span></span>
    </label>
  {/if}

  {#if caps.effects?.length}
    <div class="field effects">
      <div class="label"><span>Световые схемы</span></div>
      <div class="presets" role="group" aria-label={"Световые схемы: " + device.name}>
        {#each caps.effects as preset (preset.id)}
          <button type="button" class="btn sm" disabled={disabled} onclick={() => control({ type: "effect_start", preset: preset.id })}>{preset.label}</button>
        {/each}
      </div>
      <div class="effect-foot">
        {#if !running && device.effect?.message}<span class="effect-status" role="status">{device.effect.message}</span>{/if}
      </div>
    </div>
  {/if}

  {#if telemetryAvailable}
    <ProviderTelemetry {providerId} deviceId={device.id} name={device.name} disabled={busy || locked} unavailable={locked || unavailable} />
  {/if}
  <div class="foot">
    <span>{ready && !(running && state.on == null) ? "Состояние от устройства" : "Состояние не подтверждено"}</span>
    <button type="button" class="btn ghost sm" disabled={locked || busy} onclick={() => control({ type: "refresh" })}>{@html svg("refresh", "ti")} Обновить</button>
  </div>
  {/if}
  </div>
</article>

<style>
  .card { display: grid; gap: 4px; min-width: 0; align-content: start; padding: 14px; border-radius: 16px; background: var(--card); border: 1px solid var(--line2); }
  .card.lit { border-color: color-mix(in srgb, var(--acc) 45%, var(--line2)); }
  .top, .label, .effect-foot, .foot { display: flex; align-items: center; gap: 10px; justify-content: space-between; min-width: 0; }
  .top { margin-bottom: 6px; }
  .name { margin: 0; font-size: 15px; line-height: 1.4; }
  .expand { display: flex; width: 100%; gap: 6px; align-items: center; justify-content: space-between; border: 0; padding: 0; background: none; color: inherit; font: inherit; font-weight: 600; cursor: pointer; text-align: left; }
  .expand span { overflow-wrap: anywhere; min-width: 0; }
  .expand svg { flex: none; color: var(--fg3); }
  .expand .rotated { transform: rotate(180deg); }
  .last-observed { margin: 0; font-size: 11px; color: var(--fg3); overflow-wrap: anywhere; }
  .state-line { margin: 0; font-size: 12px; color: var(--fg2); }
  .bubble { flex: none; display: grid; place-items: center; width: 36px; height: 36px; border-radius: 11px; background: var(--raise); color: var(--fg3); }
  .lit .bubble { background: var(--acc-soft); color: var(--acc-ink); }
  .bubble :global(.i) { width: 18px; height: 18px; }
  .power { flex: none; display: flex; align-items: center; width: 38px; height: 24px; padding: 3px; border: 0; border-radius: 20px; background: var(--line2); cursor: pointer; }
  .power .knob { background: var(--fg2); width: 18px; height: 18px; border-radius: 50%; display: block; }
  .power.enabled { background: var(--acc); justify-content: flex-end; }
  .power.enabled .knob { background: #fff; }
  .power:disabled, .color-tile:disabled, .picker:has(input:disabled) { opacity: .48; cursor: not-allowed; }
  .expand:focus-visible, .power:focus-visible, .color-tile:focus-visible, .picker:focus-within { outline: 2px solid var(--acc); outline-offset: 3px; }
  .details:not([hidden]) { display: grid; gap: 14px; margin-top: 12px; }
  .compact-effect { margin-top: 8px; }
  .unknown-power { display: flex; gap: 4px; flex: none; }
  .field { display: grid; gap: 8px; min-width: 0; }
  .label { font-size: 13px; color: var(--fg2); }
  .label strong { color: var(--fg); font-weight: 600; font-variant-numeric: tabular-nums; }
  .field input[type="range"] { width: 100%; margin: 0; accent-color: var(--acc); }
  .extents { display: flex; justify-content: space-between; font-size: 11px; color: var(--fg3); }
  .palette { display: grid; grid-template-columns: repeat(5, minmax(0, 1fr)); gap: 7px; }
  .color-tile { display: grid; place-items: center; width: 100%; min-width: 0; min-height: 35px; border: 2px solid transparent; border-radius: 10px; cursor: pointer; }
  .color-tile[data-swatch="#fff4dd"] { background: #fff4dd; }
  .color-tile[data-swatch="#f0f7ff"] { background: #f0f7ff; }
  .color-tile[data-swatch="#ffb35a"] { background: #ffb35a; }
  .color-tile[data-swatch="#ff4545"] { background: #ff4545; }
  .color-tile[data-swatch="#ff7b99"] { background: #ff7b99; }
  .color-tile[data-swatch="#c568e8"] { background: #c568e8; }
  .color-tile[data-swatch="#7658e8"] { background: #7658e8; }
  .color-tile[data-swatch="#3d86ff"] { background: #3d86ff; }
  .color-tile[data-swatch="#39cfde"] { background: #39cfde; }
  .color-tile[data-swatch="#42d19e"] { background: #42d19e; }
  .color-tile[data-swatch="#57cc51"] { background: #57cc51; }
  .color-tile[data-swatch="#ffdf4a"] { background: #ffdf4a; }
  .color-tile[data-swatch="#ff853a"] { background: #ff853a; }
  .color-tile[data-swatch="#9ee66b"] { background: #9ee66b; }
  .color-tile[data-swatch="#69bfff"] { background: #69bfff; }
  .color-tile[data-swatch="#b58bf5"] { background: #b58bf5; }
  .color-tile[data-swatch="#ffe1f0"] { background: #ffe1f0; }
  .color-tile.selected { border-color: var(--fg); outline: 2px solid var(--acc); outline-offset: 1px; }
  .picker { position: relative; border-style: dashed; border-color: var(--line2); color: var(--fg); background: var(--raise); font-size: 20px; }
  .picker input { opacity: 0; position: absolute; inset: 0; width: 100%; height: 100%; cursor: pointer; }
  .effects { padding-top: 12px; border-top: 1px solid var(--line2); }
  .presets { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 6px; }
  .presets button { width: 100%; min-width: 0; white-space: normal; height: auto; min-height: 34px; padding: 7px; text-align: center; }
  .effect-foot { flex-wrap: wrap; }
  .effect-status { color: var(--fg2); font-size: 12px; overflow-wrap: anywhere; }
  .foot { margin-top: 2px; padding-top: 10px; border-top: 1px solid var(--line2); flex-wrap: wrap; font-size: 11px; color: var(--fg3); }
  .foot :global(.ti) { width: 14px; height: 14px; }
  .notice, .processing { margin: 0; font-size: 12px; color: var(--fg2); overflow-wrap: anywhere; }
  .notice.fail { color: var(--bad); }
  @media (max-width: 500px) { .card { padding: 14px; gap: 13px; } .palette { grid-template-columns: repeat(5, minmax(0, 1fr)); } }
</style>
