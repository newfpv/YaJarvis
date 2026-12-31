import test from "node:test";
import assert from "node:assert/strict";
import { validateWakePhrase } from "./wake-phrase.js";

test("valid wake phrases pass and normalize whitespace", () => {
  const cases = [
    ["Джарвис", "Джарвис"],
    ["  Эй   Оскар  ", "Эй Оскар"],
    ["Эй-Оскар", "Эй-Оскар"],
    ["O'Connor", "O'Connor"],
    ["О’Коннор 2", "О’Коннор 2"],
    ["а".repeat(48), "а".repeat(48)],
  ];
  for (const [input, expected] of cases) {
    const res = validateWakePhrase(input);
    assert.equal(res.ok, true, `expected valid for ${JSON.stringify(input)}`);
    assert.equal(res.value, expected);
    assert.equal(res.error, "");
  }
});

test("invalid wake phrases are rejected with clear errors before recording", () => {
  const invalid = [
    "",
    "   ",
    "Эй, Оскар",
    "Оскар!",
    "Оскар?",
    "Оскар 🐶",
    "12345",
    "---",
    "а".repeat(49),
  ];
  for (const input of invalid) {
    const res = validateWakePhrase(input);
    assert.equal(res.ok, false, `expected invalid for ${JSON.stringify(input)}`);
    assert.ok(res.error.length > 0);
  }
});
