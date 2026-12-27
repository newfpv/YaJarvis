// Pack variable-height cards on a fine CSS grid without changing DOM or tab order.
// ResizeObserver covers native widgets changing height as real data arrives.
export function packDashboard(node, enabled) {
  const unit = 4;
  let observer;
  let frame = 0;
  function measure() {
    frame = 0;
    if (!enabled) return;
    const gap = Number.parseFloat(getComputedStyle(node).columnGap) || 0;
    for (const child of node.children) {
      const height = child.getBoundingClientRect().height;
      const span = Math.max(1, Math.ceil((height + gap) / unit));
      if (child.style.getPropertyValue("--meow-rows") !== String(span)) {
        child.style.setProperty("--meow-rows", String(span));
      }
    }
    node.classList.add("meow-packed");
  }
  function schedule() {
    if (!frame) frame = requestAnimationFrame(measure);
  }
  function stop() {
    observer?.disconnect();
    if (frame) cancelAnimationFrame(frame);
    frame = 0;
    node.classList.remove("meow-packed");
    for (const child of node.children) child.style.removeProperty("--meow-rows");
  }
  function start() {
    if (!enabled || typeof ResizeObserver === "undefined") return;
    observer = new ResizeObserver(schedule);
    observer.observe(node);
    for (const child of node.children) observer.observe(child);
    schedule();
  }
  start();
  return {
    update(next) {
      if (enabled === next) return;
      stop();
      enabled = next;
      start();
    },
    destroy: stop,
  };
}
