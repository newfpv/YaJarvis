// Переход к настройке из поиска: дождаться её на странице, раскрыть свёрнутое, прокрутить и подсветить.
const clean = (text) => text.toLowerCase().replaceAll("ё", "е").replace(/\s+/g, " ").replace(/^\s*\d\.\s*/, "").trim();

function shown(element) {
  if (element.closest("[hidden], .hidden")) return false;
  for (let node = element; node && node !== document.body; node = node.parentElement) {
    if (getComputedStyle(node).display === "none") return false;
  }
  return true;
}

function find(label) {
  const wanted = clean(label);
  const found = [...document.querySelectorAll("#view :is(label, h2, h3, summary, span.lbl, b)")]
    .filter((e) => clean(e.textContent).startsWith(wanted) && !e.closest("dialog:not([open])") && shown(e));
  return found.find((e) => clean(e.textContent) === wanted) ?? found[0];
}

/**
 * Пометка «новое» у настроек с такими подписями, пока раздел открыт. Блоки страницы появляются
 * не сразу и перерисовываются, поэтому следим за изменениями. Возвращает функцию, которая всё убирает.
 */
export function markNew(labels) {
  const view = document.querySelector("#view");
  if (!view || !labels.length) return () => {};
  const marked = new Map();
  let timer;
  const apply = () => {
    for (const label of labels) {
      if (marked.get(label)?.isConnected) continue;
      const element = find(label);
      element?.setAttribute("data-new", "");
      marked.set(label, element);
    }
  };
  const watch = new MutationObserver(() => {
    clearTimeout(timer);
    timer = setTimeout(apply, 150);
  });
  watch.observe(view, { childList: true, subtree: true });
  apply();
  return () => {
    clearTimeout(timer);
    watch.disconnect();
    for (const element of marked.values()) element?.removeAttribute("data-new");
  };
}

let run = 0;

export function reveal(url, label, tab) {
  const target = new URL(url, location.href);
  const current = ++run;
  const deadline = Date.now() + 5000;
  const step = () => {
    if (current !== run || Date.now() > deadline) return;
    const here = location.pathname === target.pathname && (!target.hash || location.hash === target.hash);
    // Настройка может быть на другой вкладке страницы — переключаем её.
    if (here && tab) {
      const pill = [...document.querySelectorAll("#view .section-pills button")].find((b) => b.textContent.trim() === tab && shown(b));
      if (pill && pill.getAttribute("aria-pressed") !== "true") pill.click();
    }
    const element = here && find(label);
    if (!element) return setTimeout(step, 150);
    for (let node = element.parentElement; node; node = node.parentElement) {
      if (node.tagName === "DETAILS") node.open = true;
    }
    const block = element.closest(".f, label, summary, .sec-h")?.closest(".f") || element.closest(".sec-h, summary, label") || element;
    // После раскрытия и догрузки соседних блоков высота меняется — прокручиваем чуть позже.
    setTimeout(() => {
      block.scrollIntoView({ block: "center" });
      block.classList.add("found");
      setTimeout(() => block.classList.remove("found"), 2500);
    }, 250);
  };
  setTimeout(step, 150);
}
