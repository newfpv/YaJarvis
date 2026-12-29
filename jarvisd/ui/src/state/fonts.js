// Шрифт панели: выбор и свои файлы на колонке. Сам шрифт подключает тема (panelTheme.js).
import { api } from "#helpers/core.js";
import { DEFAULT_FONT, GOOGLE_FONTS } from "#helpers/fonts.js";
import { reload } from "#state/panelState.js";

export const loadFonts = () => api("GET", "/api/panel/fonts");

async function change(...request) {
  const res = await api(...request);
  await reload();
  return res;
}
export const addFont = (font) => change("POST", "/api/panel/fonts", font);
export const chooseFont = (font) => change("PUT", "/api/panel/fonts/active", { font });
export const removeFont = (id) => change("DELETE", "/api/panel/fonts/" + encodeURIComponent(id));

export const fontLabel = (font, own = []) => (!font ? DEFAULT_FONT
  : font.startsWith("file:") ? own.find((item) => "file:" + item.id === font)?.name || DEFAULT_FONT : font);

/** Варианты для списка: свои, затем Google Fonts. Выбранный шрифт темы не теряем, даже если его нет в списке. */
export function fontOptions(own, current = "") {
  const options = [
    ...own.map((font) => ({ value: "file:" + font.id, label: font.name + " (свой)" })),
    ...Object.keys(GOOGLE_FONTS).map((name) => ({ value: name, label: name })),
  ];
  if (current && current !== "standard" && !options.some((option) => option.value === current)) options.push({ value: current, label: fontLabel(current, own) });
  return options;
}
