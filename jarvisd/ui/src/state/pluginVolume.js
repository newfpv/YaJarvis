import { api, toast } from "#helpers/core.js";

let controls = [];
const subscribers = new Set();
let inflightRefresh = null;
let revision = 0;
const pending = new Map();

function notify() {
  const snapshot = controls.slice();
  for (const fn of subscribers) fn(snapshot);
}

export function pluginVolumeControls() {
  return controls;
}

export function subscribePluginVolume(fn) {
  subscribers.add(fn);
  fn(controls.slice());
  return () => { subscribers.delete(fn); };
}

export function hasPluginVolumeSubscribers() {
  return subscribers.size > 0;
}

export async function refreshPluginVolume() {
  if (inflightRefresh) {
    await inflightRefresh;
    return;
  }
  const run = async () => {
    for (;;) {
      const rev = revision;
      try {
        const r = await api("GET", "/api/panel/volume");
        if (rev !== revision) continue;
        controls = Array.isArray(r?.controls) ? r.controls : [];
        notify();
      } catch {
        // keep the last list on error; retry if a POST changed state during this fetch
        if (rev !== revision) continue;
      }
      break;
    }
  };
  inflightRefresh = run().finally(() => { inflightRefresh = null; });
  return inflightRefresh;
}

export async function setPluginVolume(plugin, id, value) {
  const key = `${plugin}\0${id}`;
  const cur = pending.get(key);
  if (cur?.inflight) {
    cur.next = value;
    if (!cur.nextPromise) {
      cur.nextPromise = new Promise((resolve) => { cur.resolveNext = resolve; });
    }
    return cur.nextPromise;
  }

  const entry = { inflight: true, next: undefined, nextPromise: null, resolveNext: null };
  pending.set(key, entry);
  let current = value;
  let currentResolve = null;
  try {
    for (;;) {
      try {
        const r = await api("POST", "/api/panel/volume", { plugin, id, value: current });
        if (Array.isArray(r?.controls)) {
          controls = r.controls;
          revision++;
          notify();
        }
      } catch (e) {
        try { toast(e?.message || String(e), true); } catch { /* no DOM in tests */ }
      }
      if (currentResolve) {
        currentResolve();
        currentResolve = null;
      }
      if (entry.next === undefined) break;
      current = entry.next;
      currentResolve = entry.resolveNext;
      entry.next = undefined;
      entry.nextPromise = null;
      entry.resolveNext = null;
    }
  } finally {
    pending.delete(key);
  }
  await refreshPluginVolume();
}
