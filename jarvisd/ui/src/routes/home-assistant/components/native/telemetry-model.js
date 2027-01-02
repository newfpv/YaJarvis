// Bounded generic native meter contract. Display exact decimal text, not JS floats.
export const METRICS = Object.freeze({
  voltage: ["Напряжение", "V", 3], active_current: ["Ток", "A", 3], active_power: ["Активная мощность", "W", 3],
  reactive_power: ["Реактивная мощность", "var", 3], apparent_power: ["Полная мощность", "VA", 3],
  rms_voltage: ["Среднеквадратичное напряжение", "V", 3], rms_current: ["Среднеквадратичный ток", "A", 3], rms_power: ["Среднеквадратичная мощность", "W", 3],
  frequency: ["Частота", "Hz", 3], power_factor: ["Коэффициент мощности", "%", 2],
  cumulative_energy_imported: ["Получено энергии всего", "kWh", 6], cumulative_energy_exported: ["Отдано энергии всего", "kWh", 6],
  periodic_energy_imported: ["Получено энергии за период", "kWh", 6], periodic_energy_exported: ["Отдано энергии за период", "kWh", 6],
});
const decimal = (v, places) => typeof v === "string" && v.length <= 24 && new RegExp(`^-?(?:0|[1-9][0-9]*)(?:\\.[0-9]{1,${places}})?$`).test(v);
export function telemetryReply(raw, id) {
  if (!raw || raw.id !== id || !["ready", "partial", "unsupported", "unavailable"].includes(raw.status)
      || !Array.isArray(raw.readings) || raw.readings.length > Object.keys(METRICS).length) throw new Error("Колонка вернула непроверенные измерения.");
  const seen = new Set();
  const readings = raw.readings.map((r) => {
    const spec = Object.hasOwn(METRICS, r?.metric) ? METRICS[r.metric] : null;
    if (!spec || seen.has(r.metric) || r.unit !== spec[1] || (r.value !== null && !decimal(r.value, spec[2]))) throw new Error("Колонка вернула непроверенные измерения.");
    seen.add(r.metric);
    return { metric: r.metric, label: spec[0], unit: spec[1], value: r.value };
  });
  return { status: raw.status, readings };
}
