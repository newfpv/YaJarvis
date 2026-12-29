<script>
  import { onMount, untrack } from "svelte";
  import { goto } from "$app/navigation";
  import { SvelteSet } from "svelte/reactivity";
  import { ask } from "#helpers/ask.js";
  import { api, toast } from "#helpers/core.js";
  import { getPanel } from "#state/panelContext.js";
  import { S, reload, speaker } from "#state/panelState.js";
  import Fold from "#components/Fold.svelte";
  import HomeAssistant from "#components/ServiceEditor/HomeAssistant.svelte";
  import { HUB_CONTROLS, SCENARIO, buildUnits, deviceControls, domain, isControl, isOn, isService, svg } from "./model.js";
  import { groupCards, panelCategories } from "./categories.js";
  import Categories from "./Categories.svelte";
  import Tile from "./Tile.svelte";
  import DeviceSheet from "./DeviceSheet.svelte";
  import Connect from "./Connect.svelte";
  import Scenarios from "./Scenarios.svelte";

  /** view: "list" — устройства и сценарии одним списком, "settings" — то, что под шестерёнкой.
      header получает сводку Home Assistant; native* — своё у колонки (сценарии и Zigbee). */
  let { view = "list", section = "", header, nativeScenarios, nativeScenarioCount = 0, nativeDevices, settingsExtra } = $props();
  const POLL_MS = 6000;
  // Группы, которыми пользуются каждый день, открыты сразу; датчики и прочее свёрнуты.
  const OPEN_GROUPS = ["light", "climate", "power", "cover", "vacuum", "security"];

  let snapshot = $derived($speaker || S || {});
  let ha = $derived(snapshot.home_assistant || {});
  let pluginMissing = $derived(snapshot.home_plugin != null && !snapshot.home_plugin.available);
  let pluginError = $derived(snapshot.home_plugin?.error || "");

  let entities = $state.raw([]);
  let areas = $state.raw([]);
  let devices = $state.raw({});
  let splitDevices = $state.raw([]);
  let categoryLayout = $state.raw(null);
  let categories = $derived(panelCategories(categoryLayout?.custom, categoryLayout?.icons));
  let categoryEditor;
  let categoryBusy = $state(false);
  let categorySeq = 0;
  let live = $state(false);
  let loading = $state(false);
  let loadedOnce = $state(false);
  let panelError = $state("");
  let scenarioCatalog = $state.raw(null);
  let scenarioError = $state("");
  let scenariosLoading = $state(false);
  let scenarioRequest = null;
  let scenarioLoadedAt = 0;

  async function loadScenarios({ reload = false } = {}) {
    if (!ha.configured || pluginMissing) return;
    if (!reload && (scenarioRequest || Date.now() - scenarioLoadedAt < 30_000)) return;
    scenarioRequest?.abort();
    const request = new AbortController();
    scenarioRequest = request;
    scenariosLoading = true;
    scenarioError = "";
    try {
      if (!scenarioCatalog) {
        const local = await api("GET", "/api/home-assistant/automations?local=true", undefined, { signal: request.signal }).catch(() => null);
        if (request.signal.aborted) return;
        if (local?.automations?.length) scenarioCatalog = local;
      }
      const data = await api("GET", "/api/home-assistant/automations", undefined, { signal: request.signal });
      if (request.signal.aborted) return;
      scenarioCatalog = data;
      scenarioLoadedAt = Date.now();
    } catch (error) {
      if (!request.signal.aborted) scenarioError = error.message;
    } finally {
      if (scenarioRequest === request) {
        scenarioRequest = null;
        scenariosLoading = false;
      }
    }
  }

  $effect(() => {
    if (!ha.configured || pluginMissing || !ha.url) return;
    // Prefetch as soon as the smart-home page opens, including its devices tab.
    untrack(() => { void loadScenarios(); });
    return () => {
      scenarioRequest?.abort();
      scenarioRequest = null;
      scenarioCatalog = null;
      scenarioLoadedAt = 0;
      scenariosLoading = false;
    };
  });

  async function refreshScenarios() {
    await Promise.all([loadPanel({ quiet: true }), loadScenarios({ reload: true })]);
  }

  let room = $state("all");
  let query = $state("");
  let showHidden = $state(false);
  let showService = $state(false);
  let filtersOpen = $state(false);
  let openedId = $state(null);

  const busyIds = new SvelteSet();
  let splitBusy = $state(false);
  let visibilityBusy = $state(false);
  let lastHidden = $state.raw([]);
  let requestSeq = 0;
  let lastLoad = 0;
  let inFlight = false;

  onMount(() => {
    const stop = getPanel()?.onPoll(() => {
      if (pluginMissing || !ha.configured || view === "settings") return;
      if (inFlight || Date.now() - lastLoad < POLL_MS) return;
      void loadPanel({ quiet: true });
    });
    if (ha.configured && !pluginMissing) void loadPanel();
    return () => stop?.();
  });

  $effect(() => {
    if (pluginMissing || !ha.configured) {
      entities = [];
      areas = [];
      splitDevices = [];
      categoryLayout = null;
      live = false;
      loadedOnce = false;
      openedId = null;
      return;
    }
    if (!loadedOnce && !inFlight) void loadPanel();
  });

  async function loadPanel({ quiet = false } = {}) {
    if (!ha.configured || pluginMissing) return;
    const seq = ++requestSeq;
    const categoryVersion = categorySeq;
    inFlight = true;
    if (!quiet) loading = true;
    try {
      const data = await api("GET", "/api/home-assistant/panel");
      if (seq !== requestSeq) return;
      entities = data.entities || [];
      areas = data.areas || [];
      devices = data.devices || {};
      splitDevices = data.split_devices || [];
      if (categoryVersion === categorySeq && !categoryBusy) categoryLayout = data.categories || null;
      live = Boolean(data.live);
      panelError = "";
      loadedOnce = true;
      lastLoad = Date.now();
    } catch (err) {
      if (seq !== requestSeq) return;
      live = false;
      panelError = err.message;
      loadedOnce = true;
      lastLoad = Date.now();
    } finally {
      if (seq === requestSeq) {
        inFlight = false;
        loading = false;
      }
    }
  }

  async function refreshAll() {
    await reload();
    if (ha.configured && !pluginMissing) await loadPanel({ quiet: true });
  }

  let installing = $state(false);
  /** Плагин Home Assistant одной кнопкой: поставить из каталога или включить, если выключен. */
  async function installHa() {
    installing = true;
    try {
      const list = await api("GET", "/api/plugins");
      const mine = (list.installed || []).find((p) => (p.manifest?.id || p.id) === "homeassistant");
      if (mine) await api("POST", "/api/plugins/homeassistant/enable", { on: true });
      else await api("POST", "/api/plugins/install", { id: "homeassistant" });
      await refreshAll();
      toast("Плагин Home Assistant готов");
    } catch (err) {
      toast(err.message, true);
    } finally {
      installing = false;
    }
  }

  async function onConnected() {
    await reload();
    await loadPanel();
  }

  async function control(entity, action, extra = {}) {
    busyIds.add(entity.entity_id);
    try {
      const res = await api("POST", "/api/home-assistant/control", {
        entity_id: entity.entity_id,
        action,
        ...extra,
      });
      await loadPanel({ quiet: true });
      if (res?.message) toast(res.message);
    } catch (err) {
      toast(err.message, true);
    } finally {
      busyIds.delete(entity.entity_id);
    }
  }

  async function saveDevice(entity, patch) {
    busyIds.add(entity.entity_id);
    try {
      await api("POST", "/api/home-assistant/device", {
        entity_id: entity.entity_id,
        ...patch,
      });
      await loadPanel({ quiet: true });
      void reload().catch(() => {});
      toast("Сохранено");
      return true;
    } catch (err) {
      toast(err.message, true);
      return false;
    } finally {
      busyIds.delete(entity.entity_id);
    }
  }

  async function saveCategory(change) {
    if (categoryBusy) return "Дождитесь сохранения";
    categoryBusy = true;
    try {
      categoryLayout = await api("POST", "/api/home-assistant/categories", change);
      return "";
    } catch (err) {
      return err.message;
    } finally {
      categorySeq++;
      categoryBusy = false;
    }
  }

  async function assignCategory(change) {
    const error = await saveCategory(change);
    if (error) toast(error, true);
  }

  async function saveDeviceSplit(deviceId, split) {
    if (!deviceId || splitBusy) return;
    splitBusy = true;
    try {
      await api("POST", "/api/home-assistant/device", { device_id: deviceId, split });
      await loadPanel({ quiet: true });
      void reload().catch(() => {});
      toast("Сохранено");
    } catch (err) {
      toast(err.message, true);
    } finally {
      splitBusy = false;
    }
  }

  async function setDevicesHidden(hidden) {
    const ids = hidden ? deviceEntities.filter((e) => !e.excluded).map((e) => e.entity_id) : lastHidden;
    if (visibilityBusy || !ids.length) return;
    if (hidden && !await ask(`Скрыть все устройства (${ids.length})? Они пропадут из списка и перестанут управляться голосом.`)) return;
    visibilityBusy = true;
    try {
      await api("POST", "/api/home-assistant/device", { entity_ids: ids, hidden });
      lastHidden = hidden ? ids : [];
      if (hidden) filtersOpen = true;
      await loadPanel({ quiet: true });
    } catch (err) {
      toast(err.message, true);
    } finally {
      visibilityBusy = false;
    }
  }

  let openedEntity = $derived(entities.find((x) => x.entity_id === openedId) || null);
  let deviceEntities = $derived(entities.filter((e) => !SCENARIO.includes(domain(e))));
  let hiddenCount = $derived(
    deviceEntities.filter((e) => e.excluded && (showService || !isService(e))).length,
  );
  let serviceCount = $derived(
    deviceEntities.filter((e) => isService(e) && Boolean(e.excluded) === showHidden).length,
  );
  let hiddenServiceCount = $derived(
    deviceEntities.filter((e) => e.excluded && isService(e)).length,
  );
  let extraFiltersOn = $derived((showService ? 1 : 0) + (showHidden ? 1 : 0));
  let scenarioCount = $derived(entities.filter((e) => SCENARIO.includes(domain(e)) && !e.excluded).length);

  let baseDevices = $derived(
    deviceEntities.filter((e) => Boolean(e.excluded) === showHidden && (showService || !isService(e))),
  );

  let splitSet = $derived(new Set(splitDevices));
  // Одна карточка — один прибор: сущности собраны по device_id реестра HA (если устройство не разделено вручную).
  let units = $derived(buildUnits(baseDevices, devices, splitSet));
  let openedUnit = $derived(openedEntity && units.find((u) => u.members.includes(openedEntity)));
  /** Сколько всего сущностей у каждого устройства, включая служебные и скрытые. */
  let perDevice = $derived.by(() => {
    const m = new Map();
    for (const e of deviceEntities) if (e.device_id) m.set(e.device_id, (m.get(e.device_id) || 0) + 1);
    return m;
  });
  const moreOf = (u) => (u.deviceId ? Math.max(0, (perDevice.get(u.deviceId) || 0) - Math.max(1, u.controls.length)) : 0);

  let roomNames = $derived.by(() => {
    const names = new Set();
    for (const a of areas) if (a) names.add(a);
    for (const u of units) if (u.area) names.add(u.area);
    return [...names].sort((a, b) => a.localeCompare(b, "ru"));
  });
  let noRoomCount = $derived(units.filter((u) => !u.area).length);

  let roomUnits = $derived.by(() => {
    if (room === "all") return units;
    if (room === "__none__") return units.filter((u) => !u.area);
    return units.filter((u) => u.area === room);
  });

  $effect(() => {
    if (showHidden && hiddenCount === 0) showHidden = false;
  });

  $effect(() => {
    if (room !== "all" && roomUnits.length === 0) room = "all";
  });

  const unitOn = (u) => (u.controls.length ? u.controls.some(isOn) : isOn(u.primary));

  let visibleUnits = $derived.by(() => {
    const q = query.trim().toLowerCase();
    const matchingCategories = new Set(categories.filter((c) => c.label.toLowerCase().includes(q)).map((c) => c.id));
    const hit = (e) =>
      e.name.toLowerCase().includes(q)
      || (e.ha_name || "").toLowerCase().includes(q)
      || e.entity_id.toLowerCase().includes(q);
    return roomUnits
      .filter((u) => !q || matchingCategories.has(categoryLayout?.assignments[u.key] || u.cat)
        || u.name.toLowerCase().includes(q) || u.area.toLowerCase().includes(q) || u.members.some(hit))
      .sort((a, b) => a.name.localeCompare(b.name, "ru") || a.key.localeCompare(b.key));
  });

  let groupedDevices = $derived(groupCards(visibleUnits, categories, categoryLayout?.assignments || {}, unitOn));

  let activeSummary = $derived.by(() => {
    const all = buildUnits(deviceEntities.filter((e) => !e.excluded && !isService(e)), devices, splitSet);
    return { total: all.length, onCount: all.filter(unitOn).length, entities: deviceEntities.length };
  });

  let openedDeviceSplitInfo = $derived.by(() => {
    const devId = openedEntity?.device_id;
    if (!devId) return { canSplit: false, visible: 0 };
    const visible = baseDevices.filter((x) => x.device_id === devId);
    const automatic = visible.filter(isControl).length > HUB_CONTROLS;
    const total = deviceEntities.filter((x) => x.device_id === devId && !isService(x)).length;
    return { canSplit: splitSet.has(devId) || (!automatic && total >= 2), automatic };
  });
  let openedDeviceSplit = $derived(Boolean(openedEntity?.device_id && splitSet.has(openedEntity.device_id)));

  let openedSiblings = $derived(
    openedEntity?.device_id
      ? deviceEntities.filter((x) => x.device_id === openedEntity.device_id && x.entity_id !== openedEntity.entity_id).slice(0, 40)
      : [],
  );
  let openedControls = $derived(deviceControls(deviceEntities, openedEntity));
  let openedDevice = $derived.by(() => {
    const d = openedEntity?.device_id ? devices[openedEntity.device_id] : null;
    return d ? { name: d.name, model: [d.manufacturer, d.model].filter(Boolean).join(" ") } : null;
  });
