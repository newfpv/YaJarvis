// Фильтры каталога плагинов: список и счётчики функций считаются по одним правилам, иначе они разойдутся.

// Что плагин добавляет; список тот же, что в jarvis/core/src/plugins/types.rs.
export const pluginTypes = [
  ["voice", "Разговор голосом"], ["llm", "Нейросеть"], ["tts", "Озвучка ответов"], ["stt", "Распознавание речи"],
  ["music", "Источник музыки"], ["home", "Управление техникой"], ["tools", "Новые команды"], ["widget", "Виджет на главной"],
  ["network", "VPN и сеть"], ["wake", "Слово активации"], ["other", "Другое"],
];

export const typesOf = (x) => x?.types || x?.inst?.types || ["other"];

// Источник, категория и функция; поиск по тексту — отдельно (pluginSearch.js).
export function pluginShown(x, { source = "all", category = "", type = "" } = {}) {
  if (source === "official" && !x.official) return false;
  if (source === "community" && x.official) return false;
  if (source === "installed" && !x.inst) return false;
  if (category && (x.category || "other") !== category) return false;
  return !type || typesOf(x).includes(type);
}

// Функции — второй фильтр: работают и по всему каталогу, и внутри категории.
// Возвращает [id, название, сколько плагинов] для функций, что есть при текущих источнике и категории;
// выбранная остаётся в списке, даже если её там нет, — иначе фильтр нельзя будет снять.
export function availableTypes(plugins, { source = "all", category = "", type = "" } = {}) {
  const shown = (plugins || []).map((plugin) => plugin.x).filter((x) => x && pluginShown(x, { source, category }));
  return pluginTypes
    .map(([id, name]) => [id, name, shown.filter((x) => typesOf(x).includes(id)).length])
    .filter(([id, , count]) => count > 0 || id === type);
}

// Функцию сбрасываем при смене категории, только если в новой её нет.
export const keepType = (plugins, filter) =>
  filter.type && availableTypes(plugins, { ...filter, type: "" }).some(([id]) => id === filter.type) ? filter.type : "";
