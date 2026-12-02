<script module>
  let lastEntities = [];
</script>

<script>
  import { onMount, untrack } from "svelte";
  import { act, api, toast } from "#helpers/core.js";
  import { S } from "#state/panelState.js";

  let { state: snapshot, refresh } = $props();
  let current = $derived(snapshot.home_assistant || {});
  let address = $state(untrack(() => current.url || ""));
  let token = $state("");
  let insecureTls = $state(untrack(() => Boolean(current.insecure_tls)));
  let rooms = $state(untrack(() => copyRooms(current.rooms)));
  let aliases = $state(untrack(() => copyAliases(current.aliases)));
  let entities = $state.raw(lastEntities);
  let info = $state.raw(null);
  let revealedBridgeToken = $state("");
  let phrases = $state([]);
  let phraseProfiles = $state([]);
  let defaultPhraseVol = $state(6);
  let phrasesErr = $state("");
  let phraseBusy = $state({});

  function copyRooms(list) {
    return (list || []).map((room) => ({
      ...room,
      service_data_text: room.service_data ? JSON.stringify(room.service_data) : "",
    }));
  }

  function copyAliases(list) {
    return (list || []).map((item) => ({ name: item.name || "", entity_id: item.entity_id || "", area: item.area || "" }));
  }

  function options(value, pattern) {
    const entries = new Map();
    if (value) entries.set(value, { entity_id: value });
    for (const entity of entities) {
      if (pattern.test(entity.entity_id)) entries.set(entity.entity_id, entity);
    }
    return [...entries.values()];
  }

  function addRoom() { rooms.push({ name: "", vacuum: "", entity: "", room_ids: "", service_data_text: "" }); }
  function removeRoom(index) { rooms.splice(index, 1); }

  function addAlias() { aliases.push({ name: "", entity_id: "", area: "" }); }
  function removeAlias(index) { aliases.splice(index, 1); }

  async function loadInfo() {
    if (!current.configured) {
      info = null;
      return;
    }
    try {
      info = await api("GET", "/api/home-assistant/info");
    } catch {
      info = null;
    }
  }

  async function loadPhrases() {
    phrasesErr = "";
    try {
      const data = await api("GET", "/api/ha/phrases");
      defaultPhraseVol = data.default_volume || 6;
      phraseProfiles = data.profiles || [];
      phrases = (data.phrases || []).map((p) => ({
        ...p,
        volume: p.volume || defaultPhraseVol,
        profile_id: p.profile_id || "",
        chime: Boolean(p.chime),
        respect_night: p.respect_night !== false,
      }));
    } catch (e) {
      phrasesErr = e.message;
    }
  }

  function addPhrase() {
    const num = phrases.length + 1;
    phrases.push({
      id: `phrase_${num}`,
      name: "",
      text: "",
      profile_id: "",
      volume: defaultPhraseVol,
      chime: false,
      respect_night: true,
      ready: false,
      duration_ms: 0,
      size_bytes: 0,
      isNew: true,
    });
  }

  async function savePhrase(index, generate = false) {
    const ph = phrases[index];
    if (!ph) return;
    phraseBusy = { ...phraseBusy, [index]: generate ? "gen" : "save" };
    phrasesErr = "";
    try {
      const res = await api("POST", "/api/ha/phrases", {
        id: ph.id,
        name: ph.name,
        text: ph.text,
        profile_id: ph.profile_id,
        volume: Number(ph.volume) || defaultPhraseVol,
        chime: Boolean(ph.chime),
        respect_night: Boolean(ph.respect_night),
        generate,
      });
      await loadPhrases();
      toast(
        generate
          ? res.cached
            ? "Фраза взята из кеша и сохранена"
            : "Фраза сгенерирована и сохранена"
          : "Фраза сохранена",
      );
    } catch (e) {
      phrasesErr = e.message;
      toast(e.message, true);
    } finally {
      const next = { ...phraseBusy };
      delete next[index];
      phraseBusy = next;
    }
  }

  async function generatePhrase(index, force = false) {
    const ph = phrases[index];
    if (!ph) return;
    if (ph.isNew) {
      await savePhrase(index, true);
      return;
    }
    phraseBusy = { ...phraseBusy, [index]: "gen" };
    phrasesErr = "";
    try {
      const res = await api("POST", `/api/ha/phrases/${encodeURIComponent(ph.id)}/generate`, { force });
      await loadPhrases();
      toast(res.cached ? "Уже в кеше" : "Фраза записана в кеш");
    } catch (e) {
      phrasesErr = e.message;
      toast(e.message, true);
    } finally {
      const next = { ...phraseBusy };
      delete next[index];
      phraseBusy = next;
    }
  }

  async function playPhrase(index) {
    const ph = phrases[index];
    if (!ph || ph.isNew) return;
    phraseBusy = { ...phraseBusy, [index]: "play" };
    phrasesErr = "";
    try {
      const res = await api("POST", `/api/ha/phrases/${encodeURIComponent(ph.id)}/play`, {
        respect_night: false,
        wait: true,
      });
      toast(res.cached ? "Воспроизведено из кеша" : "Фраза произнесена и сохранена");
      await loadPhrases();
    } catch (e) {
      phrasesErr = e.message;
      toast(e.message, true);
    } finally {
      const next = { ...phraseBusy };
      delete next[index];
      phraseBusy = next;
    }
  }

  async function removePhrase(index) {
    const ph = phrases[index];
    if (!ph) return;
    if (ph.isNew) {
      phrases.splice(index, 1);
      return;
    }
    phraseBusy = { ...phraseBusy, [index]: "del" };
    phrasesErr = "";
    try {
      await api("DELETE", `/api/ha/phrases/${encodeURIComponent(ph.id)}`);
      await loadPhrases();
      toast("Фраза удалена");
    } catch (e) {
      phrasesErr = e.message;
      toast(e.message, true);
    } finally {
      const next = { ...phraseBusy };
      delete next[index];
      phraseBusy = next;
    }
  }

  onMount(() => {
    void loadInfo();
    void loadPhrases();
  });

  async function loadEntities() {
    const data = await api("GET", "/api/home-assistant");
    entities = lastEntities = data.entities || [];
    await loadInfo();
  }

  function load(event) {
    return act(event.currentTarget, async () => {
      await loadEntities();
      toast(`Получено устройств и действий: ${entities.length}`);
    });
  }

  function discover(event) {
    return act(event.currentTarget, async () => {
      const data = await api("POST", "/api/home-assistant/rooms/discover", {});
      if (!data.rooms?.length) {
        toast("Автоматическое определение комнат недоступно. Можно выбрать готовые сценарии уборки.", true);
        return;
      }
      await loadEntities();
      rooms = copyRooms(data.rooms);
      toast(`Найдено комнат: ${data.rooms.length}. Нажмите «Проверить и сохранить».`);
    });
  }

  function save(event) {
    return act(event.currentTarget, async () => {
      const bindings = [];
      for (const room of rooms) {
        let parsedData = null;
        const rawData = (room.service_data_text || "").trim();
        if (rawData) {
          try {
            parsedData = JSON.parse(rawData);
          } catch {
            throw new Error(`Неверный JSON параметров для комнаты «${room.name || "?"}»`);
          }
        }
        bindings.push({
          name: (room.name || "").trim(),
          aliases: room.aliases || [],
          vacuum: room.vacuum || "",
          entity: room.entity || "",
          room_ids: (room.room_ids || "").trim(),
          info_entity: room.info_entity || "",
          info_room: room.info_room || "",
          result_entity: room.result_entity || "",
          ...(parsedData ? { service_data: parsedData } : {}),
        });
      }
      const cleanAliases = aliases
        .map((a) => ({ name: (a.name || "").trim(), entity_id: (a.entity_id || "").trim(), area: (a.area || "").trim() }))
        .filter((a) => a.name || a.entity_id);
      await api("PUT", "/api/home-assistant", {
        url: address,
        token,
        insecure_tls: Boolean(insecureTls),
        rooms: bindings,
        aliases: cleanAliases,
      });
      token = "";
      await refresh();
      rooms = copyRooms(S.home_assistant?.rooms);
      aliases = copyAliases(S.home_assistant?.aliases);
      await loadInfo();
    }, "Home Assistant подключён");
  }

  function rotateBridgeToken(event) {
    return act(event.currentTarget, async () => {
      const data = await api("POST", "/api/home-assistant/bridge-token", {});
      revealedBridgeToken = data.token || "";
      await refresh();
    }, "Токен моста создан");
  }

  function deleteBridgeToken(event) {
    return act(event.currentTarget, async () => {
      await api("DELETE", "/api/home-assistant/bridge-token");
      revealedBridgeToken = "";
      await refresh();
    }, "Токен моста удалён");
  }

  function copyBridgeToken(event) {
    if (!revealedBridgeToken) return;
    navigator.clipboard?.writeText(revealedBridgeToken);
    toast("Токен скопирован");
  }

  export function disconnect(event) {
    return act(event.currentTarget, async () => {
      await api("DELETE", "/api/home-assistant");
      entities = lastEntities = [];
      rooms = [];
      aliases = [];
      info = null;
      await refresh();
    }, "Home Assistant отключён");
  }
