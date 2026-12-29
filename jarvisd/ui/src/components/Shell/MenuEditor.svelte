<script>
  // Правка меню настроек: порядок пунктов и разделов, скрытие, свои названия разделов.
  import { onMount, tick, untrack } from "svelte";
  import { act, api, icon } from "#helpers/core.js";
  import { trackDraft } from "#helpers/drafts.js";
  import { arrangeMenu, menuPayload, moveItem, stepGroup, stepItem } from "#helpers/settingsMenu.js";
  import { reload } from "#state/panelState.js";

  let { entries, menu, desktop = false, pinPos = "top", onPinPos = null, onDone } = $props();
  // Черновик начинается с сохранённого порядка и дальше живёт сам.
  let groups = $state.raw(untrack(() => arrangeMenu(entries, menu)));
  let dragged = $state("");
  let list = $state();
  let saving = $state(false);
  let pointerY = 0;
  let frame = 0;
  const payload = () => JSON.stringify(menuPayload(groups, entries));
  const initial = payload();

  // Один список на разделы и пункты: при переносе между разделами строка остаётся той же и не теряет фокус.
  let rows = $derived(groups.flatMap((group, index) => [
    { id: "group " + group.key, group, index },
    ...group.items.map((item) => ({ id: item.entry[2], item })),
  ]));

  onMount(() => {
    const release = trackDraft(() => !saving && payload() !== initial);
    return () => { release(); cancelAnimationFrame(frame); };
  });

  const rename = (key, title) => { groups = groups.map((group) => (group.key === key ? { ...group, title } : group)); };
  const toggle = (url) => {
    groups = groups.map((group) => ({
      ...group,
      items: group.items.map((item) => (item.entry[2] === url ? { ...item, hidden: !item.hidden } : item)),
    }));
  };

  function start(event, url) {
    if (event.button !== 0) return;
    event.preventDefault();
    event.currentTarget.focus();
    dragged = url;
  }

  function drag(event) {
    if (!dragged) return;
    pointerY = event.clientY;
    place();
    frame ||= requestAnimationFrame(scroll);
  }

  function place() {
    let group = -1;
    let index = 0;
    for (const row of list.querySelectorAll("[data-row]")) {
      if (row.dataset.row === dragged) continue;
      const box = row.getBoundingClientRect();
      if (group >= 0 && box.top + box.height / 2 > pointerY) break;
      if ("group" in row.dataset) { group++; index = 0; } else index++;
    }
    const now = groups[group]?.items.findIndex((item) => item.entry[2] === dragged);
    if (now !== index) groups = moveItem(groups, dragged, { group, index });
  }

  // У края список листается сам: на телефоне это вся страница, на ПК — колонка меню.
  function scroll() {
    frame = 0;
    if (!dragged) return;
    const column = list.closest(".overlay .preferences");
    const box = column ? column.getBoundingClientRect() : { top: 0, bottom: innerHeight - 80 };
    const speed = pointerY < box.top + 56 ? pointerY - box.top - 56 : Math.max(0, pointerY - box.bottom + 56);
    if (!speed) return;
    (column || window).scrollBy(0, speed / 5);
    place();
    frame = requestAnimationFrame(scroll);
  }

  async function keydown(event, url) {
    const delta = { ArrowUp: -1, ArrowDown: 1 }[event.key];
    if (!delta) return;
    event.preventDefault();
    const grip = event.currentTarget;
    groups = stepItem(groups, url, delta);
    // Перенос строки в разметке снимает фокус, а стрелку обычно жмут несколько раз подряд.
    await tick();
    grip.focus();
  }

  function save(event) {
    saving = true;
    void act(event.currentTarget, async () => {
      await api("PUT", "/api/panel/menu", menuPayload(groups, entries));
      await reload();
      onDone();
    }).finally(() => { saving = false; });
  }
</script>

<svelte:window onpointermove={drag} onpointerup={() => { dragged = ""; }} onpointercancel={() => { dragged = ""; }} />

<div class="me-top">
  <button type="button" class="btn sm primary" disabled={saving} onclick={save}>Готово</button>
  <button type="button" class="btn sm ghost" disabled={saving} onclick={onDone}>Отмена</button>
  <button type="button" class="btn sm ghost danger" disabled={saving} onclick={() => { groups = arrangeMenu(entries, null); }}>Сбросить</button>
