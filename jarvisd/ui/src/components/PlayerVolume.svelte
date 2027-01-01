<script>
  import { onMount } from "svelte";
  import { icon, tip, toast } from "#helpers/core.js";
  import { speaker, savePlayerVolume } from "#state/panelState.js";
  import { mountVolume } from "#state/player.js";
  import SettingRange from "./SettingRange.svelte";

  let { state: playback, class: className = "" } = $props();
  let volume = $state();
  let level = $state(null);
  let saving = $state({ music: false, voice: false });
  let selected = $state("music");
  let voice = $derived($speaker?.voice_volume_set != null);
  let music = $derived(playback?.source !== "yandex" && playback?.sources?.length > 0 && $speaker?.settings?.music_volume != null);
  let channels = $derived(voice || music);
  let current = $derived.by(() => {
    if (selected === "station" && level !== null) return "station";
    if (selected === "voice" && voice) return "voice";
    return music ? "music" : voice ? "voice" : "station";
  });
  const hints = {
    music: "Громкость треков в плеере. Если музыка заглушает ответы, убавьте её здесь.",
    voice: "Как громко отвечает ассистент. Этот ползунок не меняет громкость музыки.",
    station: "Общая громкость Станции, как у кнопок «+» и «−». Может влиять и на музыку, и на голос.",
  };

  onMount(() => mountVolume(volume, (value) => { level = value; }));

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
      <select aria-label="Канал громкости" value={current} onchange={(e) => { selected = e.currentTarget.value; }}>
        {#if music}<option value="music">Музыка</option>{/if}
        {#if voice}<option value="voice">Голос</option>{/if}
        {#if level !== null}<option value="station">Колонка</option>{/if}
      </select>
      {@html tip(hints[current])}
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
  /* В низком виджете настраиваемой сетки есть место только для одной шкалы. */
  @container hw (max-height: 470px) {
    .picker { display: flex; }
    .picker select {
      font: inherit;
      color: inherit;
      background: transparent;
      border: 0;
      padding: 0;
      height: 32px;
      appearance: auto;
    }
    .channels .channel:not(.current), .channels .channel > span { display: none; }
  }
</style>
