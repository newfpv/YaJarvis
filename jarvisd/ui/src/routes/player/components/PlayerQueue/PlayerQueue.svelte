<script>
  import { onMount } from "svelte";
  import { icon, toast } from "#helpers/core.js";
  import { speaker } from "#state/panelState.js";
  import { isStation, providerLikes, moveQueue, music, musicWithReply, setMusicLike, subscribeLikes, subscribeMusic } from "#state/player.js";
  import styles from "./PlayerQueue.module.css";

  let { embed = false } = $props();
  let state = $state.raw(null);
  let busy = $state(false);
  let likedSet = $state.raw(new Set());
  let playing = $derived(!!(state?.playing || state?.paused));
  let yandex = $derived(state?.source === "yandex");
  let current = $derived(state?.track || {});
  let queued = $derived(state?.queue || 0);
  let next = $derived(yandex ? [] : state?.next || []);
  let editable = $derived(!!state?.can_reorder);
  let station = $derived(playing && isStation(state));
  let drag = $state.raw(null);
  let sources = $derived(state?.sources || []);
  let blockedArtists = $derived(Array.isArray(state?.blocked?.artists) ? state.blocked.artists : []);
  let blockedTracks = $derived(Array.isArray(state?.blocked?.tracks) ? state.blocked.tracks : []);
  let hasBlocked = $derived(blockedArtists.length + blockedTracks.length > 0);
  let history = $derived(
    (state?.history || [])
      .filter((track) => {
        if (!playing || yandex) return true;
        const tSrc = track?.source || (isYoutubeTrack(track) ? "youtube" : "");
        const cSrc = state?.source || "youtube";
        return !(track.ID === current.ID && (!tSrc || tSrc === cSrc));
      })
      .slice(0, 50),
  );
  let youtubeSigned = $derived(Boolean($speaker?.youtube?.plugin && ($speaker?.youtube?.account?.signed_in || $speaker?.youtube?.set)));

  onMount(() => {
    const unsubscribe = subscribeMusic((snapshot) => {
      if (drag && (snapshot?.source !== drag.source || !snapshot?.can_reorder ||
          drag.tracks.some((t, i) => snapshot.next?.[i]?.ID !== t.ID))) cancelDrag();
      state = snapshot;
    });
    const unsubLikes = subscribeLikes((ids) => { likedSet = new Set(ids); });
    return () => {
      cancelDrag();
      unsubscribe();
      unsubLikes();
    };
  });

  async function run(action) {
    if (busy) return;
    busy = true;
    try {
      await action();
    } finally {
      busy = false;
    }
  }

  function play(track, index) {
    if (!track.ID) return;
    const explicitSource = trackSource(track);
    const via = explicitSource ? { source: explicitSource } : {};
    void run(async () => {
      if (index != null && (editable || state?.source === "yandex-music")) {
        await music({ action: "queue_play", index, expected: track.ID, ...via });
        return;
      }
      const removeAfterPlay = index != null && !station;
      const ok = await music({ action: "id", ...via, query: track.ID, title: track.Title || "", author: track.Author || "" });
      if (ok && removeAfterPlay && !station && state?.next?.[index]?.ID === track.ID)
        await music({ action: "unqueue", index, expected: next[index]?.ID, ...via });
    });
  }

  function remove(index) {
    const via = state?.source && state.source !== "yandex" ? { source: state.source } : {};
    void run(() => music({ action: "unqueue", index, expected: next[index]?.ID, ...via }));
  }

  let ghost, frame;
  let x, y;

  function beginDrag(event, index) {
    if (busy || !event.isPrimary || event.button !== 0 || drag) return;
    const grip = event.currentTarget;
    const row = grip.closest("li");
    const list = row.parentElement;
    const box = row.getBoundingClientRect();
    const scroll = list.scrollHeight > list.clientHeight ? list : document.scrollingElement;
    grip.setPointerCapture(event.pointerId);
    ghost = row.cloneNode(true);
    ghost.removeAttribute("data-queue-index");
    ghost.inert = true;
    ghost.setAttribute("aria-hidden", "true");
    ghost.classList.add(styles.floating);
    ghost.style.width = box.width + "px";
    ghost.style.transformOrigin = (event.clientX - box.left) + "px " + (event.clientY - box.top) + "px";
    document.body.append(ghost);
    const step = box.height + parseFloat(getComputedStyle(list).rowGap);
    list.style.setProperty("--queue-step", step + "px");
    drag = { pointer: event.pointerId, index, to: index, source: state.source, tracks: next,
      grip, list, scroll, step, height: box.height, startY: event.clientY,
      dx: event.clientX - box.left, dy: event.clientY - box.top };
    dragOver(event);
  }

  function dragOver(event) {
    if (drag?.pointer !== event.pointerId) return;
    x = event.clientX;
    y = event.clientY;
    ghost.style.transform = "translate3d(" + (x - drag.dx) + "px," + (y - drag.dy) + "px,0) scale(.96)";
    updateTarget();
  }

  function updateTarget() {
    cancelAnimationFrame(frame);
    const { scroll, list, grip, step, height, dy, startY } = drag;
    if (!grip.isConnected) return cancelDrag();
    const box = list.getBoundingClientRect();
    const top = Math.max(box.top, 0), bottom = Math.min(box.bottom, innerHeight);
    const speed = Math.abs(y - startY) < 4 ? 0 :
      Math.min(12, Math.max(0, (y - bottom + 42) / 3)) -
      Math.min(12, Math.max(0, (top + 42 - y) / 3));
    if (speed && x >= box.left && x <= box.right) {
      const before = scroll.scrollTop;
      scroll.scrollTop += speed;
      if (before !== scroll.scrollTop) frame = requestAnimationFrame(updateTarget);
    }
    // Measure the card's centre against the original slots. Animated rows and
    // the gaps between them must never become moving hit targets.
    const center = y - dy + height / 2;
    const offset = center - list.getBoundingClientRect().top + list.scrollTop - height / 2;
    const to = Math.max(0, Math.min(drag.tracks.length - 1, Math.round(offset / step)));
    if (to !== drag.to) drag = { ...drag, to };
  }

  function cancelDrag() {
    if (!drag) return;
    const { grip, list, pointer } = drag;
    drag = null;
    cancelAnimationFrame(frame);
    list.style.removeProperty("--queue-step");
    ghost.remove();
    ghost = null;
    if (grip.hasPointerCapture(pointer)) grip.releasePointerCapture(pointer);
  }

  function move({ index, to, source, tracks }) {
    if (index === to || !tracks[to] || state?.source !== source) return;
    void run(() => moveQueue({ source, index, to,
      expected: tracks[index].ID, target: tracks[to].ID }));
  }

  function drop(event) {
    if (drag?.pointer !== event.pointerId) return;
    dragOver(event);
    const edit = drag;
    cancelDrag();
    move(edit);
  }

  function keyMove(event, index) {
    if (drag) return;
    if (!["ArrowUp", "ArrowDown"].includes(event.key) || busy) return;
    event.preventDefault();
    const to = index + (event.key === "ArrowUp" ? -1 : 1);
    if (!next[to]) return;
    event.currentTarget.closest("ul").children[to].querySelector("button").focus();
    move({ index, to, source: state.source, tracks: next });
  }

  function canLike(track) {
    return isYoutubeTrack(track) ? youtubeSigned : providerLikes(state, trackSource(track)) !== null;
  }
  function isLiked(track) {
    return isYoutubeTrack(track) ? likedSet.has(track.ID) : !!providerLikes(state, trackSource(track))?.includes(String(track.ID));
  }
  function toggleLike(track, event) {
    if (!track?.ID || busy || !canLike(track)) return;
    void run(() => setMusicLike(trackSource(track), track.ID, !isLiked(track), track, event.currentTarget));
  }

  function sourceLabel(src) {
    if (!src) return "";
    if (src === "youtube") return "YouTube";
    if (src === "yandex-music" || src === "yandex") return "Яндекс Музыка";
    return sources.find((s) => s.id === src)?.name || src;
  }

  function trackSource(track) {
    if (track?.source && track.source !== "yandex") return track.source;
    if (isYoutubeTrack(track)) return "youtube";
    return state?.source && state.source !== "yandex" ? state.source : undefined;
  }

  function isYoutubeTrack(track) {
    if (track?.source) return track.source === "youtube";
    return Boolean(!yandex && (!state?.source || state.source === "youtube") && track?.ID && !/^\d+$/.test(track.ID));
  }

  function thumbnail(track) {
    if (track?.Art || track?.art || track?.Thumb) return track.Art || track.art || track.Thumb;
    return isYoutubeTrack(track) ? `https://i.ytimg.com/vi/${encodeURIComponent(track.ID)}/mqdefault.jpg` : "";
  }

  function allowRecommend(kind, item) {
    void run(async () => {
      const reply = await musicWithReply({
        action: "allow_recommend",
        kind,
        id: item.id || "",
        name: kind === "artist" ? item.name : item.title,
        source: item.source || state?.source,
        account: item.source ? undefined : state?.account_id,
      });
      if (reply) toast(reply.message || "Возвращено в рекомендации");
    });
  }
