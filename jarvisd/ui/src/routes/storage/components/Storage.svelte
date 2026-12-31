<script>
  import { onMount } from "svelte";
  import { ask } from "#helpers/ask.js";
  import { api, icon, toast } from "#helpers/core.js";
  import { GROUPS, clearable, segments, size } from "./storage.js";

  let data = $state.raw(null);
  let failed = $state("");
  let busy = $state("");
  const controller = new AbortController();
  const { signal } = controller;

  const MB = 1024 * 1024;
  let groups = $derived(data?.groups || []);
  let plugins = $derived(data?.plugins || []);
  let freeBytes = $derived((data?.free_mb || 0) * MB);
  let totalBytes = $derived((data?.total_mb || 0) * MB);
  let bar = $derived(data ? segments(groups, data.system_bytes || 0, freeBytes) : []);
  // Меньше 10 МБ — ядру уже некуда положить обновление.
  let tight = $derived(!!data?.total_mb && data.free_mb < 10);

  async function load(fresh = false) {
    if (busy) return;
    busy = fresh ? "recount" : "load";
    try {
      data = await api("GET", "/api/storage" + (fresh ? "?fresh=1" : ""), undefined, { signal });
      failed = "";
    } catch (error) {
      if (!signal.aborted) failed = error.message;
    } finally {
      busy = "";
    }
  }

  async function clear(group) {
    if (busy || !await ask(`${GROUPS[group.id].confirm} Освободится ${size(group.clearable)}.`)) return;
    busy = group.id;
    try {
      const next = await api("POST", "/api/storage/clear", { id: group.id }, { signal });
      if (signal.aborted) return;
      data = next;
      toast(next.freed > 0 ? `Освобождено ${size(next.freed)}` : "Очищать было нечего");
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      busy = "";
    }
  }

  onMount(() => {
    void load();
    return () => controller.abort();
  });
</script>

<header class="ph">
  <h1>Хранилище</h1>
  <p class="sub">Что из данных Джарвиса занимает место на колонке и что можно освободить. Ключи, настройки, память и голоса здесь не удаляются.</p>
</header>

{#if failed}
  <p class="err" role="alert">Не удалось посчитать: {failed}</p>
{:else if !data}
  <p class="muted" role="status">Считаю, сколько занято…</p>
{:else}
  <section class="sec">
    <div class="sec-h">
      <h2>Занято</h2>
      <p>{size(totalBytes - freeBytes)} из {size(totalBytes)}, свободно {size(freeBytes)}</p>
    </div>
    <div class="sec-b">
      {#if tight}<p class="st-warn" role="status">Мало места: обновления и плагины могут не установиться.</p>{/if}
      <!-- Обёртка нужна: строкам раздела настроек общий стиль даёт отступы, и полоса сжалась бы до нуля. -->
      <div>
        <div class="st-bar" role="img" aria-label={`Занято ${size(totalBytes - freeBytes)} из ${size(totalBytes)}`}>
          {#each bar as part (part.id)}
            <i class={"st-" + part.id} style:flex-grow={part.share} title={`${GROUPS[part.id].title}: ${size(part.bytes)}`}></i>
          {/each}
        </div>
      </div>
      <ul class="st-list">
        {#each groups as group (group.id)}
          {@const about = GROUPS[group.id]}
          {#if about && (group.bytes > 0 || group.clear !== "no")}
            <li>
              <i class={"st-dot st-" + group.id} aria-hidden="true"></i>
              <div class="st-text">
                <b>{about.title}</b>
                <small>{about.hint}</small>
              </div>
              <span class="st-size">{size(group.bytes)}</span>
              {#if clearable(group)}
                <button type="button" class="btn sm" disabled={!!busy} onclick={() => clear(group)}>{busy === group.id ? "Очищаю…" : "Очистить"}</button>
              {:else if about.href && group.bytes > 0}
                <a class="btn sm ghost" href={about.href}>Открыть</a>
              {:else}
                <span></span>
              {/if}
            </li>
          {/if}
        {/each}
        {#if data.system_bytes > 0}
          <li>
            <i class="st-dot st-system" aria-hidden="true"></i>
            <div class="st-text"><b>{GROUPS.system.title}</b><small>{GROUPS.system.hint}</small></div>
            <span class="st-size">{size(data.system_bytes)}</span>
            <span></span>
          </li>
        {/if}
      </ul>
      <div>
        <button type="button" class="btn sm ghost" disabled={!!busy} onclick={() => load(true)}>{@html icon("refresh")}{busy === "recount" ? "Считаю…" : "Пересчитать"}</button>
      </div>
    </div>
  </section>

  <section class="sec">
    <div class="sec-h">
      <h2>Плагины</h2>
      <p>Вместе с их данными. Удалить или отключить плагин можно на его странице.</p>
    </div>
    <div class="sec-b">
      {#if plugins.length}
        <ul class="st-list">
          {#each plugins as plugin (plugin.id)}
            <li>
              <i class="st-dot st-plugins" aria-hidden="true"></i>
              <div class="st-text"><b>{plugin.name}</b></div>
              <span class="st-size">{size(plugin.bytes)}</span>
              <a class="btn sm ghost" href={"/plugins/" + encodeURIComponent(plugin.id)}>Открыть</a>
            </li>
          {/each}
        </ul>
      {:else}
        <p class="muted">Плагины не установлены.</p>
      {/if}
    </div>
  </section>
{/if}

<style>
  .st-bar { display: flex; height: 14px; border-radius: 999px; overflow: hidden; background: var(--raise); }
  .st-bar i { flex: 0 0 0; min-width: 3px; }
  .st-bar i + i { margin-left: 2px; }
  .st-list { list-style: none; margin: 0; padding: 0; display: grid; }
  .st-list li { display: grid; grid-template-columns: 10px minmax(0, 1fr) auto minmax(86px, auto); align-items: center; gap: 12px; padding: 12px 0; border-top: 1px solid var(--line); }
  .st-list li:first-child { border-top: 0; }
  .st-text { display: grid; gap: 3px; min-width: 0; }
  .st-text b { font-weight: 650; overflow-wrap: anywhere; }
  .st-text small { color: var(--fg2); font-size: 12.5px; line-height: 1.4; }
  .st-size { color: var(--fg2); font-variant-numeric: tabular-nums; white-space: nowrap; }
  .st-list .btn { justify-self: end; }
  .st-dot { width: 10px; height: 10px; border-radius: 50%; }
  .st-warn { color: var(--warn); }
  /* Цвета отрезков полосы и точек в списке: по группе. */
  .st-core { background: var(--acc); }
  .st-update { background: #8f7cf7; }
  .st-plugins { background: #3fa9f5; }
  .st-cache { background: #35c08a; }
  .st-phrases { background: #e0b23c; }
  .st-leftovers { background: #e2677b; }
  .st-logs { background: #9aa3b2; }
  .st-backups { background: #c07fd6; }
  .st-sounds { background: #5fd0d6; }
  .st-themes { background: #f09a5b; }
  .st-personal { background: #7d8cf0; }
  .st-system { background: color-mix(in srgb, var(--fg) 34%, transparent); }
  .st-other { background: color-mix(in srgb, var(--fg) 20%, transparent); }
  .st-free { background: transparent; }
  @media (max-width: 560px) {
    .st-list li { grid-template-columns: 10px minmax(0, 1fr) auto; }
    .st-list li > :last-child { grid-column: 2 / -1; justify-self: start; }
    .st-list li > span:last-child:empty { display: none; }
  }
</style>
