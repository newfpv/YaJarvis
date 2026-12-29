import { CATS } from "./model.js";

// В настройках хранятся только ключи. Рисуем значки из того же набора, что и карточки.
export const CATEGORY_ICONS = {
  folder: "Папка", home: "Дом", coffee: "Чашка", washer: "Стиральная машина",
  paw: "Лапа", plant: "Растение", monitor: "Монитор", wifi: "Wi-Fi",
  bulb: "Лампочка", main: "Светильник", sun: "Солнце", sunrise: "Рассвет",
  thermo: "Термометр", fan: "Вентилятор", drop: "Капля", blinds: "Жалюзи",
  plug: "Вилка", bolt: "Молния", battery: "Батарея", gauge: "Шкала",
  sensor: "Пульс", clock: "Часы", vacuum: "Робот-пылесос", sparkles: "Звезда",
  lock: "Замок", door: "Дверь", camera: "Камера", motion: "Движение",
  tv: "Телевизор", speaker: "Динамик", mic: "Микрофон", dots: "Многоточие",
};

export function panelCategories(custom = {}, icons = {}) {
  const extra = Object.entries(custom)
    .map(([id, label]) => ({ id, label, icon: "folder", custom: true }))
    .sort((a, b) => a.label.localeCompare(b.label, "ru"));
  return [...CATS, ...extra].map((c) => {
    const icon = icons[c.id];
    return typeof icon === "string" && Object.hasOwn(CATEGORY_ICONS, icon) ? { ...c, icon } : c;
  });
}

// Меняем раздел уже собранной карточки. Тип, главная сущность и команды не меняются.
export function groupCards(units, categories, assignments, isOn) {
  const groups = new Map(categories.map((c) => [c.id, { ...c, items: [], onCount: 0 }]));
  for (const unit of units) {
    const group = groups.get(assignments[unit.key]) || groups.get(unit.cat);
    group.items.push(unit);
    if (isOn(unit)) group.onCount++;
  }
  return [...groups.values()].filter((group) => group.items.length);
}
