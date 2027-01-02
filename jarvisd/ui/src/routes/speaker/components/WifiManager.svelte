<script>
  import { onMount } from "svelte";
  import { api, toast } from "#helpers/core.js";
  import { ask } from "#helpers/ask.js";

  let { localDomain = "", panelPort = 0 } = $props();
  const activePhases = ["connecting", "awaiting_confirmation", "rolling_back"];
  const finalPhases = ["confirmed", "rolled_back", "failed"];
  const phaseTitles = {
    connecting: "Подключение к выбранной сети…",
    awaiting_confirmation: "Подтвердите соединение",
    confirmed: "Переключение подтверждено",
    rolling_back: "Возвращаю прежнее соединение…",
    rolled_back: "Выполнен возврат к прежней сети",
    failed: "Не удалось завершить переключение",
  };
  let snapshot = $state.raw(null);
  let busy = $state(false);
  let loading = $state(false);
  let error = $state("");
  let uncertainKind = $state(null);
  let uncertain = $derived(uncertainKind !== null);
  let usesHttps = $state(false);
  let stopped = false;
  let requestController;
  let addOpen = $state(false);
  let addSsid = $state("");
  let addPsk = $state("");
  let addSecurity = $state("wpa-psk");
  let hidden = $state(false);
  let scanRows = $state.raw([]);
  let scanDone = $state(false);
  let scanError = $state("");

  let status = $derived(snapshot?.status);
  let networks = $derived(Array.isArray(snapshot?.networks) ? snapshot.networks : []);
  let networkGroups = $derived.by(() => {
    const groups = new Map();
    for (const network of networks) {
      if (!groups.has(network.ssid)) groups.set(network.ssid, []);
      groups.get(network.ssid).push(network);
    }
    return [...groups].map(([ssid, profiles]) => ({ ssid, profiles }));
  });
  let operation = $derived(snapshot?.operation);
  let active = $derived(activePhases.includes(operation?.phase));
  let supported = $derived(snapshot?.manager_supported === true);
  let addSupported = $derived(snapshot?.add_supported === true);
  let directAddAllowed = $derived(usesHttps && addSupported);
  let httpsUrl = $derived(typeof location !== "undefined" ? `https://${location.host}${location.pathname}${location.hash}` : "");
  let policy = $derived(snapshot?.policy);
  let policyMatched = $derived(!policy || policy.state === "matched");
  let policyReady = $derived(!!policy && typeof policy.revision === "string" && !!policy.revision);
  let current = $derived(networks.find(n => n.id === status?.id));
  let connected = $derived(status?.state === "COMPLETED" && status?.connected === true);
  let currentKnown = $derived(connected && validId(status?.id) && current?.current === true && !!status?.ip);
  let managerReady = $derived(supported && typeof snapshot?.revision === "string" && !!snapshot.revision);
  let canManage = $derived(managerReady && currentKnown && !busy && !loading && !error && !active && !uncertain
    && policy?.state !== "runtime_profiles_differ");
  let canForget = $derived(canManage && policyMatched);
  let canScan = $derived(canManage);
  let canAdd = $derived(directAddAllowed && canManage && policyMatched);
  let canCurrentOnly = $derived(canManage && policyReady && policy.can_current_only === true);
  let canRestoreSaved = $derived(canManage && policyReady && policy.can_restore_saved === true);
  let duplicateSsid = $derived(networks.some(n => n.ssid === addSsid.trim()));
  let addInputValid = $derived(validSsid(addSsid.trim()) && !duplicateSsid
    && (addSecurity === "open" ? addPsk === "" : addSecurity === "wpa-psk" && validPsk(addPsk)));
  let canConfirm = $derived(managerReady && !busy && !loading && !error && !uncertain && operation?.phase === "awaiting_confirmation"
    && currentKnown && status.id === operation.target_id && operation.remaining_seconds > 0);
  let canCancel = $derived(!!snapshot && validId(operation?.id) && !busy && !loading && !error && !uncertain
    && ["connecting", "awaiting_confirmation"].includes(operation?.phase));
  let canStartAp = $derived(!!snapshot && !busy && !loading && !error && !active && !uncertain);
  let stationAddress = $derived(localDomain ? `${localDomain}${panelPort && panelPort !== 80 ? `:${panelPort}` : ""}` : "");

  function validId(id) { return Number.isSafeInteger(id) && id >= 0; }
  function validOperation(op) {
    return op && validId(op.id) && ["select", "add"].includes(op.kind)
      && [...activePhases, ...finalPhases].includes(op.phase)
      && (validId(op.target_id) || (op.kind === "add" && op.target_id === null
        && ["connecting", "rolling_back", "rolled_back", "failed"].includes(op.phase)));
  }
  function validText(value, min, max) {
    const bytes = new TextEncoder().encode(value).length;
    return bytes >= min && bytes <= max && !/[\p{Cc}"\\]/u.test(value);
  }
  function validSsid(value) { return validText(value, 1, 32); }
  function validPsk(value) { return validText(value, 8, 63); }
  function operationTitle(op) {
    if (op.kind === "add") {
      if (op.phase === "confirmed") return "Новая сеть сохранена";
      if (op.phase === "connecting") return "Подключение к новой сети…";
      if (op.phase === "failed") return "Не удалось добавить сеть";
    }
    return phaseTitles[op.phase];
  }
  function displayName(network) { return network?.ssid || "Скрытая сеть"; }
  function profileName(network) {
    return `«${displayName(network)}» (профиль ${network.id}${network.bssid && network.bssid !== "any" ? `, BSSID ${network.bssid}` : ""})`;
  }
  function targetCurrent(network) {
    return network.current || (validId(status?.id) && network.id === status.id);
  }
  function currentBadge() { return error || uncertain ? "Была текущей" : policy?.current_only ? "Основная" : "Текущая"; }
  function safeSnapshot(value) {
    // Older cores still have the read-only status endpoint; don't enable new
    // mutations unless the manager contract is present and coherent.
    if (!value || typeof value.status !== "object" || !value.status || !Array.isArray(value.networks)) {
      throw new Error("Колонка не вернула состояние Wi-Fi.");
    }
    const ids = new Set();
    for (const n of value.networks) {
      const validBssid = n?.bssid === "any" || (typeof n?.bssid === "string" && /^(?:[0-9a-f]{2}:){5}[0-9a-f]{2}$/i.test(n.bssid));
      // Older read-only snapshots did not include BSSID; current manager snapshots must.
      if (!n || !validId(n.id) || ids.has(n.id) || typeof n.ssid !== "string"
        || (!validBssid && !(value.manager_supported !== true && n.bssid == null))) {
        throw new Error("Не удалось проверить сохранённые профили.");
      }
      ids.add(n.id);
    }
    if (value.operation != null && !validOperation(value.operation)) {
      throw new Error("Неизвестное состояние переключения. Обновите список.");
    }
    if (value.policy != null) {
      const p = value.policy;
      if (!p || !["matched", "runtime_flags_differ", "runtime_profiles_differ", "unsupported"].includes(p.state)
        || typeof p.can_restore_saved !== "boolean" || typeof p.can_current_only !== "boolean"
        || typeof p.current_only !== "boolean" || !(p.revision === null || typeof p.revision === "string")) {
        throw new Error("Неизвестные правила автоподключения Wi-Fi. Обновите список.");
      }
    }
    return value;
  }
  async function request(method, url, body) {
    const controller = new AbortController();
    requestController = controller;
    const timer = setTimeout(() => controller.abort(), method === "GET" ? 6000 : 15000);
    try {
      return await api(method, url, body, { signal: controller.signal });
    } catch (e) {
      if (!stopped && controller.signal.aborted) throw Object.assign(new Error("Колонка не ответила вовремя."), { offline: true });
      throw e;
    } finally {
      clearTimeout(timer);
      if (requestController === controller) requestController = undefined;
    }
  }
  async function refresh() {
    if (busy || loading || stopped) return;
    loading = true;
    try {
      const next = safeSnapshot(await request("GET", "/api/wifi"));
      if (stopped) return;
      snapshot = next;
      if (activePhases.includes(next.operation?.phase)
        || (addOpen && (next.add_supported !== true || (next.policy && next.policy.state !== "matched") || !usesHttps))) clearAdd();
      uncertainKind = null;
      error = "";
    } catch (e) {
      if (!stopped) error = e.message;
    } finally {
      if (!stopped) loading = false;
    }
  }
  function applyOperation(reply) {
    if (reply?.ok !== true || !validOperation(reply.operation)) {
      throw new Error("Колонка не подтвердила состояние операции. Обновите список.");
    }
    snapshot = { ...snapshot, operation: reply.operation };
  }
  function reportActionError(e) { error = e.message; toast(error, true); }
  async function runAction(action, onFailure = reportActionError) {
    if (busy || loading || stopped) return;
    busy = true;
    try { await action(); }
    catch (e) { if (!stopped) onFailure(e); }
    finally { if (!stopped) { busy = false; void refresh(); } }
  }
  async function select(network) {
    if (!canManage || targetCurrent(network)) return;
    const revision = snapshot.revision;
    await runAction(async () => {
      const warning = network.disabled ? " Этот профиль отключён; он будет временно включён, без изменения сохранённых приоритетов." : "";
      if (!await ask({ text: `Подключиться к ${profileName(network)}? IP колонки может измениться. Если вы не подтвердите новое соединение, колонка попробует вернуться к прежней сети.${warning}`, ok: "Подключить" }) || stopped) return;
      // Do not resend if the connection drops between acceptance and HTTP reply.
      uncertainKind = "switch";
      applyOperation(await request("POST", "/api/wifi/select", { id: network.id, revision }));
      toast("Запрос переключения принят. Дождитесь подтверждения соединения.");
    });
  }
  async function finish(action) {
    if (action === "confirm" ? !canConfirm : !canCancel) return;
    const id = operation.id;
    await runAction(async () => {
      uncertainKind = "switch";
      applyOperation(await request("POST", `/api/wifi/operation/${id}/${action}`));
      // No optimistic success: show the server's reported phase, then GET.
    });
  }
  async function forget(network) {
    if (!canForget || targetCurrent(network) || networks.length < 2) return;
    const revision = snapshot.revision;
    await runAction(async () => {
      if (!await ask({ text: `Забыть ${profileName(network)}? Для следующего подключения потребуется заново настроить эту сеть.`, ok: "Забыть", danger: true }) || stopped) return;
      uncertainKind = "forget";
      const reply = await request("DELETE", `/api/wifi/${network.id}`, { revision, confirm: true });
      if (reply?.ok !== true) throw new Error("Удаление не подтверждено. Обновите список.");
      toast("Сохранённая сеть удалена.");
    });
  }
  async function reconcilePolicy(action) {
    if (action === "current_only" ? !canCurrentOnly : !canRestoreSaved) return;
    const revision = policy.revision;
    const primary = action === "current_only";
    await runAction(async () => {
      const name = status.ssid || displayName(current);
      const note = primary
        ? `Сделать «${name}» основной сетью? Колонка будет автоматически подключаться только к ней. Остальные сети и пароли останутся сохранёнными, их можно подключать вручную. Эти правила заменят старые без истории отмены.`
        : "Восстановить сохранённые правила автоподключения? Будут применены правила, записанные сейчас на диске, а не предыдущая версия. Профили и пароли не изменятся.";
      if (!await ask({ text: note, ok: primary ? "Сохранить" : "Восстановить", danger: true }) || stopped) return;
      clearAdd();
      uncertainKind = "policy";
      const reply = await request("POST", "/api/wifi/policy/reconcile", { revision, policy: action, confirm: true });
      if (reply?.ok !== true) throw new Error("Сохранение правил не подтверждено. Обновите список.");
      toast(primary ? "Основная сеть и ручное подключение сохранены." : "Сохранённые правила автоподключения восстановлены.");
    });
  }
  function clearAdd() {
    addOpen = false;
    addSsid = "";
    addPsk = "";
    addSecurity = "wpa-psk";
    hidden = false;
    scanRows = [];
    scanDone = false;
    scanError = "";
  }
  function showAdd() { if (canAdd) { clearAdd(); addOpen = true; } }
  function chooseScan(row) {
    if (!canAdd || networks.some(n => n.ssid === row.ssid)) return;
    addPsk = "";
    addSsid = row.ssid;
    addSecurity = row.secured ? "wpa-psk" : "open";
    hidden = false;
  }
  async function scanNetworks() {
    if (!canScan) return;
    await runAction(async () => {
      scanError = "";
      scanRows = [];
      scanDone = false;
      const reply = await request("POST", "/api/wifi/scan");
      if (stopped) return;
      if (!Array.isArray(reply?.networks)) throw new Error("Нет результатов сканирования.");
      scanRows = reply.networks.filter(n => n && typeof n.ssid === "string" && validSsid(n.ssid)
        && typeof n.secured === "boolean");
      scanDone = true;
    }, e => { scanError = e.offline ? "Нет связи с колонкой" : "Не удалось найти сети. Введите название вручную."; });
  }
  async function addNetwork(event) {
    event.preventDefault();
    if (!canAdd || !addInputValid || !addOpen) return;
    const ssid = addSsid.trim();
    const security = addSecurity;
    const revision = snapshot.revision;
    const hiddenNetwork = hidden;
    let psk = addPsk;
    addPsk = "";
    try {
      await runAction(async () => {
        if (!await ask({ text: `Добавить сеть «${ssid}» и переключиться на неё? IP колонки может измениться. Сеть будет сохранена только после подтверждения нового соединения.`, ok: "Подключить" }) || stopped) return;
        clearAdd();
        uncertainKind = "switch";
        applyOperation(await request("POST", "/api/wifi/connect", { ssid, psk, revision, security, hidden: hiddenNetwork }));
        toast("Запрос подключения принят. Дождитесь подтверждения соединения.");
      }, e => {
        // Do not display a server-provided error for a credential-bearing request.
        error = e.offline ? "Нет связи с колонкой" : "Не удалось подтвердить приём запроса новой сети. Проверьте состояние подключения.";
        toast(error, true);
      });
    } finally { psk = ""; }
  }
  async function startWifiAp() {
    if (!canStartAp) return;
    await runAction(async () => {
      if (!await ask("Включить точку доступа YaJarvis-Setup? Колонка временно отключится от текущего Wi-Fi (до 10 минут или до выбора новой сети).") || stopped) return;
      clearAdd();
      uncertainKind = "ap";
      const res = await request("POST", "/api/wifi/setup/start");
      toast(`Точка доступа ${res?.ssid || "YaJarvis-Setup"} запускается — подключитесь с телефона к ней`);
    });
  }

  onMount(() => {
    usesHttps = window.location.protocol === "https:";
    void refresh();
    let timer;
    const loop = () => {
      if (stopped) return;
      timer = setTimeout(async () => {
        if (!document.hidden) await refresh();
        loop();
      }, active || uncertain || error ? 2000 : 10000);
    };
    loop();
    return () => { stopped = true; addPsk = ""; clearTimeout(timer); requestController?.abort(); };
  });
</script>

{#snippet profileRow(network)}
  <li class="profile" data-network-id={network.id}>
    <div class="profile-info">
      <strong>{displayName(network)}</strong>
      <small>Профиль {network.id} · BSSID: {network.bssid && network.bssid !== "any" ? network.bssid : "автоматически"}{#if targetCurrent(network)} · {currentBadge()}{:else if network.disabled} · {policy?.current_only && !error && !uncertain ? "Только вручную" : "Отключена"}{:else} · Сохранена{/if}</small>
    </div>
    {#if supported}
      <div class="row profile-actions">
        <button type="button" class="btn" aria-label={`Подключить сейчас ${profileName(network)}`} disabled={!canManage || targetCurrent(network)} onclick={() => select(network)}>Подключить сейчас</button>
        <button type="button" class="btn danger" aria-label={`Забыть ${profileName(network)}`} disabled={!canForget || targetCurrent(network) || networks.length < 2} onclick={() => forget(network)}>Забыть</button>
      </div>
    {/if}
  </li>
{/snippet}

{#snippet scanFields(interactive)}
  <button id="wifi-scan" type="button" class="btn" disabled={!canScan} onclick={scanNetworks}>Найти сети поблизости</button>
  {#if scanError}<small class="err" role="alert">{scanError}</small>{/if}
  {#if scanDone}
    {#if scanRows.length}
      <ul class="scan-list" aria-label="Найденные сети">
        {#each scanRows as row}
          <li>{#if interactive}<button type="button" class="btn" disabled={!canAdd || networks.some(n => n.ssid === row.ssid)} onclick={() => chooseScan(row)}>{row.ssid} · {row.secured ? "защищена" : "открытая"}</button>{:else}<small>{row.ssid} · {row.secured ? "защищена" : "открытая"}</small>{/if}</li>
        {/each}
      </ul>
    {:else}<small>Сети не найдены.</small>{/if}
  {/if}
{/snippet}

<div class="wifi-manager" aria-labelledby="wifi-manager-title" aria-busy={busy || loading}>
  <div class="row">
    <h3 id="wifi-manager-title">Текущая сеть</h3>
    <button id="wifi-refresh" type="button" class="btn" disabled={busy || loading} onclick={refresh}>Обновить список</button>
  </div>
  <div id="wifi-current" aria-live="polite">
    {#if error}
      <p class="err" role="alert">{error}</p>
      {#if uncertainKind === "policy"}<small>Результат сохранения правил неизвестен. Не повторяйте действие, пока не получите свежий статус.</small>
      {:else if uncertainKind === "forget"}<small>Результат удаления неизвестен. Не повторяйте действие, пока не получите свежий список.</small>
      {:else if uncertainKind === "ap"}<small>Точка доступа могла уже запуститься. Проверьте сеть YaJarvis-Setup; не повторяйте запрос.</small>
      {:else if uncertain || active}<small>Связь могла пропасть при смене сети. Повторно переключать не нужно. Подключитесь к выбранной сети и снова откройте панель{stationAddress ? ` — ${stationAddress}` : ""}.</small>{/if}
    {:else if !snapshot}
      <p>Проверяю Wi-Fi…</p>
    {:else if !status?.supported}
      <p>Состояние Wi-Fi недоступно на этой модели.</p>
    {:else if connected}
      <strong>{status.ssid || displayName(current)}</strong>
      {#if status.ip}<small>IPv4: {status.ip}{status.bssid ? ` · BSSID ${status.bssid}` : ""}</small>{:else}<small>Ожидание IP-адреса</small>{/if}
    {:else if status?.state === "COMPLETED"}
      <p>Ожидание IP-адреса{status.ssid ? ` — ${status.ssid}` : ""}</p>
    {:else if active}
      <p>Подключение…</p>
    {:else}
      <p>Не подключено</p>
    {/if}
  </div>

  {#if operation}
    <div class="operation" id="wifi-operation" aria-live="polite" data-phase={operation.phase}>
      {#if error || uncertain}<small>Последнее известное состояние</small>{/if}
      <strong>{operationTitle(operation)}</strong>
      <small>Выбранная сеть: {operation.target_ssid || "Скрытая сеть"}{#if validId(operation.target_id)} · профиль {operation.target_id}{/if}</small>
      {#if operation.ip && !error && !uncertain}<small>IPv4, полученный колонкой: {operation.ip}</small>{/if}
      {#if active}
        <small>Если панель отключится, подключитесь к выбранной сети и откройте её снова{stationAddress ? ` — ${stationAddress}` : ""}. При необходимости войдите повторно.</small>
      {/if}
      {#if operation.phase === "awaiting_confirmation"}
        <small>Если не подтвердить соединение, колонка попробует вернуться к прежней сети.{#if !error && !uncertain} Осталось: {operation.remaining_seconds} с (по данным колонки).{/if}</small>
      {/if}
      {#if operation.error}<p class="err">{operation.error}</p>{/if}
      {#if ["connecting", "awaiting_confirmation"].includes(operation.phase)}
        <div class="row">
          {#if operation.phase === "awaiting_confirmation"}
            <button type="button" id="wifi-confirm" class="btn primary" disabled={!canConfirm} onclick={() => finish("confirm")}>Подтвердить соединение</button>
          {/if}
          <button type="button" id="wifi-cancel" class="btn" disabled={!canCancel} onclick={() => finish("cancel")}>Отменить и вернуться</button>
        </div>
      {/if}
    </div>
  {/if}

  {#if snapshot && status?.supported}
    <h3>Сохранённые сети</h3>
    {#if !supported}
      <small>На этой версии доступен просмотр. Для добавления или настройки другой сети используйте точку доступа.</small>
    {:else if !currentKnown && !active && !error}
      <small>Переключение и удаление доступны после подтверждения текущей сети и её адреса.</small>
    {/if}
    {#if policy}
      <section id="wifi-policy" class="operation" aria-labelledby="wifi-policy-title" aria-live="polite">
        <h3 id="wifi-policy-title">Автоподключение</h3>
        {#if error || uncertain}<small>Последнее известное состояние</small>{/if}
        {#if policy.state === "runtime_flags_differ"}
          <strong>Текущие правила отличаются от сохранённых</strong>
          <small>Это может произойти после ручного переключения. Чтобы не сохранить случайные изменения, добавление и удаление сетей временно недоступны. Выберите, какие правила использовать.</small>
          {#if !policy.can_restore_saved}<small>Применить правила с диска нельзя, если они отключили бы текущую сеть.</small>{/if}
        {:else if policy.state === "runtime_profiles_differ"}
          <strong>Список сетей в памяти отличается от сохранённого файла</strong>
          <small>Так бывает, если удаление профиля не удалось сохранить. Профиль на диске может вернуться после перезапуска. Не повторяйте удаление: обновите список. Если расхождение осталось, обычная перезагрузка колонки перечитает сохранённые настройки, но временно прервёт связь. Решите, нужно ли это; доступна также настройка через точку доступа.</small>
        {:else if policy.state === "unsupported"}
          <small>Не удалось безопасно проверить сохранённые правила. Для добавления сети используйте точку доступа.</small>
        {:else if policy.current_only}
          <strong>Текущая сеть — основная, остальные вручную</strong>
          <small>Остальные профили и пароли сохранены. Для перехода на другую сеть нажмите «Подключить сейчас».</small>
        {:else}
          <small>Используются сохранённые правила автоподключения.</small>
        {/if}
        {#if policy.can_current_only}
          <button id="wifi-policy-current-only" type="button" class="btn policy-action" disabled={!canCurrentOnly} onclick={() => reconcilePolicy("current_only")}>Текущая сеть — основная, остальные вручную</button>
        {/if}
        {#if policy.can_restore_saved}
          <button id="wifi-policy-restore" type="button" class="btn policy-action" disabled={!canRestoreSaved} onclick={() => reconcilePolicy("restore_saved")}>Восстановить сохранённое автоподключение</button>
          <small>Применяет правила, записанные сейчас на диске, а не отменяет предыдущие изменения.</small>
        {/if}
      </section>
    {/if}
    {#if networks.length}
      <ul class="profiles" aria-label="Сохранённые сети Wi-Fi">
        {#each networkGroups as group (group.ssid)}
          {#if group.profiles.length === 1}
            {@render profileRow(group.profiles[0])}
          {:else}
            <li class="profile-group">
              <details data-network-group={group.ssid}>
                <summary>
                  <strong>{group.ssid || "Скрытая сеть"}</strong>
                  <small>Профилей: {group.profiles.length}{#if group.profiles.some(targetCurrent)} · {currentBadge()}{/if}</small>
                </summary>
                <ul class="profiles group-profiles" aria-label={`Профили сети ${group.ssid || "Скрытая сеть"}`}>
                  {#each group.profiles as network (network.id)}{@render profileRow(network)}{/each}
                </ul>
              </details>
            </li>
          {/if}
        {/each}
      </ul>
    {:else if !error}
      <p>Сохранённых сетей нет.</p>
    {/if}
  {/if}

  <div class="f">
    <h3>Добавить сеть</h3>
    {#if directAddAllowed && policyMatched}
      <button id="wifi-add-open" type="button" class="btn" disabled={!canAdd || addOpen} onclick={showAdd}>Добавить и подключить в панели</button>
      {#if addOpen}
        <form id="wifi-add-form" class="add-form" onsubmit={addNetwork} autocomplete="off">
          {@render scanFields(true)}
          <label for="wifi-add-ssid">Название сети (SSID)</label>
          <input id="wifi-add-ssid" type="text" autocomplete="off" autocapitalize="none" spellcheck="false" bind:value={addSsid} disabled={!canAdd} />
          {#if duplicateSsid}<small role="status">Эта сеть уже сохранена. Используйте её профиль выше.</small>{/if}
          <label for="wifi-add-security">Защита сети</label>
          <select id="wifi-add-security" bind:value={addSecurity} onchange={() => { addPsk = ""; }} disabled={!canAdd}>
            <option value="wpa-psk">WPA-PSK (личный пароль)</option>
            <option value="open">Открытая сеть (без пароля)</option>
          </select>
          {#if addSecurity === "wpa-psk"}
            <label for="wifi-add-psk">Пароль сети</label>
            <input id="wifi-add-psk" type="password" autocomplete="new-password" bind:value={addPsk} disabled={!canAdd} />
            <small>8–63 байта. Корпоративные сети и другие способы защиты здесь не поддерживаются.</small>
          {/if}
          <label class="hidden-network"><input type="checkbox" bind:checked={hidden} disabled={!canAdd} /> Скрытая сеть (SSID не объявляется)</label>
          <div class="row">
            <button id="wifi-add-submit" type="submit" class="btn primary" disabled={!canAdd || !addInputValid}>Подключить новую сеть</button>
            <button id="wifi-add-cancel" type="button" class="btn" disabled={busy} onclick={clearAdd}>Отмена</button>
          </div>
          <small>Для сохранения сети потребуется подтверждение после подключения.{#if addSecurity === "wpa-psk"} Пароль используется только для этого запроса.{/if}</small>
        </form>
      {/if}
    {:else if supported}
      {#if !usesHttps && snapshot?.add_https_required === true}
        <small id="wifi-https-required" role="status">Добавление через панель доступно только по HTTPS; убедитесь, что сертификат проверен браузером. По HTTP можно посмотреть сети, но нельзя отправить пароль или создать профиль.</small>
        {#if httpsUrl}<a id="wifi-https-link" class="btn" href={httpsUrl}>Открыть панель по HTTPS</a>{/if}
      {/if}
      {@render scanFields(false)}
    {/if}
    <button id="wifi-ap" type="button" class="btn" disabled={!canStartAp} onclick={startWifiAp}>Настройка через точку доступа</button>
    <small>Колонка включит сеть YaJarvis-Setup для добавления новой сети. То же — 5 нажатий кнопки микрофона. Это отдельный режим настройки, а не HTTPS-соединение с панелью.</small>
  </div>
</div>

<style>
  .wifi-manager { display:grid; gap:12px; min-width:0; }
  h3 { margin:0; font-size:15px; flex:1; }
  #wifi-current, .operation, .profile-info { display:grid; gap:4px; min-width:0; overflow-wrap:anywhere; }
  .operation { padding:12px; border:1px solid var(--line); border-radius:12px; gap:8px; }
  .profiles { display:grid; gap:8px; margin:0; padding:0; list-style:none; }
  .profile { display:grid; gap:8px; min-width:0; padding:10px 0; border-top:1px solid var(--soft-line); }
  .profile-group { min-width:0; border-top:1px solid var(--soft-line); padding:10px 0; }
  .profile-group summary { cursor:pointer; overflow-wrap:anywhere; }
  .profile-group summary small { margin-left:6px; }
  .group-profiles { padding:8px 0 0 12px; }
  .profile-actions { min-width:0; }
  .policy-action { min-width:0; width:100%; white-space:normal; overflow-wrap:anywhere; }
  .add-form { display:grid; gap:8px; min-width:0; }
  .add-form input:not([type="checkbox"]), .add-form select { min-width:0; width:100%; box-sizing:border-box; }
  .scan-list { display:grid; gap:4px; list-style:none; margin:0; padding:0; min-width:0; }
  .scan-list button { white-space:normal; overflow-wrap:anywhere; text-align:left; width:100%; }
  .hidden-network { display:flex; align-items:center; gap:6px; }
  p { margin:0; }
  @media (max-width:400px) {
    .profile-actions > :global(.btn) { flex:1; white-space:normal; }
  }
</style>
