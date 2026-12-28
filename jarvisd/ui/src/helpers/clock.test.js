import assert from "node:assert/strict";
import test from "node:test";
import { dayShare, weekNumber, zonedDate, zoneOffset } from "./clock.js";

test("clock follows the speaker's time zone, not the browser's", () => {
  const now = new Date("2026-12-31T21:30:15Z");
  const moscow = zonedDate(now, "Europe/Moscow");
  assert.equal(moscow.toISOString(), "2027-01-01T00:30:15.000Z");
  assert.equal(dayShare(moscow), 2);
  assert.equal(weekNumber(moscow), 53);
  assert.equal(weekNumber(new Date("2027-01-04T00:00:00Z")), 1);
  assert.equal(zoneOffset(now, "Europe/Moscow"), "UTC+3");
  assert.equal(zoneOffset(now, "Asia/Kolkata"), "UTC+5:30");
  assert.equal(zoneOffset(now, "America/St_Johns"), "UTC−3:30");
  assert.equal(zoneOffset(now, "UTC"), "UTC+0");
  assert.ok(zonedDate(now, "нет/такого") instanceof Date);
});
