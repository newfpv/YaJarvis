<script>
  import { onMount } from "svelte";
  import SettingSelect from "#components/SettingSelect.svelte";
  import { ask } from "#helpers/ask.js";
  import { api, icon, toast } from "#helpers/core.js";
  import { about, all, enabledCount, status, toggled } from "./mcp.js";

  let data = $state.raw(null);
  let failed = $state("");
  let busy = $state("");
  let name = $state("");
  let url = $state("");
  let token = $state("");
  // Какому серверу меняют адрес и токен.
  let editing = $state("");
  let nextUrl = $state("");
  let nextToken = $state("");
  const controller = new AbortController();
  const { signal } = controller;

  let servers = $derived(data?.servers || []);
  let left = $derived(Math.max(0, (data?.max_tools || 0) - servers.reduce((sum, server) => sum + enabledCount(server), 0)));

  function put(server) {
    data = { ...data, servers: servers.map((known) => (known.id === server.id ? server : known)) };
  }

  /** Одно действие за раз: ответ сервера заменяет то, что на экране. */
  async function run(key, work) {
    if (busy) return;
    busy = key;
    try {
      await work();
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      busy = "";
    }
  }

  async function load() {
    try {
      data = await api("GET", "/api/mcp", undefined, { signal });
      failed = "";
    } catch (error) {
      if (!signal.aborted) failed = error.message;
    }
  }

  function add(event) {
    event.preventDefault();
    void run("add", async () => {
      const server = await api("POST", "/api/mcp", { name, url, token }, { signal });
      if (signal.aborted) return;
      data = { ...data, servers: [...servers, server] };
      name = url = token = "";
      toast("Подключено. Включите нужные инструменты");
    });
  }

  const change = (server, body, message) => run(server.id, async () => {
    const next = await api("PUT", "/api/mcp/" + server.id, body, { signal });
    if (signal.aborted) return;
    put(next);
    if (message) toast(message);
  });

  function edit(server) {
    editing = editing === server.id ? "" : server.id;
    nextUrl = nextToken = "";
  }

  function reconnect(event, server) {
    event.preventDefault();
    const body = { ...(nextUrl.trim() && { url: nextUrl }), ...(nextToken.trim() && { token: nextToken }) };
    void run(server.id, async () => {
      const next = await api("PUT", "/api/mcp/" + server.id, body, { signal });
      if (signal.aborted) return;
      put(next);
      editing = "";
      nextUrl = nextToken = "";
      toast("Подключено заново");
    });
  }

  const refresh = (server) => run(server.id, async () => {
    try {
      const next = await api("POST", `/api/mcp/${server.id}/refresh`, undefined, { signal });
      if (signal.aborted) return;
      put(next);
      toast("Список обновлён");
    } catch (error) {
      await load();
      throw error;
    }
  });

  async function remove(server) {
    if (!await ask(`Удалить «${server.name}»? ИИ больше не сможет пользоваться его инструментами.`)) return;
    void run(server.id, async () => {
      await api("DELETE", "/api/mcp/" + server.id, undefined, { signal });
      if (!signal.aborted) data = { ...data, servers: servers.filter((known) => known.id !== server.id) };
    });
  }

  onMount(() => {
    void load();
    return () => controller.abort();
  });
</script>

<header class="ph">
  <h1>Инструменты MCP</h1>
  <p class="sub">Подключите к Джарвису внешние сервисы, которые умеют MCP: заметки, задачи, умный дом, свои программы. ИИ сам вызовет нужный инструмент посреди разговора.</p>
</header>

