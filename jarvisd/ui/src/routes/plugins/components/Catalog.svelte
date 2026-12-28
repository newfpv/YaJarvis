<script>
  // Каталог плагинов: всё бесплатно, ставится в одно нажатие.
  import { installConnectionPlugin, refreshConnectionCatalog, updateConnectionPlugin, updateConnectionPlugins, uploadConnectionPlugin } from "#state/connections.js";
  import { icon, plural } from "#helpers/core.js";
  import { plIcon, plSize } from "#state/plugins.js";
  import PluginName from "./PluginName.svelte";

  const categories = [
    ["", "Все категории"], ["assistant", "Ассистенты и голоса"], ["home", "Умный дом"], ["media", "Музыка и видео"],
    ["info", "Погода и справки"], ["productivity", "Дела и заметки"], ["dev", "Кодинг и IT"],
    ["fun", "Игры и развлечения"], ["system", "Колонка и система"], ["other", "Другое"],
  ];
  // Что плагин добавляет; список тот же, что в jarvis/core/src/plugins/types.rs.
  const types = [
    ["voice", "Разговор голосом"], ["llm", "Нейросеть"], ["tts", "Озвучка ответов"], ["stt", "Распознавание речи"],
    ["music", "Источник музыки"], ["home", "Управление техникой"], ["tools", "Новые команды"], ["widget", "Виджет на главной"],
    ["network", "VPN и сеть"], ["wake", "Слово активации"], ["other", "Другое"],
  ];
  const typesOf = (x) => x.types || x.inst?.types || ["other"];
  const typeNames = (x) => types.filter(([id]) => id !== "other" && typesOf(x).includes(id)).map(([, name]) => name).join(", ");
  const sources = [["all", "Все"], ["official", "Официальные"], ["community", "От сообщества"], ["installed", "Установленные"]];
  const sorts = [["popular", "По популярности"], ["installed", "По установке"], ["fresh", "По обновлению"], ["name", "По названию"]];

  let { catalog } = $props();
  let query = $state("");
  let source = $state("all");
  let category = $state("");
  let type = $state("");
  let sort = $state("popular");
  let busy = $state("");
  let filePicker = $state();

  const norm = (value) => String(value || "").toLowerCase().replaceAll("ё", "е");
  let items = $derived.by(() => {
    const words = norm(query).split(/\s+/).filter(Boolean);
    const list = (catalog?.plugins || []).filter((plugin) => {
      const x = plugin.x;
      if (source === "official" && !x.official) return false;
      if (source === "community" && x.official) return false;
      if (source === "installed" && !x.inst) return false;
      if (category && (x.category || "other") !== category) return false;
      if (type && !typesOf(x).includes(type)) return false;
      const text = norm([plugin.name, plugin.about, x.author, x.id].join(" "));
      return words.every((word) => text.includes(word));
    });
    const by = {
      popular: (a, b) => (Number(b.x.stars) || 0) - (Number(a.x.stars) || 0),
      installed: (a, b) => Number(Boolean(b.x.inst)) - Number(Boolean(a.x.inst)) || (Number(b.x.stars) || 0) - (Number(a.x.stars) || 0),
      fresh: (a, b) => String(b.x.updated || "").localeCompare(String(a.x.updated || "")),
      name: (a, b) => a.name.localeCompare(b.name, "ru"),
    }[sort];
    return list.sort((a, b) => by(a, b) || a.name.localeCompare(b.name, "ru"));
  });
  // Функции — второй шаг после категории: только те, что в ней есть, и только если есть из чего выбирать.
  let shownTypes = $derived(category ? types.filter(([id]) => id === type || (catalog?.plugins || []).some((plugin) =>
    (plugin.x.category || "other") === category && typesOf(plugin.x).includes(id))) : []);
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
        <small>{#if catalog?.updates?.length}Обновятся: {catalog.updates.map((u) => u.to ? `${u.name} (${u.from} → ${u.to})` : u.name).join(", ")}.{:else}Для установленных плагинов вышли новые версии.{/if}</small>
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
    <label class="cat-search">{@html icon("search")}<input type="search" placeholder="Найти плагин" aria-label="Найти плагин" bind:value={query}></label>
    <select aria-label="Категория" bind:value={category} onchange={() => { type = ""; }}>
      {#each categories as [id, name] (id)}<option value={id}>{name}</option>{/each}
    </select>
    {#if shownTypes.length > 1}
      <select class="cat-type" aria-label="Что добавляет плагин" bind:value={type}>
        <option value="">Все функции</option>
        {#each shownTypes as [id, name] (id)}<option value={id}>{name}</option>{/each}
      </select>
    {/if}
    <select aria-label="Сортировка" bind:value={sort}>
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
      <div class="cat-row">
        <span class="cat-ic" class:installed={!!x.inst}>{@html plIcon(plugin.icon, x.inst ? x.id : "")}</span>
        <div class="cat-t">
          <b><PluginName plugin={x} /><span class="cat-badge">{x.official ? "официальный" : "сообщество"}</span>{#if plugin.hasUpdate}<span class="cat-badge cat-upd">{x.inst?.version ? `${x.inst.version} → ${plugin.nextVersion}` : `доступно ${plugin.nextVersion}`}</span>{/if}</b>
          <small>{plugin.about || "Без описания"}</small>
          <small class="cat-meta">{[typeNames(x), x.author, typeof x.stars === "number" ? `★ ${x.stars}` : "", (x.inst?.size || x.size) ? plSize(x.inst?.size || x.size) : "", x.updated ? ago(x.updated) : ""].filter(Boolean).join(" · ")}</small>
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
  .cat-bar {display:grid;gap:10px;margin:0 0 22px}
  .cat-tools {display:grid;grid-template-columns:minmax(0,1fr);grid-auto-flow:column;grid-auto-columns:auto;gap:8px}
  .cat-tools select {padding-inline:12px;text-align:center;text-align-last:center;width:auto;height:var(--pref-h,34px);min-height:var(--pref-h,34px);border-radius:var(--pref-r,8px);font-size:13.5px}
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
  .cat-badge {font-size:11px;font-weight:550;color:var(--fg3);border:1px solid var(--line2);border-radius:999px;padding:0 7px}
  .cat-upd {color:var(--acc-ink);border-color:var(--acc);background:var(--acc-soft)}
  .cat-actions {display:flex;gap:8px;flex-wrap:wrap;justify-content:flex-end}
  .cat-row .btn {min-width:112px;min-height:var(--pref-h,34px);border-radius:var(--pref-r,8px);font-size:13.5px;justify-content:center}
  .cat-install:hover:not(:disabled) {border-color:var(--acc);color:var(--acc-ink)}
  @media (min-width:861px) {
    :global(#view.pinned-page) .cat-bar {display:flex;align-items:center;justify-content:space-between;flex-wrap:wrap;gap:12px;margin-bottom:24px}
    :global(#view.pinned-page) .cat-tools {flex:1 1 400px;max-width:660px}
    :global(#view.pinned-page) .cat-row {padding:15px 0}
  }
  @media (max-width:560px) {
    .cat-tools {grid-template-columns:repeat(2,minmax(0,1fr));grid-auto-flow:row}
    .cat-sources {display:grid;grid-template-columns:repeat(2,minmax(0,1fr));width:100%}
    .cat-sources button {height:40px;padding:0 6px;white-space:nowrap}
    .cat-search,.cat-type {grid-column:1/-1}
    .cat-type {order:1}
    .cat-tools select {width:100%;height:42px;padding-inline:6px;font-weight:500;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
    .cat-row {grid-template-columns:36px minmax(0,1fr)}
    .cat-row .btn,.cat-actions {grid-column:2;justify-self:start;justify-content:flex-start}
  }
</style>
