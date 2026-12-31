// node --test jarvisd/ui/src/helpers/pluginCatalog.test.js
import { test } from "node:test";
import assert from "node:assert/strict";
import { availableTypes, keepType, pluginShown } from "./pluginCatalog.js";

const p = (x) => ({ x });
const plugins = [
  p({ id: "vpn", category: "system", types: ["network"], official: true, inst: { id: "vpn" } }),
  p({ id: "zapret", category: "system", types: ["network"] }),
  p({ id: "awg", category: "other", types: ["network", "tools"] }),
  p({ id: "vosk", category: "home", types: ["stt", "tools"], official: true }),
  p({ id: "whisper", category: "assistant", types: ["stt"], inst: { id: "whisper" } }),
  p({ id: "dice", category: "fun" }),
];
const counts = (list) => Object.fromEntries(list.map(([id, , count]) => [id, count]));

test("функция без категории ищет по всему каталогу", () => {
  assert.deepEqual(counts(availableTypes(plugins, {})), { stt: 2, tools: 2, network: 3, other: 1 });
  const found = plugins.filter(({ x }) => pluginShown(x, { type: "stt" })).map(({ x }) => x.category);
  assert.deepEqual(found, ["home", "assistant"]);
});

test("счётчики учитывают источник и категорию, как и сам список", () => {
  assert.deepEqual(counts(availableTypes(plugins, { source: "installed" })), { stt: 1, network: 1 });
  assert.deepEqual(counts(availableTypes(plugins, { source: "official" })), { stt: 1, tools: 1, network: 1 });
  assert.deepEqual(counts(availableTypes(plugins, { source: "community", category: "system" })), { network: 1 });
});

test("выбранная функция остаётся в списке, даже если плагинов с ней нет", () => {
  assert.deepEqual(counts(availableTypes(plugins, { category: "fun", type: "stt" })), { stt: 0, other: 1 });
});

test("при смене категории функция сохраняется, только если в новой она есть", () => {
  assert.equal(keepType(plugins, { category: "assistant", type: "stt" }), "stt");
  assert.equal(keepType(plugins, { category: "system", type: "stt" }), "");
  assert.equal(keepType(plugins, { category: "", type: "network" }), "network");
  assert.equal(keepType(plugins, { category: "system", type: "" }), "");
});
