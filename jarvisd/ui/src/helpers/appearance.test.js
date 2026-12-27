import test from "node:test";
import assert from "node:assert/strict";
import { defaultAppearance, normalizeAppearance, parseAppearance, moveWidget } from "./appearance.js";

test("default is unchanged original and all widgets are available", () => {
  const state = defaultAppearance();
  assert.equal(state.theme, "original");
  assert.deepEqual(new Set(state.desktop.order), new Set(state.phone.order));
});

test("reject corrupt or unknown version preferences", () => {
  for (const raw of [null, "{", "[]", '{"version":2,"theme":"meow"}']) {
    assert.deepEqual(parseAppearance(raw), defaultAppearance());
  }
});

test("normalizes unknown fields, invalid widths and duplicate/missing widgets", () => {
  const state = normalizeAppearance({
    version: 1, theme: "meow", palette: "<bad>", density: "compact",
    desktop: { order: ["logs", "logs", "bad"], widths: { chat: 4, player: "12", logs: 99, unknown: 12 } },
    phone: { order: ["chat"] }, secret: "do not keep",
  });
  assert.equal(state.theme, "meow");
  assert.equal(state.palette, "orange");
  assert.equal(state.density, "compact");
  assert.deepEqual(state.desktop.order, ["logs", "metrics", "chat", "player", "agenda"]);
  assert.deepEqual(state.desktop.widths, { chat:4, player:6, agenda:6, logs:6 });
  assert.equal(state.phone.order[0], "chat");
  assert.equal(state.phone.order.length, 5);
  assert.equal("secret" in state, false);
});

test("reordering changes a copy and respects boundaries", () => {
  const order = ["chat", "player", "agenda"];
  assert.deepEqual(moveWidget(order, "player", -1), ["player", "chat", "agenda"]);
  assert.deepEqual(moveWidget(order, "chat", -1), order);
  assert.deepEqual(moveWidget(order, "agenda", 1), order);
  assert.deepEqual(moveWidget(order, "absent", 1), order);
  assert.deepEqual(order, ["chat", "player", "agenda"]);
});

test("roundtrip keeps desktop and phone preferences independent", () => {
  const prefs = defaultAppearance();
  prefs.theme = "meow";
  prefs.palette = "purple";
  prefs.desktop.order = moveWidget(prefs.desktop.order, "player", -1);
  prefs.desktop.widths.logs = 12;
  assert.deepEqual(parseAppearance(JSON.stringify(prefs)), prefs);
  assert.notDeepEqual(prefs.desktop.order, prefs.phone.order);
});
