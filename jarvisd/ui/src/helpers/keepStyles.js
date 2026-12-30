// Окошко «Оставить стили?» после подключения чужого CSS. Нет ответа — значит, стили мешают: вернём как было.
// Живёт в закрытом теневом дереве, а вид задан прямо у элементов с !important: CSS темы его не спрячет.
const SECONDS = 20;

function paint(element, styles) {
  for (const [name, value] of Object.entries(styles)) element.style.setProperty(name, value, "important");
  return element;
}

/** true — оставить; false — вернуть, в том числе если за отведённое время не ответили. */
export function keepStyles(name, seconds = SECONDS) {
  // Под открытым окном панель не нажимается, а человеку нужно её проверить.
  for (const dialog of document.querySelectorAll("dialog[open]")) dialog.close();
  const host = paint(document.createElement("div"), {
    all: "initial", display: "block", visibility: "visible", opacity: "1", position: "fixed", inset: "auto 12px 16px 12px",
    margin: "0 auto", width: "auto", "max-width": "440px", padding: "0", border: "0", background: "transparent",
    overflow: "visible", "z-index": "2147483647", "pointer-events": "auto",
  });
  const root = host.attachShadow({ mode: "closed" });
  const add = (parent, tag, text, styles) => {
    const element = paint(document.createElement(tag), styles);
    element.textContent = text;
    parent.append(element);
    return element;
  };
  const box = add(root, "div", "", {
    "box-sizing": "border-box", padding: "16px 18px", "border-radius": "16px", border: "1px solid #ffffff2e",
    background: "#1c1c22", color: "#f4f4f6", "box-shadow": "0 16px 60px #000a", font: "400 14px/1.45 system-ui, sans-serif",
  });
  box.setAttribute("role", "alertdialog");
  box.setAttribute("aria-label", "Оставить стили темы?");
  add(box, "div", `Оставить стили темы «${name}»?`, { font: "700 16px/1.35 system-ui, sans-serif", margin: "0 0 4px" });
  add(box, "div", "Если кнопки пропали или панель неудобна, просто подождите: стили отключатся сами.", { opacity: ".8" });
  const row = add(box, "div", "", { display: "flex", gap: "8px", "margin-top": "14px" });
  const button = {
    flex: "1", "min-height": "44px", padding: "0 14px", border: "0", "border-radius": "10px", cursor: "pointer",
    font: "600 14px/1 system-ui, sans-serif", color: "#f4f4f6", background: "#ffffff1f",
  };
  const no = add(row, "button", "", button);
  const yes = add(row, "button", "Оставить", { ...button, color: "#14100d", background: "#ff8c43" });

  return new Promise((resolve) => {
    const until = Date.now() + seconds * 1000;
    const finish = (keep) => {
      clearInterval(timer);
      host.remove();
      resolve(keep);
    };
    // Считаем по часам: во вкладке в фоне таймер браузера идёт реже.
    const tick = () => {
      const left = Math.ceil((until - Date.now()) / 1000);
      if (left <= 0) return finish(false);
      no.textContent = `Вернуть (${left})`;
    };
    const timer = setInterval(tick, 500);
    no.addEventListener("click", () => finish(false));
    yes.addEventListener("click", () => finish(true));
    tick();
    document.body.append(host);
    // Верхний слой браузера: выше любого z-index темы.
    if (host.showPopover) {
      host.popover = "manual";
      host.showPopover();
    }
    no.focus();
  });
}