</script>

{@render header?.({
  plugin: !pluginMissing && ha.configured, live, loadedOnce, loading, url: ha.url || "",
  total: activeSummary.total, onCount: activeSummary.onCount, refresh: () => loadPanel(),
})}

{#snippet setup()}
  {#if pluginMissing}
    <section class="plugin-miss">
      <span class="pm-ic">{@html svg("home")}</span>
      <div class="pm-b">
        <h2>Подключите Home Assistant</h2>
        <p>Управление домом — отдельный плагин. Он поставится из каталога YaJarvis за пару секунд, дальше останется указать адрес и токен.</p>
        {#if pluginError}<p class="pm-err">{pluginError}</p>{/if}
        <div class="row">
          <button type="button" class="btn primary" disabled={installing} onclick={installHa}>{installing ? "Устанавливаю…" : "Установить плагин Home Assistant"}</button>
          <button type="button" class="btn ghost" onclick={() => refreshAll()}>Проверить снова</button>
        </div>
      </div>
    </section>
  {:else}
    <Connect onconnected={onConnected} />
  {/if}
{/snippet}

<div class="smart-list" hidden={view !== "list"}>
  {#if panelError && !pluginMissing && ha.configured}
    <p class="banner-err" role="alert">Не удалось обновить данные из Home Assistant: {panelError}</p>
  {/if}

  <div class="scen">
    <Fold title="Сценарии" key="home-scenarios" count={nativeScenarioCount + (pluginMissing || !ha.configured ? 0 : scenarioCount) || ""}>
      {@render nativeScenarios?.()}
      {#if !pluginMissing && ha.configured}
        <div class="ha-scen">
          <h3 class="from">Home Assistant</h3>
          <Scenarios
            {entities}
            areas={roomNames}
            haUrl={ha.url || ""}
            {busyIds}
            {scenarioCatalog}
            {scenarioError}
            {scenariosLoading}
            onretry={() => loadScenarios({ reload: true })}
            onopen={(e) => openedId = e.entity_id}
            onpress={control}
            oncreated={refreshScenarios}
            onOpenSettings={(sec) => goto(`/home-assistant?view=settings&section=${encodeURIComponent(sec || "Подключение")}`)}
          />
        </div>
      {/if}
    </Fold>
  </div>

  {#if pluginMissing || !ha.configured}
    {@render nativeDevices?.()}
    {@render setup()}
  {:else}
    <div class="toolbar">
      <div class="search">
        {@html svg("search", "si")}
        <input type="text" bind:value={query} placeholder="Устройство, комната или категория…" aria-label="Поиск устройств">
        {#if query}
          <button type="button" class="clr" aria-label="Очистить поиск" onclick={() => query = ""}>{@html svg("x")}</button>
        {/if}
      </div>

      {#if lastHidden.length > 0}
        <button type="button" class="btn ghost sm" disabled={visibilityBusy} onclick={() => setDevicesHidden(false)}>Отменить скрытие</button>
      {/if}
      {#if categoryLayout}
        <button type="button" class="btn ghost sm flt-btn categories" onclick={() => categoryEditor.open()}>
          {@html svg("folder", "ti")} Категории
        </button>
      {/if}
      {#if deviceEntities.length > 0}
        <button type="button" class="btn ghost sm flt-btn" class:on={filtersOpen || extraFiltersOn > 0} aria-expanded={filtersOpen} onclick={() => filtersOpen = !filtersOpen}>
          {@html svg("sliders", "ti")} Фильтры{#if extraFiltersOn > 0} ({extraFiltersOn}){/if}
        </button>
      {/if}
    </div>

    {#if filtersOpen && deviceEntities.length > 0}
      <div class="toggles toggles-pop">
        {#if serviceCount > 0 || showService || (!showHidden && hiddenCount === 0 && hiddenServiceCount > 0)}
          <label class="sw">
            <input type="checkbox" bind:checked={showService}><span class="tr"></span>
            <span>Служебные ({serviceCount})</span>
          </label>
        {/if}
        {#if hiddenCount > 0}
          <label class="sw">
            <input type="checkbox" bind:checked={showHidden}><span class="tr"></span>
            <span>Скрытые ({hiddenCount})</span>
          </label>
        {/if}
        {#if !showHidden && deviceEntities.some((e) => !e.excluded)}
          <button type="button" class="btn ghost sm" disabled={visibilityBusy}
            data-tip="Скрывает устройства во всех комнатах. Сценарии остаются видимыми."
            onclick={() => setDevicesHidden(true)}>Скрыть всё</button>
        {/if}
      </div>
    {/if}

    {#if roomNames.length > 0}
      <div class="fchips rooms" role="group" aria-label="Комнаты">
        <button type="button" class="fchip" class:on={room === "all"} onclick={() => room = "all"}>
          Все комнаты <span>{units.length}</span>
        </button>
        {#each roomNames as r (r)}
          {@const cnt = units.filter((u) => u.area === r).length}
          {#if cnt > 0}
            <button type="button" class="fchip" class:on={room === r} onclick={() => room = r}>
              {r} <span>{cnt}</span>
            </button>
          {/if}
        {/each}
        {#if noRoomCount > 0}
          <button type="button" class="fchip" class:on={room === "__none__"} onclick={() => room = "__none__"}>
            Без комнаты <span>{noRoomCount}</span>
          </button>
        {/if}
      </div>
    {/if}

    {#if loading && !loadedOnce}
      <div class="empty">
        <b>Загружаю устройства из Home Assistant…</b>
      </div>
    {:else if visibleUnits.length === 0}
      <div class="empty">
        {#if !showHidden && units.length === 0 && hiddenCount > 0}
          <b>Все устройства скрыты</b>
          <p>Откройте «Фильтры» и включите «Скрытые», чтобы посмотреть их.</p>
        {:else}
          <b>{deviceEntities.length === 0 ? "Устройств не найдено" : "По фильтру пусто"}</b>
          <p>{deviceEntities.length === 0 ? "Проверьте подключение в настройках (шестерёнка вверху)." : "Попробуйте выбрать другую комнату или показать скрытые и служебные сущности."}</p>
        {/if}
      </div>
    {:else}
      <div class="groups">
        {#each groupedDevices as group (group.id)}
          <Fold kind="group" title={group.label} icon={svg(group.icon)} key={"ha-" + group.id}
            open={group.custom || OPEN_GROUPS.includes(group.id)} force={Boolean(query.trim())}
            count={group.onCount > 0 ? `${group.onCount} из ${group.items.length}` : group.items.length}>
            <div class="grid">
              {#each group.items as u (u.key)}
                <Tile e={u.primary} name={u.name} deviceName={u.deviceName} showRoom={room === "all"} extras={u.controls.slice(1)} more={moreOf(u)}
                  isBusy={(id) => busyIds.has(id)} busy={busyIds.has(u.primary.entity_id)}
                  onopen={() => openedId = u.primary.entity_id} onopenEntity={(x) => openedId = x.entity_id}
                  onpress={(action, extra) => control(u.primary, action, extra)} onpressEntity={(x, action) => control(x, action)} />
              {/each}
            </div>
          </Fold>
        {/each}
      </div>
    {/if}
    {@render nativeDevices?.()}
  {/if}
</div>

{#if view === "settings"}
  {#if pluginMissing || !ha.configured}
    {@render setup()}
  {:else}
    <HomeAssistant state={snapshot} refresh={refreshAll} embedded={true} initialSection={section} onsaved={() => loadPanel()} />
  {/if}
  {@render settingsExtra?.()}
{/if}

<Categories bind:this={categoryEditor} {categories} busy={categoryBusy} onsave={saveCategory} />

<DeviceSheet
  unit={categoryLayout && openedUnit}
  {categories}
  categoryId={categoryLayout?.assignments[openedUnit?.key] || ""}
  {categoryBusy}
  oncategory={assignCategory}
  oncreate={(key) => categoryEditor.open(key)}
  e={openedEntity}
  areas={roomNames}
  haUrl={ha.url || ""}
  busy={splitBusy || (openedEntity && busyIds.has(openedEntity.entity_id))}
  canSplit={openedDeviceSplitInfo.canSplit}
  automatic={openedDeviceSplitInfo.automatic}
  split={openedDeviceSplit}
  onsplit={(v) => openedEntity?.device_id && saveDeviceSplit(openedEntity.device_id, v)}
  siblings={openedSiblings}
  controls={openedControls}
  device={openedDevice}
  onselect={(id) => openedId = id}
  onclose={() => openedId = null}
  onpress={(action, extra) => openedEntity && control(openedEntity, action, extra)}
  onsave={(patch) => openedEntity && saveDevice(openedEntity, patch)}
/>

<style>
  .scen { margin-bottom: 16px; }
  .ha-scen { display: grid; }
  .from { margin: 0 0 10px; font-size: 13px; font-weight: 600; color: var(--fg3); }
  .ha-scen :global(.hero-bar:empty) { display: none; }

  .plugin-miss { display: flex; gap: 18px; align-items: flex-start; max-width: 640px; padding: 24px; border-radius: 18px;
    background: var(--card); border: 1px solid var(--line2); }
  .pm-ic { display: grid; place-items: center; flex: none; width: 48px; height: 48px; border-radius: 14px; background: var(--raise); color: var(--fg2); }
  .pm-ic :global(.i) { width: 24px; height: 24px; }
  .pm-b { display: grid; gap: 10px; }
  .pm-b h2 { margin: 0; font-size: 18px; }
  .pm-b p { margin: 0; color: var(--fg2); font-size: 14px; }
  .pm-err { color: var(--bad) !important; font: 12px/18px var(--mono); word-break: break-word; }

  .banner-err { margin: 0 0 16px; padding: 10px 14px; border-radius: 10px; background: var(--bad-soft); color: var(--bad);
    border: 1px solid color-mix(in srgb, var(--bad) 40%, transparent); font-size: 13px; }

  .toolbar { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 12px 16px; margin-bottom: 14px; }
  .search { position: relative; flex: 1 1 260px; max-width: 360px; }
  .search input { padding-left: 34px; padding-right: 30px; }
  .search :global(.si) { position: absolute; left: 10px; top: 50%; transform: translateY(-50%); width: 16px; height: 16px; color: var(--fg3); pointer-events: none; }
  .clr { position: absolute; right: 6px; top: 50%; transform: translateY(-50%); width: 24px; height: 24px; padding: 0; border: 0; border-radius: 6px;
    background: none; color: var(--fg3); display: grid; place-items: center; cursor: pointer; }
  .clr:hover { color: var(--fg); background: var(--raise); }
  .clr :global(.i) { width: 14px; height: 14px; }
  .toggles { display: flex; flex-wrap: wrap; align-items: center; gap: 16px; font-size: 13px; color: var(--fg2); }
  .categories { margin-left: auto; }
  .groups :global(summary h2) { overflow-wrap: anywhere; }
  .flt-btn :global(.ti) { width: 15px; height: 15px; }
  .flt-btn.on { border-color: var(--acc); color: var(--acc-ink); background: var(--acc-soft); }
  .toggles-pop { margin: -4px 0 14px; padding: 10px 14px; border-radius: 12px; background: var(--card); border: 1px solid var(--line); }

  .fchips { display: flex; flex-wrap: wrap; gap: 6px; margin-bottom: 16px; }
  .fchip { display: inline-flex; align-items: center; gap: 6px; height: 30px; padding: 0 12px; border-radius: 999px;
    border: 1px solid var(--line2); background: var(--card); color: var(--fg2); font: inherit; font-size: 13px; cursor: pointer;
    transition: background-color .14s var(--ease), color .14s var(--ease), border-color .14s var(--ease); }
  .fchip:hover { color: var(--fg); border-color: var(--line3); }
  .fchip.on { background: var(--raise2); color: var(--fg); border-color: var(--fg3); }
  .fchip span { font-size: 12px; color: var(--fg3); font-variant-numeric: tabular-nums; }

  .groups { display: grid; gap: 16px; }
  .grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(236px, 1fr)); gap: 12px; }
  /* телефон: плитки в два ряда, чтобы список не превращался в ленту на несколько экранов; клавиши — во всю ширину */
  @media (max-width: 600px) {
    .grid { grid-template-columns: 1fr 1fr; gap: 8px; }
    .grid > :global(.tile) { min-height: 0; padding: 10px; }
    .grid > :global(.tile:has(.gangs)) { grid-column: 1 / -1; }
  }
  .empty { padding: 36px 20px; border-radius: 16px; border: 1px dashed var(--line2); text-align: center; display: grid; gap: 6px; color: var(--fg2); }
  .empty b { color: var(--fg); font-size: 15px; }
  .empty p { margin: 0; font-size: 13px; }
  @media (max-width: 600px) { .plugin-miss { flex-direction: column; padding: 18px; } }
</style>
