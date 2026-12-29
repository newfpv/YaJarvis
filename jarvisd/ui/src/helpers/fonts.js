// Шрифты панели: готовые из Google Fonts (все с кириллицей) и чтение своих файлов.
export const DEFAULT_FONT = "Manrope";

// Название → доступные жирности: границы изменяемого шрифта или отдельные начертания.
export const GOOGLE_FONTS = {
  Inter: "100..900", Roboto: "100..900", Rubik: "300..900", "Golos Text": "400..900", Onest: "100..900",
  Geologica: "100..900", Montserrat: "100..900", Nunito: "200..1000", "Open Sans": "300..800", "Noto Sans": "100..900",
  "Source Sans 3": "200..900", "IBM Plex Sans": "100..700", "Fira Sans": "400;500;600;700", "PT Sans": "400;700",
  Ubuntu: "400;500;700", Raleway: "100..900", Commissioner: "100..900", "Wix Madefor Text": "400..800", "Exo 2": "100..900",
  Jura: "300..700", Comfortaa: "300..700", Tektur: "400..900", Play: "400;700", Oswald: "200..700",
  "JetBrains Mono": "100..800", Lora: "400..700", Literata: "200..900", Caveat: "400..700",
};

/** Ссылка на стили Google Fonts. Незнакомый шрифт темы берём старым адресом: он сам отбросит лишние жирности. */
export function fontHref(name) {
  const family = encodeURIComponent(name).replaceAll("%20", "+");
  return Object.hasOwn(GOOGLE_FONTS, name)
    ? `https://fonts.googleapis.com/css2?family=${family}:wght@${GOOGLE_FONTS[name]}&display=swap`
    : `https://fonts.googleapis.com/css?family=${family}:400,500,600,700,800&display=swap&subset=cyrillic`;
}

const WEIGHTS = [
  [/thin|hairline/, 100], [/(extra|ultra)[-_ ]?light/, 200], [/(semi|demi)[-_ ]?bold/, 600], [/(extra|ultra)[-_ ]?bold/, 800],
  [/light/, 300], [/medium/, 500], [/black|heavy/, 900], [/bold/, 700],
];
export const fileWeight = (name) => String(WEIGHTS.find(([word]) => word.test(name.toLowerCase()))?.[1]
  || name.match(/(?:^|[^\d])([1-9]00)(?!\d)/)?.[1] || 400);

export const fontName = (file) => file
  .replace(/\.(woff2?|ttf|otf)$/i, "")
  .replace(/\[[^\]]*\]|variablefont(_\w+)*|\b(vf|var|variable)\b/gi, "")
  .replace(/[-_ ]?((extra|ultra|semi|demi)?[-_ ]?(thin|hairline|light|regular|medium|bold|black|heavy)|[1-9]00)(?=$|[-_ ])/gi, "")
  .replace(/[-_]+/g, " ").trim() || "Свой шрифт";

/** Изменяемый шрифт: в списке таблиц есть fvar. Тогда один файл заменяет все начертания. */
export function isVariable(buffer) {
  const view = new DataView(buffer);
  const tag = (at) => String.fromCharCode(...new Uint8Array(buffer, at, 4));
  const kind = tag(0);
  try {
    if (kind === "wOF2") {
      let at = 48;
      const number = () => { let value = 0, byte; do { byte = view.getUint8(at++); value = value * 128 + (byte & 127); } while (byte & 128); return value; };
      for (let left = view.getUint16(12); left > 0; left--) {
        const flags = view.getUint8(at++);
        const known = flags & 63;
        if (known === 47) return true;
        let name = known;
        if (known === 63) { name = tag(at); at += 4; }
        if (name === "fvar") return true;
        number();
        // glyf и loca хранят длину всегда, кроме версии 3; остальные таблицы — только если преобразованы.
        const version = flags >> 6;
        if (known === 10 || known === 11 ? version !== 3 : version !== 0) number();
      }
      return false;
    }
    const [count, start, step] = kind === "wOFF" ? [view.getUint16(12), 44, 20] : [view.getUint16(4), 12, 16];
    for (let i = 0; i < count; i++) if (tag(start + i * step) === "fvar") return true;
  } catch { /* обрезанный файл: колонка проверит и откажет */ }
  return false;
}

function base64(buffer) {
  const bytes = new Uint8Array(buffer);
  let text = "";
  for (let i = 0; i < bytes.length; i += 32768) text += String.fromCharCode(...bytes.subarray(i, i + 32768));
  return btoa(text);
}

/** Один шрифт из выбранных файлов: каждый файл — своё начертание. */
export async function readFont(files) {
  const list = [...files];
  if (list.reduce((sum, file) => sum + file.size, 0) > 4 * 1024 * 1024) throw new Error("Шрифт больше 4 МБ");
  const faces = new Map();
  for (const file of list) {
    if (/italic|oblique/i.test(file.name) && list.length > 1) continue;
    const buffer = await file.arrayBuffer();
    const weight = isVariable(buffer) ? "100 900" : fileWeight(file.name);
    if (!faces.has(weight)) faces.set(weight, { weight, data: base64(buffer) });
  }
  if (!faces.size) throw new Error("Файлы не выбраны");
  return { name: fontName(list[0].name), faces: [...faces.values()] };
}
