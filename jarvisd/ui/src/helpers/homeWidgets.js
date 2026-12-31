// Общая логика виджетов главной страницы для Home.svelte и настроек в /themes.
import { COLS, MAX_H, clamp } from "./homeGrid.js";

export const MAX_ROW = 120;

export const BUILTIN_WIDGETS = [
  { id: "metrics", title: "Метрики колонки", description: "Температура, память, хранилище, процессор и Wi-Fi", defaultW: 12, defaultH: 2 },
  { id: "chat", title: "Чат с ассистентом", description: "Переписка и голосовой ввод", defaultW: 8, defaultH: 7 },
  { id: "player", title: "Плеер", description: "Музыка, громкость и выбор колонок", defaultW: 4, defaultH: 4 },
  { id: "schedule", title: "Расписание", description: "Будильники, таймеры и напоминания", defaultW: 4, defaultH: 3 },
  { id: "logs", title: "Журнал", description: "Последние события колонки", defaultW: 12, defaultH: 3 },
  { id: "clock", title: "Часы", description: "Время и дата крупно", defaultW: 4, defaultH: 3 },
  { id: "weather", title: "Погода", description: "Текущая погода и прогноз", defaultW: 4, defaultH: 4 },
  { id: "smart_home", title: "Умный дом", description: "Быстрые переключатели устройств", defaultW: 6, defaultH: 4 },
  { id: "notes", title: "Заметки", description: "Короткий список дел и заметок", defaultW: 6, defaultH: 4 },
];

export const DEFAULT_PLACEMENTS = [
  { id: "metrics", kind: "builtin", enabled: true, size: "full", col: 1, row: 1, w: 12, h: 2 },
  { id: "chat", kind: "builtin", enabled: true, size: "lg", col: 1, row: 3, w: 8, h: 7 },
  { id: "player", kind: "builtin", enabled: true, size: "sm", col: 9, row: 3, w: 4, h: 4 },
  { id: "schedule", kind: "builtin", enabled: true, size: "sm", col: 9, row: 7, w: 4, h: 3 },
  { id: "logs", kind: "builtin", enabled: true, size: "full", col: 1, row: 10, w: 12, h: 3 },
];

export const DEFAULT_MOBILE_PLACEMENTS = [
  { id: "player", kind: "builtin", enabled: true, size: "full", col: 1, row: 1, w: 12, h: 4 },
  { id: "schedule", kind: "builtin", enabled: true, size: "full", col: 1, row: 5, w: 12, h: 3 },
  { id: "chat", kind: "builtin", enabled: true, size: "full", col: 1, row: 8, w: 12, h: 6 },
  { id: "logs", kind: "builtin", enabled: true, size: "full", col: 1, row: 14, w: 12, h: 3 },
  { id: "metrics", kind: "builtin", enabled: true, size: "full", col: 1, row: 17, w: 12, h: 4 },
];

export const SIZE_TO_W = { sm: 4, md: 6, lg: 8, full: 12 };
export const HEIGHT_TO_H = { sm: 3, md: 5, lg: 7, xl: 9 };

export const wToSize = (w) => (w <= 4 ? "sm" : w <= 6 ? "md" : w <= 9 ? "lg" : "full");

export const defaultDims = (w) => {
  const def = BUILTIN_WIDGETS.find((b) => b.id === w.id);
  return {
    w: clamp(Number(w.w) || SIZE_TO_W[w.size] || def?.defaultW || 6, 3, COLS),
    h: clamp(Number(w.h) || HEIGHT_TO_H[w.height] || def?.defaultH || 4, 2, MAX_H),
  };
};

export function overlaps(a, b) {
  return a.col < b.col + b.w && a.col + a.w > b.col && a.row < b.row + b.h && a.row + a.h > b.row;
}

export function findFreeSpot(placed, w, h, startRow = 1) {
  for (let r = Math.max(1, startRow); r <= MAX_ROW; r++) {
    for (let c = 1; c <= COLS - w + 1; c++) {
      const cand = { col: c, row: r, w, h };
      if (!placed.some((p) => overlaps(p, cand))) return { col: c, row: r };
    }
  }
  const maxR = placed.reduce((m, p) => Math.max(m, p.row + p.h), 1);
  return { col: 1, row: clamp(maxR, 1, MAX_ROW) };
}

