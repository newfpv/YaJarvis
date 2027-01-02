<script>
  // Каталог плагинов: всё бесплатно, ставится в одно нажатие.
  import { installConnectionPlugin, refreshConnectionCatalog, updateConnectionPlugin, updateConnectionPlugins, uploadConnectionPlugin } from "#state/connections.js";
  import { icon, plural } from "#helpers/core.js";
  import { availableTypes, keepType, pluginShown, pluginTypes as types, typesOf } from "#helpers/pluginCatalog.js";
  import { matchesPlugin } from "#helpers/pluginSearch.js";
  import { pluginDepends } from "#helpers/pluginDepends.js";
  import { PL, plIcon, plSize } from "#state/plugins.js";
  import PluginName from "./PluginName.svelte";

  const categories = [
    ["", "Все категории"], ["assistant", "Ассистенты и голоса"], ["home", "Умный дом"], ["media", "Музыка и видео"],
    ["info", "Погода и справки"], ["productivity", "Дела и заметки"], ["dev", "Кодинг и IT"],
    ["fun", "Игры и развлечения"], ["system", "Колонка и система"], ["other", "Другое"],
  ];
  const typeNames = (x) => types.filter(([id]) => id !== "other" && typesOf(x).includes(id)).map(([, name]) => name).join(", ");
  const sources = [["all", "Все"], ["official", "Официальные"], ["community", "От сообщества"], ["installed", "Установленные"]];
  const sorts = [["popular", "По популярности"], ["installed", "По установке"], ["fresh", "По обновлению"], ["name", "По названию"]];

  let { catalog } = $props();
  let query = $state("");
  let queryInput = $state(null);
  let source = $state("all");
  let category = $state("");
  let type = $state("");
  let sort = $state("popular");
  let busy = $state("");
  let filePicker = $state();

  let items = $derived.by(() => {
    const list = (catalog?.plugins || []).filter((plugin) => pluginShown(plugin.x, { source, category, type }) && matchesPlugin(plugin, query));
    const by = {
      popular: (a, b) => (Number(b.x.stars) || 0) - (Number(a.x.stars) || 0),
      installed: (a, b) => Number(Boolean(b.x.inst)) - Number(Boolean(a.x.inst)) || (Number(b.x.stars) || 0) - (Number(a.x.stars) || 0),
      fresh: (a, b) => String(b.x.updated || "").localeCompare(String(a.x.updated || "")),
      name: (a, b) => a.name.localeCompare(b.name, "ru"),
    }[sort];
    return list.sort((a, b) => by(a, b) || a.name.localeCompare(b.name, "ru"));
  });
  // Функции — второй фильтр: работают и по всему каталогу, и внутри категории. Пока выбрана, список не прячем;
  // от поиска зависят только счётчики, иначе строка фильтров прыгала бы при вводе.
  let hasTypes = $derived(type !== "" || availableTypes(catalog?.plugins, { source, category }).length > 1);
  let shownTypes = $derived(availableTypes((catalog?.plugins || []).filter((plugin) => matchesPlugin(plugin, query)), { source, category, type }));
  let installedCount = $derived((catalog?.plugins || []).filter((plugin) => plugin.x.inst).length);
  let loading = $derived(!catalog || (!catalog.officialReady && !catalog.officialError));

  async function run(key, action) {
    if (busy) return;
    busy = key;
    try { await action(); }
    finally { busy = ""; }
  }

  function importFile(event) {
    const input = event.currentTarget;
    const file = input.files?.[0];
    input.value = "";
    if (file) void run("file", () => uploadConnectionPlugin(file));
  }

  const ago = (iso) => {
    const days = Math.floor((Date.now() - Date.parse(iso)) / 864e5);
    if (!Number.isFinite(days)) return "";
    if (days < 1) return "обновлён сегодня";
    if (days < 31) return `обновлён ${days} ${plural(days, "день", "дня", "дней")} назад`;
    const months = Math.floor(days / 30);
    return months < 12 ? `обновлён ${months} ${plural(months, "месяц", "месяца", "месяцев")} назад` : "обновлён больше года назад";
  };
</script>

<header class="ph"><h1>Каталог</h1><p class="sub">Бесплатные плагины для Джарвиса. Ставятся в одно нажатие.</p></header>

