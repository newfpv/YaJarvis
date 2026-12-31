// node --test jarvisd/ui/src/routes/home-assistant/components/model.test.js
import { test } from "node:test";
import assert from "node:assert/strict";
import { canRoundSensor, effectsOf, formatNumber, hasEffects, roundHint, stateText } from "./model.js";

const lamp = (effect_list) => ({ entity_id: "light.wled", attributes: { effect_list } });

test("одинаковые эффекты показываем один раз и в том же порядке", () => {
  assert.deepEqual(effectsOf(lamp(["Solid", "Blink", "Solid", "RSVD", "RSVD"])), ["Solid", "Blink", "RSVD"]);
});

test("без списка эффектов ничего не ломается", () => {
  for (const e of [undefined, {}, lamp(undefined), lamp(null), lamp([])]) assert.deepEqual(effectsOf(e), []);
  assert.equal(hasEffects(lamp([])), false);
  assert.equal(hasEffects(lamp(["Solid"])), true);
});

test("canRoundSensor и stateText учитывают display_precision и ручное округление", () => {
  const cases = [
    ["точность 0, дробное с единицей", { entity_id: "sensor.t", state: "21.6", display_precision: 0, attributes: { unit_of_measurement: "°C" } }, false, "22 °C"],
    ["точность 0, целое 24", { entity_id: "sensor.t", state: "24", display_precision: 0, attributes: { unit_of_measurement: "°C" } }, false, "24 °C"],
    ["точность 1", { entity_id: "sensor.t", state: "21.6", display_precision: 1, attributes: { unit_of_measurement: "°C" } }, true, "21.6 °C"],
    ["точность отсутствует", { entity_id: "sensor.t", state: "21.6", attributes: { unit_of_measurement: "°C" } }, true, "21.6 °C"],
    ["точность null", { entity_id: "sensor.t", state: "21.6", display_precision: null, attributes: { unit_of_measurement: "°C" } }, true, "21.6 °C"],
    ["строковая точность \"0\" не срабатывает", { entity_id: "sensor.t", state: "21.6", display_precision: "0", attributes: { unit_of_measurement: "°C" } }, true, "21.6 °C"],
    ["сохранённый round=true при точности 0 можно выключить", { entity_id: "sensor.t", state: "21.6", round: true, display_precision: 0, attributes: { unit_of_measurement: "°C" } }, true, "22 °C"],
    ["отрицательное половинное без единиц", { entity_id: "sensor.t", state: "-21.5", display_precision: 0 }, false, "-22"],
    ["отрицательное около нуля без -0", { entity_id: "sensor.t", state: "-0.2", display_precision: 0, attributes: { unit_of_measurement: "°C" } }, false, "0 °C"],
    ["недоступный датчик с round=true", { entity_id: "sensor.t", state: "unavailable", round: true, attributes: { unit_of_measurement: "°C" } }, true, "Недоступно"],
    ["недоступный датчик с точностью 0 без round", { entity_id: "sensor.t", state: "unavailable", display_precision: 0, attributes: { unit_of_measurement: "°C" } }, false, "Недоступно"],
    ["нечисловой датчик с единицей и точностью 0", { entity_id: "sensor.t", state: "ok", display_precision: 0, attributes: { unit_of_measurement: "x" } }, false, "ok x"],
    ["пустое состояние датчика", { entity_id: "sensor.t", state: "", display_precision: 0 }, false, "—"],
    ["не-датчик с round=true", { entity_id: "light.lamp", state: "on", round: true }, false, "Включено"],
    ["не-датчик с точностью 0", { entity_id: "light.lamp", state: "21.6", display_precision: 0 }, false, "21.6"],
  ];
  for (const [name, e, expectedCanRound, expectedText] of cases) {
    assert.equal(canRoundSensor(e), expectedCanRound, `canRoundSensor: ${name}`);
    assert.equal(stateText(e), expectedText, `stateText: ${name}`);
  }
});

test("roundHint объясняет сброс старого округления при нулевой точности HA", () => {
  const zeroHint = "В Home Assistant уже задана точность без десятых. Можно сбросить сохранённый выбор.";
  const defaultHint = "Показывать и озвучивать целое число без десятых";
  const cases = [
    ["числовой с precision 0 и round=true", { entity_id: "sensor.t", state: "21.6", round: true, display_precision: 0, attributes: { unit_of_measurement: "°C" } }, zeroHint],
    ["недоступный с precision 0 и round=true", { entity_id: "sensor.t", state: "unavailable", round: true, display_precision: 0, attributes: { unit_of_measurement: "°C" } }, zeroHint],
    ["дробный с единицей", { entity_id: "sensor.t", state: "21.6", attributes: { unit_of_measurement: "°C" } }, "В панели и голосом: 22 °C вместо 21.6 °C"],
    ["дробный отрицательный без единиц", { entity_id: "sensor.t", state: "-21.5" }, "В панели и голосом: -22 вместо -21.5"],
    ["целый без нулевой точности", { entity_id: "sensor.t", state: "24", attributes: { unit_of_measurement: "°C" } }, defaultHint],
    ["недоступный без нулевой точности", { entity_id: "sensor.t", state: "unavailable", round: true, attributes: { unit_of_measurement: "°C" } }, defaultHint],
  ];
  for (const [name, e, expected] of cases) {
    assert.equal(roundHint(e), expected, name);
  }
});

test("formatNumber корректно округляет и форматирует значения", () => {
  assert.equal(formatNumber("-21.5", true), "-22");
  assert.equal(formatNumber("-0.2", true), "0");
  assert.equal(formatNumber("21.6", false), "21.6");
  assert.equal(formatNumber("24.0", false), "24");
  assert.equal(formatNumber("", false), "—");
});
