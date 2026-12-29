import assert from "node:assert/strict";
import test from "node:test";
import {
  BUILTIN_WIDGETS,
  DEFAULT_MOBILE_PLACEMENTS,
  DEFAULT_PLACEMENTS,
  moveWidgetInList,
  normalizePlacements,
  reflowColumns,
  serializePlacements,
  toggleWidgetInList,
} from "./homeWidgets.js";

test("default placements include the core widgets without overlaps", () => {
  assert.equal(BUILTIN_WIDGETS.length, 9);
  const ids = DEFAULT_PLACEMENTS.map((w) => w.id);
  assert.deepEqual(ids, ["metrics", "chat", "player", "schedule", "logs"]);
  const mobIds = DEFAULT_MOBILE_PLACEMENTS.map((w) => w.id);
  assert.deepEqual(mobIds, ["player", "schedule", "chat", "logs", "metrics"]);
});

test("toggleWidgetInList adds a builtin widget and removes it cleanly", () => {
  const added = toggleWidgetInList(DEFAULT_PLACEMENTS, "clock", { mobile: false });
  assert.ok(added.some((w) => w.id === "clock"));
  const removed = toggleWidgetInList(added, "clock", { mobile: false });
  assert.ok(!removed.some((w) => w.id === "clock"));
  assert.equal(removed.length, DEFAULT_PLACEMENTS.length);
});

test("toggleWidgetInList adds a plugin widget with requested size", () => {
  const plugin = { id: "plugin:water:today", plugin_id: "water", default_size: "sm" };
  const added = toggleWidgetInList(DEFAULT_PLACEMENTS, plugin.id, { mobile: false, plugin });
  const item = added.find((w) => w.id === plugin.id);
  assert.ok(item);
  assert.equal(item.kind, "plugin");
  assert.equal(item.plugin_id, "water");
  assert.equal(item.w, 4);
  const mobAdded = toggleWidgetInList(DEFAULT_MOBILE_PLACEMENTS, plugin.id, { mobile: true, plugin });
  assert.equal(mobAdded.find((w) => w.id === plugin.id).w, 12);
});

test("moveWidgetInList reorders mobile widgets sequentially", () => {
  const moved = moveWidgetInList(DEFAULT_MOBILE_PLACEMENTS, 0, 1, true);
  assert.equal(moved[0].id, "schedule");
  assert.equal(moved[1].id, "player");
  assert.deepEqual(moveWidgetInList(moved, 0, -1, true).map((w) => w.id), moved.map((w) => w.id));
});

test("serializePlacements normalizes bounds for desktop and mobile", () => {
  const desktop = serializePlacements(reflowColumns(DEFAULT_PLACEMENTS, 2), false);
  assert.ok(desktop.every((w) => w.col >= 1 && w.col <= 12 && w.w >= 3 && w.w <= 12));
  const mobile = serializePlacements(normalizePlacements(DEFAULT_MOBILE_PLACEMENTS), true);
  assert.ok(mobile.every((w, idx) => w.col === 1 && w.w === 12 && w.row === idx + 1 && w.size === "full"));
});
