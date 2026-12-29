import assert from "node:assert/strict";
import test from "node:test";
import { mergeFields, optionList } from "./pluginOptions.js";

test("сохранённое значение остаётся в списке, даже если вариантов ещё нет", () => {
  assert.deepEqual(optionList({ options: ["а", "б"] }, "б"), [{ value: "а", label: "а" }, { value: "б", label: "б" }]);
  assert.deepEqual(optionList({}, "Москва"), [{ value: "Москва", label: "Москва" }]);
  assert.deepEqual(optionList({ options: [{ value: "7", label: "Казань" }] }, 7), [{ value: "7", label: "Казань" }]);
  assert.equal(optionList({ options: ["а"] }, "")[0].label, "Не выбрано");
  assert.deepEqual(optionList({ options: ["а"] }), [{ value: "а", label: "а" }]);
  assert.deepEqual(optionList({ options: ["off", "auto"], option_labels: { off: "Выключено" } }),
    [{ value: "off", label: "Выключено" }, { value: "auto", label: "auto" }]);
});

test("плагин меняет объявленные поля, в том числе внутри таблицы, и прячет лишние", () => {
  const declared = [
    { key: "city", type: "select", label: "Город" },
    { key: "secret", type: "text" },
    { key: "rows", type: "table", fields: [{ key: "room", type: "select" }] },
  ];
  const got = mergeFields(declared, {
    city: { options: [{ value: "1", label: "Один" }], value: "1" },
    secret: { hidden: true },
    rows: { fields: { room: { options: ["Кухня"] } } },
  });
  assert.deepEqual(got.map((f) => f.key), ["city", "rows"]);
  assert.equal(got[0].label, "Город");
  assert.equal("value" in got[0], false);
  assert.deepEqual(got[1].fields[0].options, ["Кухня"]);
  assert.deepEqual(mergeFields(declared, undefined), declared);
});
