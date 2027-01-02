<script>
  import { onMount } from "svelte";
  import { page } from "$app/state";
  import { api, plural } from "#helpers/core.js";
  import SmartHome from "../SmartHome.svelte";
  import { svg } from "../model.js";
  import Devices from "./Devices.svelte";
  import Scenarios from "./Scenarios.svelte";
  import ProviderDevices from "./ProviderDevices.svelte";
  import { deviceKey, replaceDevice, observationTime, observeState } from "./provider-model.js";

  // Одна страница: всё в одном списке, настройки — под шестерёнкой (?view=settings).
  let view = $derived(page.url.searchParams.get("view") === "settings" ? "settings" : "list");
  let section = $derived(page.url.searchParams.get("section") || "");
  let data = $state.raw(null);
  let error = $state("");
  let timer = null;

  // Provider snapshots are cached, separate from the existing Zigbee and HA requests.
  let providers = $state.raw([]);
  let providerError = $state("");
  let providerLoaded = false;
  let providerLoading = $state(false);
  let providerBusy = $state("");
  let providerQueue = $state.raw([]);
  let providerConfirmations = $state.raw({});
  let providerObservationTimes = $state.raw({});
  let providerDisposed = false;
  let providerControlRequest = null;
  const QUEUE_LIMIT = 8;
  let providerNotices = $state.raw({});
  let providerRequest = null;
  let providerSequence = 0;
  let providerTimer = null;

  function cancelProviderRead() {
    providerSequence++;
    providerRequest?.abort();
    providerRequest = null;
    providerLoading = false;
  }

  async function loadProviders() {
    if (providerRequest || providerBusy || providerQueue.length || view === "settings") return;
    const request = new AbortController();
    const seq = ++providerSequence;
    providerRequest = request;
    providerLoading = true;
    try {
      const result = await api("GET", "/api/home/providers", undefined, { signal: request.signal });
      if (request.signal.aborted || seq !== providerSequence) return;
      if (!Array.isArray(result.providers)) throw new Error("Некорректный список устройств");
      providers = result.providers;
      providerLoaded = true;
      providerError = "";
      // An accepted scene is no longer pending once its provider reports completion.
      const next = {};
      const times = {}; const observations = {}; const receipt = Date.now();
      for (const p of providers) for (const card of p.devices) {
        const key = deviceKey(p.id, card.id);
        const notice = providerNotices[key];
        if (notice && (notice.error || !(notice.scene ? card.effect?.running === false : card.status === "ready"))) next[key] = notice;
        if (providerConfirmations[key]) times[key] = providerConfirmations[key];
        const at = observationTime(p.observations, card.id, receipt); if (at !== null) observations[key] = at;
      }
      providerNotices = next; providerConfirmations = times; providerObservationTimes = observations;
    } catch (e) {
      if (request.signal.aborted || seq !== providerSequence) return;
      // An older host has no provider route; preserve its original home UI.
      if (!providerLoaded && e.message === "Ошибка 404") return;
      providerError = e.message;
    } finally {
      if (providerRequest === request) {
        providerRequest = null;
        providerLoading = false;
      }
    }
  }

  function controlProvider(providerId, deviceId, command) {
    const provider = providers.find((p) => p.id === providerId);
    if (providerDisposed || !provider || provider.locked || !provider.devices.some((d) => d.id === deviceId)) return;
    const key = deviceKey(providerId, deviceId);
    if (providerBusy === key || providerQueue.some((item) => item.key === key)) return;
    if (providerQueue.length + (providerBusy ? 1 : 0) >= QUEUE_LIMIT) {
      providerNotices = { ...providerNotices, [key]: { error: true, message: "Очередь команд занята. Повторите вручную." } };
      return;
    }
    providerNotices = { ...providerNotices, [key]: null };
    providerQueue = [...providerQueue, { providerId, deviceId, key, command }];
    void drainProviderQueue();
  }

  async function drainProviderQueue() {
    if (providerDisposed || providerBusy || !providerQueue.length) return;
    const { providerId, deviceId, key, command } = providerQueue[0];
    providerQueue = providerQueue.slice(1);
    const provider = providers.find((p) => p.id === providerId);
    if (!provider || provider.locked || !provider.devices.some((d) => d.id === deviceId)) {
      providerNotices = { ...providerNotices, [key]: { error: true, message: "Устройство больше недоступно. Команда не отправлена." } };
      void drainProviderQueue(); return;
    }
    cancelProviderRead();
    providerBusy = key;
    const request = new AbortController(); providerControlRequest = request;
    try {
      const result = await api("POST", `/api/home/providers/${encodeURIComponent(providerId)}/devices/${encodeURIComponent(deviceId)}/control`, command, { signal: request.signal });
      if (providerDisposed || request.signal.aborted) return;
      if (typeof result.confirmed !== "boolean") throw new Error("Состояние не подтверждено сервером");
      // Do not copy submitted values, or promote unconfirmed stale data to current.
      const acceptedScene = command.type === "effect_start";
      const card = result.confirmed || acceptedScene ? result.device : { ...result.device, status: "stale" };
      providers = replaceDevice(providers, providerId, deviceId, card);
      if (result.confirmed && card.status === "ready" && Object.keys(observeState({}, card.state, Date.now())).length) providerConfirmations = { ...providerConfirmations, [key]: Date.now() };
      if (!result.confirmed) {
        providerNotices = { ...providerNotices, [key]: { error: false, scene: acceptedScene, message: acceptedScene
          ? "Схема принята. Можно выбрать другую или остановить." : "Подтверждения пока нет. Обновите состояние устройства." } };
      }
    } catch (e) {
      if (!providerDisposed && !request.signal.aborted) providerNotices = { ...providerNotices, [key]: { error: true, message: e.message } };
    } finally {
      if (providerControlRequest === request) providerControlRequest = null;
      providerBusy = "";
      void drainProviderQueue();
    }
  }

  async function load() {
    try {
      data = await api("GET", "/api/home");
      error = "";
    } catch (e) {
      error = e.message;
    }
  }

  onMount(() => {
    void load();
    void loadProviders();
    const tick = () => {
      if (document.hidden || view === "settings") return;
      void load();
    };
    timer = setInterval(tick, 3000);
    providerTimer = setInterval(() => {
      if (!document.hidden && view !== "settings") void loadProviders();
    }, 6_000);
    return () => {
      clearInterval(timer);
      clearInterval(providerTimer);
      providerDisposed = true; providerQueue = []; providerControlRequest?.abort();
      cancelProviderRead();
    };
  });

  let devices = $derived(data?.devices || []);
  let zigbee = $derived(data?.zigbee || {});
  let scenarios = $derived(data?.scenarios || []);
  let onCount = $derived(devices.filter((d) => d.state?.on === true).length);
  let providerCount = $derived(providers.reduce((n, p) => n + p.devices.length, 0));
  let providerOnCount = $derived(providerError ? 0 : providers.filter((p) => !p.locked && !p.error).reduce((n, p) =>
    n + p.devices.filter((d) => d.status === "ready" && d.state?.on === true).length, 0));
