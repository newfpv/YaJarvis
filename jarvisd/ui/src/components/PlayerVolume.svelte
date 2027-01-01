<script>
  import { onMount } from "svelte";
  import { icon, tip, toast } from "#helpers/core.js";
  import { speaker, savePlayerVolume } from "#state/panelState.js";
  import { mountVolume } from "#state/player.js";
  import { refreshPluginVolume, setPluginVolume, subscribePluginVolume } from "#state/pluginVolume.js";
  import SettingRange from "./SettingRange.svelte";

  let { state: playback, class: className = "" } = $props();
  let volume = $state();
  let level = $state(null);
  let saving = $state({ music: false, voice: false });
  let selected = $state("music");
  let controls = $state.raw([]);
  let pluginChoice = $state("");
  const controlKey = (c) => JSON.stringify([c.plugin, c.id]);
  let extra = $derived(controls.find((c) => controlKey(c) === pluginChoice) ?? controls[0]);
  let pending = $state(false);
  let voice = $derived($speaker?.voice_volume_set != null);
  let music = $derived(playback?.source !== "yandex" && playback?.sources?.length > 0 && $speaker?.settings?.music_volume != null);
  let channels = $derived(voice || music || !!extra);
  let current = $derived.by(() => {
    if (extra && selected === controlKey(extra)) return selected;
    if (selected === "station" && level !== null) return "station";
    if (selected === "voice" && voice) return "voice";
    return music ? "music" : voice ? "voice" : level === null && extra ? controlKey(extra) : "station";
  });
  const hints = {
    music: "Громкость треков в плеере. Если музыка заглушает ответы, убавьте её здесь.",
    voice: "Как громко отвечает ассистент. Этот ползунок не меняет громкость музыки.",
    station: "Общая громкость Станции, как у кнопок «+» и «−». Может влиять и на музыку, и на голос.",
  };

  onMount(() => mountVolume(volume, (value) => { level = value; }));
  onMount(() => {
    const unsubscribe = subscribePluginVolume((next) => { controls = next; });
    void refreshPluginVolume();
    return unsubscribe;
  });

  function choose(key) {
    selected = key;
    if (controls.some((c) => controlKey(c) === key)) pluginChoice = key;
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

<div id="np-vol" class={className} class:channels class:hidden={level === null && !channels}>
  {#if channels}
    <div class="picker">
      <select aria-label="Канал громкости" value={current} onchange={(e) => choose(e.currentTarget.value)}>
        {#if music}<option value="music">Музыка</option>{/if}
        {#if voice}<option value="voice">Голос</option>{/if}
        {#if level !== null}<option value="station">Колонка</option>{/if}
        {#each controls as c (controlKey(c))}
          <option value={controlKey(c)}>{c.label} · {c.plugin}</option>
        {/each}
      </select>
      {@html tip(hints[current] ?? extra?.hint ?? extra?.label ?? "")}
    </div>
  {/if}
  {#if music}
    <div class="channel" class:current={current === "music"}>
      <span>Музыка {@html tip(hints.music)}</span>
      <SettingRange label="Громкость музыки" min={10} max={100} step={5}
        value={$speaker.settings.music_volume} format={(v) => `${v}%`} disabled={saving.music} onchange={(v) => save("music", v)} />
    </div>
  {/if}
  {#if voice}
    <div class="channel" class:current={current === "voice"}>
      <span>Голос {@html tip(hints.voice)}</span>
      {#key $speaker.voice_volume_profile}
        <SettingRange label="Громкость голоса" min={10} max={100} step={5}
          value={$speaker.voice_volume_set} format={(v) => `${v}%`} disabled={saving.voice} onchange={(v) => save("voice", v)} />
      {/key}
    </div>
  {/if}
  <div class="channel" class:current={current === "station"} class:hidden={level === null} title="Громкость колонки">
    {#if channels}<span>Колонка {@html tip(hints.station)}</span>{:else}{@html icon("speaker")}{/if}
    <div bind:this={volume}></div><b class="vol-big" id="vol-big" data-v={level ?? undefined}>{level ?? "–"}%</b>
  </div>
  {#if extra}
    {@const c = extra}
    <div class="channel" class:current={current === controlKey(c)}>
      <span class="plugin-label">
        <select aria-label="Регулятор плагина" value={controlKey(c)} onchange={(e) => choose(e.currentTarget.value)}>
          {#each controls as item (controlKey(item))}
            <option value={controlKey(item)}>{item.label} · {item.plugin}</option>
          {/each}
        </select>
        {@html tip(c.hint || c.label + " · " + c.plugin)}
      </span>
      {#key JSON.stringify([c.plugin, c.id, c.min, c.max, c.step, c.label, c.unit])}
        <SettingRange label={c.label + " · " + c.plugin} min={c.min} max={c.max} step={c.step} snapFromMin
          value={c.value} format={(v) => Number(v.toPrecision(8)) + c.unit}
          disabled={pending} onchange={(v) => changePlugin(c, v)} />
      {/key}
    </div>
  {/if}
</div>

<style>
  #np-vol {
    display: grid;
    grid-template-columns: 18px minmax(0, 1fr) 34px;
    align-items: center;
    gap: 2px 8px;
    min-width: 0;
    color: var(--fg2);
    font-size: 12px;
    font-weight: 600;
  }
  #np-vol.channels { grid-template-columns: max-content minmax(0, 1fr) 34px; }
  :global(.music-panel) #np-vol { width: 100%; }
  .channel, .channel :global(.rng) { display: contents; }
  .channel :global(.ic) { width: 17px; height: 17px; }
  .channel :global(.val), .vol-big {
    color: inherit;
    font-size: 12px;
    text-align: right;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .channel > span, .picker { display: flex; align-items: center; justify-content: space-between; gap: 4px; }
  .picker { display: none; }
  .plugin-label select, .picker select {
    max-width: 76px;
    font: inherit;
    color: inherit;
    background: transparent;
    border: 0;
    padding: 0;
    height: 32px;
    appearance: auto;
    text-overflow: ellipsis;
  }
  .channel :global(.val) { overflow: hidden; text-overflow: ellipsis; }
  /* В низком виджете настраиваемой сетки есть место только для одной шкалы. */
  @container hw (max-height: 470px) {
    .picker { display: flex; }
    .channels .channel:not(.current), .channels .channel > span { display: none; }
  }
</style>
