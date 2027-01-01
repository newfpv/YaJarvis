import test from "node:test";
import assert from "node:assert/strict";
import { tableRows, canCheckRows, checkedRows } from "./pluginRows.js";

test("group order is stable, reordering skips other groups and preserves source indexes", () => {
  const rows = [{ g: "a" }, { g: "b" }, { g: "a" }, {}, { g: "" }, { g: 0 }, { g: false }];
  const view = tableRows(rows, "g");
  assert.deepEqual(view.map((item) => item.index), [0, 2, 1, 3, 4, 5, 6]);
  assert.deepEqual(view.filter((item) => item.heading).map((item) => item.group), ["a", "b", "", 0, false]);
  assert.equal(view[0].next, 2);
  assert.equal(view[1].prev, 0);
  assert.equal(view[1].next, undefined);
  assert.equal(view[2].row, rows[1]);
  assert.deepEqual(tableRows(rows).map((item) => item.index), rows.map((_, i) => i));
});

test("only typed unique rows become switches and resetting leaves unrelated data intact", () => {
  const field = { type: "repeater", checklist: ["first"] };
  const rows = [{ tool: "first", enabled: true, extra: 7 }, { tool: "second", enabled: false }];
  assert.ok(canCheckRows(field, rows));
  for (const bad of [null, {}, rows[0], { tool: "third", enabled: "false" }]) {
    assert.equal(canCheckRows(field, [...rows, bad]), false);
  }
  assert.equal(canCheckRows({ ...field, type: "table" }, rows), false);
  assert.equal(canCheckRows({ type: "repeater" }, rows), false);
  const all = checkedRows(rows, true);
  assert.ok(all.every((row) => row.enabled));
  assert.equal(rows[1].enabled, false);
  assert.deepEqual(checkedRows(all, field.checklist), rows);
});