</script>

{#snippet header(ha)}
  <header class="ph">
    <div class="head">
      {#if view === "settings"}
        <h1>Настройки дома</h1>
        <div class="head-acts">
          {#if ha.plugin}
            {#if ha.url}<a class="btn ghost sm" href={ha.url} target="_blank" rel="noopener">Открыть HA {@html svg("ext", "ti")}</a>{/if}
            <button type="button" class="btn ghost sm" disabled={ha.loading} onclick={ha.refresh}>{@html svg("refresh", "ti")} Обновить</button>
          {/if}
          <a class="btn sm" href="/home-assistant">Готово</a>
        </div>
      {:else}
        <h1>Умный дом</h1>
        <a class="ib lg" href="/home-assistant?view=settings" aria-label="Настройки умного дома" title="Настройки">{@html svg("gear", "ic")}</a>
      {/if}
    </div>
    {#if view === "list"}
      {@const total = (ha.plugin ? ha.total : 0) + devices.length + providerCount}
      {@const on = (ha.plugin ? ha.onCount : 0) + onCount + providerOnCount}
      {#if ha.plugin || zigbee.available || total || providers.length}
        <p class="sub">
          {#if ha.plugin}
            <span class="st" class:ok={ha.live} class:warn={!ha.live && ha.loadedOnce}>
              {ha.live ? "Home Assistant на связи" : ha.loadedOnce ? "Нет связи с Home Assistant" : "Подключаюсь…"}
            </span>
          {:else if zigbee.available}
            <span class="st" class:ok={zigbee.running} class:warn={!zigbee.running}>{zigbee.running ? "Zigbee работает" : "Zigbee не запущен"}</span>
          {/if}
          {#if providers.length}
            <span class="st" class:ok={!providerError && providers.some((p) => !p.locked && !p.error)} class:warn={!!providerError || providers.every((p) => p.locked || p.error)}>{providerError ? "Локальные плагины недоступны" : "Локальные плагины"}</span>
          {/if}
          {#if total && (!ha.plugin || ha.loadedOnce)}
            <span>{total} {plural(total, "устройство", "устройства", "устройств")}{#if on}, включено {on}{/if}</span>
          {/if}
        </p>
      {/if}
    {/if}
  </header>
  {#if error && !data}
    <p class="banner-err" role="alert">Не удалось загрузить умный дом: {error}</p>
  {/if}
{/snippet}

{#snippet nativeScenarios()}
  {#if data}<Scenarios {data} reload={load} />{/if}
{/snippet}

{#snippet nativeDevices()}
  {#if data && (zigbee.available || devices.length)}
    <div class="own"><Devices {data} reload={load} /></div>
  {/if}
  <ProviderDevices {providers} error={providerError} loading={providerLoading} busy={providerBusy} queued={providerQueue.map((item) => item.key)} confirmations={providerConfirmations} observationTimes={providerObservationTimes} notices={providerNotices} control={controlProvider} reload={loadProviders} />
{/snippet}

{#snippet settingsExtra()}
  {#if data && !zigbee.available}
    <p class="note own">Zigbee: {zigbee.note || "на этой колонке модуля нет."}</p>
  {/if}
{/snippet}

<SmartHome {view} {section} {header} {nativeScenarios} nativeScenarioCount={scenarios.length} {nativeDevices} {settingsExtra} />

<style>
  .head { display: flex; align-items: center; justify-content: space-between; gap: 12px; flex-wrap: wrap; }
  .head-acts { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .head :global(.ti) { width: 14px; height: 14px; }
  .sub { display: flex; flex-wrap: wrap; align-items: center; gap: 4px 14px; }
  .own { margin: 20px 0; }
  .banner-err { margin: 0 0 16px; padding: 10px 14px; border-radius: 10px; background: var(--bad-soft); color: var(--bad);
    border: 1px solid color-mix(in srgb, var(--bad) 40%, transparent); font-size: 13px; }
</style>
