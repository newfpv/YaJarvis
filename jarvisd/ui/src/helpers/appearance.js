// Browser-local presentation preferences. Never store device or account configuration here.
export const appearanceKey = "yajarvis.appearance.v1";
export const widgets = [
  ["metrics", "Состояние колонки"],
  ["chat", "Переписка с ассистентом"],
  ["player", "Плеер"],
  ["agenda", "Расписание"],
  ["logs", "Логи"],
];
export const palettes = [
  ["orange", "Оранжевый"], ["blue", "Синий"], ["purple", "Фиолетовый"],
  ["green", "Зелёный"], ["pink", "Розовый"], ["slate", "Серый"],
];

export function defaultAppearance() {
  return {
    version: 1,
    theme: "original",
    palette: "orange",
    density: "comfortable",
    desktop: { order: widgets.map(([id]) => id), widths: { chat: 6, player: 6, agenda: 6, logs: 6 } },
    phone: { order: ["player", "agenda", "chat", "logs", "metrics"] },
  };
}

function normalizeOrder(input, fallback) {
  const result = [];
  if (Array.isArray(input)) {
    for (const id of input) if (fallback.includes(id) && !result.includes(id)) result.push(id);
  }
  for (const id of fallback) if (!result.includes(id)) result.push(id);
  return result;
}

export function normalizeAppearance(value) {
  const defaults = defaultAppearance();
  if (!value || value.version !== 1) return defaults;
  return {
    version: 1,
    theme: value.theme === "meow" ? "meow" : "original",
    palette: palettes.some(([id]) => id === value.palette) ? value.palette : defaults.palette,
    density: value.density === "compact" ? "compact" : "comfortable",
    desktop: {
      order: normalizeOrder(value.desktop?.order, defaults.desktop.order),
      widths: Object.fromEntries(Object.entries(defaults.desktop.widths).map(([id, width]) => [
        id, [4, 6, 12].includes(value.desktop?.widths?.[id]) ? value.desktop.widths[id] : width,
      ])),
    },
    phone: { order: normalizeOrder(value.phone?.order, defaults.phone.order) },
  };
}

export function parseAppearance(raw) {
  try { return normalizeAppearance(JSON.parse(raw)); }
  catch { return defaultAppearance(); }
}

export function moveWidget(order, id, delta) {
  const next = [...order];
  const from = next.indexOf(id);
  const to = from + delta;
  if (from < 0 || ![-1, 1].includes(delta) || to < 0 || to >= next.length) return next;
  [next[from], next[to]] = [next[to], next[from]];
  return next;
}
