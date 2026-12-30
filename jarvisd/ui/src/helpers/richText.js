// Только http и https: javascript: и data: остаются текстом.
const LINK_RE = /https?:\/\/[^\s<>"'`]+/gi;
const TAIL_RE = /[.,;:!?»…]+$/;

/** Текст подсказки кусками: обычный текст и ссылки. HTML не собираем, рисует шаблон. */
export function segments(text) {
  const src = text == null ? "" : String(text);
  const out = [];
  let at = 0;
  for (const match of src.matchAll(LINK_RE)) {
    let href = match[0];
    // Точка или скобка в конце обычно относятся к фразе, а не к адресу.
    for (;;) {
      const cut = href.replace(TAIL_RE, "");
      const close = cut.endsWith(")") && cut.split("(").length < cut.split(")").length ? cut.slice(0, -1) : cut;
      if (close === href) break;
      href = close;
    }
    if (/^https?:\/\/$/i.test(href)) continue;
    if (match.index > at) out.push({ text: src.slice(at, match.index) });
    out.push({ text: href, href });
    at = match.index + href.length;
  }
  if (at < src.length) out.push({ text: src.slice(at) });
  return out;
}
