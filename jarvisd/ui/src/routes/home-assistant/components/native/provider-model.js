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
