// Время колонки: её часовой пояс может отличаться от пояса браузера.
const FIELDS = { year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23" };

/** Дата, у которой поля UTC показывают местное время пояса `tz`. */
export function zonedDate(now, tz) {
  try {
    const parts = Object.fromEntries(new Intl.DateTimeFormat("en-CA", tz ? { ...FIELDS, timeZone: tz } : FIELDS)
      .formatToParts(now).map(({ type, value }) => [type, Number(value)]));
    return new Date(Date.UTC(parts.year, parts.month - 1, parts.day, parts.hour, parts.minute, parts.second));
  } catch {
    return tz ? zonedDate(now, "") : now;
  }
}

export function weekNumber(local) {
  const day = new Date(Date.UTC(local.getUTCFullYear(), local.getUTCMonth(), local.getUTCDate()));
  day.setUTCDate(day.getUTCDate() + 4 - (day.getUTCDay() || 7));
  const yearStart = Date.UTC(day.getUTCFullYear(), 0, 1);
  return Math.ceil(((day - yearStart) / 864e5 + 1) / 7);
}

/** Сколько процентов суток уже прошло. */
export const dayShare = (local) => Math.floor((local.getUTCHours() * 60 + local.getUTCMinutes()) / 14.4);

export function zoneOffset(now, tz) {
  const minutes = Math.round((zonedDate(now, tz) - Math.floor(now / 1000) * 1000) / 60000);
  const hours = Math.floor(Math.abs(minutes) / 60);
  const rest = Math.abs(minutes) % 60;
  return `UTC${minutes < 0 ? "−" : "+"}${hours}${rest ? ":" + String(rest).padStart(2, "0") : ""}`;
}
