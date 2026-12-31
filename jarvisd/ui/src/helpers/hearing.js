// Мастер «Подобрать слух»: попытки живут только во вкладке, совет считает колонка (POST /api/wake/probe).

export const PROBE = "/api/wake/probe";
/** С какого числа попыток колонка даёт совет. */
export const MIN_ATTEMPTS = 3;
/** Больше попыток не держим: колонка всё равно смотрит только на последние. */
export const MAX_ATTEMPTS = 10;
const FLOOR_DB = -96;

function plural(n, one, few, many) {
  const tens = n % 100;
  const last = n % 10;
  if (tens >= 11 && tens <= 14) return many;
  if (last === 1) return one;
  if (last >= 2 && last <= 4) return few;
  return many;
}

/** Уверенность модели: «0,71». */
export function formatProb(value) {
  const n = Number.isFinite(value) ? Math.min(1, Math.max(0, value)) : 0;
  return n.toFixed(2).replace(".", ",");
}

/** Громкость в dBFS: «−28 дБ», совсем тихо — «тишина». */
export function formatDb(value) {
  if (!Number.isFinite(value) || value <= FLOOR_DB) return "тишина";
  const n = Math.round(value);
  return n < 0 ? `−${-n} дБ` : `${n} дБ`;
}

/** Строка о попытке для списка. */
export function attemptLine(index, attempt, wakesFrom) {
  const parts = [`Попытка ${index + 1}: уверенность ${formatProb(attempt?.peak)}`, `громкость ${formatDb(attempt?.level_dbfs)}`];
  parts.push(Number.isInteger(wakesFrom) ? `сработало бы с чувствительности ${wakesFrom}` : "не сработало бы даже на 10");
  return parts.join(", ");
}

/** Новая попытка в конец списка, старые сверх предела отбрасываются. */
export function addAttempt(list, attempt, wakesFrom) {
  const entry = {
    peak: Number(attempt?.peak) || 0,
    level_dbfs: Number.isFinite(attempt?.level_dbfs) ? attempt.level_dbfs : FLOOR_DB,
    peak_dbfs: Number.isFinite(attempt?.peak_dbfs) ? attempt.peak_dbfs : FLOOR_DB,
    wakes_from: Number.isInteger(wakesFrom) ? wakesFrom : null,
  };
  return [...list, entry].slice(-MAX_ATTEMPTS);
}

/** Что отправить колонке: только числа замера, без подписей. */
export function probeBody(list) {
  return { attempts: list.slice(-(MAX_ATTEMPTS - 1)).map(({ peak, level_dbfs, peak_dbfs }) => ({ peak, level_dbfs, peak_dbfs })) };
}

/** Сколько ещё попыток до совета: «Ещё 2 попытки до совета» или пустая строка. */
export function attemptsLeft(count) {
  const left = MIN_ATTEMPTS - count;
  if (left <= 0) return "";
  return `Ещё ${left} ${plural(left, "попытка", "попытки", "попыток")} до совета`;
}

/**
 * Что поменять по совету: только то, что совет действительно меняет и что отличается от текущих настроек.
 * Совет «ok» подбирает чувствительность, «louder» и «quieter» — общее усиление. Второе значение в совете —
 * это лишь то, что стояло во время замера: его не возвращаем, если человек успел сдвинуть ползунок сам.
 * null — менять нечего.
 */
export function adviceChanges(advice, settings) {
  if (!advice) return null;
  const changes = {};
  if (advice.kind === "ok" && Number.isInteger(advice.sensitivity) && advice.sensitivity >= 1 && advice.sensitivity <= 10
    && advice.sensitivity !== settings?.wake_sensitivity) {
    changes.wake_sensitivity = advice.sensitivity;
  }
  if ((advice.kind === "louder" || advice.kind === "quieter")
    && Number.isInteger(advice.gain_db) && advice.gain_db >= 0 && advice.gain_db <= 42
    && advice.gain_db !== (settings?.mic_gain_db ?? 0)) {
    changes.mic_gain_db = advice.gain_db;
  }
  return Object.keys(changes).length ? changes : null;
}

/** Подпись после «Применить»: что стало и что было. */
export function appliedMessage(changes, settings) {
  const parts = [];
  if (changes?.wake_sensitivity !== undefined) {
    parts.push(`чувствительность ${changes.wake_sensitivity} (было ${settings?.wake_sensitivity ?? "—"})`);
  }
  if (changes?.mic_gain_db !== undefined) {
    parts.push(`общее усиление +${changes.mic_gain_db} дБ (было +${settings?.mic_gain_db ?? 0} дБ)`);
  }
  if (!parts.length) return "Менять нечего";
  const text = parts.join(", ");
  return text[0].toUpperCase() + text.slice(1);
}

/** После смены усиления старые попытки уже не про то: их надо записать заново. */
export function keepAttempts(changes) {
  return changes?.mic_gain_db === undefined;
}

/** Усиление поменяли после замеров (ползунком или «Применить»): старые попытки уже не про то. */
export function gainChanged(measuredGain, settings) {
  return Number.isInteger(measuredGain) && measuredGain !== (settings?.mic_gain_db ?? 0);
}

/** Пояснение, заденет ли совет чувствительность во время музыки и во время ответа. */
export function conditionsNote(settings) {
  const music = Number(settings?.wake_sensitivity_music) || 0;
  const reply = Number(settings?.wake_sensitivity_reply) || 0;
  if (music && reply) {
    return "Для музыки и для ответа чувствительность задана отдельно: совет её не меняет.";
  }
  if (music) {
    return "Во время ответа колонка слушает с общей чувствительностью, поэтому совет изменит и её. Для музыки она задана отдельно и не поменяется.";
  }
  if (reply) {
    return "Во время музыки колонка слушает с общей чувствительностью, поэтому совет изменит и её. Для ответа она задана отдельно и не поменяется.";
  }
  return "Во время музыки и во время ответа колонка слушает с этой же общей чувствительностью, поэтому совет изменит и их.";
}
