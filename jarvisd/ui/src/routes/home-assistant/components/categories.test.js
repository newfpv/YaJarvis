import { test } from "node:test";
import assert from "node:assert/strict";
import { buildUnits, CATS, svg } from "./model.js";
import { CATEGORY_ICONS, groupCards, panelCategories } from "./categories.js";

const kettle = { device_id: "dev", entity_id: "water_heater.kettle", area: "Кухня", name: "Чайник" };
const heat = { device_id: "dev", entity_id: "switch.heat", name: "Подогрев" };
const categories = panelCategories({ "custom-1": "Бытовая техника" });
const group = (units, assignments) => groupCards(units, categories, assignments, (u) => u.members.includes(heat));

test("категория общей карточки не меняет тип, комнату, команды или счётчик", () => {
  const units = buildUnits([heat, kettle]);
  const [moved] = group(units, { dev: "custom-1" });
  assert.equal(moved.label, "Бытовая техника");
  assert.equal(moved.onCount, 1);
  assert.deepEqual(moved.items[0].controls, [kettle, heat]);
  assert.equal(moved.items[0].area, "Кухня");
  assert.equal(moved.items[0].cat, "climate");
  assert.deepEqual(panelCategories(), CATS);
});

test("раздельные каналы получают свои категории, общая сохраняется после объединения", () => {
  const assignments = { dev: "custom-1", "e:switch.heat": "other" };
  const split = buildUnits([heat, kettle], {}, new Set(["dev"]));
  assert.deepEqual(group(split, assignments).map((g) => g.id), ["climate", "other"]);
  assert.equal(group(buildUnits([heat, kettle]), assignments)[0].id, "custom-1");
});

test("пустые категории скрыты, незнакомые назначения возвращают карточку в авто", () => {
  const sensor = { entity_id: "sensor.temp", name: "Температура" };
  assert.deepEqual(group([], {}), []);
  const [auto] = group(buildUnits([sensor]), { "e:sensor.temp": "missing" });
  assert.equal(auto.id, "sensor");
  assert.equal(auto.items.length, 1);
});

test("у каждой иконки есть рисунок, неизвестные ключи сохраняют стандартный вид", () => {
  const values = Object.keys(CATEGORY_ICONS).map((id) => svg(id));
  assert.equal(new Set(values).size, values.length);
  for (const c of CATS) assert.ok(CATEGORY_ICONS[c.icon]);
  const custom = { "custom-1": "Техника" };
  const changed = panelCategories(custom, { "custom-1": "coffee", light: "sun" });
  assert.equal(changed.at(-1).icon, "coffee");
  assert.equal(changed.find((c) => c.id === "light").icon, "sun");
  for (const icon of ["missing", "__proto__", "<svg>", null]) {
    const fallback = panelCategories(custom, { "custom-1": icon, light: icon });
    assert.equal(fallback.at(-1).icon, "folder");
    assert.equal(fallback.find((c) => c.id === "light").icon, "bulb");
  }
});
