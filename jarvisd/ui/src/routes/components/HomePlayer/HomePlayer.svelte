<script>
  import PlayerVolume from "#components/PlayerVolume.svelte";
  import CoverBackground from "#components/CoverBackground.svelte";
  import OutputPicker from "#components/OutputPicker.svelte";
  import { onMount } from "svelte";
  import { icon } from "#helpers/core.js";
  import { speaker } from "#state/panelState.js";
  import { artOf, clockStr, idleMusicLabel, isStation, mountPlayback, music, musicAct, musicData, musicLink, playMusicQuery, setArt, setYoutubeLike, subscribeLikes } from "#state/player.js";

  // Обложка в большом виджете: "card" — с краями, "full" — во весь виджет.
  let { coverView = "card" } = $props();

  let state = $state.raw(null);
  let cover = $state();
  let bars = $state();
  let time = $state();
  let seek = $state();
  let query = $state("");
  let pending = $state("");
  let likedSet = $state.raw(new Set());

  let track = $derived(state?.track || {});
  let active = $derived(!!(state?.playing || state?.paused));
  let yandex = $derived(state?.source === "yandex");
  let isYoutube = $derived(!state?.source || state.source === "youtube");
  let source = $derived(yandex ? "Яндекс Музыка" : state?.source_name || (isYoutube ? "YouTube" : state.source));
  let playback = $derived(active ? (state.paused ? "paused" : "playing") : state?.loading ? "loading" : "idle");
  let title = $derived(active ? track.Title || "…" : playback === "loading" ? "Ищу и включаю…" : "Плеер");
  let artist = $derived(state?.streamMessage || (active ? track.Author || source : idleMusicLabel(state)));
  let kicker = $derived(active ? source + (state.paused ? " · пауза" : "") : playback === "loading" ? "ищу…" : state ? "Плеер" : "");
  let image = $derived(active ? artOf(track, true, state) : "");
  let fallback = $derived(active ? artOf(track, false, state) : "");
  let live = $derived(active && !!state?.live);
  let station = $derived(live && isStation(state));
  let duration = $derived(state?.dur ? clockStr(state.dur) : "");
  let youtubeSigned = $derived(Boolean($speaker?.youtube?.plugin && ($speaker?.youtube?.account?.signed_in || $speaker?.youtube?.set)));
  let canLike = $derived(isYoutube ? youtubeSigned : Boolean(!yandex && state?.can_like));
  let isLiked = $derived(Boolean(!yandex && active && track?.ID && ((isYoutube && likedSet.has(track.ID)) || state?.liked)));

  onMount(() => {
    const release = mountPlayback(seek, time, bars, (snapshot) => { state = snapshot; });
    const releaseLikes = subscribeLikes((ids) => { likedSet = new Set(ids); });
    void musicData();
    return () => {
      release();
      releaseLikes();
    };
  });

  $effect(() => {
    if (cover) setArt(cover, image, fallback);
  });

  async function control(event, action) {
    if (pending) return;
    pending = action;
    try {
      await musicAct(action, event.currentTarget, { disableControl: false });
    } finally {
      pending = "";
    }
  }

  async function toggleLike(event) {
    if (pending || !track?.ID || !canLike) return;
    pending = "like";
    try {
      if (isYoutube) {
        await setYoutubeLike(track.ID, !isLiked, track, event.currentTarget);
      } else {
        await music({
          action: isLiked ? "unlike" : "like",
          id: track.ID,
          title: track.Title || "",
          author: track.Author || "",
        }, event.currentTarget);
      }
    } finally {
      pending = "";
    }
  }

  function submit(event) {
    event.preventDefault();
    const value = query.trim();
    if (playback === "loading" || active) return;
    if (!value) {
      void musicAct("toggle");
      return;
    }
    query = "";
    const configured = ($speaker?.settings?.music_source || "").trim();
    const sources = state?.sources || [];
    let chosen = configured && (!sources.length || sources.some((s) => s.id === configured))
      ? configured
      : (state?.preferred || "").trim();
    if (!chosen) {
      try {
        const saved = localStorage.getItem("yajarvis-media-library-source") || "";
        if (sources.some((s) => s.id === saved)) chosen = saved;
      } catch {}
    }
    void playMusicQuery(value, chosen);
  }
</script>

