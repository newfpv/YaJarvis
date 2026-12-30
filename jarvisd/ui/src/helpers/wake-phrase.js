const MAX_PHRASE_LEN = 48;
const HAS_LETTER = /\p{L}/u;
const ALLOWED_CHARS = /^[\p{L}\p{N} \-'’]+$/u;

/**
 * Проверка названия фразы активации по тем же правилам, что и в jarvis/core/src/wake_profiles.rs::phrase().
 */
export function validateWakePhrase(input) {
  const value = String(input ?? "").trim().split(/\s+/).filter(Boolean).join(" ");
  if (!value) {
    return { ok: false, value, error: "Введите слово или фразу" };
  }
  if ([...value].length > MAX_PHRASE_LEN) {
    return { ok: false, value, error: `Фраза должна быть не длиннее ${MAX_PHRASE_LEN} символов` };
  }
  if (!HAS_LETTER.test(value)) {
    return { ok: false, value, error: "Фраза должна содержать хотя бы одну букву" };
  }
  if (!ALLOWED_CHARS.test(value)) {
    return { ok: false, value, error: "Разрешены только буквы, цифры, пробелы, дефис и апостроф" };
  }
  return { ok: true, value, error: "" };
}
