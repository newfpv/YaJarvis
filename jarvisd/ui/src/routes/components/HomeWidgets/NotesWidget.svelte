<script>
  import { onMount } from "svelte";
  import { api, icon, toast } from "#helpers/core.js";
  import { fitRows } from "#helpers/fitRows.js";

  let items = $state.raw([]);
  let draft = $state("");
  let busy = $state(false);
  let lastLoad = 0;

  async function load() {
    lastLoad = Date.now();
    try {
      const res = await api("GET", "/api/panel/notes");
      items = res.items || [];
    } catch { /* ignore */ }
  }

  // Список могли поменять с другого устройства.
  export function refresh() {
    if (!busy && !document.hidden && Date.now() - lastLoad >= 30_000) void load();
  }

  onMount(() => { void load(); });

  async function add(event) {
    event?.preventDefault();
    const text = draft.trim();
    if (!text || busy) return;
    busy = true;
    try {
      const res = await api("POST", "/api/panel/notes", { text });
      items = res.items || items;
      draft = "";
    } catch (e) { toast(e.message, true); }
    finally { busy = false; }
  }

  async function toggle(item) {
    try {
      const res = await api("PUT", `/api/panel/notes/${encodeURIComponent(item.id)}`, { done: !item.done });
      items = res.items || items;
    } catch (e) { toast(e.message, true); }
  }

  async function remove(item) {
    try {
      const res = await api("DELETE", `/api/panel/notes/${encodeURIComponent(item.id)}`);
      items = res.items || items;
    } catch (e) { toast(e.message, true); }
  }

  let active = $derived(items.filter((item) => !item.done).length);
</script>

<section class="card hw-w hw-notes" aria-label="Заметки">
  <div class="card-head">
    <h2>{@html icon("list")}<span class="hw-tl">Заметки</span></h2>
    {#if active}<span class="badge">{active}</span>{/if}
  </div>
  <form class="hw-n-form" onsubmit={add}>
    <input type="text" maxlength="500" placeholder="Новая заметка…" bind:value={draft} disabled={busy}>
    <button type="submit" class="btn sm primary" disabled={!draft.trim() || busy} aria-label="Добавить заметку">{@html icon("plus")}</button>
  </form>
  {#if !items.length}
    <p class="muted">Список пуст — добавьте первую заметку.</p>
  {:else}
    <ul class="hw-n-list" use:fitRows>
      {#each items as item (item.id)}
        <li class:done={item.done}>
          <button type="button" class="hw-n-chk" onclick={() => toggle(item)} aria-pressed={item.done}
            aria-label={item.done ? "Вернуть в список" : "Отметить выполненной"}>
            {@html icon(item.done ? "done" : "todo")}
          </button>
          <span title={item.text}>{item.text}</span>
          <button type="button" class="ib hw-n-del" onclick={() => remove(item)} aria-label="Удалить">
            {@html icon("x")}
          </button>
        </li>
      {/each}
    </ul>
    <div class="hw-n-foot">
      <small>Выполнено {items.length - active} из {items.length}</small>
      <small>Осталось: {active}</small>
    </div>
  {/if}
</section>

<style>
  .hw-notes { container-type: size; }
  .hw-n-form { display: flex; gap: 6px; flex: none; }
  .hw-n-form input { flex: 1; min-width: 0; height: 34px; padding: 0 10px; font-size: 13px; text-overflow: ellipsis; }
  .hw-n-form .btn { flex: none; width: 34px; min-width: 34px; min-height: 34px; height: 34px; padding: 0; justify-content: center; }
  .hw-n-form .btn:disabled { opacity: 1; background: var(--raise); color: var(--fg3); border-color: var(--soft-line); box-shadow: none; cursor: default; }
  .hw-n-list {
    --row-min: 34px;
    list-style: none; margin: 0; padding: 0; display: grid; grid-template-columns: minmax(0, 1fr); grid-auto-rows: var(--row, 34px);
    align-content: start; gap: 6px; flex: 1; min-height: 0; overflow-y: auto; scrollbar-width: none; scroll-snap-type: y mandatory;
  }
  .hw-n-list::-webkit-scrollbar { display: none; }
  .hw-n-list li {
    display: flex; align-items: center; gap: 8px; padding: 0 5px 0 9px; min-width: 0; overflow: hidden; scroll-snap-align: start;
    border-radius: 10px; background: var(--raise); font-size: 13px; line-height: 1.3;
  }
  .hw-n-list li.done span { text-decoration: line-through; color: var(--fg3); }
  .hw-n-list li span { flex: 1; min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .hw-n-chk { background: none; border: 0; padding: 0; color: var(--acc); cursor: pointer; display: grid; place-items: center; flex: none; }
  .hw-n-chk :global(.ic) { width: 18px; height: 18px; }
  .hw-n-list li.done .hw-n-chk { color: var(--ok); }
  .hw-n-del { width: 26px; height: 26px; min-width: 26px; min-height: 26px; opacity: .65; flex: none; border: 0; background: none; }
  .hw-n-del:hover { opacity: 1; }
  .hw-n-foot { display: none; justify-content: space-between; gap: 8px; padding-top: 8px; border-top: 1px solid var(--soft-line); font-size: 11.5px; color: var(--fg2); flex: none; }
  /* Высокий виджет: длинная заметка в две строки */
  @container (min-height: 230px) {
    .hw-n-list { --row-min: 44px; }
    .hw-n-list li span { white-space: normal; display: -webkit-box; -webkit-box-orient: vertical; -webkit-line-clamp: 2; line-clamp: 2; overflow-wrap: anywhere; }
  }
  @container (min-height: 270px) {
    .hw-n-foot { display: flex; }
  }
  @media (max-width: 860px) {
    .hw-n-form input { height: 40px; font-size: 16px; }
    .hw-n-form .btn { width: 40px; min-width: 40px; min-height: 40px; height: 40px; }
    .hw-n-list { --row-min: 40px; }
    .hw-n-list li { font-size: 14px; }
    .hw-n-chk { min-width: 30px; min-height: 36px; margin-left: -5px; }
    .hw-n-del { width: 36px; height: 36px; }
  }
</style>
