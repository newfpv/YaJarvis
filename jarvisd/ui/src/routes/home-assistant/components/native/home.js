// Общие подписи и форматирование для своего умного дома.

export const KINDS = {
  light: "Свет",
  socket: "Розетка",
  switch: "Реле",
  sensor: "Датчик",
  button: "Кнопка",
  other: "Другое",
};

export const PROPS = {
  on: "Включено",
  brightness: "Яркость",
  temperature: "Температура",
  humidity: "Влажность",
  pressure: "Давление",
  illuminance: "Освещённость",
  motion: "Движение",
  contact_open: "Открыто",
  leak: "Протечка",
  smoke: "Дым",
  gas: "Газ",
  vibration: "Вибрация",
  power: "Мощность",
  energy: "Энергия",
  battery: "Заряд",
};

export const ACTIONS = {
  "": "Любое нажатие",
  single: "Одно нажатие",
  double: "Двойное нажатие",
  triple: "Тройное нажатие",
  long: "Долгое нажатие",
  release: "Отпустили после удержания",
  on: "Клавиша «вкл»",
  off: "Клавиша «выкл»",
  brightness_up: "Ярче",
  brightness_down: "Темнее",
};

const fmt = (v) => (Math.abs(v - Math.round(v)) < 0.05 ? String(Math.round(v)) : v.toFixed(1).replace(".", ","));

export function isPowered(d) {
  return ["light", "socket", "switch"].includes(d.kind) || (d.kind === "other" && typeof d.state?.on === "boolean");
}

// Кнопка «Найти» нужна, только если устройство умеет Identify (кластер 0x0003): тогда оно мигает.
export function canIdentify(d) {
  return !!d?.endpoints?.some((e) => e.inputs?.includes(3));
}

export function iconFor(d) {
  const s = d.state || {};
  if (d.kind === "light") return "bulb";
  if (d.kind === "socket") return "plug";
  if (d.kind === "switch") return "bolt";
  if (d.kind === "button") return "dots";
  if ("contact_open" in s) return "door";
  if ("motion" in s) return "motion";
  if ("leak" in s) return "drop";
  if ("temperature" in s || "humidity" in s) return "thermo";
  if ("illuminance" in s) return "sun";
  return "sensor";
}

export function brief(d) {
  const s = d.state || {};
  const out = [];
  if (typeof s.on === "boolean" && d.kind !== "button") {
    out.push(s.on ? "Включено" : "Выключено");
    if (s.on && typeof s.brightness === "number") out.push(`${s.brightness}%`);
  }
  if (typeof s.temperature === "number") out.push(`${fmt(s.temperature)} °C`);
  if (typeof s.humidity === "number") out.push(`${fmt(s.humidity)} %`);
  if (typeof s.pressure === "number") out.push(`${fmt(s.pressure)} мм`);
  if (typeof s.illuminance === "number") out.push(`${s.illuminance} лк`);
  if (typeof s.power === "number") out.push(`${fmt(s.power)} Вт`);
  if (typeof s.contact_open === "boolean") out.push(s.contact_open ? "Открыто" : "Закрыто");
  if (typeof s.motion === "boolean") out.push(s.motion ? "Движение" : "Тихо");
  if (typeof s.leak === "boolean") out.push(s.leak ? "Протечка!" : "Сухо");
  if (typeof s.smoke === "boolean") out.push(s.smoke ? "Дым!" : "Чисто");
  if (d.kind === "button" && s.action) out.push(`${ACTIONS[s.action] || s.action} · ${ago(s.action_at)}`);
  if (typeof s.battery === "number" && s.battery <= 25) out.push(`батарея ${s.battery}%`);
  return out.join(" · ");
}

export function ago(unix) {
  if (!unix) return "";
  const s = Math.max(0, Math.round(Date.now() / 1000 - unix));
  if (s < 60) return "только что";
  if (s < 3600) return `${Math.floor(s / 60)} мин назад`;
  if (s < 86400) return `${Math.floor(s / 3600)} ч назад`;
  return new Date(unix * 1000).toLocaleDateString("ru-RU", { day: "numeric", month: "short" });
}
