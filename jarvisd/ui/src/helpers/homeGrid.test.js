import assert from "node:assert/strict";
import test from "node:test";
import { resizeBox, shrinkNeighbours } from "./homeGrid.js";

const box = { col: 5, row: 4, w: 4, h: 4 };

test("every side moves only its own edge", () => {
  assert.deepEqual(resizeBox(box, "e", 2, 3), { col: 5, row: 4, w: 6, h: 4 });
  assert.deepEqual(resizeBox(box, "w", -2, 3), { col: 3, row: 4, w: 6, h: 4 });
  assert.deepEqual(resizeBox(box, "n", 2, -1), { col: 5, row: 3, w: 4, h: 5 });
  assert.deepEqual(resizeBox(box, "s", 2, 2), { col: 5, row: 4, w: 4, h: 6 });
  assert.deepEqual(resizeBox(box, "nw", -1, -2), { col: 4, row: 2, w: 5, h: 6 });
  assert.deepEqual(resizeBox(box, "se", 1, 1), { col: 5, row: 4, w: 5, h: 5 });
});

test("a widget never leaves the grid or gets smaller than the minimum", () => {
  for (const side of ["n", "e", "s", "w", "ne", "se", "sw", "nw"]) {
    for (const d of [-50, 50]) {
      const r = resizeBox(box, side, d, d);
      assert.ok(r.col >= 1 && r.row >= 1 && r.col + r.w <= 13 && r.w >= 3 && r.h >= 2 && r.h <= 10, side + d + JSON.stringify(r));
      // Противоположный край остаётся на месте.
      if (side.includes("w")) assert.equal(r.col + r.w, box.col + box.w);
      if (side.includes("n")) assert.equal(r.row + r.h, box.row + box.h);
    }
  }
});

test("neighbours give way and keep their place", () => {
  const list = [
    { id: "a", ...box },
    { id: "left", col: 1, row: 4, w: 4, h: 4 },
    { id: "right", col: 9, row: 4, w: 4, h: 4 },
    { id: "top", col: 5, row: 1, w: 4, h: 3 },
  ];
  const at = (side, dc, dr) => {
    const after = resizeBox(box, side, dc, dr);
    return Object.fromEntries(shrinkNeighbours(list, "a", box, after).map((x) => [x.id, x]));
  };
  assert.deepEqual(at("w", -1, 0).left, { id: "left", col: 1, row: 4, w: 3, h: 4 });
  assert.deepEqual(at("e", 1, 0).right, { id: "right", col: 10, row: 4, w: 3, h: 4 });
  assert.deepEqual(at("n", 0, -1).top, { id: "top", col: 5, row: 1, w: 4, h: 2 });
  // Меньше минимума не сжимаем.
  assert.deepEqual(at("w", -2, 0).left, list[1]);
  assert.deepEqual(at("w", -1, 0).right, list[2]);
});
