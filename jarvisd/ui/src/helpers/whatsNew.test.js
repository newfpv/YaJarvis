// node --test jarvisd/ui/src/helpers/whatsNew.test.js
import { test } from "node:test";
import assert from "node:assert/strict";
import { settingsIndex } from "./settingsIndex.js";
import { newer, newLabels, newSections, openSection, seenNow } from "./whatsNew.js";

const index = [
  ["Старая", "/speaker#light", ""],
  ["Лампа по расписанию", "/speaker#light", "", "", "0.11.10"],
  ["Имя", "/people", null, "", "0.11.10"],
  ["Из будущего", "/speaker#audio?x=1", "", "", "0.12.0"],
];
const sections = (seen, version) => [...newSections(index, seen, version)].sort();

test("версии сравниваются по числам, хвост сборки не мешает", () => {
  assert.ok(newer("0.11.10", "0.11.9"));
  assert.ok(newer("0.11.10", "0.11.9-fix5"));
  assert.ok(newer("0.11.10", "0.11.8.6"));
  assert.ok(newer("0.11.8.6", "0.11.8"));
  assert.ok(!newer("0.11.9-fix5", "0.11.9"));
  assert.ok(!newer("dev", "0.11.9") && !newer("0.11.9", ""));
});

test("после первой установки новым не считается ничего", () => {
  const seen = seenNow(null, "0.11.10", false);
  assert.deepEqual(sections(seen, "0.11.10"), []);
  // А после обновления — только то, что появилось позже.
  assert.deepEqual(sections(seenNow(seen, "0.12.0", true), "0.12.0"), ["/speaker#audio"]);
});

test("давний владелец видит новое этой версии, пока не откроет раздел", () => {
  let seen = seenNow(null, "0.11.10", true);
  assert.deepEqual(sections(seen, "0.11.10"), ["/people", "/speaker#light"]);
  assert.deepEqual(newLabels(index, seen, "0.11.10", "/speaker#light"), ["Лампа по расписанию"]);
  seen = openSection(seen, "/speaker#light", "0.11.10");
  assert.deepEqual(sections(seen, "0.11.10"), ["/people"]);
  assert.equal(seenNow(seen, "0.11.10", true), seen, "та же версия — запись не меняется");
});

test("обновление через несколько версий показывает всё, что появилось за это время", () => {
  let seen = openSection(seenNow(null, "0.11.9", true), "/speaker#light", "0.11.9");
  seen = seenNow(seen, "0.12.1", true);
  assert.deepEqual(sections(seen, "0.12.1"), ["/people", "/speaker#audio", "/speaker#light"]);
  // Откат и сборка без номера ничего новым не делают и запись не портят.
  assert.deepEqual(sections(seenNow(seen, "0.11.9", true), "0.11.9"), []);
  assert.equal(seenNow(seen, "dev", true), seen);
  assert.deepEqual(sections(null, "0.11.10"), []);
});

test("у новых настроек из списка панели версия разбирается", () => {
  for (const [label, , , , since] of settingsIndex) {
    if (since !== undefined) assert.ok(newer(since, "0.0.1"), label);
  }
});

test("настройка, которой на этой колонке нет, новой не считается", () => {
  const byModel = [
    ["Задняя подсветка", "/speaker#light", "", "", "0.11.10", "backlight"],
    ["Шифрование DNS", "/speaker#bluetooth", "", "", "0.11.10", "dnsCrypt"],
    ["Готовые DNS-серверы", "/speaker#bluetooth", "", "", "0.11.10", "dns"],
  ];
  const seen = seenNow(null, "0.11.10", true);
  const fresh = (has) => [...newSections(byModel, seen, "0.11.10", has)].sort();
  assert.deepEqual(fresh({ backlight: true, dns: true, dnsCrypt: true }), ["/speaker#bluetooth", "/speaker#light"]);
  // Колонка без задней подсветки и без своего DNS: отмечать нечего, точек нет.
  assert.deepEqual(fresh({ backlight: false, dns: false, dnsCrypt: false }), []);
  assert.deepEqual(newLabels(byModel, seen, "0.11.10", "/speaker#bluetooth", { dns: true, dnsCrypt: false }), ["Готовые DNS-серверы"]);
  // Пока панель не знает, что умеет колонка, ничего не прячем.
  assert.deepEqual(fresh(undefined), ["/speaker#bluetooth", "/speaker#light"]);
});

test("хотфикс не стирает непросмотренные новинки, а не-пути вроде @ не дают вечную точку", () => {
  const withAction = [
    ...index,
    ["Действие", "@", "", "", "0.11.10"],
  ];
  let seen = seenNow(null, "0.11.9", true);
  seen = seenNow(seen, "0.11.10", true);
  seen = seenNow(seen, "0.11.10.1", true);
  assert.deepEqual([...newSections(withAction, seen, "0.11.10.1")].sort(), ["/people", "/speaker#light"]);
  assert.deepEqual(newLabels(withAction, seen, "0.11.10.1", "@"), []);
});
