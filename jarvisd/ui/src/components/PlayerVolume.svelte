<script>
  import { onMount } from "svelte";
  import { icon, toast } from "#helpers/core.js";
  import { speaker, savePlayerVolume } from "#state/panelState.js";
  import { mountVolume } from "#state/player.js";
  import { refreshPluginVolume, setPluginVolume, subscribePluginVolume } from "#state/pluginVolume.js";
  import SettingRange from "./SettingRange.svelte";

  // Столько раскрытые ползунки ждут следующего движения, потом сворачиваются.
  const IDLE_MS = 4000;

  let { state: playback, class: className = "" } = $props();
  let root = $state();
  let level = $state(null);
  let open = $state(false);
  let place = $state.raw({});
  let saving = $state({ music: false, voice: false });
  let controls = $state.raw([]);
  let pending = $state(false);
  let voice = $derived($speaker?.voice_volume_set != null);
  let music = $derived(playback?.source !== "yandex" && playback?.sources?.length > 0 && $speaker?.settings?.music_volume != null);
  let channels = $derived(voice || music || controls.length > 0);
  let shown = $derived(open && channels);
  let title = $derived(voice || music ? "Громкость музыки и голоса" : "Все регуляторы громкости");

  function station(node) {
    return { destroy: mountVolume(node, (value) => { level = value; }) };
  }

  onMount(() => {
    const unsubscribe = subscribePluginVolume((next) => { controls = next; });
    void refreshPluginVolume();
    return unsubscribe;
  });

  // Карточка не растёт: ползунки ложатся поверх неё, вверх от общей громкости.
  // В низкой карточке без трека места сверху нет — тогда вниз, поверх страницы.
  function toggle() {
    if (!open) {
      const page = root.closest("#plh");
      const card = (page || root.closest("#np")).getBoundingClientRect();
      const row = root.getBoundingClientRect();
      const room = Math.floor(row.top - card.top - 8);
      const others = music + voice + controls.length;
      // На странице «Плеер» колонка громкости узкая, на главной ползунки и так во всю ширину.
      const wider = page ? Math.floor(Math.max(0, Math.min(300 - row.width, row.left - card.left - 16))) : 0;
      place = {
        down: !!page && room < Math.min(others, 2) * 30,
        room: `${room}px`,
        width: wider ? `${row.width + wider}px` : undefined,
        shift: wider ? `${-wider}px` : undefined,
        tight: row.width + wider < 220,
      };
    }
    open = !open;
  }

  // Открыты, пока ими пользуются: ведут ползунок, держат над ними мышь или ходят по ним с клавиатуры.
  function temporary() {
    let timer;
    let held = false;
    const wait = () => {
      clearTimeout(timer);
      timer = setTimeout(() => {
        if (held || root.matches(":hover") && matchMedia("(hover: hover)").matches || root.querySelector(":focus-visible")) wait();
        else open = false;
      }, IDLE_MS);
    };
    const press = (event) => {
      if (!root.contains(event.target)) { open = false; return; }
      held = true;
      wait();
    };
    const release = () => { held = false; wait(); };
    const key = (event) => {
      if (event.key === "Escape") open = false;
      else wait();
    };
    const close = () => { open = false; };
    addEventListener("pointerdown", press, true);
    addEventListener("pointerup", release, true);
    addEventListener("pointercancel", release, true);
    addEventListener("keydown", key);
    addEventListener("resize", close);
    wait();
    return { destroy() {
      clearTimeout(timer);
      removeEventListener("pointerdown", press, true);
      removeEventListener("pointerup", release, true);
      removeEventListener("pointercancel", release, true);
      removeEventListener("keydown", key);
      removeEventListener("resize", close);
    } };
  }

  async function changePlugin(c, value) {
    pending = true;
    try { await setPluginVolume(c.plugin, c.id, value); }
    finally { pending = false; }
  }

  async function save(target, percent) {
    saving[target] = true;
    try {
      await savePlayerVolume(target, percent);
    } catch (error) {
      toast(error.message, true);
    } finally {
      saving[target] = false;
    }
  }
</script>

