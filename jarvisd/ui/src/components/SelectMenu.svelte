<script>
  // Свой список вместо системного выпадающего у всех <select> панели.
  // Сам <select> остаётся на месте (разметка, привязки, формы и вёрстка не меняются): он рисует закрытое поле,
  // а список при открытии подменяется этим компонентом. Выбор пишется обратно в <option> и шлёт настоящие input/change.
  // На экранах телефона и сенсорных устройствах список выезжает шторкой снизу, на компьютере открывается под полем.
  import { onMount, tick } from "svelte";
  import { pullDown } from "#helpers/pullDown.js";

  let host = $state.raw(null);
  let panel = $state.raw(null);
  let open = $state(false);
  let sheet = $state(false);
  let items = $state.raw([]);
  let active = $state(-1);
  let title = $state("");
  let place = $state("");
  let field = null;
  let armed = null;
  let touch = null;
  let closedAt = 0;
  let openedAt = 0;
  let typed = "";
  let typedAt = 0;
  const uid = "sm" + Math.random().toString(36).slice(2, 7);

  const small = matchMedia("(max-width: 720px), (pointer: coarse)");
  const canOpen = (element) => element instanceof HTMLSelectElement && !element.multiple && element.size <= 1
    && !element.matches(":disabled") && !element.closest("[data-native-select]");

  function readItems(select) {
    const list = [];
    const add = (option, group) => list.push({ option, text: option.text.trim() || "—", off: option.disabled || !!group?.disabled, group: false });
    for (const node of select.children) {
      if (node instanceof HTMLOptGroupElement) {
        list.push({ text: node.label, group: true });
        for (const option of node.children) if (option instanceof HTMLOptionElement) add(option, node);
      } else if (node instanceof HTMLOptionElement) add(node);
    }
    return list;
  }

  function nameOf(select) {
    const labelled = select.getAttribute("aria-label");
    if (labelled) return labelled;
    const ids = (select.getAttribute("aria-labelledby") || "").split(/\s+/).filter(Boolean);
    const text = ids.map((id) => document.getElementById(id)?.textContent?.trim()).filter(Boolean).join(" ");
    return text || select.labels?.[0]?.textContent?.trim() || "";
  }

  async function show(select) {
    // Меню могло исчезнуть вместе с закрытым окном: иначе списки больше не открылись бы.
    if (open && !host.isConnected) close(false);
    if (open || !canOpen(select)) return;
    field = select;
    items = readItems(select);
    if (!items.some((item) => !item.group)) return;
    sheet = small.matches;
    title = nameOf(select);
    active = items.findIndex((item) => item.option?.selected && !item.off);
    if (active < 0) active = items.findIndex((item) => !item.group && !item.off);
    if (!sheet) {
      const box = select.getBoundingClientRect();
      const view = window.visualViewport;
      const vw = view?.width ?? innerWidth;
      const vh = view?.height ?? innerHeight;
      const gap = 6, edge = 8;
      const rows = items.reduce((sum, item) => sum + (item.group ? 30 : 36), 12);
      const below = vh - box.bottom - gap - edge;
      const above = box.top - gap - edge;
      const up = below < Math.min(rows, 200) && above > below;
      const room = Math.max(120, Math.min(up ? above : below, 360));
      const width = Math.min(Math.max(box.width, 200), vw - edge * 2);
      const left = Math.min(Math.max(box.left, edge), vw - width - edge);
      place = `left:${left}px;min-width:${width}px;max-height:${room}px;` + (up ? `bottom:${vh - box.top + gap}px` : `top:${box.bottom + gap}px`);
    } else place = "";
    typed = "";
    (select.closest("dialog") ?? document.body).append(host);
    open = true;
    openedAt = Date.now();
    select.setAttribute("aria-expanded", "true");
    try { host.showPopover(); } catch { open = false; select.setAttribute("aria-expanded", "false"); field = null; return; }
    await tick();
    if (!open) return;
    panel?.focus({ preventScroll: true });
    reveal(true);
  }

  // Фокус ставит скрипт, и браузер подсвечивает его, как после клавиатуры. После мыши и касания рамка не нужна.
  let pointer = false;
  function focusField(target) {
    target.toggleAttribute("data-pointer", pointer);
    target.focus({ preventScroll: true });
  }

  function close(restore = true) {
    if (!open) return;
    open = false;
    closedAt = Date.now();
    try { host.hidePopover(); } catch {}
    field?.setAttribute("aria-expanded", "false");
    if (restore && field) focusField(field);
    field = null;
  }

  // Прокручиваем только сам список. scrollIntoView двигал и подложку: на телефоне шторка
  // появлялась у верха экрана и прыгала на место, когда кончалась анимация.
  function reveal(center = false) {
    const item = panel?.querySelector("[data-active]");
    if (!item) return;
    const top = item.offsetTop, height = item.offsetHeight, view = panel.clientHeight;
    const head = panel.querySelector(".sm-top")?.offsetHeight || 0;
    if (center) panel.scrollTop = top - (view - height) / 2;
    else if (top - head < panel.scrollTop) panel.scrollTop = top - head;
    else if (top + height > panel.scrollTop + view) panel.scrollTop = top + height - view;
  }

  function pick(index) {
    const item = items[index];
    if (!item?.option || item.off) return;
    const select = field;
    if (!select?.contains(item.option)) { close(); return; }
    const changed = !item.option.selected;
    close();
    if (!changed || !select) return;
    item.option.selected = true;
    select.dispatchEvent(new Event("input", { bubbles: true }));
    select.dispatchEvent(new Event("change", { bubbles: true }));
  }

  function step(from, dir) {
    for (let i = from + dir; i >= 0 && i < items.length; i += dir) if (!items[i].group && !items[i].off) return i;
    return from;
  }

  function onkeydown(event) {
    const { key } = event;
    pointer = false;
    if (key === "Escape") { event.preventDefault(); event.stopPropagation(); close(); return; }
    if (key === "Tab") { close(); return; }
    if (key === "ArrowDown") active = step(active, 1);
    else if (key === "ArrowUp") active = step(active, -1);
    else if (key === "Home") active = step(-1, 1);
    else if (key === "End") active = step(items.length, -1);
    else if (key === "Enter" || key === " ") { if (key === " " && typed && Date.now() - typedAt < 700) typed += " "; else { pick(active); event.preventDefault(); return; } }
    else if (key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey) {
      const now = Date.now();
      typed = now - typedAt > 700 ? key.toLowerCase() : typed + key.toLowerCase();
      typedAt = now;
      const order = [...items.keys()];
      const start = typed.length === 1 ? active + 1 : active;
      const found = [...order.slice(start), ...order.slice(0, start)].find((i) => !items[i].group && !items[i].off && items[i].text.toLowerCase().startsWith(typed));
      if (found !== undefined) active = found;
    } else return;
    event.preventDefault();
    reveal();
  }

  onMount(() => {
    // Старый браузер без popover: оставляем системные списки.
    if (typeof host.showPopover !== "function") return;
    const listen = (target, type, handler, options) => { target.addEventListener(type, handler, options); return () => target.removeEventListener(type, handler, options); };
    const select = (event) => (canOpen(event.target) ? event.target : null);
    const stops = [
      listen(document, "mousedown", (event) => {
        const target = select(event);
        armed = target;
        if (!target || event.button !== 0) return;
        event.preventDefault();
        pointer = true;
        focusField(target);
      }, true),
      listen(document, "click", (event) => {
        const target = select(event);
        if (!target) return;
        event.preventDefault();
        if (armed === target && Date.now() - closedAt > 250) void show(target);
        armed = null;
      }, true),
      // На телефонах системный список открывается из касания: перехватываем его до синтетической мыши.
      listen(document, "touchstart", (event) => {
        const target = select(event);
        touch = target ? { target, x: event.touches[0].clientX, y: event.touches[0].clientY } : null;
      }, { capture: true, passive: true }),
      listen(document, "touchmove", (event) => {
        if (touch && Math.hypot(event.touches[0].clientX - touch.x, event.touches[0].clientY - touch.y) > 10) touch = null;
      }, { capture: true, passive: true }),
      listen(document, "touchend", (event) => {
        const hit = touch;
        touch = null;
        if (!hit || !event.cancelable) return;
        event.preventDefault();
        pointer = true;
        focusField(hit.target);
        void show(hit.target);
      }, { capture: true }),
      listen(document, "keydown", (event) => {
        const target = select(event);
        if (!target || open) return;
        pointer = false;
        target.removeAttribute("data-pointer");
        if (event.key === "Enter" || event.key === " " || event.key === "F4" || (event.altKey && (event.key === "ArrowDown" || event.key === "ArrowUp"))) {
          event.preventDefault();
          void show(target);
        }
      }, true),
      listen(document, "touchcancel", () => { touch = null; }, { capture: true, passive: true }),
      listen(document, "focusin", (event) => {
        if (canOpen(event.target)) {
          if (!event.target.hasAttribute("aria-expanded")) event.target.setAttribute("aria-expanded", "false");
        }
      }),
      listen(document, "focusout", (event) => { event.target.removeAttribute?.("data-pointer"); }),
      listen(window, "resize", () => { if (!sheet) close(false); }),
      listen(window, "blur", () => { if (!sheet) close(false); }),
      listen(document, "scroll", (event) => { if (open && !sheet && Date.now() - openedAt > 120 && !panel?.contains(event.target)) close(false); }, true),
    ];
    return () => { stops.forEach((stop) => stop()); host?.remove(); };
  });
