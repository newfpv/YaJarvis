<script>
  import { tick } from "svelte";
  import { ask } from "#helpers/ask.js";
  import Fold from "#components/Fold.svelte";
  import { CATS, svg } from "./model.js";
  import { CATEGORY_ICONS } from "./categories.js";

  let { categories, busy, onsave } = $props();
  let dialog;
  let input = $state();
  let card = $state("");
  let editing = $state(null);
  let name = $state("");
  let icon = $state("folder");
  let error = $state("");
  let custom = $derived(categories.filter((c) => c.custom));
  let builtin = $derived(CATS.find((c) => c.id === editing?.id));
  let original = $derived(builtin?.icon || "folder");

  function edit(category = { icon: "folder" }) {
    editing = category;
    name = category.label || "";
    icon = category.icon;
    error = "";
    tick().then(() => {
      dialog.scrollTop = 0;
      if (builtin) dialog.querySelector("input:checked")?.focus();
      else input?.select();
    });
  }

  export function open(key = "") {
    card = key;
    error = "";
    editing = null;
    if (card) edit();
    dialog.showModal();
    dialog.scrollTop = 0;
  }

  function cancel() {
    error = "";
    if (card) dialog.close();
    else editing = null;
  }

  async function submit(event) {
    event.preventDefault();
    const label = name.trim().replace(/\s+/g, " ");
    if (!label || busy) return;
    if (categories.some((c) => c.id !== editing.id && c.label.toLowerCase() === label.toLowerCase())) {
      error = "Такая категория уже есть";
      return;
    }
    const change = builtin ? { op: "icon", id: builtin.id }
      : editing.id ? { op: "rename", id: editing.id, name: label }
      : { op: "create", name: label, key: card || undefined };
    error = await onsave({ ...change, icon: icon === original ? "" : icon });
    if (!error) cancel();
  }

  async function remove(category) {
    if (!await ask(`Удалить категорию «${category.label}»? Её карточки вернутся в автоматические разделы.`)) return;
    error = await onsave({ op: "delete", id: category.id });
  }
</script>

{#snippet row(category)}
  <div class="line item">
    {@html svg(category.icon)}
    <span>{category.label}</span>
    <button type="button" class="btn ghost sm" disabled={busy}
      aria-label={(category.custom ? "Изменить категорию " : "Изменить иконку ") + category.label}
      onclick={() => edit(category)}>{@html svg("edit")}</button>
    {#if category.custom}
      <button type="button" class="btn ghost sm" disabled={busy} aria-label={"Удалить " + category.label}
        onclick={() => remove(category)}>{@html svg("trash")}</button>
    {/if}
  </div>
{/snippet}

<dialog bind:this={dialog} aria-labelledby="categories-title">
  <header>
    <h2 id="categories-title">{!editing ? "Категории" : builtin ? builtin.label : editing.id ? "Изменить категорию" : "Новая категория"}</h2>
    <button type="button" class="btn ghost sm" aria-label="Закрыть" onclick={() => dialog.close()}>{@html svg("x")}</button>
  </header>
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  {#if editing}
    {#if card}<p>Карточка сразу появится в новом разделе.</p>{/if}
    <form onsubmit={submit}>
      {#if !builtin}
        <label for="cat-name">Название категории</label>
        <input id="cat-name" bind:this={input} bind:value={name} oninput={() => error = ""} type="text"
          maxlength="40" placeholder="Например, Бытовая техника" disabled={busy} required>
      {/if}
      <fieldset disabled={busy}>
        <legend>Иконка · {CATEGORY_ICONS[icon]}</legend>
        <div class="icons">
          {#each Object.entries(CATEGORY_ICONS) as [key, title]}
            <label class="icon-option" title={title}>
              <input type="radio" name="category-icon" aria-label={title} value={key} bind:group={icon}>
              {@html svg(key)}
            </label>
          {/each}
        </div>
      </fieldset>
      <div class="line actions">
        <button type="button" class="btn ghost sm" disabled={busy || icon === original}
          onclick={() => icon = original}>По умолчанию</button>
        <button type="button" class="btn ghost sm" disabled={busy} onclick={cancel}>Отмена</button>
        <button class="btn primary" type="submit" disabled={busy || !name.trim()}>{editing.id ? "Сохранить" : "Создать"}</button>
      </div>
    </form>
  {:else}
    <p>Выберите категорию в настройках карточки. Пустые разделы в списке устройств скрыты.</p>
    <button type="button" class="btn primary" disabled={busy} onclick={() => edit()}>{@html svg("plus")} Создать категорию</button>
    {#each custom as category (category.id)}{@render row(category)}{/each}
    <div class="builtin-fold">
      <Fold title="Иконки встроенных категорий" kind="group">
        {#each categories.filter((c) => !c.custom) as category (category.id)}{@render row(category)}{/each}
      </Fold>
    </div>
  {/if}
</dialog>

<style>
  dialog { width: min(440px, 94vw); max-height: 90dvh; box-sizing: border-box; padding: 18px; border-radius: 18px;
    background: var(--card); color: var(--fg); border: 1px solid var(--line2); }
  dialog::backdrop { background: rgb(5 5 8 / .6); backdrop-filter: blur(2px); }
  header, .line { display: flex; align-items: center; gap: 8px; }
  h2 { font-size: 18px; margin: 0 auto 0 0; }
  p, label, legend { font-size: 13px; color: var(--fg2); line-height: 1.5; }
  p { margin: 8px 0 16px; }
  .builtin-fold { margin-top: 16px; }
  .err { color: var(--bad); }
  form { display: grid; gap: 6px; margin-top: 12px; }
  input, span { flex: 1; min-width: 0; overflow-wrap: anywhere; }
  .item { font-size: 14px; padding-top: 10px; margin-top: 10px; border-top: 1px solid var(--line); }
  .item > :global(svg) { color: var(--fg3); }
  dialog :global(.i) { width: 16px; height: 16px; }
  fieldset { border: 0; padding: 0; margin: 10px 0; min-width: 0; }
  legend { padding: 0; margin-bottom: 8px; }
  .icons { display: flex; flex-wrap: wrap; justify-content: center; gap: 6px; }
  .icon-option { position: relative; display: flex; align-items: center; justify-content: center;
    width: max(42px, calc((100% - 42px) / 8)); height: 42px; box-sizing: border-box; cursor: pointer;
    background: var(--raise); border: 1px solid var(--line); border-radius: 12px; }
  .icon-option :global(.i) { width: 20px; height: 20px; }
  .icon-option input { position: absolute; inset: 0; margin: 0; width: 100%; height: 100%; opacity: 0; cursor: inherit; }
  .icon-option:hover { border-color: var(--line2); color: var(--fg); }
  .icon-option:has(:checked) { border-color: var(--acc); color: var(--acc-ink); background: var(--acc-soft); }
  .icon-option:has(:focus-visible) { outline: 2px solid var(--acc); outline-offset: 2px; }
  .actions { justify-content: flex-end; flex-wrap: wrap; }
  .actions button:first-child { margin-right: auto; }
  @media (max-width: 420px) {
    .actions button:first-child { width: 100%; }
    .actions button:not(:first-child) { flex: 1; }
  }
</style>
