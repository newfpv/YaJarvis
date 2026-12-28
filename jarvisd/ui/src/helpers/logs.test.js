// node --test jarvisd/ui/src/helpers/logs.test.js
import { test } from "node:test";
import assert from "node:assert/strict";
import { parseLogLine, parseShortLogLine } from "./logs.js";

const line = "2026/12/27 00:27:45 ЯДОМ: защищённое соединение с колонкой установлено";

test("на главной время с часами, но без даты", () => {
  assert.deepEqual(parseShortLogLine(line), {
    time: "00:27:45", message: "ЯДОМ: защищённое соединение с колонкой установлено", level: "",
  });
  assert.equal(parseShortLogLine("2026/12/27 21:05:09.123 готово").time, "21:05:09");
});

test("строка без времени и полный журнал не меняются", () => {
  assert.equal(parseShortLogLine("spotify-плагин: готов").message, "spotify-плагин: готов");
  assert.equal(parseLogLine(line).time, "2026/12/27 00:27:45");
});