</script>

<p class="note">Подключите свой сервер Home Assistant. Джарвис получает реальное состояние устройств через WebSocket, области дома, скрипты, климат, историю датчиков и шаблоны.</p>

{#if current.configured && info}
  <div class={["vpn", info.ws_connected ? "ok" : "bad"]}>
    <b>{info.ws_connected ? "WebSocket онлайн (0 мс)" : "REST-режим"}</b>
    <small>Устройств: {info.entities || 0} · Комнат: {info.areas || 0} · Скриптов: {info.scripts || 0}</small>
  </div>
{/if}

<div class="f"><label for="ha-url">Адрес сервера</label><input id="ha-url" type="url" bind:value={address} placeholder="http://192.168.1.10:8123"></div>
<div class="f"><label for="ha-token">Долгосрочный токен из профиля Home Assistant</label>
  <input id="ha-token" type="password" autocomplete="off" bind:value={token} placeholder={current.configured ? "Оставьте пустым, чтобы сохранить текущий" : "Вставьте токен"}>
</div>
<div class="f">
  <label class="sw">
    <input id="ha-insecure-tls" type="checkbox" bind:checked={insecureTls}>
    <span class="tr"></span>Принимать самоподписанный HTTPS-сертификат
  </label>
</div>
<div class="row">
  <button type="button" class="btn primary" id="ha-save" onclick={save}>Проверить и сохранить</button>
  {#if current.configured}
    <button type="button" class="btn" id="ha-load" onclick={load}>Загрузить устройства</button>
    <a href={current.url + "/config/integrations/dashboard"} target="_blank" rel="noopener">Открыть Home Assistant</a>
  {/if}
</div>

<h3>Уборка по комнатам</h3><p class="note">Выберите готовый сценарий уборки либо действие Xiaomi с номерами зон. Без соответствия Джарвис попросит настроить комнату.</p>
<div id="ha-rooms">
  {#each rooms as room, index (room)}
    <div class="card" data-ha-room>
      <div class="f"><label for={"ha-name-" + index}>Название комнаты</label><input id={"ha-name-" + index} class="ha-name" bind:value={room.name} placeholder="Кухня"></div>
      <div class="f"><label for={"ha-vacuum-" + index}>Пылесос</label><select id={"ha-vacuum-" + index} class="ha-vacuum" bind:value={room.vacuum}>
        <option value="">Выберите…</option>
        {#each options(room.vacuum, /^vacuum\./) as entity (entity.entity_id)}
          <option value={entity.entity_id}>{entity.attributes?.friendly_name || entity.entity_id}</option>
        {/each}
      </select></div>
      <div class="f"><label for={"ha-entity-" + index}>Сценарий или действие уборки этой комнаты</label><select id={"ha-entity-" + index} class="ha-entity" bind:value={room.entity}>
        <option value="">Выберите…</option>
        {#each options(room.entity, /^(script|notify|text)\./) as entity (entity.entity_id)}
          <option value={entity.entity_id}>{entity.attributes?.friendly_name || entity.entity_id}</option>
        {/each}
      </select></div>
      <div class="f"><label for={"ha-ids-" + index}>Номера зон на карте — только для действия Xiaomi</label><input id={"ha-ids-" + index} class="ha-ids" bind:value={room.room_ids} placeholder="Например, 3 или 3,9"></div>
      <div class="f"><label for={"ha-data-" + index}>JSON-параметры скрипта (необязательно)</label><input id={"ha-data-" + index} class="code" bind:value={room.service_data_text} placeholder={'{"room_id": 6}'}></div>
      <button type="button" class="btn ghost" data-ha-remove onclick={() => removeRoom(index)}>Убрать комнату</button>
    </div>
  {/each}
</div>
<div class="row">
  <button type="button" class="btn" id="ha-discover-rooms" onclick={discover}>Найти комнаты пылесоса</button>
  <button type="button" class="btn" id="ha-add-room" onclick={addRoom}>Добавить комнату</button>
</div>

<h3>Голосовые псевдонимы</h3><p class="note">Быстрые имена для устройств или скриптов без задержки на нейросеть (например: «гостевой вайфай» → switch.guest_wifi).</p>
<div id="ha-aliases">
  {#each aliases as alias, index (alias)}
    <div class="card" data-ha-alias>
      <div class="f"><label for={"ha-alias-name-" + index}>Как сказать голосом</label><input id={"ha-alias-name-" + index} bind:value={alias.name} placeholder="гостевой вайфай"></div>
      <div class="f"><label for={"ha-alias-entity-" + index}>Сущность Home Assistant</label><input id={"ha-alias-entity-" + index} class="code" bind:value={alias.entity_id} list="ha-entity-datalist" placeholder="switch.guest_wifi"></div>
      <div class="f"><label for={"ha-alias-area-" + index}>Комната (необязательно)</label><input id={"ha-alias-area-" + index} bind:value={alias.area} placeholder="Зал"></div>
      <button type="button" class="btn ghost" onclick={() => removeAlias(index)}>Убрать</button>
    </div>
  {/each}
</div>
<datalist id="ha-entity-datalist">
  {#each entities as entity (entity.entity_id)}
    <option value={entity.entity_id}>{entity.attributes?.friendly_name || entity.entity_id}</option>
  {/each}
</datalist>
<div class="row">
  <button type="button" class="btn" id="ha-add-alias" onclick={addAlias}>Добавить псевдоним</button>
</div>

<h3>Обратная связь (Home Assistant → Джарвис)</h3>
<p class="note">Позволяет Home Assistant озвучивать уведомления через колонку, задавать вопросы ИИ, читать статус, менять громкость, подсветку и музыку по API (<code>/api/ha/announce</code>, <code>/api/ha/status</code>, <code>/api/ha/action</code>).</p>
<div class="card">
  <p class="note">Bearer-токен моста: <b>{current.bridge_token_set ? current.bridge_token_tail : "не создан"}</b></p>
  {#if revealedBridgeToken}
    <div class="f">
      <label for="ha-bridge-token">Новый токен (сохраните в secrets.yaml — показывается один раз)</label>
      <input id="ha-bridge-token" class="code" readonly value={revealedBridgeToken}>
    </div>
    <p class="note">Пример вызова в <code>rest_command</code>: <code>http://{typeof window !== "undefined" ? window.location.host : "192.168.x.x:8080"}/api/ha/announce</code></p>
    <div class="row">
      <button type="button" class="btn" onclick={copyBridgeToken}>Скопировать токен</button>
    </div>
  {/if}
  <div class="row">
    <button type="button" class="btn" id="ha-bridge-rotate" onclick={rotateBridgeToken}>{current.bridge_token_set ? "Перевыпустить токен" : "Создать токен"}</button>
    {#if current.bridge_token_set}
      <button type="button" class="btn ghost danger" id="ha-bridge-clear" onclick={deleteBridgeToken}>Удалить токен</button>
    {/if}
  </div>
</div>

<h3>Заготовленные фразы</h3>
<p class="note">Запишите фразу заранее выбранным ассистентом (например, ElevenLabs) — при срабатывании в Home Assistant она воспроизведётся мгновенно из кеша без ожидания и траты токенов. По умолчанию громкость {defaultPhraseVol} из 10.</p>
{#if phrasesErr}<p class="ha-phrase-err" role="alert">{phrasesErr}</p>{/if}
<div id="ha-phrases">
  {#each phrases as phrase, index (phrase.id + "-" + index)}
    <div class="card" data-ha-phrase>
      <div class="row">
        <div class="f ha-grow">
          <label for={"ha-ph-text-" + index}>Текст фразы</label>
          <input id={"ha-ph-text-" + index} bind:value={phrase.text} placeholder="Кто тут?">
        </div>
        <div class="f">
          <label for={"ha-ph-id-" + index}>ID для Home Assistant</label>
          <input id={"ha-ph-id-" + index} class="code" bind:value={phrase.id} readonly={!phrase.isNew} placeholder="door_who_is_there">
        </div>
      </div>
      <div class="row">
        <div class="f ha-grow">
          <label for={"ha-ph-name-" + index}>Название (необязательно)</label>
          <input id={"ha-ph-name-" + index} bind:value={phrase.name} placeholder="Дверь: Кто тут?">
        </div>
        <div class="f ha-grow">
          <label for={"ha-ph-prof-" + index}>Ассистент (из «Мозга»)</label>
          <select id={"ha-ph-prof-" + index} bind:value={phrase.profile_id}>
            <option value="">Активный ассистент</option>
            {#each phraseProfiles as prof (prof.id)}
              <option value={prof.id}>{prof.name} ({prof.tts_engine || prof.engine || prof.mode})</option>
            {/each}
          </select>
        </div>
      </div>
      <div class="f">
        <label for={"ha-ph-vol-" + index}>Громкость фразы: <b>{phrase.volume} / 10</b></label>
        <input id={"ha-ph-vol-" + index} type="range" min="1" max="10" step="1" bind:value={phrase.volume}>
      </div>
      <div class="row">
        <label class="sw">
          <input type="checkbox" bind:checked={phrase.chime}>
          <span class="tr"></span>Звуковой сигнал
        </label>
        <label class="sw">
          <input type="checkbox" bind:checked={phrase.respect_night}>
          <span class="tr"></span>Тишина ночью
        </label>
      </div>
      <p class="note">
        {#if phrase.ready}
          Записана · {(phrase.duration_ms / 1000).toFixed(1)} с (в кеше, {phrase.profile_name})
        {:else}
          Ещё не записана — нажмите «Записать» или озвучится и сохранится при первом вызове
        {/if}
      </p>
      <div class="row">
        <button type="button" class="btn primary" disabled={Boolean(phraseBusy[index])} onclick={() => savePhrase(index, false)}>Сохранить</button>
        <button type="button" class="btn" disabled={Boolean(phraseBusy[index])} onclick={() => generatePhrase(index, phrase.ready)}>
          {phrase.ready ? "Перезаписать" : "Записать"}
        </button>
        {#if !phrase.isNew}
          <button type="button" class="btn" disabled={Boolean(phraseBusy[index])} onclick={() => playPhrase(index)}>Прослушать</button>
        {/if}
        <button type="button" class="btn ghost danger" disabled={Boolean(phraseBusy[index])} onclick={() => removePhrase(index)}>Удалить</button>
      </div>
      <p class="note">Вызов из HA: <code>{`{"phrase_id": "${phrase.id}"}`}</code></p>
    </div>
  {/each}
</div>
<div class="row">
  <button type="button" class="btn" id="ha-add-phrase" onclick={addPhrase}>Добавить фразу</button>
</div>

<style>
  .ha-grow { flex: 1; min-width: 180px; }
  .ha-phrase-err { color: var(--bad, #ef4444); }
</style>