<div id="np-vol" bind:this={root} class={[className, { channels, open: shown, down: place.down, wide: controls.length > 0, tight: place.tight, hidden: level === null && !channels }]}
  style:width={shown ? place.width : undefined} style:margin-left={shown ? place.shift : undefined}>
  <div class="overall" class:hidden={level === null} title="Громкость колонки">
    {#if shown && !place.tight}<span class="name">Колонка</span>{:else}{@html icon("speaker")}{/if}
    <div use:station></div>
    {#if !channels}<b class="vol-big" id="vol-big" data-v={level ?? undefined}>{level ?? "–"}%</b>{/if}
  </div>
  {#if channels}
    <button class="more" class:alone={level === null} type="button" aria-expanded={open} aria-controls="np-mixer" aria-label={title}
      data-tip={level === null || open ? undefined : title} onclick={toggle}>
      {#if level === null}<span>{title}</span>{:else}<b class="vol-big" id="vol-big" data-v={level}>{level}%</b>{/if}
      {@html icon("down")}
    </button>
  {/if}
  {#if shown}
    <div class="mixer" id="np-mixer" role="group" aria-label={title} use:temporary style:--room={place.down ? "60vh" : place.room}>
      <div class="rows">
        {#if music}
          <div class="channel">
            <span class="name" data-tip="Если музыка заглушает ответы, убавьте её здесь.">{#if place.tight}{@html icon("music")}{:else}Музыка{/if}</span>
            <SettingRange label="Громкость музыки" min={10} max={100} step={5}
              value={$speaker.settings.music_volume} format={(v) => `${v}%`} disabled={saving.music} onchange={(v) => save("music", v)} />
          </div>
        {/if}
        {#if voice}
          <div class="channel">
            <span class="name" data-tip="Как громко отвечает ассистент. Музыку не меняет.">{#if place.tight}{@html icon("mic")}{:else}Голос{/if}</span>
            {#key $speaker.voice_volume_profile}
              <SettingRange label="Громкость голоса" min={10} max={100} step={5}
                value={$speaker.voice_volume_set} format={(v) => `${v}%`} disabled={saving.voice} onchange={(v) => save("voice", v)} />
            {/key}
          </div>
        {/if}
        {#each controls as c (JSON.stringify([c.plugin, c.id]))}
          <div class="channel">
            <span class="name" data-tip={[c.label, c.hint, "Плагин " + c.plugin].filter(Boolean).join(" · ")}>{c.label}</span>
            {#key JSON.stringify([c.min, c.max, c.step, c.label, c.unit])}
              <SettingRange label={c.label + " · " + c.plugin} min={c.min} max={c.max} step={c.step} snapFromMin
                value={c.value} format={(v) => Number(v.toPrecision(8)) + c.unit}
                disabled={pending} onchange={(v) => changePlugin(c, v)} />
            {/key}
          </div>
        {/each}
      </div>
    </div>
  {/if}
</div>

<style>
  #np-vol {
    --name: 18px;
    --row: 32px;
    --line: 30px;
    display: grid;
    grid-template-columns: var(--name) minmax(0, 1fr) 34px;
    align-items: center;
    gap: 0 8px;
    min-width: 0;
    color: var(--fg2);
    font-size: 12px;
    font-weight: 600;
  }
  #np-vol.channels { position: relative; grid-template-columns: var(--name) minmax(0, 1fr) 58px; }
  #np-vol.open { --name: 56px; z-index: 3; max-width: none; color: var(--fg); }
  #np-vol.open.wide { --name: 92px; }
  #np-vol.open.tight { --name: 18px; }
  :global(.music-panel) #np-vol { width: 100%; }
  .overall { display: contents; }
  #np-vol :global(.ic) { width: 17px; height: 17px; }
  .name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  #np-vol :global(.val), .vol-big {
    min-width: 0;
    margin: 0;
    color: inherit;
    font: 600 12px var(--sans);
    letter-spacing: 0;
    text-align: right;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .more {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 3px;
    height: var(--row);
    padding: 0 4px;
    border: 0;
    border-radius: 10px;
    background: transparent;
    color: inherit;
    font: inherit;
    cursor: pointer;
    transition: background .15s;
  }
  .more:hover { background: color-mix(in srgb, var(--fg) 9%, transparent); }
  .more :global(.ic) { width: 15px !important; height: 15px !important; flex: none; opacity: .8; transition: transform .15s; }
  .open:not(.down) .more :global(.ic), .down:not(.open) .more :global(.ic) { transform: rotate(180deg); }
  .more.alone { grid-column: 1 / -1; }
  .more > span { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; text-align: left; }

  /* Общая громкость остаётся под пальцем, остальные раскрываются от неё поверх карточки. */
  .mixer {
    position: absolute;
    z-index: -1;
    inset: auto -10px -5px;
    padding: 5px 10px calc(var(--row) + 5px);
    border: 1px solid color-mix(in srgb, var(--fg) 14%, transparent);
    border-radius: 14px;
    background: color-mix(in srgb, var(--raise2) 62%, transparent);
    backdrop-filter: blur(22px) saturate(1.3);
    box-shadow: 0 8px 24px -12px rgb(0 0 0 / .4);
    animation: unfold .16s ease-out;
    transform-origin: bottom;
  }
  .rows {
    display: flex;
    flex-direction: column-reverse;
    max-height: var(--room);
    overflow-y: auto;
    scrollbar-width: none;
  }
  .down .mixer { inset: -5px -10px auto; padding: calc(var(--row) + 5px) 10px 5px; transform-origin: top; }
  .down .rows { flex-direction: column; }
  :global(:is(#np, #plh):has(img.ok)) .mixer { border-color: #ffffff2e; background: #ffffff1c; backdrop-filter: blur(22px) saturate(1.3) brightness(.82); }
  .channel {
    display: grid;
    flex: none;
    grid-template-columns: var(--name) minmax(0, 1fr) 58px;
    align-items: center;
    gap: 0 8px;
    height: var(--line);
  }
  #np-vol.open .vol-big { color: inherit; }
  .channel :global(.rng) { display: contents; }
  #np-vol .channel :global(.jelly) { height: var(--line); }
  .channel :global(.val) { padding-right: 22px; overflow: hidden; text-overflow: ellipsis; }
  @keyframes unfold { from { opacity: 0; transform: scaleY(.6); } }
  @media (max-width: 860px) {
    #np-vol { --row: 44px; --line: 36px; }
  }
  @media (prefers-reduced-motion: reduce) {
    .mixer { animation: none; }
  }
</style>
