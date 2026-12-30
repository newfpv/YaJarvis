// Как страница «Умный дом» раскладывает сущности Home Assistant по разделам и рисует их.

import { packShape } from "#helpers/core.js";

export const domain = (e) => e.entity_id.split(".")[0];

/** Домены, у которых пользователь выбирает тип: основной свет, свет или не свет. */
export const TYPED = ["light", "switch", "input_boolean"];

export const KINDS = [
  ["main_light", "Основной свет", "Включается на «включи свет» в комнате: люстра, клавиша выключателя."],
  ["light", "Свет", "Лампа, торшер, лента. Включается по имени и на «весь свет»."],
  ["device", "Не свет", "Подсветка прибора, дисплей, служебный переключатель. На «свет» не реагирует."],
];
export const KIND_LABEL = Object.fromEntries(KINDS.map(([id, label]) => [id, label]));
export const kindOf = (e) => e.kind || e.auto_kind || "device";

export const SCENARIO = ["scene", "script", "automation"];
/** Служебные сущности: показываем только по переключателю «Служебные». */
const SERVICE = [
  "update", "device_tracker", "zone", "sun", "tts", "stt", "conversation", "event", "image", "wake_word",
  "assist_satellite", "notify", "text", "time", "date", "datetime", "number", "select", "button", "input_button",
  "person", "calendar", "todo", "input_text", "input_number", "input_select", "input_datetime", "counter", "timer",
];
export const isService = (e) => SERVICE.includes(domain(e)) || e.hidden_in_ha;

export const CATS = [
  { id: "light", label: "Свет", icon: "bulb" },
  { id: "climate", label: "Климат", icon: "thermo" },
  { id: "power", label: "Розетки и реле", icon: "plug" },
  { id: "cover", label: "Шторы", icon: "blinds" },
  { id: "vacuum", label: "Уборка", icon: "vacuum" },
  { id: "media", label: "Медиа", icon: "tv" },
  { id: "security", label: "Безопасность", icon: "lock" },
  { id: "sensor", label: "Датчики", icon: "gauge" },
  { id: "other", label: "Прочее", icon: "dots" },
];
const CAT_ORDER = Object.fromEntries(CATS.map((c, i) => [c.id, i]));
export const catOrder = (e) => CAT_ORDER[catOf(e)];

export function catOf(e) {
  const d = domain(e);
  const k = kindOf(e);
  if (TYPED.includes(d) && (k === "main_light" || k === "light")) return "light";
  if (["climate", "fan", "humidifier", "water_heater"].includes(d)) return "climate";
  if (["switch", "input_boolean"].includes(d)) return "power";
  if (d === "cover" || d === "valve") return "cover";
  if (d === "vacuum" || d === "lawn_mower") return "vacuum";
  if (["media_player", "remote"].includes(d)) return "media";
  if (["lock", "camera", "alarm_control_panel", "siren"].includes(d)) return "security";
  if (["sensor", "binary_sensor", "weather"].includes(d)) return "sensor";
  return "other";
}

export const POWER = ["light", "switch", "fan", "input_boolean", "humidifier", "media_player", "climate", "water_heater", "siren"];
const PASSIVE = ["sensor", "binary_sensor", "weather", "camera"];

export function isOn(e) {
  if (PASSIVE.includes(domain(e))) return false;
  return !["off", "unavailable", "unknown", "idle", "standby", "closed", "docked", "locked", "paused"].includes(e.state);
}

const STATES = {
  on: "Включено", off: "Выключено", unavailable: "Недоступно", unknown: "Нет данных", docked: "На базе",
  cleaning: "Убирает", returning: "Едет на базу", paused: "Пауза", idle: "Ожидает", open: "Открыто", closed: "Закрыто",
  opening: "Открывается", closing: "Закрывается", locked: "Заперто", unlocked: "Не заперто", playing: "Играет",
  home: "Дома", not_home: "Не дома", heat: "Обогрев", cool: "Охлаждение", auto: "Авто", dry: "Осушение",
  fan_only: "Вентиляция", heat_cool: "Авто", standby: "Ожидание", error: "Ошибка", jammed: "Заклинило",
  sunny: "Солнечно", cloudy: "Облачно", partlycloudy: "Переменная облачность", rainy: "Дождь", snowy: "Снег",
  clear_night: "Ясно", fog: "Туман", pouring: "Ливень", windy: "Ветрено", lightning: "Гроза",
};
const BINARY = {
  door: ["Открыта", "Закрыта"], window: ["Открыто", "Закрыто"], opening: ["Открыто", "Закрыто"],
  motion: ["Движение", "Тихо"], occupancy: ["Кто-то есть", "Никого"], presence: ["Кто-то есть", "Никого"],
  moisture: ["Протечка!", "Сухо"], smoke: ["Дым!", "Чисто"], gas: ["Газ!", "Чисто"], battery: ["Разряжена", "Норма"],
  connectivity: ["На связи", "Нет связи"], plug: ["Вставлено", "Свободно"], problem: ["Проблема", "Норма"],
};

