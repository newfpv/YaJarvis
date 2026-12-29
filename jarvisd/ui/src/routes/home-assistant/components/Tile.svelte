<script>
  import { POWER, catOf, details, domain, iconOf, isOn, kindOf, lightBubbleStyle, shortName, stateText, svg } from "./model.js";

  /** extras — другие выходы того же устройства (вторая клавиша выключателя), more — его служебные сущности. */
  let { e, name = "", deviceName = "", showRoom = false, extras = [], more = 0, busy = false, isBusy = () => false, onopen, onopenEntity = () => onopen(), onpress, onpressEntity } = $props();

  let gangs = $derived(extras.length ? [e, ...extras].slice(0, 4) : []);

  let d = $derived(domain(e));
  let activeEntity = $derived(gangs.length ? (gangs.find(isOn) || e) : e);
  let on = $derived(gangs.length ? gangs.some(isOn) : isOn(e));
  let cat = $derived(catOf(e));
  let off = $derived(gangs.length ? gangs.every((x) => x.state === "unavailable") : e.state === "unavailable");
  let extra = $derived(details(e));
  let renamed = $derived(gangs.length ? gangs.some((x) => Boolean(x.custom_name)) : Boolean(e.custom_name));
  let hasCustomRoom = $derived(gangs.length ? gangs.some((x) => Boolean(x.room)) : Boolean(e.room));
  let allExcluded = $derived(gangs.length ? gangs.every((x) => x.excluded) : Boolean(e.excluded));
  let hasMainLight = $derived(
    gangs.length
      ? gangs.some((x) => catOf(x) === "light" && kindOf(x) === "main_light")
      : (cat === "light" && kindOf(e) === "main_light"),
  );
</script>

