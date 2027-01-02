// Плеер: карточка на главной и отдельная страница.
import { Motion, act, api, copyText, jelly, toast } from "#helpers/core.js";
import { S } from "./panelState.js";

let M = null;
let mAt = 0;
const musicListeners = new Set();
let likedIds = new Set();
const likeListeners = new Set();
let musicReadPending = false;
let musicWrites = 0;
let musicRevision = 0;
let bufferingTimer = 0;
export const clockStr = (s) => { s = Math.max(0, Math.floor(s || 0)); return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`; };
const mPlaying = () => !!M?.playing && !M.paused && !M.connecting && !M.loading;
const hash = (n) => { const s = Math.sin(n * 127.1) * 43758.5453; return s - Math.floor(s); };
const noise = (x) => { const i = Math.floor(x), f = x - i, u = f * f * (3 - 2 * f); return hash(i) * (1 - u) + hash(i + 1) * u; };

function notifyLikes(change = null) {
  for (const listener of likeListeners) listener(likedIds, change);
}

export function subscribeLikes(listener) {
  listener(likedIds, null);
  likeListeners.add(listener);
  return () => likeListeners.delete(listener);
}

export function isTrackLiked(id) {
  return Boolean(id && likedIds.has(id));
}

// partial: пришла только страница списка — сердечки остальных треков не трогаем.
export function syncLikedIds(ids, partial = false) {
  if (!Array.isArray(ids)) return;
  const next = new Set(partial ? [...likedIds, ...ids.filter(Boolean)] : ids.filter(Boolean));
  let changed = next.size !== likedIds.size;
  if (!changed) {
    for (const id of next) {
      if (!likedIds.has(id)) { changed = true; break; }
    }
  }
  if (!changed) return;
  likedIds = next;
  notifyLikes(null);
}

function renderMusic() {
  for (const listener of musicListeners) listener(M);
}

// Все вкладки используют одинаковые идентификаторы и обложки, включая сторонние плагины.
export function mediaItem(raw, source) {
  const item = raw && typeof raw === "object" ? raw : {};
  const art = [item.Art,item.Thumb,item.art,item.thumb,item.cover].find(v=>typeof v==="string" && v.trim()) || "";
  return { ...item, source: source || item.source,
    ID: String(item.ID ?? item.id ?? ""), Title: item.Title || item.title || "",
    Author: item.Author || item.author || item.artist || "",
    Art: art, Thumb: item.Thumb || art, Duration: item.Duration ?? item.duration };
}

function mediaList(rows, source) {
  return Array.isArray(rows) ? rows.map(item=>mediaItem(item, source)).filter(item=>item.ID) : [];
}

function acceptMusic(state) {
  state = { ...state, track:mediaItem(state.track,state.source),
    next:mediaList(state.next,state.source), history:mediaList(state.history) };
  // SoundCloud 0.0.36 reports playing as soon as the worker starts, even
  // while DNS/HLS is pending. Wait for its first decoded position before
  // advancing either clock. Keep Stop available during this time.
  state.connecting = state.source === "soundcloud" && !!state.playing &&
    !state.paused && state.pos === 0;
  state.streamMessage = state.connecting ? "Подключаюсь к SoundCloud…" :
    state.source === "soundcloud" && !state.playing && !state.paused && !state.loading && state.error
      ? "SoundCloud не открыл поток. Проверьте подключение." : "";
  M = state;
  mAt = Date.now();
  clearTimeout(bufferingTimer);
  bufferingTimer = 0;
  if (state?.playing && state?.loading) {
    bufferingTimer = setTimeout(() => { bufferingTimer = 0; void musicData(); }, 400);
  }
  if (state.source && state.source !== "youtube") { renderMusic(); return; }
  if (Array.isArray(state?.liked_ids)) {
    const next = new Set(state.liked_ids.filter(Boolean));
    if (state?.track?.ID && typeof state.liked === "boolean") {
      if (state.liked) next.add(state.track.ID);
      else next.delete(state.track.ID);
    }
    likedIds = next;
    notifyLikes(null);
  } else if (state?.track?.ID && typeof state.liked === "boolean") {
    const has = likedIds.has(state.track.ID);
    if (has !== state.liked) {
      if (state.liked) likedIds.add(state.track.ID);
      else likedIds.delete(state.track.ID);
      notifyLikes(null);
    }
  }
  renderMusic();
}

// Станция, а не песня: у эфира нет длины и похожих треков, а «дальше» — другие станции.
export const isStation = (state) => !!state?.live && !!state.source && !["youtube", "yandex"].includes(state.source);

export function subscribeMusic(listener) {
  listener(M);
  musicListeners.add(listener);
  return () => musicListeners.delete(listener);
}

export async function musicData() {
  if (musicReadPending || musicWrites) return;
  musicReadPending = true;
  const revision = musicRevision;
  try {
    const state = await api("GET", "/api/music");
    if (revision === musicRevision) acceptMusic(state);
  } catch {
    // Следующий опрос повторит запрос.
  } finally {
    musicReadPending = false;
  }
}

// обложка: YouTube — крупная (если есть), иначе средняя; Яндекс Музыка — как пришла
export function setArt(img, art, fallback) {
  if (img.dataset.src === art) return;
  img.dataset.src = art; img.classList.remove("ok");
  if (!art) { img.removeAttribute("src"); return; }
  const canFallback = () => fallback && fallback !== art && img.getAttribute("src") === art;
  img.onload = () => {
    if (img.naturalWidth <= 120 && canFallback()) { img.src = fallback; return; }
    img.classList.add("ok");
  };
  img.onerror = () => { if (canFallback()) img.src = fallback; };
  img.src = art;
}

// Где сейчас звук на колонке: по этим часам видео в панели догоняет колонку.
export function playbackClock() {
  if (!M) return null;
  const playing = mPlaying();
  const pos = playing ? Math.min(M.dur || Infinity, M.pos + (Date.now() - mAt) / 1000) : M.pos ?? 0;
  return { id: M.track?.ID || "", pos, playing };
}

// управление музыкой — общее для главной и страницы «Плеер»
export function idleMusicLabel(state) {
  const sources = state?.sources;
  if (!sources) return "Включить музыку";
  const labelFor = (s) => (s.id === "yandex-music" ? "Моя волна" : s.id === "youtube" ? "Музыка с YouTube" : s.name);
  const preferred = state?.preferred && sources.find(s => s.id === state.preferred);
  if (preferred) return labelFor(preferred);
  if (sources.some(s => s.id === "yandex-music")) return "Моя волна";
  if (sources.some(s => s.id === "youtube")) return "Музыка с YouTube";
  return sources[0]?.name || "Подключите музыку";
}

export function musicAct(a, b, { disableControl = true } = {}) {
  if (a === "toggle" && !M?.playing && !M?.paused) {
    if (!M?.loading) return playMusicAction({ action: "start" });
    return;
  }
  if (!M) return;
  if (b) { b.classList.remove("k-prev", "k-next", "k-pop"); void b.offsetWidth; b.classList.add(a === "prev" ? "k-prev" : a === "next" ? "k-next" : "k-pop"); }
  const control = disableControl ? b : undefined;
  if (a === "copy") {
    const link = musicLink();
    if (link) return copyText(link).then(() => toast("Ссылка скопирована"), () => toast("Не получилось скопировать", true));
    return;
  }
  if (a === "radio") {
    return music({ action: "radio", on: !M.radio, source: M.source }, control)
      .then((ok) => ok && toast(M.radio ? "После очереди заиграют похожие треки" : "Музыка остановится в конце очереди"));
  }
  if (a === "repeat") {
    const mode = M.repeat_mode === "off" ? "all" : M.repeat_mode === "all" ? "one" : "off";
    const body = M.repeat_mode
      ? { action: "repeat", mode, source: M.source }
      : { action: "repeat", on: !M.repeat };
    return music(body, control).then((ok) => {
      if (ok) toast(M.repeat_mode === "all" ? "Повтор плейлиста" : M.repeat ? "Повтор трека" : "Без повтора");
    });
  }
  if (a === "related") {
    return music({ action: "related" }, control)
      .then((ok) => ok && toast("Включаю похожие треки"));
  }
  return music({ action: a === "toggle" ? (M.paused ? "resume" : "pause") : a }, control);
}

// перекатывающиеся цифры: сменившаяся уезжает вверх, новая въезжает снизу (назад — наоборот)
function rollTo(el, text, dir) {
  if (el.dataset.v === text) return;
  const old = el.dataset.v || "";
  el.dataset.v = text;
  if (Motion.reduce || old.length !== text.length) { el.innerHTML = [...text].map((ch) => `<span class="rd"><span>${ch}</span></span>`).join(""); return; }
  [...text].forEach((ch, i) => {
    const slot = el.children[i];
    if (!slot || old[i] === ch) return;
    slot.innerHTML = `<span class="out ${dir > 0 ? "up" : "down"}">${old[i]}</span><span class="in ${dir > 0 ? "up" : "down"}">${ch}</span>`;
  });
}

export function mountPlayback(seekEl, timeEl, eqEl, onMusic) {
  let seekHeld = null;
  let lastSec = -1;
  let lastActive = false;
  let elapsed = 0;
  const bars = eqEl?.querySelectorAll("i") ?? [];
  const anim = {
    frame(dt) { elapsed += dt; },
    render() {
      const playing = mPlaying();
      const t = Motion.reduce ? 0.37 : elapsed;
      const env = playing ? 1 : 0;
      bars.forEach((bar, i) => {
        const lvl = 0.18 + 0.82 * (0.6 * noise(t * 4.3 + i * 17.3) + 0.4 * noise(t * 9.1 + i * 31.7 + 100)) * env;
        bar.style.transform = `scaleY(${lvl.toFixed(3)})`;
      });
      const position = seekHeld ?? (playing
        ? Math.min(M.dur || Infinity, M.pos + (Date.now() - mAt) / 1000)
        : M?.pos ?? 0);
      if (M?.dur && !seek.dragging) {
        seek.range(0, M.dur);
        seek.set(position);
      }
      const sec = Math.floor(position);
      const active = !!(M?.playing || M?.paused);
      if (sec !== lastSec || active !== lastActive) {
        rollTo(timeEl, active ? clockStr(position) : "", sec >= lastSec ? 1 : -1);
        lastSec = sec;
        lastActive = active;
      }
    },
    done() { return !mPlaying(); },
  };

  const seek = jelly(seekEl, { label: "Перемотка", min: 0, max: Math.max(1, M?.dur || 1), value: 0, format: clockStr, keyStep: 5,
    disabled: () => !M?.dur || !!M.live,
    onInput(v) {
      seekHeld = v;
      Motion.add(anim);
    },
    onCancel() {
      seekHeld = null;
      Motion.add(anim);
    },
    onChange(v) {
      seekHeld = null;
      if (!M?.dur || M.live) return;
      M.pos = v;
      mAt = Date.now();
      Motion.add(anim);
      void music({ action: "seek", sec: Math.round(v) });
    },
  });
  const unsubscribe = subscribeMusic((state) => {
    onMusic(state);
    Motion.add(anim);
  });
  return () => {
    unsubscribe();
    Motion.remove(anim);
    seek.destroy();
  };
}

// Громкость общая для обеих страниц. Частые нажатия объединяются в один запрос.
const volumeListeners = new Set();
let pendingVolume = null;
let volumeSending = false;

// Громкость колонки в процентах 0..100 (шаг 5).
function volumeLevel() {
  const known = S.speaker.volume_pct ?? (S.speaker.volume >= 0 ? S.speaker.volume * 10 : null);
  const level = pendingVolume?.percent ?? known;
  return typeof level === "number" && level >= 0 ? level : null;
}

export function mountVolume(element, onLevel) {
  let previewing = false;
  const slider = jelly(element, { label: "Громкость колонки", min: 0, max: 100, step: 5, value: volumeLevel() ?? 50,
    format: (value) => value + "%",
    onInput(level) {
      previewing = true;
      onLevel(level);
      setVolume(level);
    },
    onChange(level) {
      previewing = false;
      setVolume(level);
      refreshVolume();
    },
  });
  function update(level) {
    if (previewing || slider.dragging) return;
    onLevel(level);
    if (level !== null) slider.set(level, true);
  }
  update(volumeLevel());
  volumeListeners.add(update);
  return () => {
    volumeListeners.delete(update);
    slider.destroy();
  };
}

export function refreshVolume() {
  const level = volumeLevel();
  for (const listener of volumeListeners) listener(level);
}

export function setVolume(percent, button = false) {
  if (percent === volumeLevel()) return;
  pendingVolume = { percent, button };
  refreshVolume();
  if (!volumeSending) void sendVolume();
}

// Первый шаг отправляем сразу. Пока колонка отвечает, сохраняем только последнюю позицию.
async function sendVolume() {
  volumeSending = true;
  try {
    while (pendingVolume) {
      const request = pendingVolume;
      try {
        const result = await api("POST", "/api/speaker/volume", request);
        S.speaker.volume = result.volume;
        S.speaker.volume_pct = result.percent ?? result.volume * 10;
      } catch (error) {
        if (pendingVolume === request) toast(error.message, true);
      }
      if (pendingVolume === request) pendingVolume = null;
    }
  } finally {
    volumeSending = false;
    refreshVolume();
  }
}

export async function music(body, btn) {
  return Boolean(await musicWithReply(body, btn));
}

export async function musicWithReply(body, btn) {
  const revision = ++musicRevision;
  musicWrites++;
  try {
    let state;
    await act(btn, async () => { state = await api("POST", "/api/music", body); });
    if (!state) return null;
    if (revision === musicRevision) acceptMusic(state);
    return state;
  } finally {
    musicWrites--;
  }
}

// Publish the order on pointer-up, before awaiting the speaker. music() already
// invalidates pending reads and ignores replies superseded by another action.
export async function moveQueue({ source, index, to, expected, target }) {
  const before = M;
  if (!before?.can_reorder || before.source !== source ||
      before.next[index]?.ID !== expected || before.next[to]?.ID !== target) {
    toast("Очередь уже изменилась. Выберите трек ещё раз.", true);
    return false;
  }
  const next = before.next.slice();
  next.splice(to, 0, ...next.splice(index, 1));
  const pending = { ...before, next };
  M = pending;
  renderMusic();
  const ok = await music({ action: "queue_move", source, index, to, expected, target });
  if (!ok && M === pending) {
    M = before;
    renderMusic();
    void musicData();
  }
  return ok;
}

export async function playMusicAction(body) {
  const before = M;
  const source = typeof body?.source === "string" ? body.source.trim() : "";
  const resolvedName =
    before?.sources?.find((s) => s.id === source)?.name ||
    (source === "youtube" ? "YouTube" : source === "yandex-music" ? "Яндекс Музыка" : before?.source_name);
  const loading = {
    ...before,
    loading: true,
    ...(source ? { source, source_name: resolvedName } : {}),
  };
  M = loading;
  renderMusic();
  const ok = await music(body);
  if (!ok && M === loading) {
    M = before || { loading: false };
    renderMusic();
  }
  return ok;
}

export async function playMusicQuery(query, source = "") {
  return playMusicAction(source ? { action: "play", query, source } : { action: "play", query });
}

export function youtubeLibrary(refresh = false, offset = 0, limit = 50) {
  const params = new URLSearchParams({ offset: String(offset), limit: String(limit) });
  if (refresh) params.set("refresh", "1");
  return api("GET", `/api/youtube/library?${params}`);
}

/** Медиатека музыкального плагина (Яндекс Музыка и др.): плейлисты. */
export async function musicLibrary(source, refresh = false) {
  const params = new URLSearchParams({ source });
  if (refresh) params.set("refresh", "1");
  const data = await api("GET", `/api/music/library?${params}`);
  const value = data?.value ?? data;
  return { ...value,
    playlists: mediaList(value?.playlists ?? value?.items ?? value, source),
    albums: mediaList(value?.albums, source), artists: mediaList(value?.artists, source) };
}

/** Треки плейлиста музыкального плагина. */
export async function musicPlaylistItems(source, id, refresh = false, page = null) {
  const params = new URLSearchParams({ source });
  if (page) { params.set("offset", String(page.offset)); params.set("limit", String(page.limit)); }
  if (refresh) params.set("refresh", "1");
  const data = await api("GET", `/api/music/playlist/${encodeURIComponent(id)}?${params}`);
  const value = data?.value ?? data;
  return { ...value, tracks: mediaList(value?.tracks ?? value?.items ?? value, source) };
}

export function youtubePlaylistItems(id, refresh = false, offset = 0, limit = 50) {
  const cleanId = String(id || "").trim().replace(/^VL(?=[A-Za-z0-9_-]{2,})/, "");
  const params = new URLSearchParams({ offset: String(offset), limit: String(limit) });
  if (refresh) params.set("refresh", "1");
  return api("GET", `/api/youtube/playlist/${encodeURIComponent(cleanId)}?${params}`);
}

export async function musicSearch({
  source = "",
  q = "",
  type = "",
  sort = "relevance",
  date = "",
  duration = "",
  live = false,
  hd = false,
  subtitles = false,
  params: chipParams = "",
  continuation = "",
} = {}, { signal } = {}) {
  const params = new URLSearchParams();
  if (source) params.set("source", source);
  params.set("q", String(q || "").trim());
  if (type) params.set("type", type);
  if (sort) params.set("sort", sort);
  if (date) params.set("date", date);
  if (duration && type !== "playlist") params.set("duration", duration);
  if (live && type !== "playlist") params.set("live", "1");
  if (hd && type !== "playlist") params.set("hd", "1");
  if (subtitles && type !== "playlist") params.set("subtitles", "1");
  if (chipParams) params.set("params", chipParams);
  if (continuation) params.set("continuation", continuation);
  const data = await api("GET", `/api/music/search?${params.toString()}`, undefined, { signal });
  const result = data?.value ?? data;
  const songs = source === "youtube" && type === "music";
  if (songs && result?.music_only !== true) {
    throw new Error("Для поиска по трекам обновите плагин YouTube до версии 1.1.16 или новее.");
  }
  const items = mediaList(result?.items ?? result?.tracks ?? result, source);
  return {
    ...data,
    items: songs ? items.filter((item) => item.kind === "track" && !item.is_short) : items,
    continuation: typeof result?.continuation === "string" ? result.continuation : "",
    chips: Array.isArray(result?.chips) ? result.chips : [],
    correction: result?.correction ?? null,
    blurred: Boolean(result?.blurred),
  };
}

export async function musicSuggest({ source = "youtube", q = "" } = {}, { signal } = {}) {
  const clean = String(q || "").trim();
  if (!clean) return [];
  const params = new URLSearchParams();
  if (source) params.set("source", source);
  params.set("q", clean);
  try {
    const data = await api("GET", `/api/music/suggest?${params.toString()}`, undefined, { signal });
    const list = data?.suggestions ?? data?.value?.suggestions;
    return Array.isArray(list) ? list.filter((s) => typeof s === "string" && s.trim()) : [];
  } catch {
    return [];
  }
}

export function youtubeSearch({
  q,
  type = "video",
  sort = "relevance",
  date = "",
  duration = "",
  live = false,
  hd = false,
  subtitles = false,
  params = "",
  continuation = "",
} = {}, { signal } = {}) {
  return musicSearch({ source: "youtube", q, type, sort, date, duration, live, hd, subtitles, params, continuation }, { signal });
}

// History can contain tracks from several providers with identical IDs.
export function providerLikes(state, source) {
  if (!source) return null;
  if (state?.source === source && state.can_like) return (state.liked_ids || []).map(String);
  return state?.sources?.find(item => item.id === source)?.likes?.ids?.map(String) ?? null;
}

export async function setMusicLike(source, id, liked, track = null, btn = null) {
  if (!source || source === "youtube") {
    return setYoutubeLike(id, liked, track, btn);
  }
  const ok = await music({
    action: liked ? "like" : "unlike",
    source,
    id: id || "",
    title: track?.Title || "",
    author: track?.Author || "",
  }, btn);
  if (ok) toast(liked ? "Лайк поставлен" : "Лайк убран");
  return ok ? { id, liked: Boolean(liked) } : null;
}

export async function setYoutubeLike(id, liked, track = null, btn = null) {
  let result = null;
  await act(btn, async () => {
    const res = await api("POST", "/api/youtube/like", {
      id: id || "",
      liked: typeof liked === "boolean" ? liked : undefined,
      title: track?.Title || "",
      author: track?.Author || "",
    });
    const targetId = res?.id || id;
    const nextLiked = typeof res?.liked === "boolean" ? res.liked : Boolean(liked);
    if (targetId) {
      if (nextLiked) likedIds.add(targetId);
      else likedIds.delete(targetId);
    }
    if (res?.music) acceptMusic(res.music);
    notifyLikes({ id: targetId, liked: nextLiked, track: res?.track || track });
    toast(nextLiked ? "Лайк поставлен" : "Лайк убран");
    result = res;
  });
  return result;
}

export function artOf(track, big, state = M) {
  if (track?.Art || track?.art || track?.Thumb) return track.Art || track.art || track.Thumb;
  if (!track?.ID) return state?.cover || "";
  if (state?.source && state.source !== "youtube") return state.cover || "";
  return `https://i.ytimg.com/vi/${encodeURIComponent(track.ID)}/${big ? "maxresdefault" : "mqdefault"}.jpg`;
}

export function musicLink(state = M) {
  const url = state?.link || state?.track?.Url || state?.track?.url;
  if (url) return url;
  if ((!state?.source || state.source === "youtube") && state?.track?.ID) {
    return `https://youtu.be/${encodeURIComponent(state.track.ID)}`;
  }
  return "";
}
