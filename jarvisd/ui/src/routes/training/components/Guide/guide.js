// Проводник «Обучения слова»: какой пункт открыть, решают данные колонки, а не память браузера.
import { needsReview } from "../TrainingRecords/records.js";

export const SAMPLES = 13;
export const WORDS = 10;
const READY = 20;
/** За один раз разбираем столько: у многих ждёт больше тысячи записей, и такое число только пугает. */
export const BATCH = 30;
const TARGET = 200;
const OWN_TARGET = 30;
const PATHS = ["choose", "better", "word", "all"];
// Сюда раньше вели ссылки на карточки полного вида.
const CARDS = ["training-records", "wake-training"];

/** choose — две кнопки, better и word — пути, all — прежняя страница, "" — решить по колонке. */
export function guidePath(hash, saved) {
  const name = String(hash || "").replace(/^#/, "");
  if (PATHS.includes(name)) return name;
  if (CARDS.includes(name)) return "all";
  return saved === "all" || saved === "better" ? saved : "";
}

const answered = (data) => (data?.clips || []).filter((clip) => clip.reviewed && clip.kind !== "bg");

const taken = (clip) => Date.parse(clip.time) || 0;

/** sent — что было, когда файл отправили прошлый раз: сколько разобрано и время самой свежей записи.
    Колонка показывает последние 2500 записей, поэтому одного числа мало: старые выпадают из списка. */
export function progress(data, { own = false, sent = null } = {}) {
  const all = answered(data);
  const sorted = sent ? Math.max(all.length - sent.count, all.filter((clip) => taken(clip) > sent.at).length) : all.length;
  const target = own ? OWN_TARGET : TARGET;
  return { sorted, todo: (data?.clips || []).filter(needsReview).length, target, percent: Math.min(100, Math.round(sorted * 100 / target)) };
}

export const sentAfter = (data) => ({ count: answered(data).length, at: Math.max(0, ...(data?.clips || []).map(taken)) });

export function readSent(text) {
  try {
    const { count, at } = JSON.parse(text);
    return Number.isFinite(count) && Number.isFinite(at) ? { count, at } : null;
  } catch { return null; }
}

export function collectStage(data, { own = false, sent = null, noDisk = false } = {}) {
  if (!data?.mode) return data?.offload?.connected || noDisk ? "start" : "disk";
  const { sorted, todo, target } = progress(data, { own, sent });
  if (sorted >= target) return "finish";
  return todo >= READY ? "sort" : "wait";
}

/** По умолчанию на записи 2 МБ: без Диска это около двадцати штук. null — менять не нужно. */
export function collectLimit(data) {
  const want = data?.offload?.connected ? 10 : 50;
  const limit = Math.min(want, data?.max_limit_mb ?? want);
  return limit > (data?.limit_mb ?? 0) ? limit : null;
}

export function canRefine(data) {
  const clips = data?.clips || [];
  const words = clips.filter((clip) => clip.reviewed && clip.kind === "pos").length;
  const others = clips.filter((clip) => clip.kind === "bg" || (clip.reviewed && clip.kind === "false")).length;
  return Boolean(data?.can_refine) && words >= 5 && others >= 3;
}

/** Какие записи слова колонка не приняла. Номера берём из её ответа, считаем с нуля. */
export function badSamples(message) {
  const first = /(?:«Фраза |В записи )(\d+)/iu.exec(message)?.[1];
  const rest = /Ещё не подошли:\s*([\d,\s]+)/iu.exec(message)?.[1] || "";
  return [first, ...rest.split(",")].map(Number).filter((n) => n >= 1 && n <= WORDS).map((n) => n - 1);
}

/** Записываем короткими заходами: одно нажатие, несколько записей подряд. */
export const ROUNDS = [
  { from: 0, to: 4, title: "Встаньте рядом с колонкой" },
  { from: 4, to: 7, title: "Отойдите на два-три шага" },
  { from: 7, to: 10, title: "Позовите, как зовёте обычно" },
  { from: 10, to: 13, title: "Прочитайте вслух три фразы" },
];
export const roundAt = (count) => ROUNDS.find((round) => count >= round.from && count < round.to) || null;
export const PHRASES = ["Сегодня хорошая погода", "Надо сходить в магазин", "Какой фильм посмотреть"];