</div>
<p class="me-hint">Перетаскивайте пункты за точки. Скрытые остаются в поиске.</p>
{#if desktop && onPinPos}
  <div class="me-pinpos">
    <span>Закреплённые разделы</span>
    <div class="seg" role="group" aria-label="Место закреплённых разделов в левом меню">
      <button type="button" class:on={pinPos !== "bottom"} aria-pressed={pinPos !== "bottom"} onclick={() => onPinPos("top")}>Под Умным домом</button>
      <button type="button" class:on={pinPos === "bottom"} aria-pressed={pinPos === "bottom"} onclick={() => onPinPos("bottom")}>Под Ассистентами</button>
    </div>
  </div>
{/if}
<div class={["me-list", dragged && "busy"]} bind:this={list}>
  {#each rows as row (row.id)}
    {#if row.group}
      <div class="me-group" data-row={row.id} data-group>
        <input type="text" maxlength="40" value={row.group.title} aria-label={"Название раздела " + row.group.key} oninput={(e) => rename(row.group.key, e.currentTarget.value)}>
        <button type="button" disabled={!row.index} aria-label={"Раздел выше: " + row.group.title} onclick={() => { groups = stepGroup(groups, row.group.key, -1); }}>{@html icon("up")}</button>
        <button type="button" disabled={row.index === groups.length - 1} aria-label={"Раздел ниже: " + row.group.title} onclick={() => { groups = stepGroup(groups, row.group.key, 1); }}>{@html icon("down")}</button>
      </div>
    {:else}
      {@const [, title, url, glyph] = row.item.entry}
      <div class={["me-row", row.item.hidden && "off", dragged === url && "drag"]} data-row={url}>
        <button type="button" class="me-grip" aria-label={title + ": переместить стрелками вверх и вниз"} onpointerdown={(e) => start(e, url)} onkeydown={(e) => keydown(e, url)}>{@html icon("grip")}</button>
        {@html icon(glyph)}
        <span>{title}</span>
        <button type="button" aria-pressed={row.item.hidden} aria-label={(row.item.hidden ? "Показать " : "Скрыть ") + title} title={row.item.hidden ? "Показать в меню" : "Скрыть из меню"} onclick={() => toggle(url)}>{@html icon(row.item.hidden ? "eyeOff" : "eye")}</button>
      </div>
    {/if}
  {/each}
</div>

<style>
  .me-top { display: flex; gap: 6px; padding: 14px 0 0; }
  .me-top .btn { flex: 1; min-width: 0; min-height: 32px; padding: 0 6px; font-size: 13px; }
  .me-hint { margin: 8px 4px 2px; font-size: 12px; line-height: 1.4; color: var(--fg2); }
  .me-pinpos { display: grid; gap: 6px; margin: 10px 4px 4px; padding: 8px 0 10px; border-top: 1px solid var(--soft-line); border-bottom: 1px solid var(--soft-line); }
  .me-pinpos > span { font-size: 12px; font-weight: 600; color: var(--fg2); }
  .me-pinpos .seg { display: grid; grid-template-columns: 1fr; gap: 2px; width: 100%; padding: 3px; }
  .me-pinpos .seg button { width: 100%; min-height: 28px; padding: 4px 8px; font-size: 12px; text-align: left; justify-content: flex-start; }
  .me-list.busy { user-select: none; cursor: grabbing; }
  .me-group { display: flex; align-items: center; gap: 2px; margin-top: 12px; }
  .me-group input[type=text] {
    flex: 1; min-width: 0; height: 30px; min-height: 0; padding: 0 9px; border: 1px solid transparent; border-radius: 7px;
    background: none; color: var(--fg2); font: 600 12px/1.4 var(--sans);
  }
  .me-group input[type=text]:is(:hover, :focus) { border-color: var(--line2); background: var(--raise); }
  .me-row { display: flex; align-items: center; gap: 8px; min-height: 34px; border-radius: 7px; color: var(--fg2); font: 500 14px/1.35 var(--sans); }
  .me-row span { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .me-row:hover { background: color-mix(in srgb, var(--fg) 5%, transparent); }
  .me-row.drag { background: var(--acc-soft); color: var(--fg); box-shadow: inset 0 0 0 1px var(--acc); }
  .me-row.off > :global(.ic), .me-row.off span { opacity: .45; }
  .me-list button {
    display: grid; place-items: center; flex: none; width: 28px; height: 30px; padding: 0; border: 0; border-radius: 6px;
    background: none; color: var(--fg2); cursor: pointer;
  }
  .me-list button:hover:not(:disabled) { color: var(--fg); background: color-mix(in srgb, var(--fg) 8%, transparent); }
  .me-list button:disabled { opacity: .3; cursor: default; }
  .me-list .me-grip { width: 22px; cursor: grab; touch-action: none; }
  .me-grip :global(.ic) { stroke-width: 2.6; }
  @media (max-width: 860px) {
    .me-top .btn { min-height: 42px; font-size: 14.5px; }
    .me-hint { font-size: 13.5px; }
    .me-group { margin-top: 20px; }
    .me-group input[type=text] { height: 42px; padding-inline: 10px; font-size: 16px; }
    .me-row { min-height: 48px; font-size: 16px; border-bottom: 1px solid var(--soft-line); border-radius: 0; }
    .me-list button, .me-list .me-grip { width: 42px; height: 46px; }
  }
</style>
