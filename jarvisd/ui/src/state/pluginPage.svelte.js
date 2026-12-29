import { api } from "#helpers/core.js";
import { mergeFields } from "#helpers/pluginOptions.js";
export { optionList } from "#helpers/pluginOptions.js";

/** Живая страница плагина: спрашивает его при открытии и после каждой правки полей. */
export function livePage(installed, draft) {
  let view = $state.raw(null);
  let error = $state("");
  let values = $state.raw({});
  let timer = 0;
  let turn = 0;
  let asked = "";
  let before = {};

  const url = () => `/api/plugins/${encodeURIComponent(installed().id)}/page`;
  /** Пароли плагин знает и так, в запрос они не идут. */
  function current() {
    const secret = new Set((installed().settings || []).filter((f) => f.type === "password").map((f) => f.key));
    return Object.fromEntries(Object.entries($state.snapshot(draft())).filter(([key]) => !secret.has(key)));
  }
  function show(page) {
    view = page;
    values = Object.fromEntries(Object.entries(page?.fields || {}).filter(([, f]) => "value" in f).map(([key, f]) => [key, f.value]));
    // Свою же подстановку назад не спрашиваем, иначе плагин и панель ходили бы по кругу.
    before = { ...current(), ...values };
    asked = JSON.stringify([before, installed().values]);
  }

  async function load(changed) {
    const mine = ++turn;
    try {
      const page = await api("POST", url(), { values: current(), changed });
      if (mine !== turn) return;
      show(page);
      error = "";
    } catch (e) {
      if (mine === turn) error = e.message;
    }
  }

  return {
    get error() { return error; },
    get values() { return values; },
    fields: (declared) => mergeFields(declared, view?.fields),
    /** Поля или сохранённые настройки изменились. Пока человек печатает, ждём паузы. */
    watch(text, saved) {
      const now = current();
      const key = JSON.stringify([now, saved]);
      if (key === asked) return;
      const first = !asked;
      asked = key;
      const changed = Object.keys(now).find((k) => JSON.stringify(now[k]) !== JSON.stringify(before[k])) || "";
      before = now;
      clearTimeout(timer);
      timer = setTimeout(() => load(first ? "" : changed), first ? 0 : 350);
    },
    stop() { clearTimeout(timer); turn++; },
  };
}
