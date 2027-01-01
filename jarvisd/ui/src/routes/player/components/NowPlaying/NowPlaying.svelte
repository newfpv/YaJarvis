<script>
  import CoverBackground from "#components/CoverBackground.svelte";
  import OutputPicker from "#components/OutputPicker.svelte";
  import PluginVolume from "#components/PluginVolume.svelte";
  import VolumeControl from "#components/VolumeControl.svelte";
  import { onMount } from "svelte";
  import { icon, toast } from "#helpers/core.js";
  import { speaker } from "#state/panelState.js";
  import {
    artOf,
    clockStr,
    idleMusicLabel,
    mountPlayback,
    subscribeVolume,
    music,
    musicAct,
    musicLink,
    musicWithReply,
    setArt,
    setYoutubeLike,
    subscribeLikes,
    setVolume,
    refreshVolume,
  } from "#state/player.js";
  import VideoView from "../VideoView/VideoView.svelte";
  import styles from "./NowPlaying.module.css";

  const VIDEO_KEY = "jarvis.video.open";

  let state = $state.raw(null);
  let cover = $state();
  let time = $state();
  let seek = $state();
  let level = $state(null);
  let titleWidth = $state(0);
  let textWidth = $state(0);
  let pending = $state(false);
  let likedSet = $state.raw(new Set());
  let videoOpen = $state(readVideoOpen());
  let markTrackId = $state("");
  let markPending = $state(false);
  let blockTarget = $state("");
  let blockPending = $state(false);
  let lookupTarget = $state("");
  let replacement = $state("");

  let track = $derived(state?.track || {});
  let active = $derived(!!(state?.playing || state?.paused));
  let yandex = $derived(state?.source === "yandex");
  let repeatMode = $derived(state?.repeat_mode || (state?.repeat ? "one" : "off"));
  let repeatLabel = $derived(repeatMode === "all" ? "Повтор плейлиста" : repeatMode === "one" ? "Повтор трека" : "Без повтора");
  let isYoutube = $derived(!state?.source || state.source === "youtube");
  let source = $derived(yandex ? "Яндекс Музыка" : state?.source_name || (isYoutube ? "YouTube" : state.source));
  let playback = $derived(active ? (state.paused ? "paused" : "playing") : state?.loading ? "loading" : "idle");
  let title = $derived(active ? track.Title || "…" : playback === "loading" ? "Ищу и включаю…" : "Ничего не играет");
  let artist = $derived(state?.streamMessage || (active ? track.Author || source : idleMusicLabel(state)));
  let kicker = $derived(active ? source + (state.paused ? " · пауза" : "") : playback === "loading" ? "Загрузка" : "Плеер");
  let image = $derived(active ? artOf(track, true, state) : "");
  let fallback = $derived(active ? artOf(track, false, state) : "");
  let link = $derived(active ? musicLink(state) : "");
  let overflow = $derived(Math.max(0, textWidth - titleWidth));
  let duration = $derived(state?.dur ? clockStr(state.dur) : "");
  let youtubeSigned = $derived(
    Boolean($speaker?.youtube?.plugin && ($speaker?.youtube?.account?.signed_in || $speaker?.youtube?.set)),
  );
  let canLike = $derived(isYoutube ? youtubeSigned : Boolean(!yandex && state?.can_like));
  // Видео есть только у роликов YouTube: у них ID — 11 символов.
  let canVideo = $derived(active && isYoutube && /^[\w-]{11}$/.test(track?.ID || ""));
  let canMark = $derived(canVideo && state?.uncensored_enabled === true && !state?.loading);
  let replacementActive = $derived(canVideo && state?.censor_target && state.censor_target !== track.ID);
  let suggestions = $derived(canMark && state?.censored && !state?.uncensored_replacement
    ? state?.uncensored_suggestions : undefined);
  let markTarget = $derived(state?.censor_target || track.ID);
  let markLabel = $derived(state?.censored ? "Изменить отметку о цензуре" : "Пометить как зацензурированный");
  let blockKey = $derived(JSON.stringify([state?.source, state?.account_id, track?.ID]));
  let blockOpen = $derived(blockTarget === blockKey);
  let canBlock = $derived(active && Boolean(track?.ID) && !state?.loading);
  let isLiked = $derived(
    Boolean(!yandex && active && track?.ID && ((isYoutube && likedSet.has(track.ID)) || state?.liked)),
  );

  onMount(() => {
    const releasePlayback = mountPlayback(seek, time, null, (snapshot) => { state = snapshot; });
    const releaseVolume = subscribeVolume((value) => { level = value; });
    const releaseLikes = subscribeLikes((ids) => { likedSet = new Set(ids); });
    return () => {
      releasePlayback();
      releaseVolume();
      releaseLikes();
    };
  });

  $effect(() => {
    if (cover) setArt(cover, image, fallback);
  });

  function readVideoOpen() {
    try { return localStorage.getItem(VIDEO_KEY) === "1"; } catch { return false; }
  }

  function toggleVideo() {
    videoOpen = !videoOpen;
    try { localStorage.setItem(VIDEO_KEY, videoOpen ? "1" : "0"); } catch { /* только до перезагрузки */ }
  }

  function openMark() {
    markTrackId = markTrackId === markTarget ? "" : markTarget;
    replacement = state?.uncensored_replacement || "";
  }

  async function saveMark(marked, id = markTrackId, url = replacement) {
    if (markPending || !canMark || id !== markTarget) return;
    markPending = true;
    lookupTarget = marked && !url.trim() ? id : "";
    try {
      if (await music({ action: "mark_censored", id, marked, replacement: url })) {
        if (markTrackId === id) markTrackId = "";
        toast(!marked ? "Отметка снята" : url.trim()
          ? "Замена сохранена" : "Отметка сохранена");
      }
    } finally {
      markPending = false;
      lookupTarget = "";
    }
  }

  async function dontRecommend(kind) {
    if (blockPending || !canBlock) return;
    blockPending = true;
    try {
      const reply = await musicWithReply({
        action: "dont_recommend",
        kind,
        id: track.ID || "",
        account: state?.account_id || undefined,
        source: yandex ? "alice" : state?.source || undefined,
      });
      if (reply) {
        blockTarget = "";
        toast(reply.message || "Исключено из рекомендаций");
      }
    } finally {
      blockPending = false;
    }
  }

  async function control(event, action) {
    if (pending) return;
    pending = true;
    try {
      await musicAct(action, event.currentTarget, { disableControl: false });
    } finally {
      pending = false;
    }
  }

  async function toggleLike(event) {
    if (pending || !track?.ID || !canLike) return;
    pending = true;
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
      pending = false;
    }
  }
