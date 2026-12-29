import assert from "node:assert/strict";
import test from "node:test";
import { rowHeight } from "./fitRows.js";

test("rows fill the list and the last one is never cut", () => {
  for (let space = 30; space < 600; space += 7) {
    for (const [gap, min] of [[0, 36], [6, 36], [8, 62]]) {
      const height = rowHeight(space, gap, min);
      const rows = Math.max(1, Math.floor((space + gap) / (min + gap)));
      assert.ok(rows * height + gap * (rows - 1) <= space + 0.001, `${space}/${gap}/${min}`);
      assert.ok(space < min || height >= min);
      // Когда всё помещается, строки не растягиваются на весь виджет.
      assert.ok(rowHeight(space, gap, min, 1) <= min * 1.5);
    }
  }
  assert.equal(rowHeight(0, 6, 36), 36);
});