export function isNumericSensor(e) {
  if (!e || domain(e) !== "sensor") return false;
  if (!String(e.state ?? "").trim()) return false;
  return Number.isFinite(Number(e.state));
}

export function canRoundSensor(e) {
  // Сохранённое округление всегда можно выключить, даже если датчик недоступен.
  return e?.round ? domain(e) === "sensor" : isNumericSensor(e) && e.display_precision !== 0;
}

export function formatNumber(raw, round = false) {
  if (!String(raw ?? "").trim()) return "—";
  const n = Number(raw);
  if (!Number.isFinite(n)) return raw;
  if (round) {
    const r = Math.sign(n) * Math.round(Math.abs(n));
    return String(r === 0 ? 0 : r);
  }
  return Number.isInteger(n) ? String(n) : n.toFixed(1).replace(/\.0$/, "");
}

export function roundHint(e) {
  if (e?.display_precision === 0) {
    return "В Home Assistant уже задана точность без десятых. Можно сбросить сохранённый выбор.";
  }
  if (isNumericSensor(e)) {
    const rounded = formatNumber(e.state, true);
    const exact = formatNumber(e.state, false);
    if (rounded !== exact) {
      const unit = e?.attributes?.unit_of_measurement ? ` ${e.attributes.unit_of_measurement}` : "";
      return `В панели и голосом: ${rounded}${unit} вместо ${exact}${unit}`;
    }
  }
  return "Показывать и озвучивать целое число без десятых";
}

export function stateText(e) {
  const a = e.attributes || {};
  const d = domain(e);
  if (d === "binary_sensor" && BINARY[a.device_class]) {
    const [yes, no] = BINARY[a.device_class];
    if (e.state === "on") return yes;
    if (e.state === "off") return no;
  }
  if (d === "sensor" && !String(e.state ?? "").trim()) return "—";
  const round = d === "sensor" && (e.round || e.display_precision === 0);
  if (a.unit_of_measurement && !["unavailable", "unknown"].includes(e.state)) {
    const v = formatNumber(e.state, round);
    return `${v} ${a.unit_of_measurement}`;
  }
  if (round && isNumericSensor(e)) {
    return formatNumber(e.state, true);
  }
  return STATES[e.state] || e.state;
}

export function ago(iso) {
  if (!iso) return "";
  const t = Date.parse(iso);
  if (!Number.isFinite(t)) return "";
  const sec = Math.max(0, Math.floor((Date.now() - t) / 1000));
  if (sec < 60) return "только что";
  const min = Math.floor(sec / 60);
  if (min < 60) return `${min} мин назад`;
  const hr = Math.floor(min / 60);
  if (hr < 24) return `${hr} ч назад`;
  return `${Math.floor(hr / 24)} дн назад`;
}

export function details(e) {
  const a = e.attributes || {};
  const d = domain(e);
  const out = [];
  if (d === "light" && e.state === "on" && a.brightness != null) out.push(`${Math.round(a.brightness / 2.55)}%`);
  if (d === "light" && e.state === "on" && a.color_temp_kelvin != null && a.color_mode === "color_temp") out.push(`${a.color_temp_kelvin} K`);
  if (a.current_temperature != null) out.push(`${a.current_temperature}°`);
  if (a.temperature != null && d !== "sensor" && d !== "weather") out.push(`→ ${a.temperature}°`);
  if (a.current_position != null) out.push(`${a.current_position}%`);
  if (a.battery_level != null) out.push(`заряд ${a.battery_level}%`);
  if (SCENARIO.includes(d) && a.last_triggered) {
    const t = ago(a.last_triggered);
    if (t) out.push(`запуск ${t}`);
  }
  return out.join(" · ");
}

const COLOR_MODES = ["rgb", "rgbw", "rgbww", "hs", "xy"];
const colorModes = (e) => (Array.isArray(e?.attributes?.supported_color_modes) ? e.attributes.supported_color_modes : []);

export const hasBrightness = (e) =>
  domain(e) === "light"
  && (e.attributes?.brightness != null
    || (e.attributes?.color_mode && e.attributes.color_mode !== "onoff")
    || colorModes(e).some((m) => m && m !== "onoff" && m !== "unknown"));

export const hasColor = (e) =>
  domain(e) === "light"
  && (Array.isArray(e.attributes?.rgb_color)
    || COLOR_MODES.includes(e.attributes?.color_mode)
    || colorModes(e).some((m) => COLOR_MODES.includes(m)));

export const hasColorTemp = (e) =>
  domain(e) === "light"
  && (e.attributes?.color_temp_kelvin != null
    || e.attributes?.color_mode === "color_temp"
    || colorModes(e).includes("color_temp"));

