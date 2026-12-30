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

// Цвета, которые обычно считаются сами, но которые можно задать и вручную.
export const EXTRA_COLORS = [
  ["--raise", "Кнопки"], ["--line", "Рамки"], ["--acc-ink", "Ссылки и выделение"],
  ["--ok", "Успех"], ["--warn", "Внимание"], ["--bad", "Ошибка"],
];

export function mix(a, b, share) {
  const part = (hex, i) => parseInt(hex.slice(1 + i * 2, 3 + i * 2), 16);
  return "#" + [0, 1, 2].map((i) => Math.round(part(a, i) * share + part(b, i) * (1 - share)).toString(16).padStart(2, "0")).join("");
}

/** Какой оттенок получится сам: показываем его в редакторе, пока цвет не задан. */
export function autoColor(key, colors, scheme) {
  const light = scheme === "light";
  return {
    "--raise": mix(colors["--fg"], colors["--card"], 0.07), "--line": mix(colors["--fg"], colors["--card"], 0.13),
    "--acc-ink": mix(colors["--acc"], light ? "#000000" : "#ffffff", 0.62),
    "--ok": light ? "#157a3c" : "#4ccf86", "--warn": light ? "#9c4b07" : "#e2a336", "--bad": light ? "#c52222" : "#ff8a80",
  }[key];
}

/** Заданные вручную дополнительные цвета темы. */
export function extraColors(vars) {
  return Object.fromEntries(EXTRA_COLORS.map(([key]) => [key, hexOr(vars?.[key], "")]).filter(([, value]) => value));
}

/** Переменные темы для сохранения: свои оттенки остаются, пока не поменяли цвет, от которого они зависят.
    `extra` — дополнительные цвета из редактора: убранный там цвет снова считается сам. */
export function themeVars(original, colors, radius, extra = null) {
  const before = original?.vars || {};
  const kept = {};
  for (const [key, value] of Object.entries(before)) {
    if (key in colors || key === "--radius") continue;
    if (extra && EXTRA_COLORS.some(([name]) => name === key) && hexOr(value, "")) continue;
    const sources = FOLLOWS[key] || [];
    if (sources.every((source) => hexOr(before[source], "") === colors[source])) kept[key] = value;
  }
  // Рамки карточек рисует --soft-line.
  const own = extra?.["--line"] && extra["--line"] !== hexOr(before["--line"], "") ? { "--soft-line": extra["--line"] } : {};
  return { ...kept, ...colors, ...extra, ...own, "--radius": `${radius}px` };
}

function toHsl(hex) {
  const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255);
  const max = Math.max(r, g, b), min = Math.min(r, g, b), d = max - min, l = (max + min) / 2;
  if (!d) return [0, 0, l];
  const h = max === r ? ((g - b) / d + 6) % 6 : max === g ? (b - r) / d + 2 : (r - g) / d + 4;
  return [h * 60, d / (1 - Math.abs(2 * l - 1)), l];
}

export function fromHsl(h, s, l) {
  const a = s * Math.min(l, 1 - l);
  const channel = (n) => {
    const k = (n + h / 30) % 12;
    return Math.round((l - a * Math.max(-1, Math.min(k - 3, 9 - k, 1))) * 255).toString(16).padStart(2, "0");
  };
  return `#${channel(0)}${channel(8)}${channel(4)}`;
}

/** Вся палитра из одного цвета: фон и текст того же оттенка, текст читается всегда. */
export function paletteFrom(accent, scheme) {
  const [h, s, l] = toHsl(accent);
  const tint = Math.min(s, 0.3), light = scheme === "light";
  const tone = (share, lightness) => fromHsl(h, tint * share, lightness);
  const card = light ? "#ffffff" : tone(0.8, 0.13);
  // Акцент не должен сливаться с карточкой.
  let level = l;
  while (contrast(fromHsl(h, s, level), card) < 3.2 && level > 0.05 && level < 0.95) level += light ? -0.02 : 0.02;
  return light ? {
    "--bg0": tone(1, 0.95), "--bg": tone(0.8, 0.97), "--card": card, "--side-bg": tone(0.8, 0.975),
    "--chat-bg": tone(1, 0.94), "--fg": tone(0.9, 0.11), "--fg2": tone(0.5, 0.34), "--acc": fromHsl(h, s, level),
  } : {
    "--bg0": tone(1, 0.075), "--bg": tone(0.9, 0.09), "--card": card, "--side-bg": tone(0.9, 0.085),
    "--chat-bg": tone(0.9, 0.1), "--fg": tone(0.6, 0.96), "--fg2": tone(0.4, 0.71), "--acc": fromHsl(h, s, level),
  };
}

/** Самый заметный цвет картинки: RGBA подряд, как у canvas. Серая картинка — пусто. */
export function accentOf(pixels) {
  const bins = Array.from({ length: 24 }, () => ({ weight: 0, r: 0, g: 0, b: 0 }));
  for (let i = 0; i + 3 < pixels.length; i += 4) {
    if (pixels[i + 3] < 128) continue;
    const [r, g, b] = pixels.slice(i, i + 3);
    const max = Math.max(r, g, b), min = Math.min(r, g, b);
    if (max < 50 || max - min < 40) continue;
    const [h] = toHsl("#" + [r, g, b].map((v) => v.toString(16).padStart(2, "0")).join(""));
    const weight = (max - min) / 255 * (max / 255), bin = bins[Math.floor(h / 15) % 24];
    bin.weight += weight; bin.r += r * weight; bin.g += g * weight; bin.b += b * weight;
  }
  const best = bins.reduce((a, b) => (b.weight > a.weight ? b : a));
  if (best.weight < 1) return "";
  return "#" + [best.r, best.g, best.b].map((v) => Math.round(v / best.weight).toString(16).padStart(2, "0")).join("");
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
