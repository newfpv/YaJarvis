import assert from "node:assert/strict";
import test from "node:test";
import { mergeFields, optionList, settingRows } from "./pluginOptions.js";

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

test("соседние поля с одним row идут одной строкой, скрытое поле строку не рвёт", () => {
  const fields = [
    { key: "persona", row: "link" }, { key: "account", row: "link" }, { key: "linked", row: "link" },
    { key: "note" }, { key: "a", row: "x" }, { key: "b", row: "y" },
  ];
  const keys = (list) => settingRows(list).map((r) => r.fields.map((f) => f.key));
  assert.deepEqual(keys(fields), [["persona", "account", "linked"], ["note"], ["a"], ["b"]]);
  assert.deepEqual(keys(mergeFields(fields, { account: { hidden: true } })), [["persona", "linked"], ["note"], ["a"], ["b"]]);
  assert.deepEqual(settingRows(fields).map((r) => r.key), ["row:link", "note", "row:x", "row:y"]);
  assert.deepEqual(settingRows([]), []);
});
