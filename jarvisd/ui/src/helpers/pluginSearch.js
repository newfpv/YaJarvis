// Поиск по каталогу плагинов: регистр и Unicode-формы не должны влиять на результат.
export const normalizePluginSearch = (value) => String(value ?? "")
  .normalize("NFKC")
  // Верхний регистр перед нижним сворачивает и многобуквенные пары вроде «ß» → «ss».
  .toUpperCase()
  .toLowerCase()
  .replaceAll("ё", "е");

export function matchesPlugin(plugin, query) {
  const words = normalizePluginSearch(query).split(/\s+/).filter(Boolean);
  const text = normalizePluginSearch([plugin?.name, plugin?.about, plugin?.x?.author, plugin?.x?.id].join(" "));
  return words.every((word) => text.includes(word));
}
