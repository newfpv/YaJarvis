<script module>
  const pageSize = 40;
  const storageLimits = [1, 2, 3, 4, 5, 10, 20, 30, 40, 50, 75, 100];
  let archiveView = { filter: "all", limit: pageSize, skipped: new Set() };
</script>

<script>
  import { onMount, untrack } from "svelte";
  import { ask } from "#helpers/ask.js";
  import { api, icon, toast } from "#helpers/core.js";
  import BackgroundRecording from "../BackgroundRecording/BackgroundRecording.svelte";
  import RecordReview from "../RecordReview/RecordReview.svelte";
  import {
    BADGES,
    applyReviewAnswer,
    buildHudSnapshot,
    createSessionTracker,
    launchConfetti,
    loadGamifyState,
    playSfx,
    saveGamifyState,
  } from "./gamify.js";
  import {
    clearClipCache,
    clipDownloadName,
    clipDownloadUrl,
    clipKey,
    clipProb,
    clipSec,
    clipUrl,
    clipWhen,
    evictClip,
    needsReview,
    prefetchQueue,
    recordsUrl,
    rekeyClip,
    reviewQueue,
    reviewedName,
  } from "./records.js";
  import styles from "./TrainingRecords.module.css";

  // simple — только разбор записей, без лимитов, рангов и архива: так его показывает проводник.
  // batch — сколько записей разобрать за один раз, autostart — играть первую сразу.
  let { phrase, profileId, onrefined, simple = false, batch = Infinity, autostart = false, onempty } = $props();
  let batchDone = $state(0);
  let scope = $derived("?profile_id=" + encodeURIComponent(profileId));
  let refining = $state(false);

  const MAX_HISTORY = 30;
  const MAX_PENDING_DELETES = 10;

  const controller = new AbortController();
  const { signal } = controller;
  let data = $state.raw(null);
  let error = $state("");
  let pending = $state(false);
  let connected = $state(null);
  let view = $state.raw(archiveView);
  let autoplay = $state(untrack(() => autostart));
  let audio = $state();
  let selectedKey = $state("");
  let archivePlaying = $state(false);
  let reviewHistory = $state.raw([]);
  let revisit = $state.raw(null);
  let visitToken = $state(0);
  let gamifyState = $state.raw(loadGamifyState());
  const gamifySession = createSessionTracker();
  let sessionTick = $state(0);
  let confettiCanvas = $state();
  let lastFeedback = $state.raw(null);
  let feedbackSeq = 0;
  let feedbackTimer = null;
  const moveQueue = [];
  const pendingDeletes = [];
  let drainingMoves = null;
  let moveEpoch = 0;
  let syncTimer = null;

  let clips = $derived(data?.clips || []);
  let counts = $derived(data?.counts || {});
  let offload = $derived(data?.offload || {});
  let hasCloud = $derived(connected ?? Boolean(offload.connected));
  let queue = $derived(reviewQueue(clips, simple ? new Set() : view.skipped));
  let activeClip = $derived(revisit ? revisit.currentClip : batchDone < batch ? queue[0] : undefined);
  let canGoBack = $derived(reviewHistory.length > 0);
  let remainingCount = $derived.by(() => {
    const inQueue = Boolean(revisit) && queue.some((item) => sameClipRef(item, revisit.currentClip));
    return Math.min(queue.length - (inQueue ? 1 : 0), batch - batchDone) + (revisit ? 1 : 0);
  });
  let visibleClips = $derived(clips.filter((clip) => {
    if (view.filter === "all") return true;
    if (view.filter === "todo") return needsReview(clip);
    return clip.kind === view.filter;
  }));
  let filters = $derived([
    ["all", "Все", clips.length],
    ["pos", phrase, counts.pos || 0],
    ["false", "Не " + phrase, counts.false || 0],
    ["bg", "Фон", counts.bg || 0],
    ["todo", "Не проверено", clips.filter(needsReview).length],
  ]);
  let busy = $derived(pending || Boolean(error));
  let maxLimit = $derived(data?.max_limit_mb ?? 100);
  let gamifyHud = $derived.by(() => {
    void sessionTick;
    return buildHudSnapshot(gamifyState, gamifySession, remainingCount);
  });
  let limitOptions = $derived.by(() => {
    const options = storageLimits.filter((megabytes) => megabytes <= maxLimit);
    if (maxLimit >= 1 && !options.includes(maxLimit)) options.push(maxLimit);
    if (data && !options.includes(data.limit_mb)) options.push(data.limit_mb);
    return options.sort((a, b) => a - b);
  });

  onMount(() => {
    window.addEventListener("pagehide", flushPendingDeletesKeepalive);
    window.addEventListener("keydown", handleDoneKey, { capture: true });
    void run(refresh);
    return () => {
      window.removeEventListener("pagehide", flushPendingDeletesKeepalive);
      window.removeEventListener("keydown", handleDoneKey, { capture: true });
      flushPendingDeletesKeepalive();
      clearTimeout(syncTimer);
      clearTimeout(feedbackTimer);
      clearClipCache();
      controller.abort();
    };
  });

  $effect(() => {
    const upcoming = queue.slice(0, 12);
    if (upcoming.length) prefetchQueue(upcoming, 12);
  });

  $effect(() => {
    if (simple && data && !activeClip && !error) untrack(() => void finish());
  });

  async function finish() {
    if (await flushPendingDeletesToQueue() && !signal.aborted) onempty();
  }

  function sameClipRef(a, b) {
    if (!a || !b) return false;
    return clipKey(a) === clipKey(b) || (a.kind === b.kind && a.name === b.name);
  }

  function findClipInList(list, target) {
    if (!Array.isArray(list) || !target) return null;
    const key = clipKey(target);
    return list.find((item) => clipKey(item) === key)
      || list.find((item) => item.kind === target.kind && item.name === target.name)
      || null;
  }

  function applyPendingDeletesMask(fresh) {
    if (!pendingDeletes.length || !fresh?.clips) return fresh;
    const nextCounts = { ...(fresh.counts || {}) };
    const nextClips = fresh.clips.filter((clip) => {
      const held = pendingDeletes.some((entry) => entry.key === clipKey(clip) || sameClipRef(entry.clip, clip));
      if (held) {
        nextCounts[clip.kind] = Math.max(0, (nextCounts[clip.kind] || 0) - 1);
      }
      return !held;
    });
    return { ...fresh, counts: nextCounts, clips: nextClips };
  }

  async function refresh(force = false, flushDeletes = true) {
    if (force && flushDeletes && (pendingDeletes.length || moveQueue.length)) {
      await flushPendingDeletesToQueue();
    }
    const epoch = moveEpoch;
    try {
      const url = recordsUrl + scope + (force ? "&refresh=1" : "");
      const rawFresh = await api("GET", url, undefined, { signal });
      if (!force && (epoch !== moveEpoch || drainingMoves || moveQueue.length)) return;
      const fresh = applyPendingDeletesMask(rawFresh);
      data = fresh;
      if (revisit) {
        const found = findClipInList(fresh.clips, revisit.currentClip);
        revisit = found ? { ...revisit, currentClip: found } : null;
      }
      error = "";
      if (selectedKey && !fresh.clips?.some((clip) => clipKey(clip) === selectedKey)) {
        audio.pause();
        audio.removeAttribute("src");
        audio.load();
        selectedKey = "";
      }
    } catch (failure) {
      if (!signal.aborted) error = failure.message;
    }
  }

  function handleConnection(value) {
    const changed = connected !== null && connected !== value;
    connected = value;
    if (changed) void run(() => refresh(true));
  }

  async function run(action) {
    if (pending) return;
    pending = true;
    try {
      await action();
    } catch (failure) {
      if (!signal.aborted) toast(failure.message, true);
    } finally {
      pending = false;
    }
  }

  function archiveAudio(node) {
    return { destroy: () => node.pause() };
  }

  function stopArchive() {
    audio?.pause();
    archivePlaying = false;
  }

  function playClip(clip) {
    const key = clipKey(clip);
    if (selectedKey === key && !audio.paused) {
      stopArchive();
      return;
    }
    if (selectedKey !== key) {
      selectedKey = key;
      audio.src = clipUrl(clip);
    }
    void audio.play().catch(() => {});
  }

  function saveView(change) {
    view = archiveView = { ...view, ...change };
  }

  function changeSettings(event, field, value) {
    const input = event.currentTarget;
    if (field === "mode" || field === "voice_review") input.checked = Boolean(data[field]);
    else input.value = data.limit_mb;
    if (busy) return;
    void run(async () => {
      await api("PUT", recordsUrl, { [field]: value }, { signal });
      data = { ...data, [field]: value };
    });
  }

  function drainMoves() {
    // Training and downloads must wait for the last optimistic answer.
    return drainingMoves ??= sendMoves().finally(() => { drainingMoves = null; });
  }

  async function sendMoves() {
    clearTimeout(syncTimer);
    syncTimer = null;
    let failed = false;
    while (moveQueue.length && !signal.aborted) {
      const { clip, to } = moveQueue.shift();
      try {
        await api("POST", recordsUrl + "/move", { kind: clip.kind, name: clip.name, to, reviewed: true }, { signal });
      } catch (failure) {
        const msg = failure?.message || "";
        const missing = /не найдена|not found|404/i.test(msg);
        if (missing) {
          if (!signal.aborted) toast("Одна запись уже была перемещена — пропускаю");
          continue;
        }
        failed = true;
        moveQueue.length = 0;
        if (!signal.aborted) toast(msg, true);
        break;
      }
    }
    if (signal.aborted) return false;
    if (failed) {
      pendingDeletes.length = 0;
      reviewHistory = [];
      revisit = null;
      await refresh(true, false);
    } else if (!moveQueue.length) {
      syncTimer = setTimeout(() => {
        syncTimer = null;
        if (!drainingMoves && !moveQueue.length && !pending && !signal.aborted) {
          void refresh();
        }
      }, 2500);
    }
    return !failed;
  }

  function stopIfSelected(clip) {
    const key = clipKey(clip);
    if (selectedKey === key) {
      audio.pause();
      audio.removeAttribute("src");
      audio.load();
      selectedKey = "";
      archivePlaying = false;
    }
  }

  function pushHistory(entry) {
    const next = [...reviewHistory, entry];
    reviewHistory = next.length > MAX_HISTORY ? next.slice(next.length - MAX_HISTORY) : next;
  }

  function previousAnswerLabel(entry) {
    switch (entry?.action) {
      case "pos": return `Предыдущий выбор: «${phrase}»`;
      case "false": return `Предыдущий выбор: «Не ${phrase}»`;
      case "skip": return "Было пропущено";
      case "delete": return "Удаление отменено";
      default: return "";
    }
  }

  function syncHistoryAfterArchiveChange(oldClip, to, nextClip) {
    if (to === "delete") {
      if (revisit && sameClipRef(revisit.currentClip, oldClip)) revisit = null;
      reviewHistory = reviewHistory.filter((entry) => !sameClipRef(entry.currentClip, oldClip));
      return;
    }
    if (!nextClip) return;
    if (revisit && sameClipRef(revisit.currentClip, oldClip)) {
      revisit = { ...revisit, action: to, currentClip: nextClip };
    }
    reviewHistory = reviewHistory.map((entry) =>
      sameClipRef(entry.currentClip, oldClip) ? { ...entry, action: to, currentClip: nextClip } : entry
    );
  }

  function moveClipOptimistic(clip, to, { keepCached = false } = {}) {
    if (busy || !data) return null;
    const currentItem = findClipInList(data.clips, clip);
    if (!currentItem) return null;
    const key = clipKey(currentItem);
    moveEpoch++;
    clearTimeout(syncTimer);
    syncTimer = null;
    stopIfSelected(currentItem);
    const nextCounts = { ...(data.counts || {}) };
    nextCounts[currentItem.kind] = Math.max(0, (nextCounts[currentItem.kind] || 0) - 1);
    let nextClips;
    let nextClip = null;
    if (to === "delete") {
      evictClip(currentItem);
      nextClips = data.clips.filter((item) => clipKey(item) !== key);
    } else {
      nextCounts[to] = (nextCounts[to] || 0) + 1;
      nextClip = { ...currentItem, kind: to, name: reviewedName(currentItem.name), reviewed: true };
      if (keepCached) rekeyClip(currentItem, nextClip);
      else evictClip(currentItem);
      nextClips = data.clips.map((item) => (clipKey(item) === key ? nextClip : item));
    }
    data = { ...data, counts: nextCounts, clips: nextClips };
    if (!keepCached) {
      syncHistoryAfterArchiveChange(currentItem, to, nextClip);
    }
    moveQueue.push({ clip: currentItem, to });
    void drainMoves();
    return nextClip;
  }

  function deferReviewDelete(clip) {
    if (!data) return false;
    const currentItem = findClipInList(data.clips, clip);
    if (!currentItem) return false;
    const key = clipKey(currentItem);
    moveEpoch++;
    clearTimeout(syncTimer);
    syncTimer = null;
    stopIfSelected(currentItem);
    const nextCounts = { ...(data.counts || {}) };
    nextCounts[currentItem.kind] = Math.max(0, (nextCounts[currentItem.kind] || 0) - 1);
    data = {
      ...data,
      counts: nextCounts,
      clips: data.clips.filter((item) => clipKey(item) !== key),
    };
    pendingDeletes.push({ key, clip: currentItem });
    while (pendingDeletes.length > MAX_PENDING_DELETES) {
      const oldest = pendingDeletes.shift();
      evictClip(oldest.clip);
      moveQueue.push({ clip: oldest.clip, to: "delete" });
    }
    if (moveQueue.length) void drainMoves();
    return true;
  }

  async function flushPendingDeletesToQueue() {
    while (pendingDeletes.length) {
      const item = pendingDeletes.shift();
      evictClip(item.clip);
      moveQueue.push({ clip: item.clip, to: "delete" });
    }
    if (moveQueue.length || drainingMoves) {
      return await drainMoves();
    }
    return true;
  }

  function flushPendingDeletesKeepalive() {
    if (!pendingDeletes.length) return;
    const batch = pendingDeletes.splice(0, pendingDeletes.length);
    for (const item of batch) {
      try {
        void fetch(recordsUrl + "/move", {
          method: "POST",
          headers: { "Content-Type": "application/json", "X-Jarvis": "1" },
          credentials: "same-origin",
          keepalive: true,
          body: JSON.stringify({ kind: item.clip.kind, name: item.clip.name, to: "delete", reviewed: true }),
        }).catch(() => {});
      } catch { /* игнор при закрытии */ }
    }
  }

  function toggleGamifySound() {
    const next = { ...gamifyState, soundEnabled: !gamifyState.soundEnabled };
    gamifyState = next;
    saveGamifyState(next);
  }

  function showFloatingFeedback(action, text, durationMs = 700) {
    clearTimeout(feedbackTimer);
    lastFeedback = { id: ++feedbackSeq, action, text };
    feedbackTimer = setTimeout(() => {
      lastFeedback = null;
    }, durationMs);
  }

  function emitGamifyFeedback(targetClip, action, remainingAfter) {
    const res = applyReviewAnswer(gamifyState, gamifySession, {
      clipKey: clipKey(targetClip),
      action,
      remainingAfter,
    });
    gamifyState = res.state;
    sessionTick++;

    if (res.done || res.rankedUp || res.goalHit || res.milestone || res.newBadges.length) {
      playSfx("milestone", res.state.soundEnabled);
      launchConfetti(confettiCanvas);
    } else if (action !== "skip") {
      playSfx(action, res.state.soundEnabled);
    }

    let floatText = res.xpGained > 0
      ? (res.multiplier > 1 ? `+${res.xpGained} XP · ×${res.multiplier}` : `+${res.xpGained} XP`)
      : "";
    if (res.rankedUp && res.newRank) {
      floatText = `Новый ранг: ${res.newRank.title}!`;
      toast(`Поздравляем! Новый ранг: ${res.newRank.title}`);
    } else if (res.newBadges.length) {
      floatText = `Достижение: ${res.newBadges[0].title}!`;
      toast(`Открыто достижение: ${res.newBadges[0].title}`);
    } else if (res.goalHit) {
      floatText = `Цель дня выполнена · +25 XP!`;
      toast(`Цель дня выполнена! Следующая цель: ${res.state.dailyGoal}`);
    }
    if (floatText) {
      showFloatingFeedback(action, floatText, res.rankedUp || res.newBadges.length ? 1100 : 650);
    } else if (action !== "skip") {
      showFloatingFeedback(action, "", 220);
    }
  }

  function answer(to) {
    if (busy || !activeClip || (simple && to === "skip")) return;
    const targetClip = activeClip;
    const first = !revisit;
    let answered = false;
    autoplay = true;
    stopArchive();
    if (revisit) {
      const entry = revisit;
      revisit = null;
      if (entry.action === "pos" || entry.action === "false") {
        if (to === entry.currentClip.kind) {
          pushHistory({ ...entry, action: to });
          answered = true;
        } else if (to === "skip") {
          pushHistory(entry);
          answered = true;
        } else if (to === "delete") {
          if (deferReviewDelete(entry.currentClip)) {
            pushHistory({ ...entry, action: "delete" });
            answered = true;
          }
        } else {
          const nextClip = moveClipOptimistic(entry.currentClip, to, { keepCached: true });
          if (nextClip) {
            pushHistory({ ...entry, action: to, currentClip: nextClip });
            answered = true;
          }
        }
      } else {
        const target = findClipInList(data?.clips, entry.currentClip) || targetClip;
        if (to === "skip") {
          saveView({ skipped: new Set(view.skipped).add(clipKey(target)) });
          pushHistory({ action: "skip", origKind: entry.origKind, currentClip: target });
          answered = true;
        } else if (to === "delete") {
          if (deferReviewDelete(target)) {
            pushHistory({ action: "delete", origKind: entry.origKind, currentClip: target });
            answered = true;
          }
        } else {
          const nextClip = moveClipOptimistic(target, to, { keepCached: true });
          if (nextClip) {
            pushHistory({ action: to, origKind: entry.origKind, currentClip: nextClip });
            answered = true;
          }
        }
      }
    } else {
      const origKind = targetClip.kind;
      if (to === "skip") {
        saveView({ skipped: new Set(view.skipped).add(clipKey(targetClip)) });
        pushHistory({ action: "skip", origKind, currentClip: targetClip });
        answered = true;
      } else if (to === "delete") {
        if (deferReviewDelete(targetClip)) {
          pushHistory({ action: "delete", origKind, currentClip: targetClip });
          answered = true;
        }
      } else {
        const nextClip = moveClipOptimistic(targetClip, to, { keepCached: true });
        if (nextClip) {
          pushHistory({ action: to, origKind, currentClip: nextClip });
          answered = true;
        }
      }
    }
    if (answered && first) batchDone++;
    if (answered && !simple) {
      const remainingAfter = reviewQueue(data?.clips || [], view.skipped).length;
      emitGamifyFeedback(targetClip, to, remainingAfter);
    }
  }

  function goBack() {
    if (busy || !reviewHistory.length || !data) return;
    autoplay = true;
    stopArchive();
    const stack = [...reviewHistory];
    let nextRevisit = null;
    while (stack.length) {
      const entry = stack.pop();
      if (entry.action === "skip") {
        const nextSkipped = new Set(view.skipped);
        const found = findClipInList(data.clips, entry.currentClip);
        if (!found) continue;
        nextSkipped.delete(clipKey(entry.currentClip));
        nextSkipped.delete(clipKey(found));
        saveView({ skipped: nextSkipped });
        nextRevisit = { ...entry, currentClip: found };
        break;
      }
      if (entry.action === "delete") {
        let idx = -1;
        const entryKey = clipKey(entry.currentClip);
        for (let i = pendingDeletes.length - 1; i >= 0; i--) {
          if (pendingDeletes[i].key === entryKey || sameClipRef(pendingDeletes[i].clip, entry.currentClip)) {
            idx = i;
            break;
          }
        }
        if (idx === -1) continue;
        const [restored] = pendingDeletes.splice(idx, 1);
        moveEpoch++;
        clearTimeout(syncTimer);
        syncTimer = null;
        if (!findClipInList(data.clips, restored.clip)) {
          const nextCounts = { ...(data.counts || {}) };
          nextCounts[restored.clip.kind] = (nextCounts[restored.clip.kind] || 0) + 1;
          data = { ...data, counts: nextCounts, clips: [restored.clip, ...(data.clips || [])] };
        }
        nextRevisit = { ...entry, currentClip: restored.clip };
        break;
      }
      const found = findClipInList(data.clips, entry.currentClip);
      if (!found) continue;
      nextRevisit = { ...entry, currentClip: found };
      break;
    }
    reviewHistory = stack;
    revisit = nextRevisit;
    visitToken++;
  }

  function handleDoneKey(event) {
    if (activeClip || !canGoBack || busy) return;
    if (event.altKey || event.ctrlKey || event.metaKey
        || event.target.closest?.("input, textarea, select, [contenteditable]")) return;
    if (event.key === "Backspace") {
      event.preventDefault();
      event.stopPropagation();
      if (!event.repeat) goBack();
    }
  }

  function downloadArchive(event) {
    if (!pendingDeletes.length && !moveQueue.length && !drainingMoves) return;
    event.preventDefault();
    const href = event.currentTarget.getAttribute("href");
    void run(async () => {
      if (!await flushPendingDeletesToQueue()) return;
      if (!signal.aborted && href) {
        const link = document.createElement("a");
        link.href = href;
        link.download = "";
        link.click();
      }
    });
  }

  async function clearRecords() {
    const prompt = hasCloud
      ? `Удалить записи «${phrase}» с колонки и из папки YaJarvis на Яндекс Диске? Сначала лучше скачать архив.`
      : `Удалить записи для «${phrase}»? Сначала лучше скачать архив.`;
    if (busy || !await ask(prompt)) return;
    void run(async () => {
      clearTimeout(syncTimer);
      syncTimer = null;
      moveQueue.length = 0;
      pendingDeletes.length = 0;
      reviewHistory = [];
      revisit = null;
      moveEpoch++;
      clearClipCache();
      await api("DELETE", recordsUrl + scope, undefined, { signal });
      toast("Записи удалены");
      await refresh(true, false);
    });
  }

  function refine() {
    void run(async () => {
      refining = true;
      try {
        if (!await flushPendingDeletesToQueue()) return;
        const result = await api("POST", "/api/train/wake/refine", { id: profileId }, { signal });
        if (signal.aborted) return;
        await onrefined(result.profile.id);
        toast(`Сохранена модель «${phrase}» · ${result.profile.id.slice(0, 6)}. Проверьте её в списке фраз.`);
      } finally {
        refining = false;
      }
    });
  }

  function restoreModel() {
    void run(async () => {
      await api("POST", "/api/train/model/restore", undefined, { signal });
      toast("Прежняя модель сохранена для «Джарвиса»");
    });
  }
