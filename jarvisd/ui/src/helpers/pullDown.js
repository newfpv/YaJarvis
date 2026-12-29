// Шторку снизу закрывают за язычок: тянут вниз, бросают вниз или просто нажимают на него.
// use:pullDown={{ tab: ".класс-язычка", close }} — на верхней части шторки; сама шторка — её родитель.
// Только на телефоне, в том числе боком: на компьютере язычка нет, и тянуть нечего. То же условие в стилях.
const PHONE = "(pointer: coarse) and (max-width: 639px), (pointer: coarse) and (max-height: 500px)";

export function pullDown(node, options) {
  let pull = null;
  const sheet = () => node.parentElement;

  function start(event) {
    if (event.button !== 0 || event.target.closest("button,a,input") || !matchMedia(PHONE).matches) return;
    node.setPointerCapture(event.pointerId);
    pull = { from: event.clientY, y: event.clientY, at: event.timeStamp, speed: 0, tab: !!event.target.closest(options.tab) };
    sheet().style.animation = "none";
    sheet().style.transition = "none";
  }

  function move(event) {
    if (!pull) return;
    pull.speed = (event.clientY - pull.y) / Math.max(1, event.timeStamp - pull.at);
    pull.y = event.clientY;
    pull.at = event.timeStamp;
    sheet().style.transform = `translateY(${Math.max(0, pull.y - pull.from)}px)`;
  }

  function end(event) {
    if (!pull) return;
    const { from, y, at, speed, tab } = pull;
    pull = null;
    const panel = sheet();
    const away = event.type === "pointerup" && leaves({ way: y - from, speed, idle: event.timeStamp - at, tab, height: panel.offsetHeight });
    panel.style.transition = "transform .2s ease-out";
    panel.style.transform = away ? "translateY(calc(100% + 24px))" : "";
    if (away) setTimeout(() => { if (panel.isConnected) options.close(); }, 200);
  }

  const events = { pointerdown: start, pointermove: move, pointerup: end, pointercancel: end };
  for (const [name, handler] of Object.entries(events)) node.addEventListener(name, handler);
  return {
    update(next) { options = next; },
    destroy() { for (const [name, handler] of Object.entries(events)) node.removeEventListener(name, handler); },
  };
}

/** Закрыть или вернуть на место: треть высоты, резкий бросок вниз или нажатие на язычок. */
export function leaves({ way, speed, idle, tab, height }) {
  if (way < 6) return tab && way > -6;
  return way > Math.min(120, height / 3) || (way > 24 && speed > 0.5 && idle < 80);
}