</script>

<section class={["card", styles.card]} id="plh" data-state={playback} data-video={videoOpen && canVideo ? "open" : undefined} aria-labelledby="pl-title">
  <CoverBackground {image} {fallback}/>
  <div class={styles.top}>
    <div class={styles.cover}>
      {@html icon("music")}
      <img bind:this={cover} alt="">
    </div>
    <div class={styles.meta}>
      <div class={styles.kicker}>
        <span>{kicker}</span>
      </div>
      {#key title}
        <h2 class={[styles.title, { [styles.scroll]: overflow > 4 }]} id="pl-title" {title}
          bind:clientWidth={titleWidth} style:--distance={`${-overflow}px`}
          style:--duration={`${Math.max(6, overflow / 28)}s`}>
          <span class={styles.titleText} bind:clientWidth={textWidth}>{title}</span>
        </h2>
      {/key}
      {#key artist}
        <div class={styles.artist} title={artist}>{artist}</div>
      {/key}
      {#if replacementActive}
        <a class={styles.replacement} href={`https://youtu.be/${encodeURIComponent(track.ID)}`}
          target="_blank" rel="noopener noreferrer">Заменено на версию без цензуры</a>
      {/if}
      {#if lookupTarget && lookupTarget === markTarget}
        <span class={styles.replacementStatus} role="status">Ищу варианты замены…</span>
      {:else if suggestions}
        {#if suggestions.length}
          <div class={styles.replacementStatus}>Возможные замены</div>
          {#each suggestions as { id, title, author } (id)}
            <div class={styles.suggestion}>
              <a class={styles.replacement} href={`https://youtu.be/${encodeURIComponent(id)}`}
                target="_blank" rel="noopener noreferrer">{title}{author ? ` · ${author}` : ""}</a>
              <button class="btn sm" type="button" disabled={markPending}
                onclick={() => saveMark(true, markTarget, id)}>Сохранить замену</button>
            </div>
          {/each}
        {:else}
          <span class={styles.replacementStatus} role="status">Варианты замены не найдены</span>
        {/if}
      {/if}
    </div>
  </div>

  {#if videoOpen && canVideo}
    <div class={styles.videoWrap}>
      {#key track.ID}
        <VideoView id={track.ID} {link} />
      {/key}
    </div>
  {/if}

  {#if canMark && markTrackId === markTarget}
    <form class={styles.markForm} onsubmit={(event) => { event.preventDefault(); void saveMark(true); }}>
      <label>
        Ссылка на версию без цензуры
        <input bind:value={replacement} placeholder="Пусто для автопоиска" disabled={markPending}>
      </label>
      <button class="btn sm" type="submit" disabled={markPending}>Сохранить отметку</button>
      {#if state?.censored}
        <button class="btn sm" type="button" disabled={markPending} onclick={() => saveMark(false)}>Снять отметку</button>
      {/if}
    </form>
  {/if}

  {#if canBlock && blockOpen}
    <div class={styles.blockBar} role="group" aria-label="Не рекомендовать">
      <button class="btn sm" type="button" disabled={blockPending}
        onclick={() => dontRecommend("track")}>Не рекомендовать этот трек</button>
      {#if track?.Author}
        <button class="btn sm" type="button" disabled={blockPending}
          onclick={() => dontRecommend("artist")}>{track.Artists?.length > 1 ? "Не рекомендовать всех исполнителей" : "Не рекомендовать исполнителя"}</button>
      {/if}
      <button class="btn sm" type="button" disabled={blockPending}
        onclick={() => { blockTarget = ""; }}>Отмена</button>
    </div>
  {/if}

  <div class={styles.bottom}>
    <div class={["progress", styles.seek]} aria-hidden={!active}>
      <span class="roll" id="pl-cur" bind:this={time}></span><div bind:this={seek}></div><span>{duration}</span>
    </div>
    <div class={styles.bar}>
      <div class={styles.actions}>
        {#if !yandex && active && track?.ID && canLike}
            <button class="cbtn" class:liked={isLiked} id="pl-like" type="button"
              disabled={pending || !canLike}
              data-tip={isYoutube && !youtubeSigned ? "Войдите в аккаунт YouTube в настройках" : isLiked ? "Убрать лайк" : "Поставить лайк"}
              aria-label={isLiked ? "Убрать лайк" : "Поставить лайк"} aria-pressed={isLiked}
              onclick={toggleLike}>{@html icon("heart")}<span>Лайк</span></button>
        {/if}
        {#if active}
          <button class="cbtn" id="pl-related" type="button" disabled={pending}
            data-tip="Играть похожие треки" aria-label="Играть похожие"
            onclick={(event) => control(event, "related")}>{@html icon("radio")}<span>Похожие</span></button>
        {/if}
        {#if canVideo}
          <button class="cbtn" class:on={videoOpen} id="pl-video" type="button"
            data-tip={videoOpen ? "Скрыть видео" : "Показать клип: звук на колонке, видео здесь"}
            aria-label="Видео" aria-pressed={videoOpen} onclick={toggleVideo}>{@html icon("video")}<span>Клип</span></button>
        {/if}
        {#if canBlock}
          <button class="cbtn" class:on={blockOpen} id="pl-ban" type="button" disabled={blockPending}
            data-tip="Не рекомендовать трек или исполнителя" aria-label="Не рекомендовать"
            aria-expanded={blockOpen} onclick={() => { blockTarget = blockOpen ? "" : blockKey; }}>{@html icon("ban")}<span>Скрыть</span></button>
        {/if}
        {#if canMark}
          <button class="cbtn" class:on={state?.censored} type="button" disabled={markPending}
            aria-label={markLabel} aria-expanded={markTrackId === markTarget}
            data-tip={markLabel} onclick={openMark}>{@html icon("edit")}<span>Цензура</span></button>
        {/if}
        {#if link}
          <a class="cbtn" href={link} target="_blank" rel="noopener" aria-label="Открыть в браузере"
            data-tip={yandex ? "Открыть в Яндекс Музыке" : isYoutube ? "Открыть на YouTube" : `Открыть (${source})`}>{@html icon("ext")}<span>Открыть</span></a>
        {/if}
        <OutputPicker />
      </div>
      <div class={styles.controls}>
        <button class="cbtn" id="pl-stop" type="button" disabled={!active || pending} data-tip="Выключить" aria-label="Выключить"
          onclick={(event) => control(event, "stop")}>{@html icon("stop", "solid")}</button>
        <button class="cbtn" id="pl-prev" type="button" disabled={!active || pending || state?.can_prev === false}
          aria-label="Предыдущий" onclick={(event) => control(event, "prev")}>{@html icon("prev", "solid")}</button>
        <button class="cbtn big" id="pl-toggle" type="button" disabled={playback === "loading" || pending}
          aria-busy={playback === "loading"}
          aria-label={playback === "playing" ? "Пауза" : state?.paused ? "Продолжить" : "Включить музыку"}
          onclick={(event) => control(event, "toggle")}>{@html icon(playback === "playing" ? "pause" : "play", "solid")}</button>
        <button class="cbtn" id="pl-next" type="button" disabled={!active || pending || state?.can_next === false}
          aria-label="Следующий" onclick={(event) => control(event, "next")}>{@html icon("skip", "solid")}</button>
        {#if !yandex && typeof state?.repeat==="boolean"}
        <button class="cbtn" class:on={repeatMode !== "off"} data-repeat={repeatMode} id="pl-repeat" type="button"
          disabled={!active || pending || yandex}
          data-tip={repeatLabel} aria-label={repeatLabel} aria-pressed={repeatMode !== "off"}
          onclick={(event) => control(event, "repeat")}>
          {@html icon("repeat")}
          {#if repeatMode === "one"}<span class={styles.repeatOne} aria-hidden="true">1</span>{/if}
        </button>
        {/if}
      </div>
      <div class={styles.volumeStack}>
        <div class={styles.volume} class:hidden={level === null} id="np-vol">
          <VolumeControl
            variant="player"
            value={level}
            label="Громкость колонки"
            title="Громкость колонки"
            onInput={(v) => { level = v; setVolume(v); }}
            onChange={(v) => { level = v; setVolume(v); refreshVolume(); }}
          />
        </div>
        <PluginVolume />
      </div>
    </div>
  </div>
</section>
