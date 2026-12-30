// Оформление темы сверх цветов: те же варианты, что в theme_style.rs.
export const SHADOWS = [["", "Как в панели"], ["none", "Без тени"], ["soft", "Мягкая"], ["deep", "Глубокая"], ["glow", "Свечение акцентом"], ["hard", "Жёсткая"], ["bevel", "Объёмная, как в старых ОС"]];
export const BUTTONS = [["", "Как в панели"], ["flat", "Плоские"], ["outline", "Контурные"], ["gloss", "Глянцевые"], ["bevel", "Объёмные"]];
export const HEADERS = [["", "Обычные"], ["line", "С чертой"], ["plate", "На плашке"]];
export const DENSITY = [["compact", "Компактно"], ["", "Обычно"], ["roomy", "Просторно"]];
export const BACKGROUNDS = [["", "Мягкое свечение"], ["plain", "Ровный цвет"], ["gradient", "Градиент"], ["dots", "Точки"], ["grid", "Сетка"], ["lines", "Полосы"]];
export const WALLPAPER_FIT = [["", "На весь экран"], ["contain", "Целиком"], ["tile", "Плиткой"]];

/** Изменить одну настройку. Пустое значение убираем: такого поля в теме просто нет. */
export function withStyle(style, key, value) {
  const next = { ...style };
  if (value === "" || value === false || value === null || value === undefined || (Array.isArray(value) && !value.length)) delete next[key];
  else next[key] = value;
  return next;
}

/** Сколько цветов у фона: градиенту нужны два, узорам один. */
export const backgroundColors = (kind) => ({ gradient: 2, dots: 1, grid: 1, lines: 1 })[kind] || 0;
export const hasAngle = (kind) => kind === "gradient" || kind === "lines";