</script>

<svelte:window onblur={cancelDrag} onkeydown={e => { if (e.key === "Escape") cancelDrag(); }} />

{#snippet trackInfo(track, image, badge)}
  <span class={styles.image} aria-hidden="true">
    {@html icon("music")}
    {#if image}
      {#key image}
        <img src={image} alt="" loading="lazy" onerror={(event) => event.currentTarget.hidden = true}>
      {/key}
    {/if}
  </span>
  <span class={styles.description}>
    <b>{track.Title || "…"}</b>
    <span>{[track.Author, badge].filter(Boolean).join(" · ")}</span>
  </span>
{/snippet}

{#snippet row(track, badge = "", index = null)}
  {@const liked = isLiked(track)}
  <li class={[styles.row, {
    [styles.lifted]: index != null && drag?.index === index,
    [styles.moveUp]: index != null && drag && drag.index < index && index <= drag.to,
    [styles.moveDown]: index != null && drag && drag.to <= index && index < drag.index,
  }]} data-queue-index={index}>
    {#if index != null && editable}
      <button class={styles.grip} type="button" aria-label={`Переместить «${track.Title}»`}
        aria-keyshortcuts="ArrowUp ArrowDown"
        onpointerdown={(e) => beginDrag(e, index)} onpointermove={dragOver} onpointerup={drop}
        onlostpointercapture={cancelDrag} onpointercancel={cancelDrag}
        onkeydown={(e) => keyMove(e, index)}>
        <svg width="16" height="22" viewBox="0 0 16 22" fill="currentColor" aria-hidden="true">
          {#each [5, 11, 17] as y}<circle cx="5" cy={y} r="1.6"/><circle cx="11" cy={y} r="1.6"/>{/each}
        </svg>
      </button>
    {/if}
    <button class={styles.track} type="button" aria-label={`Включить «${track.Title || "…"}»`}
      disabled={busy || !track.ID} onclick={() => play(track, index)}>
      {@render trackInfo(track, thumbnail(track), badge)}
    </button>
    {#if canLike(track)}
      <button class={["ib", styles.remove, { [styles.keepVisible]: liked, liked }]} type="button" disabled={busy}
        aria-label={liked ? `Убрать лайк «${track.Title || "…"}»` : `Поставить лайк «${track.Title || "…"}»`}
        aria-pressed={liked}
        data-tip={liked ? "Убрать лайк" : "Поставить лайк"}
        onclick={(event) => toggleLike(track, event)}>
        {@html icon("heart")}
      </button>
    {/if}
    {#if index != null && !station}
      <button class={["ib", styles.remove]} type="button" disabled={busy}
        aria-label={`Убрать из очереди «${track.Title || "…"}»`} data-tip="Убрать" onclick={() => remove(index)}>
        {@html icon("x")}
      </button>
    {/if}
  </li>
{/snippet}

<div class={embed ? styles.twoCol : styles.stack}>
<section class={embed ? styles.embedSec : "card"} aria-labelledby="player-queue-title">
  <div class={embed ? styles.embedHead : "card-head"}>
    <h2 id="player-queue-title">{station ? "Другие станции" : "Дальше"}</h2>
  </div>
  {#if next.length}
    <ul class={[styles.list, { [styles.sorting]: drag }]}
        style:--slot={drag ? drag.to * drag.step + "px" : null} aria-label={station ? "Другие станции" : "Дальше"}>
      {#each next as track, index}
        {@render row(track, index < queued || station ? "" : state.wave ? "Моя волна" : state.radio ? "похожее" : "дальше", editable || index < queued ? index : null)}
      {/each}
    </ul>
  {/if}
  {#if playing && yandex}
    <p class="empty">Очередью Яндекс Музыки управляет Алиса: «Алиса, следующий трек», «Алиса, включи похожее».</p>
  {:else if !next.length}
    <p class="empty">{station ? "Других станций нет. Добавьте их в настройках плагина." : state ? "Очередь пуста. Добавляйте треки из поиска или медиатеки." : "Загружаю очередь…"}</p>
  {/if}
</section>

<section class={embed ? styles.embedSec : "card"} aria-labelledby="player-history-title">
  <div class={embed ? styles.embedHead : "card-head"}><h2 id="player-history-title">Недавно слушали</h2></div>
  {#if history.length}
    <ul class={styles.list}>
      {#each history as track}
        {@render row(track, track.source_name || sourceLabel(track.source))}
      {/each}
    </ul>
  {:else if state}
    <p class="empty">Здесь появится то, что включали на колонке</p>
  {/if}
</section>

{#if hasBlocked}
<section class={embed ? styles.embedSec : "card"} aria-labelledby="player-blocked-title">
  <div class={embed ? styles.embedHead : "card-head"}><h2 id="player-blocked-title">Исключено из рекомендаций</h2></div>
  <ul class={styles.list}>
    {#each blockedArtists as item (`artist:${item.source}:${item.id}:${item.name}`)}
      <li class={styles.row}>
        <div class={styles.track}>
          <span class={styles.description}>
            <b>{item.name}</b>
            <span>{["Исполнитель", sourceLabel(item.source || state?.source)].filter(Boolean).join(" · ")}</span>
          </span>
        </div>
        <button class="btn sm" type="button" disabled={busy}
          onclick={() => allowRecommend("artist", item)}>Вернуть</button>
      </li>
    {/each}
    {#each blockedTracks as item (`track:${item.source}:${item.id}:${item.title}`)}
      <li class={styles.row}>
        <div class={styles.track}>
          <span class={styles.description}>
            <b>{item.title}</b>
            <span>{["Трек", item.author, sourceLabel(item.source || state?.source)].filter(Boolean).join(" · ")}</span>
          </span>
        </div>
        <button class="btn sm" type="button" disabled={busy}
          onclick={() => allowRecommend("track", item)}>Вернуть</button>
      </li>
    {/each}
  </ul>
</section>
{/if}
</div>
