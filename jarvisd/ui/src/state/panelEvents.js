const types = ["snapshot", "volume_changed", "track_changed", "source_changed",
  "playback_changed", "position_changed", "queue_changed"];

function valid(data) {
  if (data?.v !== 1 || !Number.isSafeInteger(data.rev) || data.rev < 0) return false;
  const { volume_pct: volume, music } = data;
  if (volume !== null && !(Number.isFinite(volume) && volume >= 0 && volume <= 100)) return false;
  return music === null || (
    typeof music?.source === "string" && typeof music.source_name === "string" &&
    (music.track === null || (typeof music.track?.ID === "string" &&
      typeof music.track.Title === "string" && typeof music.track.Author === "string")) &&
    [music.playing, music.paused, music.loading].every(value => typeof value === "boolean") &&
    [music.pos, music.dur].every(value => Number.isFinite(value) && value >= 0) &&
    Number.isSafeInteger(music.queue_rev) && music.queue_rev >= 0
  );
}

// Одна подписка на сессию App. HTTP остаётся основным до первого снимка.
// Закрываем даже CONNECTING: браузер не повторяет некоторые ошибки (например 404),
// а две параллельные стратегии повтора могли бы открыть два потока.
export function listenPanelEvents(signal, apply, fallback) {
  if (signal.aborted || typeof EventSource === "undefined") return;
  let source;
  let timer;
  let delay = 2000;
  let revision;

  function close() {
    clearTimeout(timer);
    source?.close();
    source = undefined;
    if (revision !== undefined) fallback();
    revision = undefined;
  }

  function retry() {
    close();
    timer = setTimeout(connect, delay);
    delay = Math.min(delay * 2, 30000);
  }

  function connect() {
    if (source || signal.aborted || document.hidden) return;
    clearTimeout(timer);
    try {
      source = new EventSource("/api/events");
    } catch {
      retry();
      return;
    }
    const current = source;
    timer = setTimeout(retry, 8000);
    current.onerror = () => { if (current === source) retry(); };
    for (const type of types) current.addEventListener(type, event => {
      if (current !== source || signal.aborted) return;
      let data;
      try { data = JSON.parse(event.data); } catch { return retry(); }
      if (!valid(data)) return retry();
      if (revision === undefined && type !== "snapshot") return;
      if (revision !== undefined && data.rev <= revision) return;
      clearTimeout(timer);
      delay = 2000;
      revision = data.rev;
      apply(data, type);
    });
  }

  signal.addEventListener("abort", close, { once: true });
  document.addEventListener("visibilitychange", () => document.hidden ? close() : connect(), { signal });
  window.addEventListener("pagehide", close, { signal });
  window.addEventListener("pageshow", connect, { signal });
  window.addEventListener("online", connect, { signal });
  connect();
}
