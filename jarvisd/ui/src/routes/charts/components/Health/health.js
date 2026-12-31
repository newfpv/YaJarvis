// Блок «Как дела у колонки за сутки»: подписи к счётчикам из /api/health.
import { profilePath } from "#helpers/paths.js";

const DAY = 86400;

/** «1,4 с» из миллисекунд; без замеров — «нет данных». */
export function seconds(ms) {
  if (!Number.isFinite(ms)) return "нет данных";
  return (ms / 1000).toLocaleString("ru-RU", { minimumFractionDigits: 1, maximumFractionDigits: 1 }) + " с";
}

/** Счёт начался с запуска: после перезапуска «сутки» могут оказаться минутами. */
export function period(uptime) {
  if (!Number.isFinite(uptime)) return "";
  if (uptime >= DAY) return "за последние 24 часа";
  const minutes = Math.floor(uptime / 60);
  const ago = minutes < 60 ? `${minutes} мин` : `${Math.floor(minutes / 60)} ч ${minutes % 60} мин`;
  return `с момента запуска, ${ago} назад`;
}

/** «12% вызовов»; без вызовов — пусто. */
export function share(part, whole) {
  return whole > 0 && part > 0 ? `${Math.round(part / whole * 100)}% вызовов` : "";
}

/** Карточки: заголовок, число и пояснение. Нет ответа ядра — «нет данных». */
export function cards(summary) {
  const s = summary || {};
  const n = (value) => (Number.isFinite(value) ? String(value) : "нет данных");
  const answered = [Number.isFinite(s.answered) ? `ответил: ${s.answered}` : "", s.errors > 0 ? `ошибок: ${s.errors}` : ""];
  return [
    { id: "wakes", title: "Звали", value: n(s.wakes), note: answered.filter(Boolean).join(", ") },
    { id: "false_wake", title: "Ложных срабатываний", value: n(s.false_wake), note: share(s.false_wake, s.wakes) || "никто ничего не сказал или имени не было" },
    { id: "not_for_me", title: "Промолчал", value: n(s.not_for_me), note: share(s.not_for_me, s.wakes) || "решил, что говорят не с ним" },
    { id: "near_miss", title: "Почти услышал имя", value: n(s.near_miss), note: "и не откликнулся" },
    {
      id: "first_sound", title: "Ответ начинается через", value: seconds(s.first_sound_median_ms),
      note: Number.isFinite(s.first_sound_p90_ms) ? `в среднем; медленные: ${seconds(s.first_sound_p90_ms)}` : "",
    },
    { id: "limits", title: "Упирался в лимит ключей", value: n(s.limits), note: "Gemini не сообщает остаток квоты" },
  ];
}

/** Куда ведёт совет: «@» — страница текущего ассистента. Некуда вести — совет без ссылки. */
export function tipLink(tip, active) {
  if (tip?.link !== "@") return tip?.link || "";
  return active ? profilePath(active) : "";
}
