import test from "node:test";
import assert from "node:assert/strict";
import { atDefault, canReset, conditionValues, displayValue, hasReadonlyChild, resetValue } from "./pluginSettings.js";
import { neededFor, shownFor } from "./conditions.js";
import { canCheckRows } from "./pluginRows.js";

test("поле только для чтения управляет видимостью и обязательностью без записи в черновик", () => {
  for (const mode of [true, false, "local", "remote"]) {
    const field = { key: "mode", type: typeof mode === "boolean" ? "bool" : "select", readonly: true, default: mode };
    const draft = { text: "правка" };
    for (const saved of [{}, { mode }]) {
      const current = conditionValues([field], saved, draft);
      for (const expected of [true, false]) {
        const rule = [{ key: "mode", one_of: [expected ? String(mode) : "other"] }];
        assert.equal(shownFor({ visible_if: rule }, current), expected);
        assert.equal(neededFor({ required_if: rule }, current), expected);
      }
    }
    assert.deepEqual(draft, { text: "правка" });
  }
  assert.equal(conditionValues([{ key: "a", type: "bool" }], { a: false }, { a: true }).a, true);
});

test("сброс сохраняет тип, ноль, false и пустую строку", () => {
  for (const [type, value] of [["bool", false], ["number", 0], ["range", 0], ["text", ""], ["textarea", ""]]) {
    const field = { type, reset: true, default: value };
    assert.equal(resetValue(field), value);
    assert.ok(atDefault(field, value));
    assert.equal(canReset({ ...field, readonly: true }), false);
    assert.equal(canReset({ ...field, reset: false }), false);
  }
  assert.ok(atDefault({ type: "number", default: 0 }, "0"));
  assert.equal(atDefault({ type: "number", default: 0 }, ""), false);
});

test("не предлагаем сброс без корректного значения и не подменяем пропавший вариант первым", () => {
  for (const type of ["number", "range", "bool", "text", "select", "table", "sequence", "repeater"]) {
    for (const value of [undefined, null]) {
      const field = { type, reset: true, default: value };
      assert.equal(canReset(field), false);
      assert.equal(resetValue(field), undefined);
    }
  }
  for (const field of [
    { type: "password", default: "example" }, { type: "number", default: "bad" },
    { type: "select", default: "missing", options: ["a"] }, { type: "range", min: 2, default: 1 },
    { type: "table", default: {} }, { type: "bool", default: "false" },
  ]) assert.equal(canReset({ ...field, reset: true }), false);
  const city = { type: "select", options: [{ value: "a", label: "Город" }], default: "a", reset: true };
  assert.equal(resetValue(city), "a");
  assert.equal(displayValue(city, "a"), "Город");
});

test("сброс списка копирует все вложенные значения, переключатели не меняют readonly", () => {
  const field = { type: "repeater", reset: true, default: [{ steps: [{ on: true }] }],
    fields: [{ key: "enabled", type: "bool", readonly: true }], checklist: [] };
  const draft = resetValue(field);
  assert.ok(atDefault(field, draft));
  draft[0].steps[0].on = false;
  assert.equal(atDefault(field, draft), false);
  assert.equal(resetValue(field)[0].steps[0].on, true);
  assert.equal(canCheckRows(field, [{ tool: "one", enabled: true }]), false);
  assert.ok(hasReadonlyChild({ fields: [field] }));
});

test("показания панели не выводят содержимое пароля или скрытые данные коллекции", () => {
  assert.equal(displayValue({ type: "password" }, "example"), "Задан");
  assert.equal(displayValue({ type: "bool" }, false), "Нет");
  assert.equal(displayValue({ type: "table" }, [{ hidden: "example" }]), "Записей в списке 1");
});