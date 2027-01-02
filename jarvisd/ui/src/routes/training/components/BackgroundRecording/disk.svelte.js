import { api, toast } from "#helpers/core.js";

export const backgroundUrl = "/api/train/background";
const cloudUrl = backgroundUrl + "/cloud";
const activationUrl = "https://oauth.yandex.ru/device";

/** Вход в Яндекс Диск: один и тот же для полного вида и для проводника. */
export function yandexDisk(onconnection = () => {}) {
  const controller = new AbortController();
  const { signal } = controller;
  let result = $state.raw(null);
  let pending = $state(false);
  let reading = $state(false);
  let error = $state("");
  let timer;
  let revision = 0;

  function update(next) {
    result = next;
    error = "";
    onconnection(Boolean(next.connected));
  }

  function scheduleRefresh() {
    clearTimeout(timer);
    if (!signal.aborted && (result?.running || result?.login?.code)) timer = setTimeout(refresh, 2500);
  }

  async function refresh() {
    if (pending) return;
    if (reading) {
      scheduleRefresh();
      return;
    }
    const currentRevision = revision;
    reading = true;
    try {
      const next = await api("GET", backgroundUrl, undefined, { signal });
      if (currentRevision === revision) update(next);
    } catch (failure) {
      if (!signal.aborted && currentRevision === revision) error = failure.message;
    } finally {
      reading = false;
      if (currentRevision === revision) scheduleRefresh();
    }
  }

  async function change(method, url, input) {
    if (pending) return false;
    pending = true;
    revision++;
    clearTimeout(timer);
    try {
      update(await api(method, url, input, { signal }));
      return true;
    } catch (failure) {
      if (!signal.aborted) toast(failure.message, true);
      return false;
    } finally {
      pending = false;
      scheduleRefresh();
    }
  }

  return {
    get result() { return result; },
    get pending() { return pending; },
    get reading() { return reading; },
    get error() { return error; },
    /** Адрес, где вводят код. Старые версии плагина его не присылают. */
    get page() {
      try {
        const url = new URL(result?.login?.url || activationUrl);
        if (url.protocol === "https:" && !url.username && !url.password) return url;
      } catch { /* ниже */ }
      return new URL(activationUrl);
    },
    refresh,
    change,
    connect: () => change("PUT", cloudUrl, {}),
    disconnect: () => change("DELETE", cloudUrl),
    stop() {
      controller.abort();
      clearTimeout(timer);
    },
  };
}