{#if failed}
  <p class="err" role="alert">Не удалось загрузить: {failed}</p>
{:else if !data}
  <p class="muted" role="status">Загружаю…</p>
{:else}
  {#each servers as server (server.id)}
    <section class="sec">
      <div class="sec-h">
        <h2>{server.name}</h2>
        <p>{server.address}</p>
      </div>
      <div class="sec-b">
        <div class="f">
          <label for={"mcp-on-" + server.id}>Давать ИИ</label>
          <SettingSelect id={"mcp-on-" + server.id} label={"Давать ИИ инструменты «" + server.name + "»"} value={server.enabled} disabled={!!busy}
            onchange={(enabled) => change(server, { enabled })} />
          <small class:tone-bad={!!server.error}>{status(server)}</small>
        </div>
        {#each server.tools as tool (tool.name)}
          <div class="f">
            <label for={`mcp-${server.id}-${tool.name}`}>{tool.title || tool.name}</label>
            <SettingSelect id={`mcp-${server.id}-${tool.name}`} label={tool.title || tool.name} value={tool.on} disabled={!!busy || !server.enabled}
              onchange={(on) => change(server, { tools: toggled(server, tool.name, on) })} />
            <small>{#if !tool.read_only}<b>Может менять данные.</b> {/if}{about(tool)}</small>
          </div>
        {/each}
        <div class="mcp-row">
          {#if server.tools.length > 1}
            <button type="button" class="btn sm" disabled={!!busy || !server.enabled || !left} onclick={() => change(server, { tools: all(server, true, left) }, "Включено")}>Включить все</button>
            <button type="button" class="btn sm" disabled={!!busy || !enabledCount(server)} onclick={() => change(server, { tools: [] }, "Выключено")}>Выключить все</button>
          {/if}
          <button type="button" class="btn sm ghost" disabled={!!busy} aria-expanded={editing === server.id} onclick={() => edit(server)}>{@html icon("edit")}Адрес и токен</button>
          <button type="button" class="btn sm ghost" disabled={!!busy || !server.has_url} onclick={() => refresh(server)}>{@html icon("refresh")}{busy === server.id ? "Подождите…" : "Обновить список"}</button>
          <button type="button" class="btn sm ghost" disabled={!!busy} onclick={() => remove(server)}>{@html icon("trash")}Удалить</button>
        </div>
        {#if editing === server.id || !server.has_url}
          <form class="mcp-edit" onsubmit={(event) => reconnect(event, server)}>
            <input type="url" aria-label="Новый адрес" placeholder={server.has_url ? "Новый адрес" : "Адрес: https://example.com/mcp"} required={!server.has_url} autocomplete="off" bind:value={nextUrl}>
            <input type="password" aria-label="Новый токен" placeholder={server.has_token ? "Новый токен" : "Токен, если нужен"} autocomplete="off" bind:value={nextToken}>
            <button class="btn sm primary" disabled={!!busy || (!nextUrl.trim() && !nextToken.trim())}>{busy === server.id ? "Проверяю связь…" : "Подключить"}</button>
          </form>
        {/if}
      </div>
    </section>
  {/each}

  {#if servers.length < data.max_servers}
    <form class="sec" onsubmit={add}>
      <div class="sec-h">
        <h2>Новый сервер</h2>
        <p>Адрес и токен берут в самом сервисе, в разделе про MCP.</p>
      </div>
      <div class="sec-b">
        <div class="f">
          <label for="mcp-name">Название</label>
          <input id="mcp-name" type="text" maxlength="40" required placeholder="Мои заметки" bind:value={name}>
        </div>
        <div class="f">
          <label for="mcp-url">Адрес</label>
          <input id="mcp-url" type="url" required placeholder="https://example.com/mcp" autocomplete="off" bind:value={url}>
          <small>Сервер в домашней сети может быть и на http://. Нужен адрес Streamable HTTP, старые адреса «…/sse» не подходят.</small>
        </div>
        <div class="f">
          <label for="mcp-token">Токен</label>
          <input id="mcp-token" type="password" autocomplete="off" placeholder="Если нужен" bind:value={token}>
          <small>Хранится на колонке зашифрованным и уходит только этому серверу.</small>
        </div>
        <div class="mcp-row">
          <button class="btn primary" disabled={!!busy || !name.trim() || !url.trim()}>{busy === "add" ? "Проверяю связь…" : "Подключить"}</button>
        </div>
      </div>
    </form>
  {/if}

  <p class="note">Подключайте только те сервисы, которым доверяете: их описания и ответы читает ИИ, а всё, что он передаёт инструменту, видит сервис. Джарвис считает их ответы сведениями, а не указаниями.</p>
{/if}

<style>
  .mcp-row { display: flex; flex-wrap: wrap; gap: 8px; }
  .mcp-edit { display: grid; grid-template-columns: repeat(auto-fit, minmax(200px, 1fr)); gap: 8px; align-items: center; }
</style>