/** Эффекты лампы без повторов: WLED отдаёт одинаковые названия, а список на странице повторов не терпит. */
export const effectsOf = (e) => [...new Set(Array.isArray(e?.attributes?.effect_list) ? e.attributes.effect_list.filter(Boolean) : [])];

export const hasEffects = (e) => domain(e) === "light" && effectsOf(e).length > 0;

export const LIGHT_PRESETS = [
  { name: "Тёплый", rgb: [255, 197, 143] },
  { name: "Белый", rgb: [255, 255, 255] },
  { name: "Красный", rgb: [255, 59, 48] },
  { name: "Оранжевый", rgb: [255, 149, 0] },
  { name: "Жёлтый", rgb: [255, 214, 10] },
  { name: "Зелёный", rgb: [52, 199, 89] },
  { name: "Бирюзовый", rgb: [50, 215, 210] },
  { name: "Голубой", rgb: [10, 132, 255] },
  { name: "Синий", rgb: [88, 86, 214] },
  { name: "Розовый", rgb: [255, 55, 165] },
];

export function rgbToHex(rgb) {
  if (!Array.isArray(rgb) || rgb.length !== 3) return "#ffc46b";
  return "#" + rgb.map((v) => Math.max(0, Math.min(255, Math.round(Number(v) || 0))).toString(16).padStart(2, "0")).join("");
}

