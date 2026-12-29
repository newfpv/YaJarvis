// View helpers for the bounded native provider card contract; no device-specific routing in UI.
export const asRgb = (value) => typeof value === "string" && /^#[0-9a-f]{6}$/i.test(value) ? value.toLowerCase() : null;

export function kelvin(mired) {
  return Number.isFinite(mired) && mired > 0 ? `${Math.round(1_000_000 / mired)} К` : "—";
}

export function stateLabel(device, locked = false, unavailable = false) {
  if (locked) return "Хранилище закрыто";
  if (unavailable || device.status === "unreachable") return "Нет связи";
  if (device.status !== "ready") return "Нужно обновить состояние";
  if (device.state?.on === true) return "Включено";
  if (device.state?.on === false) return "Выключено";
  return "Состояние неизвестно";
}

export function replaceDevice(providers, providerId, deviceId, card) {
  if (!card || card.id !== deviceId) throw new Error("Устройство не подтверждено сервером");
  return providers.map((p) => p.id !== providerId ? p : {
    ...p, devices: p.devices.map((d) => d.id === deviceId ? card : d),
  });
}

export const deviceKey = (providerId, deviceId) => JSON.stringify([providerId, deviceId]);

// Only a previously observed ready field may become a last-confirmed label.
// A repeated cached snapshot with the same value does not advance its age.
export function observeState(previous, state, at, force = false, upstream = false) {
  const next = { ...previous };
  const values = { on: typeof state?.on === "boolean" ? state.on : null,
    brightness: Number.isInteger(state?.brightness) && state.brightness >= 1 && state.brightness <= 100 ? state.brightness : null,
    rgb: asRgb(state?.rgb), temperature_mired: Number.isInteger(state?.temperature_mired) && state.temperature_mired > 0 ? state.temperature_mired : null };
  for (const [field, value] of Object.entries(values)) {
    if (value === null) continue;
    const knownTime = Number.isFinite(at) ? at : null;
    const same = next[field]?.value === value;
    if (!same) next[field] = { value, at: knownTime };
    else if (knownTime !== null && (force || next[field]?.at == null || (upstream && knownTime > next[field].at + 1500))) next[field] = { value, at: knownTime };
  }
  return next;
}
export const observedTime = (at) => Number.isFinite(at) ? new Date(at).toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit", second: "2-digit" }) : "";

// Cached observation ages are converted at snapshot receipt, never on a UI timer.
export function observationTime(ages, id, receipt) {
  if (!Array.isArray(ages) || !Number.isFinite(receipt)) return null;
  const item = ages.find((a) => a?.id === id);
  return Number.isInteger(item?.age_seconds) && item.age_seconds >= 0 && item.age_seconds <= 2592000
    ? receipt - item.age_seconds * 1000 : null;
}