</script>

<canvas bind:this={confettiCanvas} class={styles.confetti} aria-hidden="true"></canvas>

{#if error}
  <div class="row" role="status">
    <span class="err">{error}</span>
    <button class="btn" type="button" disabled={pending} onclick={() => run(refresh)}>Повторить</button>
  </div>
{/if}

{#if data && simple}
  {#if activeClip}
    <RecordReview simple {phrase} clip={activeClip} {visitToken} remaining={remainingCount} {autoplay} {busy} {canGoBack}
      onanswer={answer} onback={goBack} onplay={() => { autoplay = true; }} />
  {:else}
    <p class="note" role="status">Всё разобрано. Сохраняю ответы…</p>
  {/if}
{:else if data}
  <section class="sec">
    <div class="sec-h">
      <h2>Короткие записи</h2>
      <p>Колонка сохраняет срабатывания «{phrase}» и фон. У каждой модели свои записи.</p>
    </div>
    <div class="sec-b">
      <label class="sw">
        <input type="checkbox" checked={data.mode} disabled={busy}
          onchange={(event) => changeSettings(event, "mode", event.currentTarget.checked)}>
        <span class="tr"></span>Собирать примеры
      </label>
      <label class="sw">
        <input type="checkbox" checked={Boolean(data.voice_review)} disabled={busy}
          onchange={(event) => changeSettings(event, "voice_review", event.currentTarget.checked)}>
        <span class="tr"></span>Разметка голосом («тебе послышалось» / «правильно услышал»)
      </label>
      <div class="f">
        <label for="train-limit">Общий лимит на колонке</label>
        <select id="train-limit" value={data.limit_mb} disabled={busy}
          onchange={(event) => changeSettings(event, "limit_mb", Number(event.currentTarget.value))}>
          {#each limitOptions as megabytes (megabytes)}
            <option value={megabytes}>{megabytes} МБ</option>
          {/each}
        </select>
        <small>Занято {(data.used_kb / 1024).toFixed(1)} МБ{data.max_limit_mb && data.max_limit_mb < 100
          ? ` · доступно до ${data.max_limit_mb} МБ: 5 МБ всегда остаются свободными` : ""}</small>
      </div>
      <p class="note">
        {hasCloud
          ? "Фон и проверенные записи сразу выгружаются на Яндекс Диск. До 100 свежих записей для проверки всегда остаются на колонке (или подкачиваются заранее), чтобы при разметке не ждать загрузки."
          : "Подключите Яндекс Диск в разделе ниже, чтобы проверенные записи и фон автоматически уходили в облако, а на колонке всегда оставалось до 100 свежих записей для быстрой проверки."}
        {hasCloud && data.remote ? ` На Диске: ${data.remote}.` : ""}
        {offload.running ? " Выгружаю…" : ""}
        {offload.sent ? ` Выгружено за сеанс: ${offload.sent}.` : ""}
      </p>
      {#if hasCloud && offload.error}<p class="note err">{offload.error}. Новые записи пока сохраняются на колонке.</p>{/if}
      {#if data.legacy_kb}<p class="note">Старый архив занимает {(data.legacy_kb / 1024).toFixed(1)} МБ.</p>{/if}
    </div>
  </section>

  <BackgroundRecording onconnection={handleConnection} />

  <section class="sec">
    <div class="sec-h">
      <h2>Проверка записей «{phrase}»</h2>
      <p>Клавиши 1 и 2 выбирают отметку, R включает запись с начала, пробел ставит на паузу, Backspace возвращает к предыдущей записи.</p>
    </div>
    <div class="sec-b">
      {#if activeClip}
        <RecordReview
          {phrase}
          clip={activeClip}
          {visitToken}
          remaining={remainingCount}
          {autoplay}
          {archivePlaying}
          {busy}
          {canGoBack}
          previousAnswer={revisit ? previousAnswerLabel(revisit) : ""}
          originalKind={revisit ? revisit.origKind : ""}
          gamify={gamifyHud}
          {lastFeedback}
          {counts}
          ontogglesound={toggleGamifySound}
          onanswer={answer}
          onback={goBack}
          onplay={() => { autoplay = true; stopArchive(); }}
        />
      {:else}
        <div class={styles.doneBox}>
          <div class={styles.done}>
            {@html icon("done")}
            <b>Всё проверено</b>
            {#if canGoBack}
              <span class="spacer"></span>
              <button
                class="btn sm ghost {styles.backDone}"
                type="button"
                disabled={busy}
                onclick={goBack}
                title="Вернуться к предыдущей записи (Backspace)"
              >{@html icon("left")} Назад <kbd>⌫</kbd></button>
            {/if}
          </div>
          <div class={styles.doneMeta}>
            <span>Ранг: <b>{gamifyHud.rank.title}</b> ({gamifyHud.xp} XP)</span>
            <span>Сегодня: <b>{gamifyHud.todayCount}</b></span>
            <span>Лучшая серия: <b>{gamifyHud.bestStreak}</b></span>
          </div>
          {#if gamifyHud.unlockedBadges.length > 0}
            <div class={styles.doneBadges}>
              {#each BADGES.filter((b) => gamifyHud.unlockedBadges.includes(b.id)) as badge (badge.id)}
                <span class={styles.doneBadge} title={badge.hint}>{badge.title}</span>
              {/each}
            </div>
          {/if}
        </div>
      {/if}
    </div>
  </section>

  {#if data.can_refine}
    <section class="sec">
      <div class="sec-h">
        <h2>Дообучить «{phrase}» на колонке</h2>
        <p>Нужно 5 подтверждённых обращений и 3 ложных срабатывания или записи фона.
          Колонка сохранит новую модель отдельно. Проверьте её в списке фраз перед включением.</p>
      </div>
      <div class="sec-b">
        <button class="btn primary" type="button" disabled={busy} onclick={refine}>
          {refining ? "Дообучаю…" : "Дообучить на колонке"}
        </button>
      </div>
    </section>
  {/if}

  <section class="sec">
    <div class="sec-h">
      <h2>Дообучить на компьютере</h2>
      <p>В архив входят все записи выбранной модели. Для обучения используются проверенные обращения, ложные срабатывания и фон.</p>
    </div>
    <div class="sec-b {styles.finetune}">
      <div class="row">
        <div class="chips">
          <span class="chip k-pos">{phrase} <b>{counts.pos || 0}</b></span>
          <span class="chip k-false">Не {phrase} <b>{counts.false || 0}</b></span>
          <span class="chip">Фон <b>{counts.bg || 0}</b></span>
        </div>
        <span class="spacer"></span>
        {#if clips.length}
          <a class="btn primary" href={recordsUrl + "/download" + scope} download onclick={downloadArchive}>Скачать записи</a>
        {:else}
          <button class="btn" type="button" disabled>Скачать записи</button>
        {/if}
      </div>
      {#if !clips.length}
        <p class="note">Здесь срабатывания из обычной жизни: включите «Собирать примеры», и колонка начнёт их складывать. Десять записей из «Новой фразы» сюда не попадают, они нужны только для обучения на колонке.</p>
      {/if}
      <ol class="steps">
        <li><b>Скачайте и распакуйте архив.</b> Записи уже разложены по вашим ответам.</li>
        <li><b>Дообучите модель.</b> В распакованной папке установите зависимости командой <code>pip install torch numpy</code> и запустите <code>python finetune.py</code>.</li>
        <li><b>Загрузите</b> <code>wake_new.bin</code> в разделе «Новая фраза» с именем «{phrase}». Проверьте и выберите модель в списке.</li>
      </ol>
      {#if data.prev_model}
        <div><button class="btn ghost {styles.restore}" type="button" disabled={busy} onclick={restoreModel}>Вернуть прежнюю модель «Джарвис»</button></div>
      {/if}
    </div>
  </section>

  <section class="sec">
    <div class="sec-h"><h2>Все записи</h2></div>
    <div class="sec-b">
      <audio
        bind:this={audio}
        use:archiveAudio
        preload="none"
        onplay={() => { archivePlaying = true; }}
        onpause={() => { archivePlaying = false; }}
        onended={() => { archivePlaying = false; }}
        onerror={() => toast("Не удалось воспроизвести запись.", true)}
      ></audio>
      <div class="row">
        <div class="seg {styles.filters}" role="group" aria-label="Фильтр записей">
          {#each filters as [value, name, count] (value)}
            <button type="button" class:on={view.filter === value} aria-pressed={view.filter === value}
              onclick={() => saveView({ filter: value, limit: pageSize })}>{name} <small>{count}</small></button>
          {/each}
        </div>
        <span class="spacer"></span>
        {#if hasCloud}
          <button class="btn sm ghost" type="button" disabled={busy} onclick={() => run(() => refresh(true))}>Обновить</button>
        {/if}
        {#if clips.length}
          <button class="btn sm ghost danger" type="button" disabled={busy} onclick={clearRecords}>Удалить все</button>
        {/if}
      </div>
      <div class={styles.list}>
        {#each visibleClips.slice(0, view.limit) as clip (clipKey(clip))}
          {@const playing = selectedKey === clipKey(clip) && archivePlaying}
          <div class={styles.clip}>
            <button class="ib {styles.play}" class:playing type="button" aria-label={playing ? "Пауза" : "Прослушать"}
              onclick={() => playClip(clip)}>{@html icon(playing ? "pause" : "play", "solid")}</button>
            <span class={styles.meta}>
              <b>
                {clipWhen(clip)}
                {#if clip.remote}
                  <span class="on-cloud" title="На Яндекс Диске — колонка докачает при прослушивании"
                    aria-label="На Яндекс Диске" role="img">{@html icon("cloud")}</span>
                {/if}
              </b>
              <small>{clipSec(clip).toFixed(1)} с{clipProb(clip) ? ` · ${clipProb(clip)}%` : ""}{clip.reviewed ? " · проверено" : ""}</small>
            </span>
            <div class="seg sm {styles.labels}">
              {#if clip.kind === "bg"}
                <button type="button" class="on" disabled>Фон</button>
              {:else}
                <button type="button" class:on={clip.reviewed && clip.kind === "pos"} aria-pressed={clip.reviewed && clip.kind === "pos"} disabled={busy}
                  onclick={() => (!clip.reviewed || clip.kind !== "pos") && moveClipOptimistic(clip, "pos")}>{phrase}</button>
                <button type="button" class:on={clip.reviewed && clip.kind === "false"} aria-pressed={clip.reviewed && clip.kind === "false"} disabled={busy}
                  onclick={() => (!clip.reviewed || clip.kind !== "false") && moveClipOptimistic(clip, "false")}>Не {phrase}</button>
              {/if}
            </div>
            <div class={styles.clipActions}>
              <a
                class="ib {styles.download}"
                href={clipDownloadUrl(clip)}
                download={clipDownloadName(clip)}
                aria-label="Скачать запись"
                title="Скачать WAV"
              >{@html icon("download")}</a>
              <button class="ib {styles.delete}" type="button" aria-label="Удалить запись" title="Удалить запись" disabled={busy}
                onclick={() => moveClipOptimistic(clip, "delete")}>{@html icon("x")}</button>
            </div>
          </div>
        {:else}
          <p class="note">Здесь пока пусто</p>
        {/each}
      </div>
      {#if visibleClips.length > view.limit}
        {@const remaining = visibleClips.length - view.limit}
        <button class="btn sm ghost" type="button" onclick={() => saveView({ limit: view.limit + pageSize })}>
          Показать ещё {Math.min(pageSize, remaining)} из {remaining}
        </button>
      {/if}
    </div>
  </section>
{:else if pending}
  <p class="note" role="status">Загружаю записи…</p>
{/if}