</script>

<div bind:this={host} class="sm-host" class:sm-sheet={sheet} popover="manual" {onkeydown} role="presentation" onpointerdown={() => { pointer = true; }}
  onclick={(event) => { if (event.target === host) close(); }}
  onwheel={(event) => { if (event.target === host) close(false); }}>
  {#if open}
    <div bind:this={panel} class="sm-panel" style={place} role="listbox" tabindex="-1" aria-label={title || undefined}
      aria-activedescendant={active >= 0 ? `${uid}-${active}` : undefined}>
      {#if sheet}
        <div class="sm-top" use:pullDown={{ tab: ".sm-grab", close }}>
          <div class="sm-grab" aria-hidden="true"></div>
          {#if title}<div class="sm-head">{title}</div>{/if}
        </div>
      {/if}
      {#each items as item, i (i)}
        {#if item.group}
          <div class="sm-grp" role="presentation" aria-hidden="true">{item.text}</div>
        {:else}
          <div id="{uid}-{i}" class="sm-opt" role="option" aria-selected={item.option.selected} aria-disabled={item.off || undefined}
            data-active={i === active ? "" : undefined}
            onpointermove={() => { if (!item.off) active = i; }}
            onclick={() => pick(i)}>
            <span class="sm-tick" aria-hidden="true"></span>
            <span class="sm-txt">{item.text}</span>
          </div>
        {/if}
      {/each}
    </div>
  {/if}
</div>

<style>
  .sm-host { position: fixed; inset: 0; width: auto; height: auto; margin: 0; padding: 0; border: 0; background: transparent; color: var(--fg); overflow: hidden; overflow: clip; overscroll-behavior: contain; touch-action: none; }
  .sm-host:not(:popover-open) { display: none; }
  .sm-host.sm-sheet { background: rgb(0 0 0 / .5); -webkit-backdrop-filter: blur(2px); backdrop-filter: blur(2px); animation: sm-fade .2s ease-out; }
  .sm-panel { position: fixed; display: flex; flex-direction: column; padding: 6px; max-width: calc(100vw - 16px); overflow-y: auto; overscroll-behavior: contain; outline: none; scrollbar-width: thin; touch-action: pan-y;
    background: color-mix(in srgb, var(--raise) 94%, transparent); border: 1px solid var(--line2); border-radius: 14px; font-size: 14px;
    box-shadow: 0 18px 48px -12px rgb(0 0 0 / .7), 0 2px 8px rgb(0 0 0 / .35); -webkit-backdrop-filter: blur(18px) saturate(1.4); backdrop-filter: blur(18px) saturate(1.4);
    transform-origin: top left; animation: sm-pop .16s var(--ease, ease-out); }
  .sm-sheet .sm-panel { left: 0; right: 0; max-width: none; bottom: 0; top: auto; max-height: min(72dvh, 560px); border-width: 1px 0 0; border-radius: 22px 22px 0 0; padding: 0 12px calc(12px + env(safe-area-inset-bottom));
    background: var(--raise); -webkit-backdrop-filter: none; backdrop-filter: none; transform-origin: bottom; animation: sm-sheet .28s var(--ease, ease-out); }
  /* Язычок с названием остаётся сверху, когда список прокручен: за него шторку тянут вниз. */
  .sm-top { flex: none; position: sticky; top: 0; z-index: 1; margin: 0 -12px; padding-top: 12px; background: var(--raise); }
  .sm-grab { display: none; }
  @media (pointer: coarse) and (max-width: 639px), (pointer: coarse) and (max-height: 500px) {
    .sm-top { padding-top: 0; touch-action: none; user-select: none; }
    .sm-grab { display: grid; place-items: center; height: 24px; }
    .sm-grab::before { content: ""; width: 40px; height: 5px; border-radius: 3px; background: var(--line3); transition: background .15s; }
    .sm-top:active .sm-grab::before { background: var(--fg3); }
  }
  .sm-head { padding: 2px 12px 12px; text-align: center; font-weight: 700; font-size: 15px; color: var(--fg2); }
  .sm-grp { padding: 10px 12px 4px; font-size: 12px; font-weight: 700; letter-spacing: .02em; text-transform: uppercase; color: var(--fg3); }
  .sm-opt { display: flex; align-items: center; gap: 8px; min-height: 36px; padding: 6px 12px 6px 8px; border-radius: 9px; cursor: pointer; line-height: 20px; user-select: none; -webkit-tap-highlight-color: transparent; }
  .sm-sheet .sm-opt { min-height: 48px; padding-left: 12px; border-radius: 12px; font-size: 16px; }
  .sm-opt[data-active] { background: var(--raise2); }
  .sm-opt:active { background: var(--line2); }
  .sm-opt[aria-disabled=true] { opacity: .4; cursor: default; }
  .sm-txt { flex: 1; min-width: 0; overflow-wrap: anywhere; }
  .sm-tick { flex: none; width: 16px; height: 16px; }
  .sm-opt[aria-selected=true] { font-weight: 700; }
  .sm-opt[aria-selected=true] .sm-tick { background: var(--acc); -webkit-mask: var(--check) center / contain no-repeat; mask: var(--check) center / contain no-repeat; }
  .sm-panel { --check: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='black' stroke-width='3' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='m5 12.5 4.5 4.5L19 7.5'/%3E%3C/svg%3E"); }
  @keyframes sm-pop { from { opacity: 0; transform: scale(.96) translateY(-4px); } }
  @keyframes sm-sheet { from { transform: translateY(100%); } }
  @keyframes sm-fade { from { opacity: 0; } }
  @media (prefers-reduced-motion: reduce) { .sm-host, .sm-panel { animation: none !important; } }
</style>