export function resolveCollisions(list, anchorId) {
  const items = list.map((x) => ({ ...x }));
  const anchor = anchorId ? items.find((x) => x.id === anchorId) : null;
  for (let pass = 0; pass < 16; pass++) {
    let moved = false;
    if (anchor) {
      for (const other of items) {
        if (other.id === anchor.id) continue;
        if (overlaps(anchor, other)) {
          other.row = clamp(anchor.row + anchor.h, 1, MAX_ROW);
          moved = true;
        }
      }
    }
    items.sort((a, b) => (a.row - b.row) || (a.col - b.col));
    for (let i = 0; i < items.length; i++) {
      for (let j = i + 1; j < items.length; j++) {
        if (overlaps(items[i], items[j])) {
          const mover = items[j].id === anchorId ? items[i] : items[j];
          const blocker = mover === items[j] ? items[i] : items[j];
          mover.row = clamp(blocker.row + blocker.h, 1, MAX_ROW);
          moved = true;
        }
      }
    }
    if (!moved) break;
  }
  return items.sort((a, b) => (a.row - b.row) || (a.col - b.col));
}

export function normalizePlacements(raw) {
  const out = [];
  for (const item of raw || []) {
    const dims = defaultDims(item);
    let col = Number(item.col) || 0;
    let row = Number(item.row) || 0;
    if (col >= 1 && row >= 1) {
      col = clamp(col, 1, COLS - dims.w + 1);
      row = clamp(row, 1, MAX_ROW);
    } else {
      const spot = findFreeSpot(out, dims.w, dims.h);
      col = spot.col;
      row = spot.row;
    }
    out.push({ ...item, col, row, w: dims.w, h: dims.h, size: wToSize(dims.w) });
  }
  return resolveCollisions(out, null);
}

export function reflowColumns(list, cols) {
  const span = cols === 2 ? 6 : cols === 3 ? 4 : 0;
  if (!span) {
    return normalizePlacements(
      DEFAULT_PLACEMENTS.filter((d) => list.some((x) => x.id === d.id))
        .concat(list.filter((x) => !DEFAULT_PLACEMENTS.some((d) => d.id === x.id)).map((x) => ({ ...x, col: 0, row: 0 }))),
    );
  }
  const placed = [];
  for (const item of list) {
    const w = item.id === "metrics" ? 12 : span;
    const h = defaultDims(item).h;
    const spot = findFreeSpot(placed, w, h);
    placed.push({ ...item, col: spot.col, row: spot.row, w, h, size: wToSize(w) });
  }
  return placed;
}

export function serializePlacements(list, forMobile) {
  return list.map((w, idx) => ({
    ...w,
    size: forMobile ? "full" : wToSize(w.w || 6),
    col: forMobile ? 1 : clamp(w.col || 1, 1, COLS),
    row: forMobile ? idx + 1 : clamp(w.row || 1, 1, MAX_ROW),
    w: forMobile ? 12 : clamp(w.w || 6, 3, COLS),
    h: clamp(w.h || 4, 2, MAX_H),
  }));
}

export function toggleWidgetInList(list, id, { mobile = false, plugin = null } = {}) {
  const exists = list.some((w) => w.id === id);
  if (exists) {
    return list.filter((w) => w.id !== id);
  }
  if (plugin) {
    const w = mobile ? 12 : (SIZE_TO_W[plugin.default_size] || 6);
    const h = 4;
    if (mobile) {
      return [...list, { id: plugin.id, kind: "plugin", plugin_id: plugin.plugin_id, enabled: true, size: "full", col: 1, row: list.length + 1, w: 12, h }];
    }
    const spot = findFreeSpot(list, w, h);
    return [...list, { id: plugin.id, kind: "plugin", plugin_id: plugin.plugin_id, enabled: true, size: wToSize(w), col: spot.col, row: spot.row, w, h }];
  }
  const def = BUILTIN_WIDGETS.find((b) => b.id === id);
  if (!def) return list;
  if (mobile) {
    return [...list, { id: def.id, kind: "builtin", enabled: true, size: "full", col: 1, row: list.length + 1, w: 12, h: def.defaultH }];
  }
  const spot = findFreeSpot(list, def.defaultW, def.defaultH);
  return [...list, { id: def.id, kind: "builtin", enabled: true, size: wToSize(def.defaultW), col: spot.col, row: spot.row, w: def.defaultW, h: def.defaultH }];
}

export function moveWidgetInList(list, idx, delta, mobile = false) {
  const next = idx + delta;
  if (next < 0 || next >= list.length) return list;
  const copy = [...list];
  if (mobile) {
    [copy[idx], copy[next]] = [copy[next], copy[idx]];
    return copy;
  }
  const a = copy[idx];
  const b = copy[next];
  copy[idx] = { ...b, col: a.col, row: a.row };
  copy[next] = { ...a, col: b.col, row: b.row };
  return resolveCollisions(copy, a.id);
}
