<script>
  import { optionList } from "#helpers/pluginOptions.js";

  let { field, rows, saving, onchange, onsave } = $props();

  let baseline = $derived(new Set(field.checklist));
  let titles = $derived(new Map(
    optionList(field.fields.find((item) => item.key === "tool"))
      .map(({ value, label }) => [value, label]),
  ));
  let dirty = $derived(rows.some((row) => Boolean(row.enabled) !== baseline.has(row.tool)));

  function setAll(enabled) {
    onchange(rows.map((row) => ({ ...row, enabled })));
  }

  function cancel() {
    onchange(rows.map((row) => ({ ...row, enabled: baseline.has(row.tool) })));
  }
</script>

<div class="checklist">
  <div class="toolbar" role="group" aria-label="Действия со списком">
    <button class="btn sm primary" type="button" disabled={saving || !dirty} onclick={onsave}>Сохранить</button>
    <button class="btn sm" type="button" disabled={saving || !rows.some((row) => !row.enabled)}
      onclick={() => setAll(true)}>Выбрать все</button>
    <button class="btn sm" type="button" disabled={saving || !rows.some((row) => row.enabled)}
      onclick={() => setAll(false)}>Убрать все</button>
    <button class="btn sm ghost" type="button" disabled={saving || !dirty} onclick={cancel}>Отмена</button>
  </div>

  {#if rows.length}
    <ul class="items">
      {#each rows as row (row.tool)}
        <li>
          <label class="item">
            <span>{titles.get(row.tool) || row.tool.split("@")[0]}</span>
            <input type="checkbox" role="switch" checked={Boolean(row.enabled)} disabled={saving}
              onchange={(event) => {
                const enabled = event.currentTarget.checked;
                onchange(rows.map((item) => item.tool === row.tool ? { ...item, enabled } : item));
              }} />
          </label>
        </li>
      {/each}
    </ul>
  {:else}
    <p class="note">Нет доступных инструментов</p>
  {/if}
</div>

<style>
  .checklist { min-width: 0; }
  .toolbar { display: flex; flex-wrap: wrap; gap: .5rem; }
  .items { list-style: none; padding: 0; margin: .75rem 0 0; }
  .items li { border-top: 1px solid var(--line); }
  .item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 1rem;
    min-height: 2.75rem;
    padding: .25rem 0;
    cursor: pointer;
    overflow-wrap: anywhere;
  }
  input {
    appearance: none;
    box-sizing: border-box;
    flex: 0 0 auto;
    border: 1px solid var(--line);
    width: 2.1rem;
    height: 1.15rem;
    border-radius: 1rem;
    background: var(--card);
    position: relative;
    cursor: inherit;
    margin: 0;
  }
  input::before {
    content: "";
    position: absolute;
    top: .14rem;
    left: .14rem;
    width: .75rem;
    height: .75rem;
    border-radius: 50%;
    background: var(--fg);
  }
  input:checked { background: var(--acc); }
  input:checked::before { left: 1.05rem; background: var(--on-acc); }
  input:focus-visible { outline: 2px solid var(--acc); outline-offset: 3px; }
  input:disabled { opacity: .6; cursor: default; }
</style>
