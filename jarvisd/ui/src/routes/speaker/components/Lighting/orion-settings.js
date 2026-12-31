const DEFAULT_MUSIC_PALETTE = ["#ff5a2a", "#2a8cff", "#7b2cff"];
const DEFAULT_ZONES = [
  "#ff7030", "#e2614a", "#c55364", "#a8447f", "#8b3699", "#6e27b3",
  "#5726ba", "#4631af", "#343da3", "#234997", "#11548c", "#006080",
];

const SCENE_KEYS = new Set(["candle", "breathe", "flow", "night", "static", "palette", "music", "off"]);
const ANIM_KEYS = ["music_shape", "music_motion", "music_anim_colors", "music_speed", "music_sensitivity", "music_react", "music_smooth"];
const SHAPES = [["legacy", "Прежняя светомузыка"], ["gradient", "Градиент"], ["symmetry", "Симметрия"], ["alternating", "Чередование"], ["rainbow", "Радуга"], ["solid", "Сплошной"]];
const MOTIONS = [["static", "Статика"], ["wave", "Волна"], ["breathe", "Дыхание"], ["flow", "Поток"], ["flash", "Вспышка"], ["spectrum", "Спектр"]];
const ANIM_DEFAULT = { music_shape: "legacy", music_motion: "static", music_anim_colors: ["#ff0080", "#0000ff"], music_speed: 1, music_sensitivity: 1, music_react: 1, music_smooth: 0.12 };

