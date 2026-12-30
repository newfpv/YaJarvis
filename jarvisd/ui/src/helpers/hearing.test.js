// node --test jarvisd/ui/src/helpers/hearing.test.js
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  MAX_ATTEMPTS, addAttempt, adviceChanges, appliedMessage, attemptLine, attemptsLeft, conditionsNote,
  formatDb, formatProb, gainChanged, keepAttempts, probeBody,
} from "./hearing.js";

test("числа показываются по-русски", () => {
  assert.equal(formatProb(0.714), "0,71");
  assert.equal(formatProb(2), "1,00");
  assert.equal(formatProb(NaN), "0,00");
  assert.equal(formatDb(-27.6), "−28 дБ");
  assert.equal(formatDb(0), "0 дБ");
  assert.equal(formatDb(-96), "тишина");
  assert.equal(formatDb(undefined), "тишина");
});

test("строка попытки говорит, с какой чувствительности сработало бы", () => {
  assert.equal(
    attemptLine(1, { peak: 0.71, level_dbfs: -28 }, 4),
    "Попытка 2: уверенность 0,71, громкость −28 дБ, сработало бы с чувствительности 4",
  );
  assert.equal(
    attemptLine(0, { peak: 0.05, level_dbfs: -50 }, null),
    "Попытка 1: уверенность 0,05, громкость −50 дБ, не сработало бы даже на 10",
  );
});

test("попыток не больше предела, колонке уходят только числа", () => {
  let list = [];
  for (let i = 0; i < MAX_ATTEMPTS + 3; i++) list = addAttempt(list, { peak: i / 20, level_dbfs: -30, peak_dbfs: -10 }, 5);
  assert.equal(list.length, MAX_ATTEMPTS);
  assert.equal(list[0].peak, 3 / 20);
  const body = probeBody(list);
  assert.equal(body.attempts.length, MAX_ATTEMPTS - 1);
  assert.deepEqual(Object.keys(body.attempts[0]).sort(), ["level_dbfs", "peak", "peak_dbfs"]);
  assert.deepEqual(addAttempt([], {}, undefined), [{ peak: 0, level_dbfs: -96, peak_dbfs: -96, wakes_from: null }]);
});

test("сколько попыток осталось до совета", () => {
  assert.equal(attemptsLeft(0), "Ещё 3 попытки до совета");
  assert.equal(attemptsLeft(2), "Ещё 1 попытка до совета");
  assert.equal(attemptsLeft(3), "");
  assert.equal(attemptsLeft(7), "");
});

test("применяется только то, что отличается от текущего", () => {
  const settings = { wake_sensitivity: 5, mic_gain_db: 6 };
  assert.equal(adviceChanges(null, settings), null);
  assert.equal(adviceChanges({ kind: "ok", sensitivity: 5, gain_db: 6 }, settings), null);
  assert.deepEqual(adviceChanges({ kind: "ok", sensitivity: 7, gain_db: 6 }, settings), { wake_sensitivity: 7 });
  assert.deepEqual(adviceChanges({ kind: "louder", sensitivity: 5, gain_db: 12 }, settings), { mic_gain_db: 12 });
  assert.deepEqual(adviceChanges({ kind: "ok", sensitivity: 3, gain_db: 0 }, {}), { wake_sensitivity: 3 });
  // Чужие значения не проходят.
  assert.equal(adviceChanges({ kind: "ok", sensitivity: 11, gain_db: 60 }, settings), null);
  assert.equal(adviceChanges({ kind: "quieter", sensitivity: 11, gain_db: 60 }, settings), null);
});

test("совет не возвращает значение, которое человек сдвинул сам после замера", () => {
  // Совет «ставьте 6» получен при +6 дБ, потом усиление вручную подняли до +12.
  const settings = { wake_sensitivity: 5, mic_gain_db: 12 };
  assert.deepEqual(adviceChanges({ kind: "ok", sensitivity: 6, gain_db: 6 }, settings), { wake_sensitivity: 6 });
  // Совет «прибавьте усиление» при чувствительности 5, а её уже поставили 7.
  assert.deepEqual(
    adviceChanges({ kind: "louder", sensitivity: 5, gain_db: 18 }, { wake_sensitivity: 7, mic_gain_db: 12 }),
    { mic_gain_db: 18 },
  );
  // «Подойдите ближе» ничего не меняет.
  assert.equal(adviceChanges({ kind: "far", sensitivity: 5, gain_db: 0 }, { wake_sensitivity: 7, mic_gain_db: 12 }), null);
});

test("после ручной смены усиления попытки устаревают", () => {
  assert.equal(gainChanged(6, { mic_gain_db: 6 }), false);
  assert.equal(gainChanged(6, { mic_gain_db: 12 }), true);
  assert.equal(gainChanged(0, {}), false);
  assert.equal(gainChanged(null, { mic_gain_db: 12 }), false);
});

test("пояснение про музыку и ответ не обещает лишнего", () => {
  // По умолчанию 0 — общая чувствительность: совет меняет и музыку, и ответ.
  assert.match(conditionsNote({ wake_sensitivity_music: 0, wake_sensitivity_reply: 0 }), /изменит и их/);
  assert.match(conditionsNote({}), /изменит и их/);
  assert.match(conditionsNote({ wake_sensitivity_music: 3, wake_sensitivity_reply: 4 }), /не меняет/);
  assert.match(conditionsNote({ wake_sensitivity_music: 3, wake_sensitivity_reply: 0 }), /Во время ответа .* изменит/);
  assert.match(conditionsNote({ wake_sensitivity_music: 0, wake_sensitivity_reply: 4 }), /Во время музыки .* изменит/);
});

test("подпись после применения показывает, что было", () => {
  assert.equal(
    appliedMessage({ wake_sensitivity: 7, mic_gain_db: 12 }, { wake_sensitivity: 5, mic_gain_db: 6 }),
    "Чувствительность 7 (было 5), общее усиление +12 дБ (было +6 дБ)",
  );
  assert.equal(appliedMessage({ mic_gain_db: 0 }, { mic_gain_db: 6 }), "Общее усиление +0 дБ (было +6 дБ)");
  assert.equal(appliedMessage(null, {}), "Менять нечего");
});

test("после смены усиления попытки записываются заново", () => {
  assert.equal(keepAttempts({ wake_sensitivity: 6 }), true);
  assert.equal(keepAttempts({ mic_gain_db: 12 }), false);
});