<section class="sec">
  <div class="sec-h"><h2>Управление</h2></div>
  <div class="sec-b">
    {#if catalog?.canUpdate}
      <div class="f">
        <label for="cat-update">Обновления</label>
        <button id="cat-update" class="btn primary" type="button" disabled={!!busy} onclick={() => run("update", updateConnectionPlugins)}>{busy === "update" ? "Обновляю…" : "Обновить все"}</button>
        <small>{#if catalog?.updates?.length}Обновятся: {catalog.updates.map((u) => u.to ? `${u.name} (${u.from} → ${u.to})` : `${u.name} (версии в каталоге нет, проверю)`).join(", ")}.{:else}Для установленных плагинов вышли новые версии.{/if}</small>
      </div>
    {/if}
    <div class="f">
      <label for="cat-refresh">Каталог</label>
      <button id="cat-refresh" class="btn" type="button" disabled={!!busy} onclick={() => run("refresh", refreshConnectionCatalog)}>{busy === "refresh" ? "Обновляю…" : "Обновить"}</button>
      <small>{catalog?.freeSpace ? `Свободно на колонке ${catalog.freeSpace} МБ.` : "Список плагинов с GitHub."}</small>
    </div>
    <div class="f">
      <label for="cat-file">Плагин из файла</label>
      <input type="file" bind:this={filePicker} accept=".zip,application/zip" hidden onchange={importFile}>
      <button id="cat-file" class="btn" type="button" disabled={!!busy} onclick={() => filePicker.click()}>{busy === "file" ? "Устанавливаю…" : "Выбрать .zip"}</button>
      <small>Сторонние плагины автор YaJarvis не проверяет — ставьте то, чему доверяете.
        <a href="https://docs.neewfpv.com/yajarvis/dev/plugins-manifest/" target="_blank" rel="noopener">Как сделать свой</a></small>
    </div>
  </div>
</section>

<div class="cat-bar">
  <div class="cat-tools">
    <label class="cat-search">{@html icon("search")}<input type="search" placeholder="Найти плагин" aria-label="Найти плагин" bind:value={query} bind:this={queryInput}/>{#if query}<button type="button" class="pref-clear" aria-label="Очистить поиск" title="Очистить поиск" onclick={()=>{query="";queryInput?.focus()}}>{@html icon("x")}</button>{/if}</label>
    <select class="cat-cat" aria-label="Категория" bind:value={category} onchange={() => { type = keepType(catalog?.plugins, { source, category, type }); }}>
      {#each categories as [id, name] (id)}<option value={id}>{name}</option>{/each}
    </select>
    {#if hasTypes}
      <select class="cat-type" aria-label="Что добавляет плагин" bind:value={type}>
        <option value="">Все функции</option>
        {#each shownTypes as [id, name, count] (id)}<option value={id}>{name} · {count}</option>{/each}
      </select>
    {/if}
    <select class="cat-sort" aria-label="Сортировка" bind:value={sort}>
      {#each sorts as [id, name] (id)}<option value={id}>{name}</option>{/each}
    </select>
  </div>
  <div class="seg cat-sources" role="tablist" aria-label="Источник">
    {#each sources as [id, name] (id)}
      <button type="button" role="tab" aria-selected={source === id} class:on={source === id} onclick={() => source = id}>
        {name}{#if id === "installed" && installedCount}<small>{installedCount}</small>{/if}
      </button>
    {/each}
  </div>
</div>

{#if catalog?.officialError || catalog?.communityError}
  <p class="note bad" role="status">Каталог обновился не полностью: {catalog.officialError || catalog.communityError}</p>
{/if}

<section class="sec cat-sec">
  <div class="sec-h"><h2>{source === "installed" ? "Установленные" : "Плагины"}</h2><p>{items.length ? `Показано: ${items.length}` : "Пусто"}</p></div>
  <div class="sec-b cat-list">
    {#each items as plugin (plugin.key)}
      {@const x = plugin.x}
      {@const deps = pluginDepends(x.inst?.depends, PL.data?.installed, x.inst?.id)}
      <div class="cat-row">
        <span class="cat-ic" class:installed={!!x.inst}>{@html plIcon(plugin.icon, x.inst ? x.id : "")}</span>
        <div class="cat-t">
          <b><PluginName plugin={x} /><span class="cat-badge">{x.official ? "официальный" : "сообщество"}</span>{#if plugin.hasUpdate}<span class="cat-badge cat-upd">{x.inst?.version ? `${x.inst.version} → ${plugin.nextVersion}` : `доступно ${plugin.nextVersion}`}</span>{/if}</b>
          <small>{plugin.about || "Без описания"}</small>
          <small class="cat-meta">{[typeNames(x), x.author, typeof x.stars === "number" ? `★ ${x.stars}` : "", (x.inst?.size || x.size) ? plSize(x.inst?.size || x.size) : "", x.updated ? ago(x.updated) : ""].filter(Boolean).join(" · ")}</small>
          {#each deps as dep (dep.id)}
            <a class="lnk cat-dep" href={dep.href}>{dep.text}</a>
          {/each}
        </div>
        {#if x.inst && plugin.hasUpdate}
          <div class="cat-actions">
            <button class="btn primary" type="button" disabled={!!busy} onclick={() => run("upd:" + x.inst.id, () => updateConnectionPlugin(x.inst.id))}>
              {busy === "upd:" + x.inst.id ? "Обновляю…" : "Обновить"}
            </button>
            <a class="btn" href={"/plugins/" + encodeURIComponent(x.inst.id)}>Открыть</a>
          </div>
        {:else if x.inst}
          <a class="btn" href={"/plugins/" + encodeURIComponent(x.inst.id)}>Открыть</a>
        {:else}
          <button class="btn cat-install" type="button" disabled={!!busy} onclick={() => run(plugin.key, () => installConnectionPlugin(x))}>
            {busy === plugin.key ? "Ставлю…" : "Установить"}
          </button>
        {/if}
      </div>
    {:else}
      <p class="muted">{loading ? "Загружаю каталог…" : query || category || type || source !== "all" ? "Ничего не найдено." : "Каталог пуст."}</p>
    {/each}
  </div>
</section>

<style>
  .cat-bar {display:grid;gap:10px;margin:0 0 22px;container-type:inline-size}
  .cat-tools {display:grid;grid-template-columns:minmax(160px,1fr);grid-auto-flow:column;grid-auto-columns:auto;gap:8px}
  .cat-tools select {padding:0 32px 0 12px;text-align:left;text-align-last:left;width:auto;max-width:220px;height:var(--pref-h,34px);min-height:var(--pref-h,34px);border-radius:var(--pref-r,8px);font-size:13.5px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
  .cat-sources {margin:0;width:fit-content;max-width:100%;flex-wrap:wrap;border-radius:var(--pref-r,8px)}
  .cat-sources button {height:calc(var(--pref-h,34px) - 6px);min-height:0;padding:0 12px;border-radius:calc(var(--pref-r,8px) - 2px);font-size:13px}
  .cat-sources small {margin-left:6px;color:var(--fg2)}
  .cat-row {display:grid;grid-template-columns:36px minmax(0,1fr) auto;align-items:center;gap:14px;padding:13px 0;border-top:1px solid var(--soft-line);border-radius:0;box-shadow:none}
  .cat-row:first-child {border-top:0}
  .cat-ic {display:grid;place-items:center;width:36px;height:36px;border-radius:10px;background:var(--raise);color:var(--fg2)}
  .cat-ic.installed {color:var(--acc-ink);background:var(--acc-soft)}
  .cat-ic :global(.ic) {width:18px;height:18px}
  .cat-t {display:grid;gap:2px;min-width:0}
  .cat-t b {font-size:14px;font-weight:620;display:flex;align-items:center;gap:8px;flex-wrap:wrap}
  .cat-t small {font-size:12.5px;line-height:1.45;color:var(--fg2)}
  .cat-t .cat-meta {font-size:12px;color:var(--fg3)}
  .cat-dep {font-size:12.5px;width:fit-content}
  .cat-badge {font-size:11px;font-weight:550;color:var(--fg3);border:1px solid var(--line2);border-radius:999px;padding:0 7px}
  .cat-upd {color:var(--acc-ink);border-color:var(--acc);background:var(--acc-soft)}
  .cat-actions {display:flex;gap:8px;flex-wrap:wrap;justify-content:flex-end}
  .cat-row .btn {min-width:112px;min-height:var(--pref-h,34px);border-radius:var(--pref-r,8px);font-size:13.5px;justify-content:center}
  .cat-install:hover:not(:disabled) {border-color:var(--acc);color:var(--acc-ink)}
  @media (min-width:861px) {
    :global(#view.pinned-page) .cat-bar {display:flex;align-items:center;justify-content:space-between;flex-wrap:wrap;gap:12px;margin-bottom:24px}
    :global(#view.pinned-page) .cat-tools {flex:1 1 min(740px,100%);max-width:860px}
    :global(#view.pinned-page) .cat-row {padding:15px 0}
  }
  /* Узко для четырёх полей в ряд: поиск и сортировка сверху, категория и функция под ними — две ровные строки. */
  @container (max-width:740px) {
    .cat-tools {grid-template-columns:repeat(2,minmax(0,1fr));grid-auto-flow:row}
    .cat-search {grid-area:1/1}
    .cat-sort {grid-area:1/2}
    .cat-tools:not(:has(.cat-type)) .cat-cat {grid-column:1/-1}
    .cat-tools select {width:100%;max-width:none}
  }
  @container (max-width:420px) {
    .cat-search {grid-area:auto;grid-column:1/-1}
    .cat-sort {grid-area:auto}
  }
  @media (max-width:560px) {
    .cat-sources {display:grid;grid-template-columns:repeat(2,minmax(0,1fr));width:100%}
    .cat-sources button {height:40px;padding:0 6px;white-space:nowrap}
    .cat-tools select {width:100%;height:42px;padding:0 28px 0 10px;font-weight:500;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
    .cat-row {grid-template-columns:36px minmax(0,1fr)}
    .cat-row .btn,.cat-actions {grid-column:2;justify-self:start;justify-content:flex-start}
  }
</style>
