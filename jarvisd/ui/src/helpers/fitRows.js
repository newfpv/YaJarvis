// Делит высоту списка на целое число строк, чтобы нижняя строка не резалась краем виджета.
// Наименьшая высота строки задаётся в CSS (--row-min), готовая возвращается в --row.
export function rowHeight(space, gap, min, needed = Infinity) {
  if (!(space > 0) || !(min > 0)) return min;
  const rows = Math.max(1, Math.floor((space + gap) / (min + gap)));
  const full = (space - gap * (rows - 1)) / rows;
  // Строк меньше, чем места: не растягиваем их на весь виджет.
  return needed > rows ? full : Math.min(full, min * 1.5);
}

export function fitRows(node) {
  const apply = () => {
    const css = getComputedStyle(node);
    const space = node.clientHeight - parseFloat(css.paddingTop) - parseFloat(css.paddingBottom);
    const columns = css.gridTemplateColumns.split(" ").length || 1;
    const height = rowHeight(space, parseFloat(css.rowGap) || 0, parseFloat(css.getPropertyValue("--row-min")) || 48,
      Math.ceil(node.childElementCount / columns));
    node.style.setProperty("--row", `${Math.floor(height * 10) / 10}px`);
  };
  const observer = new ResizeObserver(apply);
  observer.observe(node);
  const list = new MutationObserver(apply);
  list.observe(node, { childList: true });
  return {
    destroy() {
      observer.disconnect();
      list.disconnect();
    },
  };
}
