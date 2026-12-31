// Раздел «Хранилище»: подписи групп и расчёт полосы. Чистые функции, их проверяет node --test.

// Порядок тот же, что отдаёт ядро (jarvis/core/src/web/storage.rs). `confirm` — вопрос перед очисткой.
export const GROUPS = {
  core: { title: "Программа Джарвиса", hint: "Нужна для работы. Удаляется только вместе с Джарвисом." },
  update: { title: "Обновление и прежняя версия", hint: "Прежняя версия нужна для отката после обновления. Обычно Джарвис удаляет её сам." },
  plugins: { title: "Плагины", hint: "Сколько занимает каждый, видно ниже. Удалить плагин можно на его странице.", href: "/plugins" },
  cache: {
    title: "Кеш озвучки", hint: "Готовые короткие фразы и пробы голоса. Запишутся заново, когда понадобятся.",
    confirm: "Очистить кеш озвучки? Короткие фразы и пробы голоса запишутся заново, когда понадобятся.",
  },
  phrases: { title: "Готовые фразы", hint: "Ответы на слово активации и фразы сценариев. Сами не восстановятся. Удаляются на странице ассистента и в разделе «Умный дом»." },
  leftovers: {
    title: "Недописанные файлы", hint: "Остались после сбоя или нехватки места. Можно смело убрать.",
    confirm: "Убрать недописанные файлы? Они остались после сбоя и больше не нужны.",
  },
  logs: {
    title: "Журналы", hint: "Нужны для отчёта об ошибке. Новый журнал начнётся сам.",
    confirm: "Очистить журналы? Если собираетесь отправлять отчёт об ошибке, сначала скачайте его в разделе «Логи».",
  },
  backups: {
    title: "Ночные копии настроек", hint: "Самая новая копия остаётся всегда.",
    confirm: "Очистить старые копии настроек? Самая новая останется.",
  },
  sounds: { title: "Звуки и мелодии", hint: "Ваши мелодии и сигналы. Удаляются по одному в своих разделах.", href: "/speaker#sounds" },
  themes: { title: "Оформление", hint: "Темы, шрифты, значки и анимации. Удаляются в разделе «Темы».", href: "/themes" },
  personal: { title: "Настройки, память и прочее", hint: "Ваши настройки, ключи и память. Отсюда не удаляются." },
  system: { title: "Система и Алиса", hint: "Прошивка колонки и её данные. Джарвис их не трогает." },
  other: { title: "Прочее" },
  free: { title: "Свободно" },
};

const number = (value, digits) => value.toLocaleString("ru-RU", { maximumFractionDigits: digits, minimumFractionDigits: 0 });

/** 860000 → «840 КБ», 13000000 → «12,4 МБ». */
export function size(bytes) {
  if (!(bytes > 0)) return "0 КБ";
  if (bytes < 1024 * 1024) return Math.max(1, Math.round(bytes / 1024)) + " КБ";
  const mb = bytes / 1024 / 1024;
  if (mb < 1024) return number(mb, mb < 100 ? 1 : 0) + " МБ";
  return number(mb / 1024, 1) + " ГБ";
}

/**
 * Можно ли очистить группу кнопкой. `clearable` — сколько она освободит: у журналов и копий это меньше,
 * чем группа занимает (журнал запусков и самая новая копия остаются).
 */
export function clearable(group) {
  return group.clear !== "no" && group.clearable > 0;
}

/**
 * Отрезки полосы: группы Джарвиса, затем система и свободное место. Отрезки тоньше 1% сливаются
 * в «Прочее», иначе их не разглядеть.
 */
export function segments(groups, systemBytes, freeBytes) {
  const all = [...groups.filter((g) => g.bytes > 0).map((g) => ({ id: g.id, bytes: g.bytes }))];
  if (systemBytes > 0) all.push({ id: "system", bytes: systemBytes });
  const total = all.reduce((sum, part) => sum + part.bytes, 0) + Math.max(0, freeBytes);
  if (!total) return [];
  const shown = all.filter((part) => part.bytes / total >= 0.01);
  const small = all.filter((part) => part.bytes / total < 0.01).reduce((sum, part) => sum + part.bytes, 0);
  if (small > 0) shown.push({ id: "other", bytes: small });
  if (freeBytes > 0) shown.push({ id: "free", bytes: freeBytes });
  return shown.map((part) => ({ ...part, share: part.bytes / total }));
}