<div class="tile" class:on class:off class:excluded={allExcluded} data-cat={cat}>
  <button type="button" class="hit" onclick={onopen} aria-label={"Настроить: " + e.name}></button>
  <div class="top">
    <span class="bubble" style={lightBubbleStyle(activeEntity)}>{@html svg(iconOf(e))}</span>
    <div class="top-acts">
      <button type="button" class="cfg-btn" title="Настроить для голоса" aria-label={"Настроить для голоса: " + (name || e.name)} onclick={onopen}>
        {@html svg("sliders", "ti")}
      </button>
      {#if !gangs.length}
        {#if POWER.includes(d) && !off}
          <label class="sw" title={on ? "Выключить" : "Включить"}>
            <input type="checkbox" checked={on} disabled={busy} aria-label={(on ? "Выключить " : "Включить ") + e.name}
              onchange={() => onpress(on ? "turn_off" : "turn_on")}><span class="tr"></span>
          </label>
        {:else if d === "scene" || d === "script"}
          <button type="button" class="btn sm" disabled={busy} onclick={() => onpress("turn_on")}>Запустить</button>
        {:else if d === "automation" && !off}
          <div class="auto-acts">
            <button type="button" class="btn sm" disabled={busy} onclick={() => onpress("trigger")}>Запуск</button>
            <label class="sw" title={on ? "Выключить" : "Включить"}>
              <input type="checkbox" checked={on} disabled={busy} aria-label={(on ? "Выключить " : "Включить ") + e.name}
                onchange={() => onpress(on ? "turn_off" : "turn_on")}><span class="tr"></span>
            </label>
          </div>
        {:else if (d === "button" || d === "input_button") && !off}
          <button type="button" class="btn sm" disabled={busy} onclick={() => onpress("press")}>Нажать</button>
        {/if}
      {/if}
    </div>
  </div>
  <b class="name">{name || e.name}</b>
  {#if gangs.length}
    {#if showRoom && e.area}<span class="tile-st">{e.area}</span>{/if}
    <div class="gangs">
      {#each gangs as x (x.entity_id)}
        {@const xon = isOn(x)}
        {@const xd = domain(x)}
        {@const xoff = x.state === "unavailable"}
        <div class="gang-row" class:on={xon} class:off={xoff} class:excluded={x.excluded}>
          <button type="button" class="gang-open" title={"Настроить: " + x.name}
            aria-label={"Настроить для голоса: " + x.name}
            onclick={() => onopenEntity(x)}>
            <span class="gang-name">{shortName(x, deviceName)}</span>
            {#if x.excluded}<span class="gang-ic warn" title="Джарвис не видит">{@html svg("eyeOff", "ti")}</span>{/if}
            <span class="gang-ic edit">{@html svg("sliders", "ti")}</span>
          </button>
          {#if POWER.includes(xd) && !xoff}
            <label class="sw gang-sw" title={xon ? "Выключить" : "Включить"}>
              <input type="checkbox" checked={xon} disabled={isBusy(x.entity_id)}
                aria-label={(xon ? "Выключить " : "Включить ") + x.name}
                onchange={() => onpressEntity(x, xon ? "turn_off" : "turn_on")}>
              <span class="tr"></span>
            </label>
          {:else}
            <span class="gang-st">{stateText(x)}</span>
          {/if}
        </div>
      {/each}
    </div>
  {:else}
    <span class="tile-st">{#if showRoom && e.area}<span class="dim">{e.area}{" · "}</span>{/if}{stateText(e)}{#if extra}<span class="dim">{" · "}{extra}</span>{/if}</span>
  {/if}
  {#if allExcluded || renamed || hasCustomRoom || more || hasMainLight}
    <div class="tags">
      {#if more}<span class="tag">+{more} в устройстве</span>{/if}
      {#if hasMainLight}<span class="tag main">основной свет</span>{/if}
      {#if renamed}<span class="tag">своё имя</span>{/if}
      {#if hasCustomRoom}<span class="tag">комната вручную</span>{/if}
      {#if allExcluded}<span class="tag warn">{@html svg("eyeOff", "ti")}Джарвис не видит</span>{/if}
    </div>
  {/if}
</div>

<style>
  .tile { position: relative; display: flex; flex-direction: column; gap: 6px; min-height: 132px; padding: 14px 14px 12px; border-radius: 16px;
    background: var(--card); border: 1px solid var(--line); transition: border-color .18s var(--ease), background-color .18s var(--ease), transform .18s var(--ease); }
  .tile:hover { border-color: var(--line3); transform: translateY(-1px); }
  .tile:has(.hit:focus-visible) { outline: 2px solid var(--acc); outline-offset: 2px; }
  .hit { position: absolute; inset: 0; border: 0; background: none; border-radius: inherit; cursor: pointer; }
  .hit:focus-visible { outline: none; }
  .top { display: flex; align-items: flex-start; justify-content: space-between; gap: 8px; margin-bottom: 4px; }
  .top-acts { position: relative; z-index: 1; display: flex; align-items: center; gap: 6px; }
  .auto-acts { display: flex; align-items: center; gap: 6px; }
  .cfg-btn { display: grid; place-items: center; width: 28px; height: 28px; padding: 0; border-radius: 8px; border: 1px solid transparent;
    background: none; color: var(--fg3); cursor: pointer; transition: color .14s var(--ease), background-color .14s var(--ease); }
  .cfg-btn:hover { background: var(--raise); color: var(--fg); border-color: var(--line2); }
  .cfg-btn :global(.ti) { width: 15px; height: 15px; }
  .bubble { display: grid; place-items: center; width: 40px; height: 40px; border-radius: 12px; background: var(--raise); color: var(--fg2); transition: background-color .18s var(--ease), color .18s var(--ease); }
  .bubble :global(.i) { width: 21px; height: 21px; }
  .name { font-weight: 600; line-height: 1.25; overflow-wrap: anywhere; }
  .tile-st { font-size: 13px; color: var(--fg2); }
  .dim { color: var(--fg3); }
  .tags { display: flex; flex-wrap: wrap; gap: 4px; margin-top: auto; padding-top: 4px; }
  .tag { display: inline-flex; align-items: center; gap: 4px; font-size: 11px; line-height: 18px; padding: 0 7px; border-radius: 999px; background: var(--raise); color: var(--fg2); }
  .tag :global(.ti) { width: 12px; height: 12px; }
  .tag.main { background: var(--acc-soft); color: var(--acc-ink); }
  .tag.warn { background: var(--bad-soft); color: var(--bad); }

  .tile.on { background: color-mix(in srgb, var(--card) 88%, var(--acc)); border-color: color-mix(in srgb, var(--line) 50%, var(--acc)); }
  .tile.on .bubble { background: var(--acc); color: var(--on-acc); }
  .tile.on[data-cat="light"] .bubble { background: #ffc46b; color: #3a2400; box-shadow: 0 0 18px #ffc46b55; }
  .tile.on[data-cat="climate"] .bubble { background: #6bc3ff; color: #062236; }
  .tile.on[data-cat="vacuum"] .bubble, .tile.on[data-cat="media"] .bubble { background: #a78bfa; color: #1b1033; }
  .gangs { position: relative; z-index: 1; display: grid; grid-template-columns: minmax(0, 1fr); gap: 6px; margin-top: 2px; }
  .gang-row { display: flex; align-items: center; gap: 6px; min-width: 0; min-height: 34px; padding: 3px 6px 3px 4px; border-radius: 10px;
    border: 1px solid var(--line2); background: var(--raise); transition: border-color .14s var(--ease), background-color .14s var(--ease); }
  .gang-row.on { background: color-mix(in srgb, var(--raise) 82%, var(--acc)); border-color: color-mix(in srgb, var(--line2) 45%, var(--acc)); }
  .gang-row.off { opacity: .55; }
  .gang-row.excluded { border-style: dashed; }
  .gang-open { flex: 1; min-width: 0; display: flex; align-items: center; gap: 6px; padding: 4px 6px; border: 0; border-radius: 7px;
    background: none; color: var(--fg); font: inherit; font-size: 12.5px; font-weight: 500; text-align: left; cursor: pointer;
    transition: background-color .14s var(--ease), color .14s var(--ease); }
  .gang-open:hover { background: color-mix(in srgb,var(--fg) 7%,transparent); }
  .gang-name { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .gang-ic { display: inline-grid; place-items: center; flex: none; color: var(--fg3); opacity: .55;
    transition: opacity .14s var(--ease), color .14s var(--ease); }
  .gang-open:hover .gang-ic.edit, .gang-open:focus-visible .gang-ic.edit { opacity: 1; color: var(--fg); }
  .gang-ic.warn { opacity: 1; color: var(--bad); }
  .gang-ic :global(.ti) { width: 13px; height: 13px; }
  .gang-st { padding: 0 4px; font-size: 11.5px; color: var(--fg3); white-space: nowrap; }
  .gang-sw { gap: 0; min-height: 20px; flex: none; }
  .gang-sw .tr { width: 32px; height: 20px; border-radius: 10px; }
  .gang-sw .tr::after { width: 14px; height: 14px; top: 3px; left: 3px; }
  .gang-sw input:checked + .tr::after { transform: translateX(12px); }
  .tile.off { opacity: .55; }
  .tile.excluded { border-style: dashed; }
  .tile.excluded .bubble { opacity: .6; }
  @media (prefers-reduced-motion: reduce) { .tile, .bubble { transition: none; } .tile:hover { transform: none; } }
</style>