export function hexToRgb(hex) {
  const m = /^#?([0-9a-f]{6})$/i.exec(String(hex || "").trim());
  if (!m) return null;
  const n = parseInt(m[1], 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}

export function lightColorName(rgb) {
  if (!Array.isArray(rgb) || rgb.length !== 3) return "";
  const hit = LIGHT_PRESETS.find((p) =>
    Math.abs(p.rgb[0] - rgb[0]) <= 6
    && Math.abs(p.rgb[1] - rgb[1]) <= 6
    && Math.abs(p.rgb[2] - rgb[2]) <= 6,
  );
  return hit ? hit.name : rgbToHex(rgb).toUpperCase();
}

export function kelvinToRgb(kelvin) {
  const t = Math.max(1000, Math.min(12000, Number(kelvin) || 4000)) / 100;
  const clamp = (v) => Math.max(0, Math.min(255, Math.round(v)));
  const r = t <= 66 ? 255 : 329.698727446 * ((t - 60) ** -0.1332047592);
  const g = t <= 66 ? 99.4708025861 * Math.log(t) - 161.1195681661 : 288.1221695283 * ((t - 60) ** -0.0755148492);
  const b = t >= 66 ? 255 : t <= 19 ? 0 : 138.5177312231 * Math.log(t - 10) - 305.0447927307;
  return [clamp(r), clamp(g), clamp(b)];
}

export function lightBubbleStyle(e) {
  if (!e || domain(e) !== "light" || !isOn(e)) return "";
  const a = e.attributes || {};
  let rgb = Array.isArray(a.rgb_color) && a.rgb_color.length === 3 ? a.rgb_color : null;
  if (!rgb && a.color_temp_kelvin != null) rgb = kelvinToRgb(a.color_temp_kelvin);
  if (!rgb) return "";
  const [r, g, b] = rgb.map((v) => Math.max(0, Math.min(255, Math.round(Number(v) || 0))));
  const fg = 0.299 * r + 0.587 * g + 0.114 * b > 155 ? "#1b1408" : "#ffffff";
  return `background: rgb(${r} ${g} ${b}); color: ${fg}; box-shadow: 0 0 20px rgb(${r} ${g} ${b} / .45);`;
}

export const SHAPES = {
  bulb: '<path d="M9 18h6M10 22h4"/><path d="M12 2a7 7 0 0 0-4 12.7c.6.5 1 1.2 1 2V17h6v-.3c0-.8.4-1.5 1-2A7 7 0 0 0 12 2Z"/>',
  main: '<path d="M12 2v5"/><path d="M4.5 14a7.5 7.5 0 0 1 15 0Z"/><path d="M9.5 17.5a2.5 2.5 0 0 0 5 0"/>',
  thermo: '<path d="M14 4v10.54a4 4 0 1 1-4 0V4a2 2 0 0 1 4 0Z"/>',
  fan: '<path d="M10.8 9.2C9 5.4 10.2 2 13 2c2.4 0 3 2.6 1.2 5.3l-1.6 2.4"/><path d="M14.8 10.8c3.8-1.8 7.2-.6 7.2 2.2 0 2.4-2.6 3-5.3 1.2l-2.4-1.6"/><path d="M13.2 14.8c1.8 3.8.6 7.2-2.2 7.2-2.4 0-3-2.6-1.2-5.3l1.6-2.4"/><path d="M9.2 13.2C5.4 15 2 13.8 2 11c0-2.4 2.6-3 5.3-1.2l2.4 1.6"/><circle cx="12" cy="12" r="1.6"/>',
  drop: '<path d="M12 22a7 7 0 0 0 7-7c0-2-1-3.9-3-5.5S12.5 5.5 12 3c-.5 2.5-2 4.9-4 6.5S5 13 5 15a7 7 0 0 0 7 7Z"/>',
  plug: '<path d="M12 22v-5M9 8V2M15 8V2"/><path d="M18 8v5a4 4 0 0 1-4 4h-4a4 4 0 0 1-4-4V8Z"/>',
  blinds: '<path d="M3 3h18M20 7H8M20 11H8M10 19h10M8 15h12M4 3v14"/><circle cx="4" cy="19" r="2"/>',
  vacuum: '<circle cx="12" cy="12" r="9"/><circle cx="12" cy="12" r="3"/><path d="M12 3v3"/>',
  tv: '<rect width="20" height="14" x="2" y="3" rx="2"/><path d="M8 21h8M12 17v4"/>',
  lock: '<rect width="18" height="11" x="3" y="11" rx="2"/><path d="M7 11V7a5 5 0 0 1 10 0v4"/>',
  camera: '<path d="m16 13 5.2 3.5a.5.5 0 0 0 .8-.4V7.9a.5.5 0 0 0-.8-.4L16 11"/><rect width="14" height="12" x="2" y="6" rx="2"/>',
  gauge: '<path d="m12 14 4-4"/><path d="M3.34 19a10 10 0 1 1 17.32 0"/>',
  door: '<path d="M13 4h3a2 2 0 0 1 2 2v14M2 20h3M13 20h9M10 12v.01"/><path d="M13 4.56v16.01a.5.5 0 0 1-.6.48L5 19.4V5.56a2 2 0 0 1 1.5-1.94l4-1A2 2 0 0 1 13 4.56Z"/>',
  motion: '<circle cx="13" cy="4" r="2"/><path d="m7 21 3-6 3 3v5M7 12l3-3 4 2 3 3M10 9l1 6"/>',
  sun: '<circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M6.3 17.7l-1.4 1.4M19.1 4.9l-1.4 1.4"/>',
  coffee: '<path d="M3 9h14v8a4 4 0 0 1-4 4H7a4 4 0 0 1-4-4ZM17 10h2a3 3 0 0 1 0 6h-2M6 3v2m4-2v2m4-2v2"/>',
  washer: '<rect x="4" y="2" width="16" height="20" rx="2"/><circle cx="12" cy="14" r="5"/><path d="M7 6h.01M10 6h.01M7 14q2.5-2 5 0t5 0"/>',
  paw: '<ellipse cx="4.5" cy="10" rx="1.7" ry="2.2"/><ellipse cx="9" cy="5.5" rx="1.7" ry="2.3"/><ellipse cx="15" cy="5.5" rx="1.7" ry="2.3"/><ellipse cx="19.5" cy="10" rx="1.7" ry="2.2"/><path d="M6 16l3-4a3.7 3.7 0 0 1 6 0l3 4a3 3 0 0 1-3.2 4.7 10 10 0 0 0-5.6 0A3 3 0 0 1 6 16Z"/>',
  plant: '<path d="M12 21v-6c0-6-4-8-10-8 0 6 4 9 10 9m0-4c0-6 4-9 10-9 0 6-4 9-10 9M6 21h12"/>',
  monitor: '<rect x="2" y="3" width="20" height="14" rx="2"/><path d="M12 17v4M8 21h8"/>',
  wifi: '<path d="M5 12.5a10 10 0 0 1 14 0M8.5 16a5 5 0 0 1 7 0M12 19.5h.01M1.5 9a15 15 0 0 1 21 0"/>',
  battery: '<rect x="2" y="6" width="17" height="12" rx="2"/><path d="M22 10v4M6 10v4m4-4v4"/>',
  folder: '<path d="M3 6a2 2 0 0 1 2-2h5l3 3h6a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z"/>',
  dots: '<circle cx="12" cy="12" r="1"/><circle cx="19" cy="12" r="1"/><circle cx="5" cy="12" r="1"/>',
  play: '<polygon points="6 3 20 12 6 21 6 3"/>',
  gear: '<path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z"/><circle cx="12" cy="12" r="3"/>',
  bolt: '<path d="M13 2 3 14h9l-1 8 10-12h-9l1-8z"/>',
  search: '<circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/>',
  refresh: '<path d="M21 12a9 9 0 0 0-9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M3 12a9 9 0 0 0 9 9 9.75 9.75 0 0 0 6.74-2.74L21 16"/><path d="M16 16h5v5"/>',
  eyeOff: '<path d="M10.73 5.08A10.43 10.43 0 0 1 12 5c7 0 10 7 10 7a13.16 13.16 0 0 1-1.67 2.68M6.61 6.61A13.53 13.53 0 0 0 2 12s3 7 10 7a9.74 9.74 0 0 0 5.39-1.61M2 2l20 20"/><path d="M14.12 14.12a3 3 0 1 1-4.24-4.24"/>',
  edit: '<path d="M21.17 6.81a1 1 0 0 0-3.99-3.99L3.84 16.17a2 2 0 0 0-.5.83l-1.32 4.35a.5.5 0 0 0 .62.62l4.35-1.32a2 2 0 0 0 .83-.5z"/>',
  home: '<path d="M3 10.5 12 3l9 7.5V20a1 1 0 0 1-1 1h-5v-6h-6v6H4a1 1 0 0 1-1-1Z"/>',
  x: '<path d="M18 6 6 18M6 6l12 12"/>',
  ext: '<path d="M15 3h6v6M10 14 21 3M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/>',
  check: '<path d="M20 6 9 17l-5-5"/>',
  mic: '<path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z"/><path d="M19 10v2a7 7 0 0 1-14 0v-2M12 19v3"/>',
  clock: '<circle cx="12" cy="12" r="10"/><path d="M12 6v6l4 2"/>',
  sunrise: '<path d="M12 2v8M4.93 10.93l1.41 1.41M2 18h2M20 18h2M19.07 10.93l-1.41 1.41M22 22H2M8 6l4-4 4 4M16 18a4 4 0 0 0-8 0"/>',
  sensor: '<path d="M22 12h-4l-3 9L9 3l-3 9H2"/>',
  arrowDown: '<path d="M12 5v14M19 12l-7 7-7-7"/>',
  plus: '<path d="M5 12h14M12 5v14"/>',
  trash: '<path d="M3 6h18M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/>',
  up: '<path d="m18 15-6-6-6 6"/>',
  down: '<path d="m6 9 6 6 6-6"/>',
  sliders: '<path d="M21 4h-7M10 4H3M21 12h-9M8 12H3M21 20h-5M12 20H3M14 2v4M8 10v4M16 18v4"/>',
  speaker: '<path d="M11 4.7a.7.7 0 0 0-1.2-.5L6.4 7.6A1.4 1.4 0 0 1 5.4 8H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.4a1.4 1.4 0 0 1 1 .4l3.4 3.4a.7.7 0 0 0 1.2-.5z"/><path d="M16 9a5 5 0 0 1 0 6"/>',
  sparkles: '<path d="M9.9 15.5 12 21l2.1-5.5L20 13l-5.9-2.5L12 5l-2.1 5.5L4 13z"/>',
  pause: '<rect x="6" y="4" width="4" height="16" rx="1"/><rect x="14" y="4" width="4" height="16" rx="1"/>',
};

export const svg = (name, cls = "i") =>
  `<svg class="${cls}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${packShape(name) ?? SHAPES[name] ?? SHAPES.dots}</svg>`;

export function iconOf(e) {
  const d = domain(e);
  const dc = e.attributes?.device_class;
  if (catOf(e) === "light") return kindOf(e) === "main_light" ? "main" : "bulb";
  if (d === "fan") return "fan";
  if (d === "humidifier" || dc === "humidity" || dc === "moisture") return "drop";
  if (d === "camera") return "camera";
  if (d === "weather") return "sun";
  if (dc === "door" || dc === "window" || dc === "opening" || dc === "garage_door") return "door";
  if (dc === "motion" || dc === "occupancy" || dc === "presence") return "motion";
  if (dc === "power" || dc === "energy" || dc === "voltage" || dc === "current") return "bolt";
  if (dc === "temperature") return "thermo";
  return CATS.find((c) => c.id === catOf(e))?.icon || "dots";
}

// ——— Устройства ———
// HA присылает 500 сущностей, а приборов в доме десятки: у розетки есть ещё «защита от детей»,
// «индикатор», датчик мощности. Собираем их обратно в устройство по device_id из реестра HA
// (у Zigbee это IEEE-адрес прибора, у Wi-Fi — MAC/серийник), поэтому одинаковые розетки не слипаются.

const CONTROL = ["light", "switch", "fan", "input_boolean", "humidifier", "media_player", "climate", "water_heater",
  "cover", "valve", "vacuum", "lawn_mower", "lock", "siren"];
/** Больше стольких выходов — это шлюз или хаб: показываем выходы отдельными карточками. */
export const HUB_CONTROLS = 4;

export const isControl = (e) => CONTROL.includes(domain(e)) && !e.sub;

const byImportance = (a, b) =>
  catOrder(a) - catOrder(b) || (a.name || a.entity_id).localeCompare(b.name || b.entity_id, "ru");

/** Имя выхода без имени устройства: «Выключатель зал Клавиша 1» → «Клавиша 1». */
export function shortName(e, deviceName) {
  const n = e.name || e.entity_id;
  if (deviceName && n.toLowerCase().startsWith(deviceName.toLowerCase())) {
    const rest = n.slice(deviceName.length).replace(/^[\s_\-–—:·]+/, "").trim();
    if (rest) return rest;
  }
  return n;
}

function unit(key, members, dev) {
  const controls = members.filter(isControl).sort(byImportance);
  const primary = controls[0] || [...members].sort(byImportance)[0];
  const multi = controls.length > 1;
  return {
    key,
    deviceId: key.startsWith("e:") ? "" : key,
    primary,
    controls,
    members,
    name: multi && dev?.name ? dev.name : primary.name,
    deviceName: dev?.name || "",
    area: primary.area || dev?.area || "",
    cat: catOf(primary),
    model: [dev?.manufacturer, dev?.model].filter(Boolean).join(" "),
  };
}

/** Карточки устройств из видимых сущностей. devices — реестр HA из /panel, splitDevices — Set<device_id> для разделения. */
export function buildUnits(list, devices = {}, splitDevices = null) {
  const groups = new Map();
  for (const e of list) {
    const k = e.device_id || "e:" + e.entity_id;
    let g = groups.get(k);
    if (!g) groups.set(k, (g = []));
    g.push(e);
  }
  const out = [];
  for (const [key, members] of groups) {
    const dev = devices[key];
    const forceSplit = !key.startsWith("e:") && (
      members.filter(isControl).length > HUB_CONTROLS
      || Boolean(splitDevices?.has(key))
    );
    if (forceSplit) {
      for (const m of members) out.push(unit("e:" + m.entity_id, [m], dev));
      continue;
    }
    out.push(unit(key, members, dev));
  }
  return out;
}

/** Управляемые каналы одного прибора (например, клавиши выключателя) для переключения в шторке. */
export function deviceControls(allEntities, entity) {
  if (!entity?.device_id) return [];
  const list = allEntities
    .filter((x) => x.device_id === entity.device_id && isControl(x) && !isService(x))
    .sort(byImportance);
  if (list.length < 2 || list.length > HUB_CONTROLS) return [];
  if (!list.some((x) => x.entity_id === entity.entity_id)) return [];
  return list;
}

// ——— Конструктор «ЕСЛИ → ТО» и человекопонятные подписи ———

export const WEEKDAY_LABELS = [
  ["mon", "Пн"],
  ["tue", "Вт"],
  ["wed", "Ср"],
  ["thu", "Чт"],
  ["fri", "Пт"],
  ["sat", "Сб"],
  ["sun", "Вс"],
];
const WEEKDAY_MAP = Object.fromEntries(WEEKDAY_LABELS);

export const TRIGGER_DEVICE_DOMAINS = new Set([
  "binary_sensor", "light", "switch", "input_boolean", "lock", "cover",
  "vacuum", "fan", "climate", "humidifier", "water_heater", "media_player", "person",
]);

export const ACTION_DEVICE_DOMAINS = new Set([
  "light", "switch", "input_boolean", "vacuum", "climate", "cover",
  "lock", "fan", "media_player", "humidifier", "water_heater", "button", "input_button",
]);

export function triggerStatesFor(e) {
  if (!e) return [["on", "Включилось"], ["off", "Выключилось"]];
  const d = domain(e);
  const dc = e.attributes?.device_class || "";
  if (d === "binary_sensor") {
    if (BINARY[dc]) return [["on", BINARY[dc][0]], ["off", BINARY[dc][1]]];
    return [["on", "Сработало"], ["off", "В норме"]];
  }
  if (d === "lock") return [["locked", "Заперт"], ["unlocked", "Отперт"]];
  if (d === "cover") return [["open", "Открылись"], ["closed", "Закрылись"]];
  if (d === "vacuum") {
    return [
      ["cleaning", "Начал уборку"],
      ["docked", "Вернулся на базу"],
      ["returning", "Едет на базу"],
      ["paused", "На паузе"],
      ["error", "Ошибка"],
    ];
  }
  if (d === "climate") {
    return [["heat", "Обогрев"], ["cool", "Охлаждение"], ["auto", "Авто"], ["off", "Выключился"]];
  }
  if (d === "media_player") {
    return [["playing", "Играет"], ["paused", "На паузе"], ["idle", "Ожидает"], ["off", "Выключен"]];
  }
  if (d === "person") return [["home", "Дома"], ["not_home", "Ушёл из дома"]];
  return [["on", "Включилось"], ["off", "Выключилось"]];
}

export function deviceActionsFor(e) {
  const d = typeof e === "string" ? e : domain(e);
  const bri = typeof e === "object" && e ? hasBrightness(e) : false;
  if (d === "light") {
    return [
      { service: "light.turn_on", label: "Включить", needsBrightness: bri },
      { service: "light.turn_off", label: "Выключить" },
      { service: "light.toggle", label: "Переключить" },
    ];
  }
  if (d === "switch" || d === "input_boolean") {
    return [
      { service: `${d}.turn_on`, label: "Включить" },
      { service: `${d}.turn_off`, label: "Выключить" },
      { service: `${d}.toggle`, label: "Переключить" },
    ];
  }
  if (d === "vacuum") {
    return [
      { service: "vacuum.start", label: "Начать уборку" },
      { service: "vacuum.pause", label: "Пауза" },
      { service: "vacuum.stop", label: "Остановить" },
      { service: "vacuum.return_to_base", label: "На базу" },
      { service: "vacuum.locate", label: "Подать сигнал" },
    ];
  }
  if (d === "climate") {
    return [
      { service: "climate.turn_on", label: "Включить" },
      { service: "climate.turn_off", label: "Выключить" },
      { service: "climate.set_temperature", label: "Задать температуру", needsTemp: true },
      { service: "climate.set_hvac_mode", label: "Режим климата", needsHvac: true },
    ];
  }
  if (d === "water_heater") {
    return [
      { service: "water_heater.turn_on", label: "Включить" },
      { service: "water_heater.turn_off", label: "Выключить" },
      { service: "water_heater.set_temperature", label: "Задать температуру", needsTemp: true },
    ];
  }
  if (d === "cover") {
    return [
      { service: "cover.open_cover", label: "Открыть" },
      { service: "cover.close_cover", label: "Закрыть" },
      { service: "cover.stop_cover", label: "Стоп" },
      { service: "cover.set_cover_position", label: "Позиция (%)", needsPosition: true },
    ];
  }
  if (d === "lock") {
    return [
      { service: "lock.lock", label: "Запереть" },
      { service: "lock.unlock", label: "Отпереть" },
    ];
  }
  if (d === "fan") {
    return [
      { service: "fan.turn_on", label: "Включить" },
      { service: "fan.turn_off", label: "Выключить" },
      { service: "fan.toggle", label: "Переключить" },
    ];
  }
  if (d === "humidifier") {
    return [
      { service: "humidifier.turn_on", label: "Включить" },
      { service: "humidifier.turn_off", label: "Выключить" },
    ];
  }
  if (d === "media_player") {
    return [
      { service: "media_player.media_play", label: "Воспроизвести" },
      { service: "media_player.media_pause", label: "Пауза" },
      { service: "media_player.media_stop", label: "Стоп" },
      { service: "media_player.turn_on", label: "Включить" },
      { service: "media_player.turn_off", label: "Выключить" },
    ];
  }
  if (d === "button" || d === "input_button") {
    return [{ service: `${d}.press`, label: "Нажать" }];
  }
  if (d === "scene") return [{ service: "scene.turn_on", label: "Запустить сцену" }];
  if (d === "script") return [{ service: "script.turn_on", label: "Запустить скрипт" }];
  if (d === "automation") {
    return [
      { service: "automation.trigger", label: "Запустить" },
      { service: "automation.turn_on", label: "Включить" },
      { service: "automation.turn_off", label: "Выключить" },
    ];
  }
  return [
    { service: `${d}.turn_on`, label: "Включить" },
    { service: `${d}.turn_off`, label: "Выключить" },
  ];
}

export function parseDelaySeconds(hmsStr) {
  const parts = String(hmsStr || "").trim().split(":").map(Number);
  if (parts.length === 3 && parts.every(Number.isFinite)) {
    return Math.max(1, parts[0] * 3600 + parts[1] * 60 + parts[2]);
  }
  if (parts.length === 2 && parts.every(Number.isFinite)) {
    return Math.max(1, parts[0] * 60 + parts[1]);
  }
  return 5;
}

export function secondsToHms(total) {
  const s = Math.max(1, Math.min(86399, Math.round(Number(total) || 1)));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const rem = s % 60;
  return [h, m, rem].map((n) => String(n).padStart(2, "0")).join(":");
}

export function formatDelayRu(hmsStr) {
  const total = parseDelaySeconds(hmsStr);
  if (total < 60) return `${total} сек`;
  if (total % 3600 === 0) return `${total / 3600} ч`;
  if (total % 60 === 0 && total < 3600) return `${total / 60} мин`;
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  return [h ? `${h} ч` : "", m ? `${m} мин` : "", s ? `${s} сек` : ""].filter(Boolean).join(" ");
}

function entityName(id, entityMap) {
  if (!id) return "";
  if (Array.isArray(id)) return id.map((x) => entityName(x, entityMap)).join(", ");
  return entityMap.get(id)?.name || id;
}

export function formatTriggerRu(t, entityMap) {
  if (!t) return "";
  if (t.kind === "phrases") {
    const ph = (t.phrases || []).map((p) => `«${p}»`).join(", ");
    return `Скажу: ${ph}`;
  }
  if (t.kind === "all_states") return "Когда выполнены все условия";
  if (t.kind === "time") return `В ${t.at}`;
  if (t.kind === "sun") {
    const ev = t.event === "sunrise" ? "На рассвете" : "На закате";
    if (!t.offset || t.offset === "00:00:00") return ev;
    const neg = t.offset.startsWith("-");
    const dur = formatDelayRu(neg ? t.offset.slice(1) : t.offset);
    return `${ev} (${neg ? `за ${dur} до` : `через ${dur} после`})`;
  }
  if (t.kind === "state") {
    const ent = entityMap.get(t.entity_id);
    const name = ent?.name || t.entity_id;
    const labelFor = (val) => {
      if (!val) return "";
      const found = triggerStatesFor(ent).find(([v]) => v === val);
      return found ? found[1].toLowerCase() : (STATES[val] || val).toLowerCase();
    };
    const to = t.to ? ` → ${labelFor(t.to)}` : " изменилось";
    const hold = t.for ? ` (держится ${formatDelayRu(t.for)})` : "";
    return `${name}${to}${hold}`;
  }
  return t.summary || "Условие запуска";
}

export function formatConditionRu(c, entityMap) {
  if (!c) return "";
  if (c.kind === "weekdays") {
    return (c.weekdays || []).map((d) => WEEKDAY_MAP[d] || d).join(", ");
  }
  if (c.kind === "time_range") {
    if (c.after && c.before) return `с ${c.after} до ${c.before}`;
    if (c.after) return `после ${c.after}`;
    if (c.before) return `до ${c.before}`;
  }
  if (c.kind === "state") {
    const ent = entityMap.get(c.entity_id);
    const name = ent?.name || c.entity_id;
    const st = triggerStatesFor(ent).find(([v]) => v === c.state)?.[1] || STATES[c.state] || c.state;
    return `${name}: ${st.toLowerCase()}`;
  }
  return c.summary || "Дополнительное условие";
}

const SERVICE_VERB = {
  turn_on: "Включить",
  turn_off: "Выключить",
  toggle: "Переключить",
  start: "Запустить уборку",
  pause: "Пауза",
  stop: "Остановить",
  return_to_base: "На базу",
  locate: "Подать сигнал",
  open_cover: "Открыть",
  close_cover: "Закрыть",
  stop_cover: "Стоп",
  set_cover_position: "Позиция",
  lock: "Запереть",
  unlock: "Отпереть",
  press: "Нажать",
  trigger: "Запустить",
  set_temperature: "Температура",
  set_hvac_mode: "Режим",
  media_play: "Воспроизвести",
  media_pause: "Пауза",
  media_stop: "Стоп",
};

export function formatStepRu(s, entityMap, profileMap = null) {
  if (!s) return "";
  if (s.kind === "sound") return "Подать звуковой сигнал";
  if (s.kind === "delay") return `Подождать ${formatDelayRu(s.delay)}`;
  if (s.kind === "service") {
    if (s.entity_id === "script.yajarvis_say" || (s.service === "script.yajarvis_say")) {
      const vars = s.data?.variables || s.data || {};
      const txt = vars.text || "";
      const profId = vars.profile || vars.profile_id || "";
      const profName = profId ? (profileMap?.get(profId)?.name || profId) : "";
      const who = profName ? ` (${profName})` : "";
      return txt ? `Сказать колонкой${who}: «${txt}»` : `Сказать колонкой${who}`;
    }
    const [dom = "", act = ""] = (s.service || "").split(".");
    const who = entityName(s.entity_id, entityMap) || dom;
    const verb = SERVICE_VERB[act] || act;
    const extras = [];
    if (s.data?.brightness_pct != null) extras.push(`${s.data.brightness_pct}%`);
    if (Array.isArray(s.data?.rgb_color) && s.data.rgb_color.length === 3) {
      extras.push(`цвет ${lightColorName(s.data.rgb_color)}`);
    }
    if (s.data?.color_temp_kelvin != null) extras.push(`${s.data.color_temp_kelvin} K`);
    if (s.data?.effect) extras.push(`эффект «${s.data.effect}»`);
    if (s.data?.temperature != null) extras.push(`${s.data.temperature}°`);
    if (s.data?.hvac_mode) extras.push(STATES[s.data.hvac_mode] || s.data.hvac_mode);
    if (s.data?.position != null) extras.push(`${s.data.position}%`);
    const tail = extras.length ? ` (${extras.join(", ")})` : "";
    if (!s.entity_id) return `${s.service}${tail}`;
    return `${verb}: ${who}${tail}`;
  }
  return s.summary || "Действие";
}
