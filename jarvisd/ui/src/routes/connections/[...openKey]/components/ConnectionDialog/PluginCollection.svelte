<script>
  import SettingRange from "#components/SettingRange.svelte";
  import SettingSelect from "#components/SettingSelect.svelte";
  import RichHint from "#components/RichHint.svelte";
  import { icon, toast } from "#helpers/core.js";
  import { atDefault, canReset, displayValue, hasReadonlyChild, resetValue } from "#helpers/pluginSettings.js";
  import { optionList } from "#helpers/pluginOptions.js";
  import { tableRows, canCheckRows, checkedRows } from "#helpers/pluginRows.js";
  import PluginCollection from "./PluginCollection.svelte";
  import styles from "./PluginCollection.module.css";

  let {
    field,
    value = [],
    onchange,
    idPrefix = "pl-col",
    depth = 0,
  } = $props();

  let editingIndex = $state(null);
  let editingRow = $state(null);
  let activeSection = $state("");
  let importInput = $state(null);
  let failedIcons = $state({});

  const isCollection = (f) => f?.type === "table" || f?.type === "repeater" || f?.type === "sequence";
  const clone = (v) => JSON.parse(JSON.stringify(v ?? null));

  let rows = $derived(Array.isArray(value) ? value : []);
  let subfields = $derived(Array.isArray(field?.fields) ? field.fields : []);
  let maxItems = $derived(Math.min(200, Math.max(1, Number(field?.max_items) || 200)));
  let canReorder = $derived(field?.reorder !== false && (Boolean(field?.reorder) || field?.type === "sequence" || field?.type === "repeater"));
  let readonlyRows = $derived(hasReadonlyChild(field));
  let checklist = $derived(canCheckRows(field, rows));
  let titles = $derived(new Map(optionList(subfields.find((sub) => sub.key === "tool"))
    .map(({ value, label }) => [value, label])));
  let groupField = $derived(subfields.find((sub) => sub.key === field.group_by));
  let groupKey = $derived(groupField?.type !== "password" ? groupField?.key : undefined);
  let groupInput = $state("");
  let rowToggle = $derived(field.type === "table" && field.row_toggle &&
    subfields.some((sub) => sub.key === "enabled" && sub.type === "bool" && !sub.readonly));
  let visibleFields = $derived(subfields.filter((sub) => !sub.hidden && !(rowToggle && sub.key === "enabled")));
  let columns = $derived(
    field?.columns?.length
      ? field.columns.filter((col) => visibleFields.some((sub) => sub.key === col.key))
      : visibleFields
          .filter((f) => !isCollection(f))
          .slice(0, 3)
          .map((f) => ({ key: f.key, label: f.label || f.key })),
  );

  // Картинка или ссылка хотя бы в одной записи — место под них есть во всех, иначе столбцы разъезжаются.
  let hasIcons = $derived(rows.some((row) => rowIcon(row)));
  let hasLinks = $derived(rows.some((row) => rowUrl(row)));

  let sections = $derived.by(() => {
    const map = new Map();
    for (const sub of visibleFields) {
      const name = (sub.section || "").trim() || "Основное";
      if (!map.has(name)) map.set(name, []);
      map.get(name).push(sub);
    }
    return [...map.entries()].map(([name, items]) => ({ name, items }));
  });

  $effect.pre(() => {
    if (editingIndex !== null && (editingIndex < 0 || editingIndex >= rows.length)) {
      editingIndex = null;
      editingRow = null;
    }
  });

  $effect.pre(() => {
    if (sections.length && !sections.some((s) => s.name === activeSection)) {
      activeSection = sections[0].name;
    }
  });

  function isRangeField(sub) {
    if (!sub) return false;
    if (sub.type === "range") return true;
    if (sub.type !== "number") return false;
    if (sub.min == null || sub.max == null || sub.min === "" || sub.max === "") return false;
    const min = Number(sub.min);
    const max = Number(sub.max);
    return Number.isFinite(min) && Number.isFinite(max) && max > min;
  }

  function defaultValueFor(sub) {
    if (sub.default !== undefined && sub.default !== null) return clone(sub.default);
    if (sub.type === "bool") return false;
    if (isRangeField(sub)) return Number.isFinite(Number(sub.min)) ? Number(sub.min) : 0;
    if (sub.type === "number") return null;
    if (sub.type === "select") return optionList(sub)[0]?.value ?? "";
    if (isCollection(sub)) return [];
    return "";
  }

  function createEmptyRow() {
    const row = {};
    for (const sub of subfields) row[sub.key] = defaultValueFor(sub);
    return row;
  }

  function normalizeRow(raw) {
    const base = raw && typeof raw === "object" ? clone(raw) : {};
    for (const sub of subfields) {
      if (!Object.hasOwn(base, sub.key) || base[sub.key] === undefined) {
        base[sub.key] = defaultValueFor(sub);
      }
    }
    return base;
  }

  function addRow(group) {
    if (rows.length >= maxItems) return;
    const nextRow = createEmptyRow();
    if (groupKey && !groupField.readonly && group !== undefined) nextRow[groupKey] = group;
    const next = [...clone(rows), nextRow];
    onchange(next);
    if (field?.type === "table") {
      editingIndex = next.length - 1;
      editingRow = normalizeRow(nextRow);
      activeSection = sections[0]?.name || "";
    }
  }

  function removeRow(index) {
    const next = clone(rows).filter((_, idx) => idx !== index);
    if (editingIndex === index) {
      editingIndex = null;
      editingRow = null;
    } else if (editingIndex !== null && editingIndex > index) {
      editingIndex -= 1;
    }
    onchange(next);
  }

  function moveRow(index, delta) {
    const target = index + delta;
    if (target < 0 || target >= rows.length) return;
    const next = clone(rows);
    [next[index], next[target]] = [next[target], next[index]];
    if (editingIndex === index) editingIndex = target;
    else if (editingIndex === target) editingIndex = index;
    onchange(next);
  }

  function openDialog(node) {
    node.showModal();
    return { destroy: () => node.close() };
  }

  function openEdit(index) {
    editingIndex = index;
    editingRow = normalizeRow(rows[index]);
    activeSection = sections[0]?.name || "";
  }

  function applyEdit() {
    if (editingIndex === null || !editingRow) return;
    const next = clone(rows);
    next[editingIndex] = clone(editingRow);
    editingIndex = null;
    editingRow = null;
    onchange(next);
  }

  function cancelEdit() {
    editingIndex = null;
    editingRow = null;
  }

  function updateItemField(index, key, val) {
    const next = clone(rows);
    const current = next[index] && typeof next[index] === "object" ? next[index] : {};
    if (editingIndex === index && editingRow) editingRow[key] = val;
    current[key] = val;
    next[index] = current;
    onchange(next);
  }

  function formatCell(row, colKey) {
    const val = row?.[colKey];
    if (typeof val === "boolean") return val ? "Да" : "Нет";
    if (Array.isArray(val)) return `${val.length} шт.`;
    if (val === null || val === undefined || val === "") return "—";
    return String(val);
  }
  function exportJson() {
    const filename = `${String(field?.key || "list").replace(/[^a-z0-9_-]+/gi, "_")}.json`;
    const blob = new Blob([JSON.stringify(rows, null, 2)], { type: "application/json;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  async function handleImport(event) {
    const input = event.currentTarget;
    const file = input?.files?.[0];
    if (input) input.value = "";
    if (!file || readonlyRows) return;
    try {
      const text = await file.text();
      const parsed = JSON.parse(text);
      if (!Array.isArray(parsed)) {
        toast("Файл должен содержать JSON-массив записей");
        return;
      }
      const normalized = parsed
        .filter((item) => item && typeof item === "object" && !Array.isArray(item))
        .slice(0, maxItems)
        .map((item) => normalizeRow(item));
      if (!normalized.length && parsed.length > 0) {
        toast("В файле нет подходящих записей");
        return;
      }
      editingIndex = null;
      editingRow = null;
      onchange(normalized);
      const trimmed = parsed.length > maxItems ? ` (ограничено до ${maxItems})` : "";
      toast(`Импортировано записей: ${normalized.length}${trimmed}. Нажмите «Сохранить».`);
    } catch {
      toast("Не удалось прочитать JSON-файл");
    }
  }

  function normalizeHttpUrl(raw) {
    if (typeof raw !== "string") return "";
    const trimmed = raw.trim();
    if (!/^https?:\/\/\S+$/i.test(trimmed)) return "";
    try {
      const parsed = new URL(trimmed);
      return parsed.protocol === "http:" || parsed.protocol === "https:" ? trimmed : "";
    } catch {
      return "";
    }
  }

  function isImageField(sub) {
    if (!sub || isCollection(sub)) return false;
    if (sub.type === "image") return true;
    const isText = !sub.type || sub.type === "text";
    return isText && /^(icon|art|thumb|cover|image|logo)$/i.test(String(sub.key || ""));
  }

  function rowIcon(row) {
    if (!row || typeof row !== "object") return "";
    for (const key of ["icon", "art", "thumb", "cover", "image", "logo"]) {
      const found = normalizeHttpUrl(row[key]);
      if (found) return found;
    }
    for (const sub of subfields) {
      if (!isImageField(sub)) continue;
      const found = normalizeHttpUrl(row[sub.key]);
      if (found) return found;
    }
    return "";
  }

  function markIconFailed(url) {
    if (url && !failedIcons[url]) {
      failedIcons = { ...failedIcons, [url]: true };
    }
  }

  function rowUrl(row) {
    if (!row || typeof row !== "object") return "";
    const direct = normalizeHttpUrl(row.url);
    if (direct) return direct;
    for (const sub of subfields) {
      // адрес обложки — не ссылка на саму запись
      if (isCollection(sub) || isImageField(sub)) continue;
      const found = normalizeHttpUrl(row[sub.key]);
      if (found) return found;
    }
    return "";
  }
</script>

{#snippet controlFor(sub, val, id, onSet)}
  {@render editorControl(sub, val, id, onSet)}
  {#if canReset(sub)}
    <button type="button" class="btn sm ghost" data-reset={id} disabled={atDefault(sub, val)}
      aria-label={"Сбросить поле «" + (sub.label || sub.key) + "» к значению по умолчанию"}
      onclick={() => onSet(resetValue(sub))}>Сбросить</button>
  {/if}
{/snippet}

{#snippet editorControl(sub, val, id, onSet)}
  {#if sub.readonly}
    <input {id} type="text" readonly value={displayValue(sub, val ?? sub.default)} data-readonly="true" />
  {:else if isCollection(sub) && depth < 3}
    <PluginCollection
      field={sub}
      value={Array.isArray(val) ? val : []}
      idPrefix={id}
      depth={depth + 1}
      onchange={(next) => onSet(next)}
    />
  {:else if sub.type === "select"}
    <select {id} value={val ?? optionList(sub)[0]?.value ?? ""} onchange={(e) => onSet(e.currentTarget.value)}>
      {#each optionList(sub, val) as option (option.value)}<option value={option.value}>{option.label}</option>{/each}
    </select>
  {:else if sub.type === "bool"}
    <SettingSelect {id} label={sub.label || sub.key} value={Boolean(val)} onchange={(next) => onSet(next)} />
  {:else if isRangeField(sub)}
    {@const min = Number.isFinite(Number(sub.min)) ? Number(sub.min) : 0}
    {@const max = Number.isFinite(Number(sub.max)) && Number(sub.max) > min ? Number(sub.max) : min + 100}
    {@const step = Number.isFinite(Number(sub.step)) && Number(sub.step) > 0 ? Number(sub.step) : 1}
    {@const cur = Number.isFinite(Number(val)) ? Math.min(max, Math.max(min, Number(val))) : min}
    <SettingRange {id} label={sub.label || sub.key} {min} {max} {step} value={cur}
      format={(v) => `${v}${sub.unit || ""}`} onchange={(next) => onSet(next)} />
  {:else if sub.type === "number"}
    <input
      {id}
      type="number"
      value={val ?? ""}
      oninput={(e) => {
        const raw = e.currentTarget.value;
        const num = Number(raw);
        onSet(raw === "" || !Number.isFinite(num) ? null : num);
      }}
    />
  {:else if sub.type === "textarea"}
    <textarea
      {id}
      rows="3"
      value={val ?? ""}
      oninput={(e) => onSet(e.currentTarget.value)}
    ></textarea>
  {:else if isImageField(sub)}
    {@const previewUrl = normalizeHttpUrl(val)}
    <div class={styles.inputWithPreview}>
      {#if previewUrl && !failedIcons[previewUrl]}
        <img class={styles.previewThumb} src={previewUrl} alt="" loading="lazy"
          referrerpolicy="no-referrer" onerror={() => markIconFailed(previewUrl)} />
      {:else if previewUrl}
        <span class={styles.thumbFallback} title="Не удалось загрузить изображение">{@html icon("music")}</span>
      {/if}
      <input
        {id}
        type="text"
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"
        value={val ?? ""}
        oninput={(e) => onSet(e.currentTarget.value)}
      />
    </div>
  {:else}
    <input
      {id}
      type="text"
      autocomplete="off"
      autocapitalize="off"
      spellcheck="false"
      value={val ?? ""}
      oninput={(e) => onSet(e.currentTarget.value)}
    />
  {/if}
{/snippet}

<div id={idPrefix} class={styles.root} data-col-key={field.key} data-col-type={field.type}>
  {#if checklist}
    <div class={styles.foot}>
      <button type="button" class="btn sm" onclick={() => onchange(checkedRows(rows, true))}>Выбрать все</button>
      <button type="button" class="btn sm" onclick={() => onchange(checkedRows(rows, false))}>Убрать все</button>
      <button type="button" class="btn sm ghost" onclick={() => onchange(checkedRows(rows, field.checklist))}>Сбросить выбор</button>
    </div>
    {#each rows as row, index (row.tool)}
      {@const title = titles.get(row.tool) || row.tool}
      <div class={styles.row}>
        <span>{title}</span>
        <SettingSelect label={title} value={row.enabled} onchange={(v) => updateItemField(index, "enabled", v)} />
      </div>
    {:else}
      <p class={styles.empty}>Список пуст</p>
    {/each}
  {:else if field.type === "table"}
    {#if rows.length}
      <div class={[styles.list, field.scroll && styles.scroll]} role="list">
        {#each tableRows(rows, groupKey) as { row, index, group, heading, prev, next } (index)}
          {@const href = rowUrl(row)}
          {@const iconUrl = rowIcon(row)}
          {#if heading}
            <div class={styles.group} role="listitem">
              <strong>{group === "" ? field.group_none_label || "Без группы" : formatCell(row, groupKey)}</strong>
              <button type="button" class="btn sm ghost" disabled={groupField?.readonly || rows.length >= maxItems}
                onclick={() => addRow(group)}>Добавить запись</button>
            </div>
          {/if}
          <div class={[styles.row, { [styles.editing]: editingIndex === index, [styles.hasThumb]: hasIcons }]} role="listitem" data-col-row={index}>
            {#if iconUrl}
              {#if !failedIcons[iconUrl]}
                <img class={styles.thumb} src={iconUrl} alt="" loading="lazy"
                  referrerpolicy="no-referrer" onerror={() => markIconFailed(iconUrl)} />
              {:else}
                <span class={styles.thumbFallback} title="Не удалось загрузить иконку">{@html icon("music")}</span>
              {/if}
            {:else if hasIcons}
              <span class={styles.thumbEmpty} aria-hidden="true"></span>
            {/if}
            <div class={styles.cells}>
              {#if rowToggle}
                <SettingSelect label={"Запись " + (index + 1)} value={Boolean(row?.enabled)}
                  onchange={(v) => updateItemField(index, "enabled", v)} />
              {/if}
              {#each columns as col (col.key)}
                <div class={styles.cell}>
                  <span class={styles.cellLabel}>{col.label || col.key}</span>
                  <span class={styles.cellValue}>{formatCell(row, col.key)}</span>
                </div>
              {/each}
            </div>
            <div class={styles.actions}>
              {#if href}
                <a class={styles.iconBtn} {href} target="_blank" rel="noopener noreferrer"
                  data-col-open={index} aria-label="Открыть ссылку в браузере" title="Открыть в браузере">
                  {@html icon("ext")}
                </a>
              {:else if hasLinks}
                <span class={styles.linkEmpty} aria-hidden="true"></span>
              {/if}
              {#if canReorder}
                <button type="button" class={styles.iconBtn} data-col-up={index} disabled={prev === undefined}
                  aria-label="Переместить выше" title="Выше" onclick={() => moveRow(index, prev - index)}>
                  {@html icon("up")}
                </button>
                <button type="button" class={styles.iconBtn} data-col-down={index} disabled={next === undefined}
                  aria-label="Переместить ниже" title="Ниже" onclick={() => moveRow(index, next - index)}>
                  {@html icon("down")}
                </button>
              {/if}
              <button type="button" class={styles.iconBtn} data-col-edit={index}
                aria-label="Редактировать запись" title="Редактировать" onclick={() => openEdit(index)}>
                {@html icon("edit")}
              </button>
              <button type="button" class={[styles.iconBtn, styles.danger]} data-col-del={index}
                aria-label="Удалить запись" title="Удалить" onclick={() => removeRow(index)}>
                {@html icon("trash")}
              </button>
            </div>
          </div>
        {/each}
      </div>
    {:else}
      <p class={styles.empty}>Записей пока нет</p>
    {/if}

    {#if editingIndex !== null && editingRow}
      {@const currentSection = sections.find((s) => s.name === activeSection) || sections[0]}
      {#snippet editor()}
      <div class={styles.editor} data-col-editor={editingIndex}>
        <div class={styles.editorHead}>
          <strong>{field.item_label || "Запись"} #{editingIndex + 1}</strong>
          {#if sections.length > 1}
            <div class={styles.sectionPills} role="tablist" aria-label="Разделы записи">
              {#each sections as sec (sec.name)}
                <button
                  type="button"
                  role="tab"
                  class={[currentSection?.name === sec.name && styles.on]}
                  aria-selected={currentSection?.name === sec.name}
                  data-col-sec={sec.name}
                  onclick={() => { activeSection = sec.name; }}
                >
                  {sec.name}
                </button>
              {/each}
            </div>
          {/if}
        </div>
        <div class={styles.subFields}>
          {#each currentSection?.items || [] as sub (sub.key)}
            {@const subId = `${idPrefix}-row${editingIndex}-${sub.key}`}
            <div class={styles.subField}>
              <label for={subId}>{sub.label || sub.key}</label>
              {@render controlFor(sub, editingRow[sub.key], subId, (v) => { editingRow[sub.key] = v; })}
              {#if sub.hint}<small class={["rich", sub.tone && "tone-" + sub.tone]}><RichHint text={sub.hint} /></small>{/if}
            </div>
          {/each}
        </div>
        <div class={styles.editorFoot}>
          <button type="button" class="btn sm ghost" data-col-cancel onclick={cancelEdit}>Отмена</button>
          <button type="button" class="btn sm primary" data-col-apply onclick={applyEdit}>Применить</button>
        </div>
      </div>
      {/snippet}
      {#if field.inline_editor === false}
        <dialog class={styles.dialog} aria-label={field.item_label || "Запись"}
          use:openDialog oncancel={cancelEdit}>
          {@render editor()}
        </dialog>
      {:else}
        {@render editor()}
      {/if}
    {/if}
    {#if groupKey && !groupField.readonly && ["text", "string", ""].includes(groupField.type || "")}
      <div class={styles.group}>
        <input aria-label="Название группы" placeholder="Название группы" bind:value={groupInput} />
        <button type="button" class="btn sm" disabled={!groupInput.trim() || rows.length >= maxItems}
          onclick={() => { addRow(groupInput.trim()); groupInput = ""; }}>{field.add_group_label || "Добавить группу"}</button>
      </div>
    {/if}
  {:else}
    {#if rows.length}
      <div class={styles.list} role="list">
        {#each rows as row, index (index)}
          {@const href = rowUrl(row)}
          <div class={styles.cardItem} role="listitem" data-col-item={index}>
            <div class={styles.cardHead}>
              <span class={styles.cardTitle}>
                {field.item_label || (field.type === "sequence" ? "Шаг" : "Элемент")} #{index + 1}
              </span>
              <div class={styles.actions}>
                {#if href}
                  <a class={styles.iconBtn} {href} target="_blank" rel="noopener noreferrer"
                    data-col-open={index} aria-label="Открыть ссылку в браузере" title="Открыть в браузере">
                    {@html icon("ext")}
                  </a>
                {/if}
                {#if canReorder}
                  <button type="button" class={styles.iconBtn} data-col-up={index} disabled={index === 0}
                    aria-label="Переместить выше" title="Выше" onclick={() => moveRow(index, -1)}>
                    {@html icon("up")}
                  </button>
                  <button type="button" class={styles.iconBtn} data-col-down={index} disabled={index === rows.length - 1}
                    aria-label="Переместить ниже" title="Ниже" onclick={() => moveRow(index, 1)}>
                    {@html icon("down")}
                  </button>
                {/if}
                <button type="button" class={[styles.iconBtn, styles.danger]} data-col-del={index}
                  aria-label="Удалить элемент" title="Удалить" onclick={() => removeRow(index)}>
                  {@html icon("trash")}
                </button>
              </div>
            </div>
            <div class={styles.cardFields}>
              {#each visibleFields as sub (sub.key)}
                {@const subId = `${idPrefix}-item${index}-${sub.key}`}
                <div class={[styles.subField, { [styles.wideSub]: isCollection(sub) || sub.type === "textarea" }]}>
                  <label for={subId}>{sub.label || sub.key}</label>
                  {@render controlFor(sub, row?.[sub.key], subId, (v) => updateItemField(index, sub.key, v))}
                  {#if sub.hint}<small class={["rich", sub.tone && "tone-" + sub.tone]}><RichHint text={sub.hint} /></small>{/if}
                </div>
              {/each}
            </div>
          </div>
        {/each}
      </div>
    {:else}
      <p class={styles.empty}>{field.type === "sequence" ? "Шаги пока не добавлены" : "Элементов пока нет"}</p>
    {/if}
  {/if}

  {#if !checklist}
  <div class={styles.foot}>
    <button
      type="button"
      class="btn sm"
      data-col-add={field.key}
      disabled={rows.length >= maxItems}
      onclick={() => addRow()}
    >
      {@html icon("plus")}
      {field.add_label || (field.type === "sequence" ? "Добавить шаг" : "Добавить запись")}
    </button>
    {#if depth === 0}
      <button
        type="button"
        class="btn sm ghost"
        data-col-export={field.key}
        disabled={!rows.length}
        onclick={exportJson}
      >
        Экспорт JSON
      </button>
      <button
        type="button"
        class="btn sm ghost"
        data-col-import={field.key}
        disabled={readonlyRows}
        title={readonlyRows ? "В списке есть поля только для чтения" : undefined}
        onclick={() => importInput?.click()}
      >
        Импорт JSON
      </button>
      <input
        bind:this={importInput}
        type="file"
        accept=".json,application/json"
        hidden
        onchange={handleImport}
      />
    {/if}
  </div>
  {/if}
</div>
