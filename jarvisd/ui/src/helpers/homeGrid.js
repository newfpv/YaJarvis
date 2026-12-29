// Размер виджета в редакторе главной: сетка из 12 колонок, строки не ограничены.
export const COLS = 12;
export const MIN_W = 3;
export const MIN_H = 2;
export const MAX_H = 10;

export const clamp = (value, min, max) => Math.max(min, Math.min(max, value));

/** Новое место виджета, если потянуть его за сторону или угол: n, e, s, w, ne, se, sw, nw. */
export function resizeBox(box, side, dCols, dRows) {
  let { col, row, w, h } = box;
  if (side.includes("e")) w = clamp(w + dCols, MIN_W, COLS - col + 1);
  if (side.includes("w")) {
    const right = col + w;
    col = clamp(col + dCols, 1, right - MIN_W);
    w = right - col;
  }
  if (side.includes("s")) h = clamp(h + dRows, MIN_H, MAX_H);
  if (side.includes("n")) {
    const bottom = row + h;
    row = clamp(row + dRows, Math.max(1, bottom - MAX_H), bottom - MIN_H);
    h = bottom - row;
  }
  return { col, row, w, h };
}

const overlaps = (a, b) => a.col < b.col + b.w && b.col < a.col + a.w && a.row < b.row + b.h && b.row < a.row + a.h;

/**
 * Сосед уступает место, как при переносе границы между окнами: сужается с той стороны, откуда на него
 * наехали. Если он стал бы меньше минимума, остаётся как был — его сдвинет вниз resolveCollisions.
 */
export function shrinkNeighbours(list, id, before, after) {
  return list.map((other) => {
    if (other.id === id || !overlaps(after, other)) return other;
    let next = other;
    if (other.col + other.w <= before.col) next = { ...other, w: after.col - other.col };
    else if (other.col >= before.col + before.w) {
      const col = after.col + after.w;
      next = { ...other, col, w: other.col + other.w - col };
    } else if (other.row + other.h <= before.row) next = { ...other, h: after.row - other.row };
    return next.w >= MIN_W && next.h >= MIN_H ? next : other;
  });
}
