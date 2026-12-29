// node --test jarvisd/ui/src/helpers/pluginSearch.test.js
import { test } from "node:test";
import assert from "node:assert/strict";
import { matchesPlugin, normalizePluginSearch } from "./pluginSearch.js";

const plugin = {
  name: "Погода",
  about: "Прогноз погоды и осадков",
  x: { author: "newfpv", id: "weather" },
};

test("поиск по названию, описанию, автору и id не зависит от регистра", () => {
  for (const query of ["погода", "ПОГОДА", "ПогоДа", "ПРОГНОЗ", "WEATHER", "NewFpv"]) {
    assert.equal(matchesPlugin(plugin, query), true, query);
  }
});

test("запрос из нескольких слов и ё/е нормализуются", () => {
  assert.equal(matchesPlugin(plugin, "  ПРОГНОЗ   ОСАДКОВ "), true);
  assert.equal(matchesPlugin({ name: "Ёлка", x: {} }, "ЕЛКА"), true);
  assert.equal(matchesPlugin(plugin, "ПОГОДА ВЧЕРА"), false);
});

test("Unicode-регистр и совместимые формы приводятся к одному виду", () => {
  assert.equal(normalizePluginSearch("Straße"), normalizePluginSearch("STRASSE"));
  assert.equal(normalizePluginSearch("e\u0301"), normalizePluginSearch("É"));
  assert.equal(matchesPlugin({ name: "Straße", x: {} }, "STRASSE"), true);
});
