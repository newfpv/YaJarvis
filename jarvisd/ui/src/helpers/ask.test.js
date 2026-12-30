import assert from "node:assert/strict";
import { test } from "node:test";
import { readFileSync } from "node:fs";
import { globSync } from "node:fs";
import { get } from "svelte/store";
import { answer, ask, askLabels, question } from "./ask.js";

test("only an explicit yes counts as consent", async () => {
  const first = ask("Удалить?");
  answer(true);
  assert.equal(await first, true);
  for (const no of [false, undefined, "yes"]) {
    const other = ask("Удалить?");
    answer(no);
    assert.equal(await other, false);
  }
});

test("a second question waits for the first one", async () => {
  const first = ask("Первый?"), second = ask({ text: "Второй?", ok: "Да" });
  assert.equal(get(question).text, "Первый?");
  answer(true);
  assert.equal(get(question).text, "Второй?");
  answer(false);
  assert.equal(get(question), null);
  assert.deepEqual([await first, await second], [true, false]);
  answer(true); // лишний ответ ничего не ломает
});

test("the button says what will happen", () => {
  assert.deepEqual(askLabels({ text: "Удалить «Свет»?" }), { ok: "Удалить", no: "Отмена", danger: true });
  assert.deepEqual(askLabels({ text: "Выйти из ChatGPT на колонке?" }), { ok: "Выйти", no: "Отмена", danger: false });
  assert.deepEqual(askLabels({ text: "Есть правки. Уйти?", ok: "Уйти" }), { ok: "Уйти", no: "Отмена", danger: false });
  assert.equal(askLabels({ text: "Подключить стили?", no: "Только цвета" }).no, "Только цвета");
});

test("the panel never uses browser windows", () => {
  const root = new URL("../", import.meta.url);
  const bad = globSync("**/*.{svelte,js}", { cwd: root }).filter((file) => !file.endsWith(".test.js"))
    .filter((file) => /(?<![\w.])(window\.)?(confirm|alert|prompt)\(/.test(readFileSync(new URL(file.replaceAll("\\", "/").replaceAll("[", "%5B").replaceAll("]", "%5D"), root), "utf8")));
  assert.deepEqual(bad, []);
});
