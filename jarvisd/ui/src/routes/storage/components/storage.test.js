// node --test jarvisd/ui/src/routes/storage/components/storage.test.js
import { test } from "node:test";
import assert from "node:assert/strict";
import { GROUPS, clearable, segments, size } from "./storage.js";

test("размер пишется в привычных единицах", () => {
  assert.equal(size(0), "0 КБ");
  assert.equal(size(300), "1 КБ");
  assert.equal(size(860160), "840 КБ");
  assert.equal(size(13002342), "12,4 МБ");
  assert.equal(size(250 * 1024 * 1024), "250 МБ");
  assert.equal(size(1288490189), "1,2 ГБ");
});

test("очистить можно только то, что ядро создаст заново, и последнюю копию не трогаем", () => {
  assert.ok(clearable({ id: "cache", clear: "button", bytes: 10, clearable: 10 }));
  assert.ok(!clearable({ id: "cache", clear: "button", bytes: 0, clearable: 0 }));
  assert.ok(!clearable({ id: "personal", clear: "no", bytes: 10, clearable: 0 }));
  // Одна копия или только журнал запусков: место занято, но чистить нечего.
  assert.ok(!clearable({ id: "backups", clear: "confirm", bytes: 10, clearable: 0 }));
  assert.ok(!clearable({ id: "logs", clear: "confirm", bytes: 3000, clearable: 0 }));
  assert.ok(clearable({ id: "backups", clear: "confirm", bytes: 30, clearable: 20 }));
  // У каждой очищаемой группы есть вопрос, у остальных его нет.
  for (const [id, group] of Object.entries(GROUPS)) {
    assert.equal(Boolean(group.confirm), ["cache", "leftovers", "logs", "backups"].includes(id), id);
  }
});

test("полоса делит всё место, мелочь сливается, свободное в конце", () => {
  const groups = [
    { id: "core", bytes: 30_000 }, { id: "plugins", bytes: 20_000 }, { id: "cache", bytes: 300 },
    { id: "logs", bytes: 200 }, { id: "sounds", bytes: 0 },
  ];
  const bar = segments(groups, 25_000, 24_500);
  assert.deepEqual(bar.map((part) => part.id), ["core", "plugins", "system", "other", "free"]);
  assert.equal(bar.find((part) => part.id === "other").bytes, 500);
  assert.ok(Math.abs(bar.reduce((sum, part) => sum + part.share, 0) - 1) < 1e-9);
  assert.deepEqual(segments([], 0, 0), []);
  // Раздел полон: отрезка «Свободно» нет.
  assert.deepEqual(segments([{ id: "core", bytes: 10 }], 0, 0).map((part) => part.id), ["core"]);
});
