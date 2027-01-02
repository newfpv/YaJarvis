<script module>
  const guess = {
    pos: "колонка решила, что звали",
    false: "колонка сработала, но решила, что зря",
    near: "колонка насторожилась, но не сработала",
  };

  const PREVENTED_KEYS = new Set(["1", "2", "0", " ", "Backspace", "r", "R", "к", "К", "s", "S", "ы", "Ы"]);
</script>

<script>
  import { onMount, untrack } from "svelte";
  import { icon, plural } from "#helpers/core.js";
  import Go from "../Guide/Go.svelte";
  import ReviewGuide from "./ReviewGuide.svelte";
  import { BADGES } from "../TrainingRecords/gamify.js";
  import {
    CLIP_LEAD_SEC,
    clipDownloadName,
    clipDownloadUrl,
    clipKey,
    clipProb,
    clipStartSec,
    clipTriggerMs,
    clipTriggerSec,
    clipWhen,
    emptyWave,
    getCachedClip,
    preloadClip,
  } from "../TrainingRecords/records.js";
  import styles from "./RecordReview.module.css";

  let {
    clip,
    phrase,
    visitToken = 0,
    remaining,
    autoplay,
    archivePlaying,
    busy,
    canGoBack = false,
    previousAnswer = "",
    originalKind = "",
    gamify = null,
    lastFeedback = null,
    counts = {},
    onplay,
    onanswer,
    onback,
    ontogglesound,
    simple = false,
  } = $props();

  let audio = $state();
  let mediaSrc = $state("");
  let bars = $state.raw(emptyWave);
  let playing = $state(false);
  let wantPlay = $state(untrack(() => Boolean(autoplay)));
  let loading = $state(false);
  let playbackError = $state("");
  let duration = $state(0);
  let currentTime = $state(0);
  let pressedKey = $state("");
  let badgesOpen = $state(false);
  let heard = $state(untrack(() => Boolean(autoplay)));
  let seekedInitial = false;
  let disposed = false;
  let loadSeq = 0;
  let pulseTimer = null;

  let guessKind = $derived(originalKind || clip.kind);
  let progress = $derived(duration ? Math.round(currentTime * bars.length / duration) : 0);
  let exactTrigger = $derived(clipTriggerMs(clip) !== null);
  let triggerSec = $derived(clipTriggerSec(clip, duration));
  let startSec = $derived(clipStartSec(clip, duration));
  let triggerPct = $derived(duration > 0 ? Math.max(0, Math.min(99.5, (triggerSec / duration) * 100)) : 0);
  let zoneStartSec = $derived(duration > 0 ? startSec : 0);
  let zoneLeftPct = $derived(duration > 0 ? (zoneStartSec / duration) * 100 : 0);
  let zoneWidthPct = $derived(duration > 0 ? Math.max(0, 100 - zoneLeftPct) : 0);
  let clipId = $derived(`${clipKey(clip)}:${visitToken}`);

  let goalPct = $derived.by(() => {
    if (!gamify?.dailyGoal) return 0;
    return Math.max(0, Math.min(100, Math.round((gamify.todayCount / gamify.dailyGoal) * 100)));
  });

  let balanceTotal = $derived(Math.max(1, (counts.pos || 0) + (counts.false || 0) + remaining));
  let balPosPct = $derived(Math.round(((counts.pos || 0) / balanceTotal) * 100));
  let balFalsePct = $derived(Math.round(((counts.false || 0) / balanceTotal) * 100));

  function isEditableTarget(target) {
    return Boolean(target?.closest?.("input, textarea, select, [contenteditable]") || target?.isContentEditable);
  }

  function applyLoadedClip(targetClip, loaded, shouldPlay) {
    bars = loaded.bars;
    duration = loaded.duration;
    playbackError = "";
    loading = false;
    seekedInitial = false;
    const start = clipStartSec(targetClip, loaded.duration);
    currentTime = start;
    const prevSrc = mediaSrc;
    mediaSrc = loaded.blobUrl;
    if (shouldPlay) wantPlay = true;
    if (audio && prevSrc && prevSrc === loaded.blobUrl) {
      if (audio.readyState >= 1) {
        seekedInitial = true;
        audio.currentTime = start;
        currentTime = start;
        if (wantPlay) void audio.play().catch(() => {});
      }
    }
  }

  function loadClip(targetClip) {
    const seq = ++loadSeq;
    const cached = getCachedClip(targetClip);
    if (cached) {
      applyLoadedClip(targetClip, cached, Boolean(untrack(() => autoplay)));
      return;
    }
    loading = true;
    playbackError = "";
    playing = false;
    if (audio && !audio.paused) audio.pause();
    void preloadClip(targetClip).then((loaded) => {
      if (disposed || seq !== loadSeq) return;
      applyLoadedClip(targetClip, loaded, Boolean(autoplay) || wantPlay);
    }).catch((err) => {
      if (disposed || seq !== loadSeq) return;
      loading = false;
      playbackError = err?.message || "Не удалось загрузить запись";
    });
  }

  $effect(() => {
    void clipId;
    const targetClip = untrack(() => clip);
    if (untrack(() => autoplay)) wantPlay = true;
    untrack(() => {
      loadClip(targetClip);
    });
  });

  $effect(() => {
    if (archivePlaying) {
      wantPlay = false;
      audio?.pause();
    }
  });

  function pulseAnswer(action) {
    clearTimeout(pulseTimer);
    pressedKey = action;
    pulseTimer = setTimeout(() => { pressedKey = ""; }, 170);
  }

  function triggerAnswer(action, fromKeyboard = false) {
    if (fromKeyboard) pulseAnswer(action);
    onanswer(action);
  }

  function handleKey(event) {
    if (event.altKey || event.ctrlKey || event.metaKey || isEditableTarget(event.target)) return;

    let action = "";
    if (event.key === "1" || event.code === "Digit1" || event.code === "Numpad1") {
      action = "pos";
    } else if (event.key === "2" || event.code === "Digit2" || event.code === "Numpad2") {
      action = "false";
    } else if (event.key === "0" || event.code === "Digit0" || event.code === "Numpad0" || event.code === "KeyR") {
      action = "zero";
    } else if (event.code === "KeyS") {
      action = "skip";
    } else if (event.key === "Backspace") {
      action = "back";
    } else if ((event.code === "Space" || event.key === " ") && !event.target?.closest?.("a, input, textarea, select")) {
      action = "toggle";
    }

    if (!action) return;

    event.preventDefault();
    event.stopPropagation();
    event.stopImmediatePropagation?.();

    if (event.repeat) return;
    if (action === "toggle") {
      toggle();
    } else if (action === "zero") {
      playFromZero();
    } else if (action === "back") {
      if (canGoBack && !busy && onback) onback();
    } else if (!busy) {
      triggerAnswer(action, true);
    }
  }

  function handleKeypress(event) {
    if (event.altKey || event.ctrlKey || event.metaKey || isEditableTarget(event.target)) return;
    if (PREVENTED_KEYS.has(event.key) || (event.code === "Space" && !event.target?.closest?.("a, input, textarea, select"))) {
      event.preventDefault();
      event.stopPropagation();
    }
  }

  onMount(() => {
    const media = audio;
    window.addEventListener("keydown", handleKey, { capture: true });
    window.addEventListener("keypress", handleKeypress, { capture: true });
    return () => {
      disposed = true;
      clearTimeout(pulseTimer);
      window.removeEventListener("keydown", handleKey, { capture: true });
      window.removeEventListener("keypress", handleKeypress, { capture: true });
      media?.pause();
    };
  });

  function applyInitialStart(dur) {
    if (seekedInitial || !audio) return;
    seekedInitial = true;
    const start = clipStartSec(clip, dur);
    if (start > 0 && Math.abs(audio.currentTime - start) > 0.05) {
      audio.currentTime = start;
    }
    currentTime = audio.currentTime;
  }

  function handleMetadata() {
    if (!audio) return;
    const dur = Number.isFinite(audio.duration) ? audio.duration : duration;
    duration = dur;
    applyInitialStart(dur);
    if (wantPlay && audio.paused) {
      void audio.play().catch(() => {});
    }
  }

  function handleEnded() {
    if (!audio) return;
    const dur = duration || audio.duration || 0;
    const start = clipStartSec(clip, dur);
    audio.currentTime = start;
    currentTime = start;
    if (wantPlay) {
      void audio.play().catch(() => {});
    } else {
      playing = false;
    }
  }

  function play() {
    wantPlay = true;
    if (audio && mediaSrc && audio.readyState >= 1) {
      applyInitialStart(duration || audio.duration || 0);
      void audio.play().catch(() => {});
    }
  }

  function toggle() {
    if (!audio) return;
    if (audio.paused) {
      if (duration > 0 && audio.currentTime >= duration - 0.05) {
        audio.currentTime = startSec;
      }
      play();
    } else {
      wantPlay = false;
      audio.pause();
    }
  }

  function seek(event) {
    if (!audio) return;
    seekedInitial = true;
    audio.currentTime = Number(event.currentTarget.value);
    play();
  }

  function playFromZero() {
    if (!audio) return;
    seekedInitial = true;
    audio.currentTime = 0;
    play();
  }

  function handleAnswerClick(event, action) {
    event.currentTarget?.blur?.();
    triggerAnswer(action, false);
  }

  let flashClass = $derived.by(() => {
    if (!lastFeedback) return "";
    if (lastFeedback.action === "pos") return styles.flashPos;
    if (lastFeedback.action === "false") return styles.flashFalse;
    if (lastFeedback.action === "delete") return styles.flashDel;
    return "";
  });

  let comboClass = $derived.by(() => {
    const s = gamify?.streak || 0;
    if (s >= 25) return styles.comboMax;
    if (s >= 10) return styles.comboHot;
    if (s >= 5) return styles.comboWarm;
    return "";
  });

  let unlockedSet = $derived(new Set(gamify?.unlockedBadges || []));
