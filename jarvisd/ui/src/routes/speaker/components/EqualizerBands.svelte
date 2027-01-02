<script>
  // Полосы эквалайзера: вертикальные ползунки рядом, через них идёт плавная линия.
  // Двойное касание возвращает полосу на ноль, сохраняем, когда ползунок отпустили.
  import { onDestroy, untrack } from "svelte";
  import { Motion } from "#helpers/core.js";

  // bands — значения в дБ, labels — короткие подписи под полосами, names — полные названия для чтения вслух.
  let { bands, labels, names = labels, limit = 12, onchange, onediting } = $props();

  let draft = $state.raw(null);
  let held = $state(-1);
  let lifted = $state(0);
  let timer = 0;
  let frame = 0;
  // Ползунок берут и не по центру: он не должен прыгать под палец.
  let offset = 0;
  let values = $derived(draft || bands);
  // Что нарисовано сейчас: к новому пресету линия и ползунки едут вместе, за пальцем идут без задержки.
  let shown = $state.raw(untrack(() => [...bands]));

  const clamp = (value) => Math.min(limit, Math.max(-limit, value));
  const place = (value) => 50 - (value / limit) * 50;
  const decibels = (value) => (value > 0 ? "+" : value < 0 ? "−" : "") + Math.abs(value);

  $effect(() => {
    const target = held >= 0 ? values.map((value, i) => (i === held ? lifted : value)) : values;
    cancelAnimationFrame(frame);
    if (held >= 0 || Motion.reduce) { shown = target; return; }
    const from = untrack(() => shown);
    const start = performance.now();
    const step = (now) => {
      const part = Math.min(1, Math.max(0, (now - start) / 200));
      const eased = 1 - (1 - part) ** 3;
      shown = target.map((value, i) => from[i] + (value - from[i]) * eased);
      if (part < 1) frame = requestAnimationFrame(step);
    };
    frame = requestAnimationFrame(step);
  });

  $effect(() => { onediting?.(draft !== null || held >= 0); });
  onDestroy(() => { cancelAnimationFrame(frame); clearTimeout(timer); });

  // Линия проходит точно через ползунки и между ними не выскакивает выше соседних.
  let curve = $derived.by(() => {
    const width = 100 / shown.length;
    const x = shown.map((_, i) => width * (i + 0.5));
    const y = shown.map(place);
    const slope = y.slice(1).map((value, i) => (value - y[i]) / width);
    const tilt = y.map((_, i) => {
      const a = slope[i - 1], b = slope[i];
      return a === undefined || b === undefined || a * b <= 0 ? 0 : (2 * a * b) / (a + b);
    });
    let path = `M${x[0]} ${y[0]}`;
    for (let i = 1; i < y.length; i++) {
      path += `C${x[i - 1] + width / 3} ${y[i - 1] + (tilt[i - 1] * width) / 3} ${x[i] - width / 3} ${y[i] - (tilt[i] * width) / 3} ${x[i]} ${y[i]}`;
    }
    return path;
  });

  function put(index, value) {
    if (values[index] === value) return false;
    draft = values.map((old, i) => (i === index ? value : old));
    send();
    return true;
  }

  function send() {
    clearTimeout(timer);
    timer = setTimeout(async () => {
      const sent = draft;
      try { await onchange([...sent]); } finally { if (draft === sent) draft = null; }
    }, 250);
  }

  function read(event) {
    const box = event.currentTarget.querySelector(".track").getBoundingClientRect();
    return (1 - (2 * (event.clientY - box.top)) / (box.height || 1)) * limit;
  }

  function grab(event, index) {
    if (!event.isPrimary || event.button !== 0) return;
    // Пальцем тянут сам ползунок: остальная полоса прокручивает страницу.
    const knob = !!event.target.closest("[role=slider]");
    if (event.pointerType === "touch" && !knob) return;
    clearTimeout(timer);
    try { event.currentTarget.setPointerCapture(event.pointerId); } catch { /* палец уже убрали */ }
    offset = knob ? values[index] - read(event) : 0;
    lifted = clamp(read(event) + offset);
    held = index;
    event.currentTarget.querySelector("[role=slider]").focus({ preventScroll: true });
  }

  function drag(event, index) {
    if (held === index) lifted = clamp(read(event) + offset);
  }

  function release(event, index) {
    if (held !== index) return;
    const value = Math.round(event.type === "pointercancel" ? lifted : clamp(read(event) + offset)) || 0;
    held = -1;
    if (!put(index, value) && draft) send();
  }

  function tap(event, index) {
    if (event.pointerType === "touch" && !event.target.closest("[role=slider]")) put(index, Math.round(clamp(read(event))) || 0);
  }

  function press(event, index) {
    const now = values[index];
    const next = { ArrowUp: now + 1, ArrowRight: now + 1, ArrowDown: now - 1, ArrowLeft: now - 1, PageUp: now + 3, PageDown: now - 3, Home: -limit, End: limit, Delete: 0 }[event.key];
    if (next === undefined) return;
    event.preventDefault();
    put(index, clamp(next));
  }
</script>

<div class="eq">
  <svg viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true"><path d={curve} /></svg>
  {#each labels as label, i (label)}
    {@const value = held === i ? Math.round(lifted) || 0 : values[i] ?? 0}
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
    <div class="band" onpointerdown={(event) => grab(event, i)} onpointermove={(event) => drag(event, i)}
      onpointerup={(event) => release(event, i)} onpointercancel={(event) => release(event, i)}
      onclick={(event) => tap(event, i)} ondblclick={() => put(i, 0)}>
      <b class:on={value !== 0} aria-hidden="true">{decibels(value)}</b>
      <span class="track">
        <span class="knob" role="slider" tabindex="0" aria-label={names[i]} aria-orientation="vertical"
          aria-valuemin={-limit} aria-valuemax={limit} aria-valuenow={value} aria-valuetext={decibels(value) + " дБ"}
          style:top={place(shown[i] ?? 0) + "%"} onkeydown={(event) => press(event, i)}></span>
      </span>
      <span aria-hidden="true">{label}</span>
    </div>
  {/each}
</div>

<style>
  .eq {position:relative;margin:8px 0 4px;display:flex;justify-content:space-between;user-select:none;-webkit-user-select:none}
  /* Линия занимает ту же высоту, что и дорожки: под строкой значений. */
  svg {position:absolute;left:0;top:32px;width:100%;height:150px;overflow:visible;pointer-events:none}
  path {fill:none;stroke:var(--acc);stroke-width:2.5;stroke-linecap:round;stroke-linejoin:round;vector-effect:non-scaling-stroke}
  .band {flex:1 1 0;min-width:0;display:grid;justify-items:center;gap:14px;font-size:12.5px;color:var(--fg2);white-space:nowrap;cursor:pointer;-webkit-tap-highlight-color:transparent}
  .band b {height:18px;line-height:18px;font-weight:500;color:var(--fg3);font-variant-numeric:tabular-nums}
  .band b.on {color:var(--fg)}
  .track {position:relative;width:4px;height:150px;border-radius:5px;background:var(--raise2)}
  .knob {position:absolute;left:50%;width:20px;height:20px;transform:translate(-50%,-50%);border-radius:50%;background:var(--acc);outline:none;touch-action:none}
  /* Пальцу нужно место больше, чем сам кружок. */
  .knob::after {content:"";position:absolute;inset:-11px -8px}
  .knob:focus-visible {outline:2px solid var(--acc-ink);outline-offset:3px}
</style>
