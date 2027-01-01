import { api } from "#helpers/core.js";
import { mergeFields } from "#helpers/pluginOptions.js";
export { optionList } from "#helpers/pluginOptions.js";

/** Живая страница плагина: спрашивает его при открытии, после каждой правки полей, после действия и по `refresh_s`. */
export function livePage(installed, draft) {
  let view = $state.raw(null);
  let error = $state("");
  let values = $state.raw({});
  let timer = 0;
  let tick = 0;
  let turn = 0;
  let busy = false;
  let again = false;
  let stopped = false;
  let asked = "";
  let before = {};

  const url = () => `/api/plugins/${encodeURIComponent(installed().id)}/page`;
  const live = () => !stopped && installed()?.live_page && installed().running;
  function editable(data) {
    const keys = new Set((installed().settings || []).filter((f) => f.type !== "password" && !f.readonly).map((f) => f.key));
    return Object.fromEntries(Object.entries(data).filter(([key]) => keys.has(key)));
  }
  function current() {
    return editable($state.snapshot(draft()));
  }
  /** `quiet` — обновление без правки: значения не трогаем, иначе затёрли бы то, что человек сейчас печатает. */
  function show(page, quiet) {
    view = page;
    if (quiet) return;
    values = editable(Object.fromEntries(Object.entries(page?.fields || {}).filter(([, f]) => "value" in f).map(([key, f]) => [key, f.value])));
    // Свою же подстановку назад не спрашиваем, иначе плагин и панель ходили бы по кругу.
    before = { ...current(), ...values };
    asked = JSON.stringify([before, installed().values]);
  }

  /** Следующее обновление по таймеру, если плагин его просил. На скрытой вкладке и у выключенного плагина не спрашиваем. */
  function arm() {
    clearTimeout(tick);
    const every = Number(view?.refresh_s);
    if (every > 0) tick = setTimeout(() => (document.hidden || timer || busy || !live() ? arm() : load("", true)), every * 1000);
  }

  async function load(changed, quiet = false) {
    const mine = ++turn;
    busy = true;
    try {
      const page = await api("POST", url(), { values: current(), changed });
      if (mine !== turn) return;
      show(page, quiet);
      error = "";
    } catch (e) {
      if (mine === turn) error = e.message;
    } finally {
      if (mine === turn) {
        busy = false;
        if (again && live()) { again = false; load("", true); } else arm();
      }
    }
  }

  return {
    get error() { return error; },
    get values() { return values; },
    // При фоновом обновлении меняются только показания, пользовательская правка сохраняется.
    readonlyValue: (key) => view?.fields?.[key]?.value,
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
      timer = setTimeout(() => { timer = 0; load(first ? "" : changed); }, first ? 0 : 350);
    },
    /** Действие плагина закончилось: подписи и подсказки могли поменяться. */
    refresh() {
      if (!live() || timer) return;
      if (busy) again = true;
      else load("", true);
    },
    stop() { stopped = true; clearTimeout(timer); clearTimeout(tick); turn++; },
  };
}
