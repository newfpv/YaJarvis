// Цвета редактора тем. Остальные оттенки сервер выводит из этих (derived_vars в panel.rs).
export const SCHEME_COLORS = {
  dark: {
    "--bg0": "#121218", "--bg": "#14141a", "--card": "#1b1b22", "--side-bg": "#15151a",
    "--chat-bg": "#15151b", "--fg": "#f7f5f4", "--fg2": "#b0afb9", "--acc": "#ff8c43",
  },
  light: {
    "--bg0": "#eef1f6", "--bg": "#f5f7fb", "--card": "#ffffff", "--side-bg": "#f8f9fc",
    "--chat-bg": "#f1f4f9", "--fg": "#14161f", "--fg2": "#4d5364", "--acc": "#e56a1c",
  },
};

// Какие оттенки перестают подходить, когда меняют цвет-источник.
const FOLLOWS = {
  "--raise": ["--card", "--fg"], "--raise2": ["--card", "--fg"],
  "--line": ["--card", "--fg"], "--line2": ["--card", "--fg"], "--line3": ["--card", "--fg"],
  "--soft": ["--card"], "--soft-line": ["--fg"], "--ink2": ["--fg"], "--fg3": ["--fg2", "--card"],
  "--acc-soft": ["--acc", "--card"], "--acc-ink": ["--acc", "--card"], "--on-acc": ["--acc"], "--bg-glow": ["--acc"],
  "--ok": ["--card"], "--ok-soft": ["--card"], "--warn": ["--card"], "--bad": ["--card"], "--bad-soft": ["--card"],
};

export const hexOr = (value, fallback) => (/^#[0-9a-f]{6}$/i.test(String(value || "").trim()) ? value.trim().toLowerCase() : fallback);

export function schemeColors(vars, scheme) {
  const defaults = SCHEME_COLORS[scheme === "light" ? "light" : "dark"];
  return Object.fromEntries(Object.keys(defaults).map((key) => [key, hexOr(vars?.[key], defaults[key])]));
}

/** Переменные темы для сохранения: свои оттенки остаются, пока не поменяли цвет, от которого они зависят. */
export function themeVars(original, colors, radius) {
  const before = original?.vars || {};
  const kept = {};
  for (const [key, value] of Object.entries(before)) {
    if (key in colors || key === "--radius") continue;
    const sources = FOLLOWS[key] || [];
    if (sources.every((source) => hexOr(before[source], "") === colors[source])) kept[key] = value;
  }
  return { ...kept, ...colors, "--radius": `${radius}px` };
}

function luminance(hex) {
  const channel = (start) => {
    const value = parseInt(hex.slice(start, start + 2), 16) / 255;
    return value <= 0.03928 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5);
}

export function contrast(a, b) {
  const [high, low] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (high + 0.05) / (low + 0.05);
}

/** Чем плоха палитра: текст, который не прочитать на своём фоне. */
export function unreadable(colors) {
  const pairs = [
    ["--fg", "--card", "Основной текст на карточках"], ["--fg", "--bg0", "Основной текст на фоне страницы"],
    ["--fg2", "--card", "Вторичный текст на карточках"], ["--fg2", "--side-bg", "Вторичный текст в меню"],
  ];
  return pairs.filter(([text, back]) => contrast(colors[text], colors[back]) < 4.5).map(([, , label]) => label);
}

/** Смена схемы: тёмный фон в светлой теме не прочитать, поэтому меняем палитру, сохраняя акцент. */
export function switchScheme(colors, scheme) {
  const isLight = luminance(colors["--bg0"]) > 0.35;
  if (isLight === (scheme === "light")) return colors;
  return { ...SCHEME_COLORS[scheme === "light" ? "light" : "dark"], "--acc": colors["--acc"] };
}
