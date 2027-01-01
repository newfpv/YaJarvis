// node --test jarvisd/ui/src/helpers/pluginDepends.test.js
import { test } from "node:test";
import assert from "node:assert/strict";
import { pluginDepends } from "./pluginDepends.js";

const installed = [
  { id: "soulbeet-navidrome", name: "Мост Navidrome", enabled: false },
  { id: "soulbeet", name: "Soulbeet", enabled: true },
];

test("установленная и включённая зависимость молчит", () => {
  assert.deepEqual(pluginDepends(["soulbeet"], installed), []);
  assert.deepEqual(pluginDepends([], installed), []);
  assert.deepEqual(pluginDepends(undefined, installed), []);
});

test("выключенную зависимость предлагает включить и ведёт на её страницу", () => {
  assert.deepEqual(pluginDepends(["soulbeet-navidrome"], installed), [
    { id: "soulbeet-navidrome", text: "Включите плагин Мост Navidrome", href: "/plugins/soulbeet-navidrome" },
  ]);
});

test("неустановленную зависимость предлагает установить и ведёт в каталог", () => {
  assert.deepEqual(pluginDepends(["soulbeet-navidrome"], []), [
    { id: "soulbeet-navidrome", text: "Установите плагин soulbeet-navidrome", href: "/plugins" },
  ]);
});

test("без имени показывает id", () => {
  assert.deepEqual(pluginDepends(["my-depend"], [{ id: "my-depend", enabled: false }]), [
    { id: "my-depend", text: "Включите плагин my-depend", href: "/plugins/my-depend" },
  ]);
});

test("повторы, ссылка на себя и некорректные id не ломают список", () => {
  const hints = pluginDepends(["aa", "aa", "self", "../bad", null, "soulbeet-navidrome", "soulbeet-navidrome"], installed, "self");
  assert.deepEqual(hints.map(h => h.id), ["aa", "soulbeet-navidrome"]);
  assert.deepEqual(pluginDepends("aa", installed), []);
});
