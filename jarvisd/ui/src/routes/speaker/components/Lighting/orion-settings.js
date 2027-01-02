const DEFAULT_ZONES = [
  "#ff7030", "#e2614a", "#c55364", "#a8447f", "#8b3699", "#6e27b3",
  "#5726ba", "#4631af", "#343da3", "#234997", "#11548c", "#006080",
];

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

function readValues(values) {
  const v = values || {};
  const brightness = clampNumber(v.brightness, 0, 1, 0.25);
  return {
    enabled: Boolean(v.enabled),
    scene: typeof v.scene === "string" ? v.scene : "static",
    speed: clampNumber(v.speed, 0.05, 4, 1),
    brightness,
    zones: parseZones(v.zones),
  };
}

export { readValues, normalizeHex };

export function encode(patch) {
  return Object.fromEntries(Object.entries(patch).map(([key, value]) => [key, Array.isArray(value) ? JSON.stringify(value) : value]));
}