</script>

<div class="{styles.player} {flashClass}">
  {#if gamify}
    <div class={styles.hudRow}>
      <span
        class={styles.rankPill}
        title={gamify.rank.nextTitle ? `${gamify.xp} / ${gamify.rank.nextXp} XP до «${gamify.rank.nextTitle}»` : `${gamify.xp} XP · Максимальный ранг`}
      >
        <span>{gamify.rank.title}</span>
        <span class={styles.xpTrack} aria-hidden="true">
          <span class={styles.xpFill} style:width={`${gamify.rank.progressPct}%`}></span>
        </span>
      </span>

      <span class="{styles.comboPill} {comboClass}" title={`Лучшая серия: ${gamify.bestStreak}`}>
        {#if gamify.streak > 0}
          серия {gamify.streak}{#if gamify.multiplier > 1} · ×{gamify.multiplier}{/if}
        {:else}
          серия 0
        {/if}
      </span>

      <span class={styles.goalPill} title="Дневная мини-цель разметки">
        <span class={styles.goalBar} style:width={`${goalPct}%`} aria-hidden="true"></span>
        <span class={styles.goalText}>{gamify.todayCount}/{gamify.dailyGoal}</span>
      </span>

      <span class={styles.pace}>
        {#if gamify.speedPerMin > 0}
          {gamify.speedPerMin}/мин{#if gamify.etaLabel} · {gamify.etaLabel}{/if}
        {/if}
      </span>

      <span class="spacer"></span>

      <button
        type="button"
        class="{styles.hudBtn} {badgesOpen ? styles.hudBtnOn : ''}"
        aria-expanded={badgesOpen}
        onclick={() => { badgesOpen = !badgesOpen; }}
      >Награды {gamify.unlockedBadges.length}/{BADGES.length}</button>

      <button
        type="button"
        class="{styles.hudBtn} {styles.soundBtn}"
        title={gamify.soundEnabled ? "Выключить звуковые отклики" : "Включить звуковые отклики"}
        aria-label={gamify.soundEnabled ? "Выключить звук разметки" : "Включить звук разметки"}
        aria-pressed={gamify.soundEnabled}
        onclick={() => ontogglesound?.()}
      >{@html icon(gamify.soundEnabled ? "speaker" : "mute")}</button>
    </div>

    <div class={styles.balanceTrack} title={`${phrase}: ${counts.pos || 0} · Не ${phrase}: ${counts.false || 0} · Осталось: ${remaining}`}>
      <div class={styles.balPos} style:width={`${balPosPct}%`}></div>
      <div class={styles.balFalse} style:width={`${balFalsePct}%`}></div>
    </div>

    {#if badgesOpen}
      <div class={styles.badgePopover} role="dialog" aria-label="Достижения разметки">
        <div class={styles.badgeHead}>
          <span>Достижения · всего {gamify.xp} XP · {gamify.totalReviewed} записей</span>
          <button type="button" class="btn sm ghost" onclick={() => { badgesOpen = false; }}>Закрыть</button>
        </div>
        <div class={styles.badgeGrid}>
          {#each BADGES as badge (badge.id)}
            <div class="{styles.badgeCard} {unlockedSet.has(badge.id) ? styles.badgeUnlocked : ''}">
              <b>{badge.title}</b>
              <small>{badge.hint}</small>
            </div>
          {/each}
        </div>
      </div>
    {/if}
  {/if}

  {#if lastFeedback?.text}
    {#key lastFeedback.id}
      <div class={styles.xpFloat} aria-live="polite">{lastFeedback.text}</div>
    {/key}
  {/if}

  {#if !simple}
  <div class={styles.head}>
    <span class="chip k-{guessKind} {styles.guess}">{guess[guessKind]}{clipProb(clip) ? ` · ${clipProb(clip)}%` : ""}</span>
    <span class="chip {styles.triggerChip}">
      {#if duration > 0}
        триггер {exactTrigger ? "" : "~"}{triggerSec.toFixed(1)} с
      {:else}
        триггер —
      {/if}
    </span>
    <span class="spacer"></span>
    <span class="muted {styles.headWhen}">{clipWhen(clip)} · осталось {remaining}</span>
  </div>
  {/if}

  <audio
    bind:this={audio}
    bind:currentTime
    bind:duration
    src={mediaSrc || undefined}
    preload="auto"
    onloadedmetadata={handleMetadata}
    onended={handleEnded}
    onplaying={() => { playing = true; heard = true; playbackError = ""; onplay(); }}
    onpause={() => { playing = false; }}
    onerror={() => { if (mediaSrc) playbackError = "Не удалось воспроизвести запись"; }}
  ></audio>

  <div class={styles.controls} hidden={simple && !heard}>
    <button
      class="np-play"
      type="button"
      aria-label={playing ? "Пауза" : "Прослушать"}
      onclick={(e) => { e.currentTarget.blur(); toggle(); }}
    >{@html icon(playing ? "pause" : "play", "solid")}</button>

    <div class="{styles.wave} {loading ? styles.waveLoading : ''}">
      {#if duration > 0 && !simple}
        <div class={styles.triggerZone} style:left={`${zoneLeftPct}%`} style:width={`${zoneWidthPct}%`} aria-hidden="true"></div>
      {/if}
      {#each bars as height, index}
        <i aria-hidden="true" class:filled={index < progress} style:--height={height + "%"}></i>
      {/each}
      {#if duration > 0 && !simple}
        <div class={styles.triggerMark} style:left={`${triggerPct}%`} aria-hidden="true"></div>
      {/if}
      <input
        type="range"
        aria-label="Позиция в записи"
        min="0"
        max={duration || 0}
        step="0.01"
        value={currentTime}
        disabled={!duration}
        oninput={seek}
      >
    </div>

    <span class={styles.time}>{currentTime.toFixed(1)} / {duration ? duration.toFixed(1) : "…"} с</span>
  </div>

  {#if simple}
    {#if playbackError}
      <p class="oops" role="alert">{playbackError} <button class="btn sm ghost" type="button" onclick={() => loadClip(clip)}>Повторить</button></p>
    {/if}
    {#if !heard}
      <p>Разберём {remaining} {plural(remaining, "запись", "записи", "записей")}, это пара минут. Послушайте и ответьте, зовут ли в ней колонку.</p>
      <Go disabled={loading} onclick={play}>Послушать</Go>
    {:else}
      <b class={styles.ask}>Слышно «{phrase}», и зовут колонку?</b>
      <div class={styles.verdict}>
        <button class="btn primary" type="button" disabled={busy} onclick={(e) => handleAnswerClick(e, "pos")}>Да</button>
        <button class="btn" type="button" disabled={busy} onclick={(e) => handleAnswerClick(e, "false")}>Нет</button>
      </div>
      <p class={styles.advice}>Телевизор, песня, похожее слово или разговор о колонке: «Нет».</p>
      <div class={styles.rest}>
        {#if canGoBack}<button class="quiet" type="button" disabled={busy} onclick={(e) => { e.currentTarget.blur(); onback?.(); }}>Вернуть прошлую</button>{/if}
        <button class="quiet" type="button" disabled={busy} onclick={(e) => handleAnswerClick(e, "delete")}>Непонятно или личное: удалить</button>
      </div>
      <p class={styles.advice}>Осталось {remaining}</p>
    {/if}
  {:else}
  <div class={styles.metaRow}>
    <div class={styles.metaLeft}>
      {#if playbackError}
        <span class={styles.metaErr} role="status">{playbackError}</span>
        <button class="btn sm ghost" type="button" onclick={() => loadClip(clip)}>Повторить</button>
      {:else if previousAnswer}
        <span class="chip {styles.prevChip}">{previousAnswer}</span>
      {:else if loading}
        <span class="muted">Загружаю запись…</span>
      {:else if startSec > 0.05}
        <span class="muted">Старт с {startSec.toFixed(1)} с (за {CLIP_LEAD_SEC} с до триггера)</span>
      {:else}
        <span class="muted">Воспроизведение с начала (0.0 с)</span>
      {/if}
    </div>
    <button
      class="btn sm ghost {loading || startSec <= 0.05 ? styles.metaBtnHidden : ''}"
      type="button"
      disabled={loading || startSec <= 0.05}
      onclick={(e) => { e.currentTarget.blur(); playFromZero(); }}
    >Сначала (0.0 с) <kbd>R</kbd></button>
  </div>

  <b class={styles.question}>Обращались к колонке фразой «{phrase}»?</b>
  <ReviewGuide {phrase} />
  <div class={styles.answers}>
    <button
      class="btn primary {pressedKey === 'pos' ? styles.keyPulse : ''}"
      type="button"
      disabled={busy}
      onclick={(e) => handleAnswerClick(e, "pos")}
    >{phrase} <kbd>1</kbd></button>
    <button
      class="btn {pressedKey === 'false' ? styles.keyPulse : ''}"
      type="button"
      disabled={busy}
      onclick={(e) => handleAnswerClick(e, "false")}
    >Не {phrase} <kbd>2</kbd></button>
  </div>

  <div class={styles.actions}>
    <div class={styles.actionsLeft}>
      <button
        class="btn sm ghost {styles.back}"
        type="button"
        disabled={busy || !canGoBack}
        onclick={(e) => { e.currentTarget.blur(); onback?.(); }}
        title="Вернуться к предыдущей записи (Backspace)"
      >{@html icon("left")} Назад <kbd>⌫</kbd></button>
      <button
        class="btn sm ghost"
        type="button"
        disabled={busy}
        onclick={(e) => handleAnswerClick(e, "skip")}
      >Пропустить</button>
      <a
        class="btn sm ghost {styles.download}"
        href={mediaSrc || clipDownloadUrl(clip)}
        download={clipDownloadName(clip)}
        aria-label="Скачать запись"
        title="Скачать WAV"
      >{@html icon("download")} Скачать</a>
    </div>
    <button
      class="btn sm ghost danger"
      type="button"
      disabled={busy}
      onclick={(e) => handleAnswerClick(e, "delete")}
    >Удалить запись</button>
  </div>
  {/if}
</div>