function parseAnimColors(raw) {
  let colors = raw;
  if (typeof raw === "string") { try { colors = JSON.parse(raw); } catch { colors = null; } }
  if (!Array.isArray(colors) || colors.length < 2 || colors.length > 4 || colors.some((c) => !/^#[0-9a-f]{6}$/i.test(c))) return [...ANIM_DEFAULT.music_anim_colors];
  return colors.map((c) => c.toLowerCase());
}

function normalizeHex(value, fallback) {
  const text = String(value ?? "").trim();
  if (/^#[0-9a-fA-F]{6}$/.test(text)) return text.toLowerCase();
  if (/^[0-9a-fA-F]{6}$/.test(text)) return "#" + text.toLowerCase();
  return fallback;
}

function clampNumber(value, min, max, fallback) {
  const num = Number(value);
  if (value === "" || value == null || !Number.isFinite(num)) return fallback;
  return Math.min(max, Math.max(min, num));
}

function parseZones(raw) {
  let list = raw;
  if (typeof raw === "string") {
    try { list = JSON.parse(raw); } catch { list = null; }
  }
  if (!Array.isArray(list)) return [...DEFAULT_ZONES];
  return Array.from({ length: 12 }, (_, i) => normalizeHex(list[i], DEFAULT_ZONES[i]));
}

function parseMusicPalette(raw) {
  let list = raw;
  if (typeof raw === "string") {
    try { list = JSON.parse(raw); } catch { list = null; }
  }
  if (!Array.isArray(list) || !list.length) return [...DEFAULT_MUSIC_PALETTE];
  const colors = list.slice(0, 6).map((c, i) => normalizeHex(c, DEFAULT_MUSIC_PALETTE[i % DEFAULT_MUSIC_PALETTE.length]));
  return colors.length ? colors : [...DEFAULT_MUSIC_PALETTE];
}

function readValues(values) {
  const v = values || {};
  const brightness = clampNumber(v.brightness, 0, 1, 0.25);
  const speed = clampNumber(v.speed, 0.05, 4, 1);
  const gamma = clampNumber(v.gamma, 1, 3, 2.2);
  const fps = Math.round(clampNumber(v.fps, 20, 30, 25));
  const seed = Math.round(clampNumber(v.seed, 0, 100002, 1));
  return {
    music_sync: v.music_sync === "energy" ? "energy" : "beat",
    music_shape: SHAPES.some(([key]) => key === v.music_shape) ? v.music_shape : ANIM_DEFAULT.music_shape,
    music_motion: MOTIONS.some(([key]) => key === v.music_motion) ? v.music_motion : ANIM_DEFAULT.music_motion,
    music_anim_colors: parseAnimColors(v.music_anim_colors),
    music_speed: clampNumber(v.music_speed, 0.05, 4, ANIM_DEFAULT.music_speed),
    music_sensitivity: clampNumber(v.music_sensitivity, 0, 4, ANIM_DEFAULT.music_sensitivity),
    music_react: clampNumber(v.music_react, 0, 1, ANIM_DEFAULT.music_react),
    music_smooth: clampNumber(v.music_smooth, 0, 1, ANIM_DEFAULT.music_smooth),
    enabled: Boolean(v.enabled),
    scene: SCENE_KEYS.has(v.scene) ? v.scene : "candle",
    auto_music: v.auto_music == null ? true : Boolean(v.auto_music),
    music_colors: ["palette", "cover", "warm", "custom"].includes(v.music_colors) ? v.music_colors : "palette",
    music_palette: parseMusicPalette(v.music_palette),
    idle_scene: typeof v.idle_scene === "string" && v.idle_scene ? v.idle_scene : "candle",
    brightness,
    speed,
    zones: parseZones(v.zones),
    gamma,
    fps,
    seed,
    color: normalizeHex(v.color, "#ff9b40"),
  };
}

function hexToRgb(hex) {
  const value = normalizeHex(hex, "#000000").slice(1);
  return [0, 2, 4].map((offset) => parseInt(value.slice(offset, offset + 2), 16));
}

function rgbToHex(rgb) {
  return "#" + rgb.map((part) => Math.max(0, Math.min(255, Math.round(part))).toString(16).padStart(2, "0")).join("");
}

function gradientZones(from, to) {
  const a = hexToRgb(from);
  const b = hexToRgb(to);
  return Array.from({ length: 12 }, (_, i) => {
    const t = i / 11;
    return rgbToHex(a.map((part, j) => part * (1 - t) + b[j] * t));
  });
}

function presetZones(stops) {
  const colors = stops.map(hexToRgb);
  return Array.from({ length: 12 }, (_, i) => {
    const t = i / 11;
    const [from, to, k] = t < 0.5
      ? [colors[0], colors[1], t * 2]
      : [colors[1], colors[2], (t - 0.5) * 2];
    return rgbToHex(from.map((part, j) => part * (1 - k) + to[j] * k));
  });
}

function fmtSpeed(value) {
  const text = Number(value).toFixed(2).replace(/0+$/, "");
  return "×" + (text.endsWith(".") ? text + "0" : text);
}


export { readValues, SHAPES, MOTIONS, ANIM_KEYS, normalizeHex, gradientZones, presetZones, fmtSpeed };

export function animation(settings) {
  const values = readValues(settings);
  const result = Object.fromEntries(ANIM_KEYS.map(key => [key, values[key]]));
  result.music_sync = values.music_sync;
  return result;
}

export function encode(patch) {
  return Object.fromEntries(Object.entries(patch).map(([key, value]) => [key, Array.isArray(value) ? JSON.stringify(value) : value]));
}

export function activate(settings) {
  return encode({ ...animation(settings), auto_music: true });
}

// Only animation fields cross the draft boundary, never power, EQ or brightness.
export function parsePreset(text) {
  const file = JSON.parse(text);
  const data = file?.settings ?? file;
  const colors = typeof data?.music_anim_colors === 'string'
    ? JSON.parse(data.music_anim_colors) : data?.music_anim_colors;
  const settings = animation(data);
  if (!Array.isArray(colors) || colors.length < 2 || colors.length > 4
    || !colors.every(c => typeof c === 'string' && /^#[0-9a-f]{6}$/i.test(c))
    || ANIM_KEYS.some(key => key !== 'music_anim_colors' && data[key] !== settings[key])
    || (data.music_sync !== undefined && data.music_sync !== settings.music_sync)) {
    throw new Error('Проверьте параметры анимации в файле');
  }
  return { name: typeof file.name === 'string' ? file.name.trim() : '', settings };
}
