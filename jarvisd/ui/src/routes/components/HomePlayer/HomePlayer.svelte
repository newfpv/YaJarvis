<script>
  import HomeVolume from "../HomeVolume/HomeVolume.svelte";
  import CoverBackground from "#components/CoverBackground.svelte";
  import OutputPicker from "#components/OutputPicker.svelte";
  import { onMount } from "svelte";
  import { icon } from "#helpers/core.js";
  import { speaker } from "#state/panelState.js";
  import { artOf, clockStr, idleMusicLabel, mountPlayback, music, musicAct, musicData, playMusicQuery, setArt, setYoutubeLike, subscribeLikes } from "#state/player.js";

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

<section class="card np" id="np" data-state={playback}>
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
    <button class="cbtn" type="button" data-m="prev" id="np-prev" aria-label="Предыдущий"
      disabled={pending === "prev" || state?.can_prev === false}
      onclick={(event) => control(event, "prev")}>{@html icon("prev", "solid")}</button>
    <button class="cbtn big" type="button" data-m="toggle" id="np-toggle" disabled={pending === "toggle"}
      aria-label={state?.paused ? "Продолжить" : "Пауза"}
      onclick={(event) => control(event, "toggle")}>{@html icon(playback === "playing" ? "pause" : "play", "solid")}</button>
    <button class="cbtn" type="button" data-m="next" id="np-next" aria-label="Следующий"
      disabled={pending === "next" || state?.can_next === false}
      onclick={(event) => control(event, "next")}>{@html icon("skip", "solid")}</button>
    {#if !yandex && active && track?.ID && canLike}
      <button class="cbtn" class:liked={isLiked} type="button" data-m="like" id="np-like"
        aria-label={isLiked ? "Убрать лайк" : "Поставить лайк"} aria-pressed={isLiked}
        disabled={pending === "like" || !canLike}
        data-tip={isYoutube && !youtubeSigned ? "Войдите в YouTube в настройках" : isLiked ? "Убрать лайк" : "Поставить лайк"}
        onclick={toggleLike}>{@html icon("heart")}</button>
    {:else}
      <button class="cbtn" type="button" data-m="copy" aria-label="Скопировать ссылку" disabled={pending === "copy"}
        onclick={(event) => control(event, "copy")}>{@html icon("link")}</button>
    {/if}
  </div>
  <div class="progress np-play-ui">
    <span class="roll" id="np-cur" bind:this={time}></span><div id="np-seek" bind:this={seek}></div><span id="np-dur">{duration}</span>
  </div>
  <form class="np-form" id="np-form" onsubmit={submit}>
    <input type="text" id="np-q" placeholder="Трек или исполнитель" aria-label="Что включить" autocomplete="off" bind:value={query}>
    <button class="cbtn big" type="submit" aria-label={query.trim() ? "Включить по запросу" : "Включить музыку"}
      aria-busy={playback === "loading"} disabled={playback === "loading"}>{@html icon("play", "solid")}</button>
  </form>
  <OutputPicker compact />
  <HomeVolume embedded />
</section>
