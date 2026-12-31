import test from "node:test";
import assert from "node:assert/strict";
import { readMetrics } from "./metrics.js";

const disk = (system, points) => readMetrics(system, points, { showStorage: true }).find((card) => card.id === "disk");

test("storage is hidden by default", () => {
  const cards = readMetrics({ disk_total_mb: 87, disk_free_mb: 24 }, []);
  assert.equal(cards.length, 5);
  assert.equal(cards.find((card) => card.id === "disk"), undefined);
});

test("storage shows what is used, and its history", () => {
  const card = disk({ disk_total_mb: 87, disk_free_mb: 24 }, [{ disk: 30 }, { disk: 24 }, {}]);
  assert.deepEqual([card.value, card.total, card.unit], [63, 87, "МБ"]);
  assert.deepEqual(card.series, [57, 63, null]);
});

test("large storage is counted in gigabytes", () => {
  const card = disk({ disk_total_mb: 5530, disk_free_mb: 4096 }, []);
  assert.deepEqual([card.value, card.total, card.unit], [1.4, 5.4, "ГБ"]);
});

test("no reading is not a zero", () => {
  assert.equal(disk({}, [{}]).value, null);
  assert.equal(disk({ disk_total_mb: 87, disk_free_mb: 87 }, []).value, 0);
  assert.equal(readMetrics({}, [], { showStorage: true }).length, 6);
});