<section class="card np" id="np" data-state={playback} data-cover={coverView}>
  <CoverBackground {image} {fallback}/>
  <div class="mu-top" title={active ? kicker : undefined}>
    <a class="cover" href="/player" id="np-cover" aria-label="Открыть плеер">
      {@html icon("music")}<img id="np-art" bind:this={cover} alt="">
    </a>
    <a class="np-info" href="/player">
      {#key title}
        <div class="np-title" id="np-title" {title}>{title}</div>
      {/key}
      {#key artist}
        <div class="np-artist" id="np-artist" title={artist}>{artist}</div>
      {/key}
    </a>
    <a class="open-player" href="/player" aria-label="Перейти в плеер">
      <span class="np-src" class:hidden={!active} id="np-kicker"><span class="np-eq" bind:this={bars} aria-hidden="true"><i></i><i></i><i></i><i></i></span></span>
      {@html icon("right")}
    </a>
  </div>
  <div class="controls np-play-ui">
    <button class="cbtn" type="button" data-m="stop" aria-label="Выключить" disabled={pending === "stop"}
      onclick={(event) => control(event, "stop")}>{@html icon("stop", "solid")}</button>
    <button class="cbtn" type="button" data-m="prev" id="np-prev" aria-label={station ? "Предыдущая станция" : "Предыдущий"}
      disabled={pending === "prev" || state?.can_prev === false || (station && state?.can_next === false)}
      onclick={(event) => control(event, "prev")}>{@html icon("prev", "solid")}</button>
    <button class="cbtn big" type="button" data-m="toggle" id="np-toggle" disabled={pending === "toggle"}
      aria-label={state?.paused ? "Продолжить" : "Пауза"}
      onclick={(event) => control(event, "toggle")}>{@html icon(playback === "playing" ? "pause" : "play", "solid")}</button>
    <button class="cbtn" type="button" data-m="next" id="np-next" aria-label={station ? "Следующая станция" : "Следующий"}
      disabled={pending === "next" || state?.can_next === false}
      onclick={(event) => control(event, "next")}>{@html icon("skip", "solid")}</button>
    {#if !yandex && active && track?.ID && canLike}
      <button class="cbtn" class:liked={isLiked} type="button" data-m="like" id="np-like"
        aria-label={isLiked ? "Убрать лайк" : "Поставить лайк"} aria-pressed={isLiked}
        disabled={pending === "like" || !canLike}
        data-tip={isYoutube && !youtubeSigned ? "Войдите в YouTube в настройках" : isLiked ? "Убрать лайк" : "Поставить лайк"}
        onclick={toggleLike}>{@html icon("heart")}</button>
    {:else}
      <button class="cbtn" type="button" data-m="copy" aria-label="Скопировать ссылку" disabled={pending === "copy" || (station && !musicLink(state))}
        onclick={(event) => control(event, "copy")}>{@html icon("link")}</button>
    {/if}
  </div>
  <div class={["progress", "np-play-ui", { live }]}>
    {#if live}<span class="on-air"><i></i>{state.paused ? "Эфир на паузе" : "В эфире"}</span>{/if}
    <span class="roll" id="np-cur" bind:this={time}></span><div id="np-seek" bind:this={seek}></div><span id="np-dur">{duration}</span>
  </div>
  <div class="np-quick">
    <button type="button" class="np-quick-play" disabled={playback === "loading"} onclick={(event) => control(event, "toggle")}>
      {@html icon("play", "solid")}<span>Моя волна</span>
    </button>
    <a class="np-quick-open" href="/player">Открыть плеер {@html icon("right")}</a>
  </div>
  <form class="np-form" id="np-form" onsubmit={submit}>
    <input type="text" id="np-q" placeholder="Трек или артист" aria-label="Что включить" autocomplete="off" bind:value={query}>
    <button class="cbtn big" type="submit" aria-label={query.trim() ? "Включить по запросу" : "Включить музыку"}
      aria-busy={playback === "loading"} disabled={playback === "loading"}>{@html icon("play", "solid")}</button>
  </form>
  <OutputPicker compact />
  <PlayerVolume {state} />
</section>

<style>
  .np-quick {
    display: none;
    align-items: center;
    gap: 8px;
    width: 100%;
  }
  .np-quick-play {
    flex: 1;
    min-width: 0;
    height: 40px;
    padding: 0 14px;
    border-radius: 12px;
    border: 1px solid color-mix(in srgb, var(--acc) 35%, transparent);
    background: var(--acc-soft);
    color: var(--acc-ink);
    font: 650 13.5px/1 var(--sans);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 7px;
    cursor: pointer;
    white-space: nowrap;
    transition: background .15s, border-color .15s;
  }
  .np-quick-play:hover:not(:disabled) {
    background: color-mix(in srgb, var(--acc) 26%, var(--card));
    border-color: var(--acc);
  }
  .np-quick-play :global(.ic) { width: 15px; height: 15px; flex: none; }
  .np-quick-open {
    flex: none;
    height: 40px;
    padding: 0 12px;
    border-radius: 12px;
    border: 1px solid var(--soft-line);
    background: var(--raise);
    color: var(--fg2);
    font: 600 12.5px/1 var(--sans);
    display: inline-flex;
    align-items: center;
    gap: 4px;
    text-decoration: none;
    white-space: nowrap;
    transition: background .15s, color .15s;
  }
  .np-quick-open:hover { background: var(--raise2); color: var(--fg); }
  .np-quick-open :global(.ic) { width: 14px; height: 14px; }
</style>
