import { test } from "node:test";
import assert from "node:assert/strict";
import { asRgb, stateLabel, kelvin, replaceDevice, deviceKey } from "./provider-model.js";

test("color swatches only accept bounded hex colors", () => {
  assert.equal(asRgb("#FF8000"), "#ff8000");
  for (const invalid of [null, "red", "#ab", "#abcdef; color: red", "#abcdef\nhello"]) assert.equal(asRgb(invalid), null);
});
test("confirmed, locked, stale and unknown device states are distinct", () => {
  assert.equal(stateLabel({ status: "ready", state: { on: true } }), "Включено");
  assert.equal(stateLabel({ status: "ready", state: { on: false } }), "Выключено");
  assert.equal(stateLabel({ status: "ready", state: { on: null } }), "Состояние неизвестно");
  assert.equal(stateLabel({ status: "stale", state: { on: true } }), "Нужно обновить состояние");
  assert.equal(stateLabel({ status: "ready", state: { on: true } }, true), "Хранилище закрыто");
  assert.equal(stateLabel({ status: "ready", state: { on: true } }, false, true), "Нет связи");
  assert.equal(kelvin(250), "4000 К"); assert.equal(kelvin(null), "—");
});
test("replace only the provider-addressed card, not other nodes with the same ID", () => {
  const a = { id: "2", state: { on: false } };
  const b = { id: "2", state: { on: true } };
  const all = [{ id: "p1", devices: [a] }, { id: "p2", devices: [b] }];
  const next = replaceDevice(all, "p1", "2", { id: "2", state: { on: true } });
  assert.equal(next[0].devices[0].state.on, true); assert.equal(all[0].devices[0].state.on, false);
  assert.equal(next[1], all[1]);
  assert.throws(() => replaceDevice(all, "p1", "2", { id: "3" }), /Устройство не подтверждено/);
  assert.notEqual(deviceKey("p:a", "2"), deviceKey("p", "a:2"));
});
