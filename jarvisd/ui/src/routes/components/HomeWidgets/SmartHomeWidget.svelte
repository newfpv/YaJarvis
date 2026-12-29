<script>
  import { onMount } from "svelte";
  import { api, icon, toast } from "#helpers/core.js";
  import { fitRows } from "#helpers/fitRows.js";
  import { speaker } from "#state/panelState.js";

  const REFRESH = 10_000;

  let loading = $state(false);
  let ready = $state(false);
  let lastLoad = 0;
  let busy = $state("");
  let zigbeeDevices = $state.raw([]);
  let zigbeeScenarios = $state.raw([]);
  let haEntities = $state.raw([]);

  let haConfigured = $derived(Boolean($speaker?.home_assistant?.configured));

  async function load() {
    if (loading) return;
    loading = true;
    lastLoad = Date.now();
    try {
      const [zb, ha] = await Promise.all([
        api("GET", "/api/home").catch(() => null),
        haConfigured ? api("GET", "/api/homeassistant/panel").catch(() => null) : Promise.resolve(null),
      ]);
      // Сервер не ответил: оставляем прошлые плитки, а не пустой виджет.
      if (zb) zigbeeDevices = (zb.devices || []).filter((d) => ["light", "switch", "socket", "relay", "outlet"].includes(d.kind) || d.state?.on !== undefined).slice(0, 24);
      if (zb) zigbeeScenarios = (zb.scenarios || []).slice(0, 16);
      if (ha || !haConfigured) haEntities = (ha?.entities || [])
        .filter((e) => {
          const dom = String(e.entity_id || "").split(".")[0];
          return ["light", "switch", "fan", "scene", "script", "input_boolean"].includes(dom);
        })
        .slice(0, 24);
    } finally {
      loading = false;
      ready = true;
    }
  }

  // Опрос главной идёт каждые две секунды, а здесь по два запроса на раз.
  export function refresh() {
    if (!busy && !loading && !document.hidden && Date.now() - lastLoad >= REFRESH) void load();
  }

  onMount(() => { void load(); });

  async function toggleZigbee(d) {
    busy = "zb:" + d.id;
    try {
      const next = !Boolean(d.state?.on);
      await api("POST", `/api/home/devices/${encodeURIComponent(d.id)}/control`, { on: next });
      await load();
    } catch (e) { toast(e.message, true); }
    finally { busy = ""; }
  }

  async function runZigbeeScenario(sc) {
    busy = "sc:" + sc.id;
    try {
      await api("POST", `/api/home/scenarios/${encodeURIComponent(sc.id)}/run`, {});
      toast(`Сценарий «${sc.name}» запущен`);
    } catch (e) { toast(e.message, true); }
    finally { busy = ""; }
  }

  async function toggleHa(e) {
    busy = "ha:" + e.entity_id;
    const dom = String(e.entity_id || "").split(".")[0];
    const isAction = dom === "scene" || dom === "script";
    const action = isAction ? "turn_on" : (e.state === "on" ? "turn_off" : "turn_on");
    try {
      await api("POST", "/api/homeassistant/control", { entity_id: e.entity_id, action });
      if (isAction) toast(`Запущено: ${e.name || e.entity_id}`);
      await load();
    } catch (err) { toast(err.message, true); }
    finally { busy = ""; }
  }

  let hasAny = $derived(zigbeeDevices.length > 0 || zigbeeScenarios.length > 0 || haEntities.length > 0);
</script>

<section class="card hw-w hw-home" aria-label="Умный дом">
  <div class="card-head">
    <h2>{@html icon("home")}<span class="hw-tl">Умный дом</span></h2>
    <div class="hw-h-act">
      <button type="button" class="ib hw-refresh" disabled={!ready} onclick={() => load()} aria-label="Обновить">{@html icon("refresh")}</button>
      <a class="btn sm ghost" href="/home-assistant">Все</a>
    </div>
  </div>
  {#if !ready && !hasAny}
    <p class="muted">Загружаю устройства…</p>
  {:else if !hasAny}
    <p class="muted">Подключите <a class="lnk" href="/home-assistant">Home Assistant или Zigbee</a>, чтобы управлять светом и сценариями прямо с главной.</p>
  {:else}
    <div class="hw-tiles" use:fitRows>
      {#each zigbeeDevices as d (d.id)}
        {@const on = Boolean(d.state?.on)}
        <button type="button" class="hw-tile" class:on disabled={busy === "zb:" + d.id} onclick={() => toggleZigbee(d)}>
          <span class="hw-dot" class:on></span>
          <b title={d.name || d.id}>{d.name || d.id}</b>
          <small>{on ? "Вкл" : "Выкл"}</small>
        </button>
      {/each}
      {#each zigbeeScenarios as sc (sc.id)}
        <button type="button" class="hw-tile" disabled={busy === "sc:" + sc.id} onclick={() => runZigbeeScenario(sc)}>
          {@html icon("bolt")}
          <b>{sc.name}</b>
          <small>Сценарий</small>
        </button>
      {/each}
      {#each haEntities as e (e.entity_id)}
        {@const dom = String(e.entity_id || "").split(".")[0]}
        {@const run = dom === "scene" || dom === "script"}
        {@const on = !run && e.state === "on"}
        {@const lost = e.state === "unavailable"}
        {@const name = e.name || e.attributes?.friendly_name || e.entity_id}
        <button type="button" class="hw-tile" class:on class:lost disabled={lost || busy === "ha:" + e.entity_id} onclick={() => toggleHa(e)}>
          {#if run}{@html icon("bolt")}{:else}<span class="hw-dot" class:on></span>{/if}
          <b title={name}>{name}</b>
          <small>{lost ? "Недоступно" : run ? "Запуск" : on ? "Вкл" : "Выкл"}</small>
        </button>
      {/each}
    </div>
  {/if}
</section>

<style>
  .hw-home { container-type: size; }
  .hw-h-act { display: flex; align-items: center; gap: 4px; flex: none; }
  .hw-h-act .btn { min-height: 28px; padding: 0 8px; }
  .hw-tiles {
    --row-min: 66px;
    display: grid; grid-template-columns: repeat(auto-fill, minmax(132px, 1fr)); grid-auto-rows: var(--row, 66px);
    align-content: start; gap: 8px; flex: 1; min-height: 0;
    overflow-y: auto; scrollbar-width: none; scroll-snap-type: y mandatory;
  }
  .hw-tiles::-webkit-scrollbar { display: none; }
  .hw-tile {
    display: grid; align-content: center; gap: 3px; text-align: left; padding: 6px 12px; min-width: 0; overflow: hidden;
    border-radius: 12px; border: 1px solid var(--soft-line); background: var(--raise); color: var(--fg);
    cursor: pointer; scroll-snap-align: start; transition: border-color .15s, background-color .15s;
  }
  .hw-tile:hover:enabled { border-color: var(--line3); }
  .hw-tile.on { border-color: var(--acc); background: color-mix(in srgb, var(--acc) 14%, var(--raise)); }
  .hw-tile.lost { opacity: .55; cursor: default; }
  .hw-tile b { font-size: 13px; line-height: 1.3; font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .hw-tile small { font-size: 11.5px; line-height: 1.3; color: var(--fg2); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .hw-tile :global(.ic) { width: 14px; height: 14px; margin: -3px 0; flex: none; color: var(--acc-ink); }
  .hw-dot { width: 8px; height: 8px; border-radius: 50%; background: var(--fg3); flex: none; }
  .hw-dot.on { background: var(--ok); }
  /* Узкий или низкий виджет: плитка в одну строку */
  @container (max-height: 190px) or (max-width: 260px) {
    .hw-tiles { --row-min: 34px; gap: 6px; }
    .hw-tile { display: flex; align-items: center; gap: 7px; padding: 0 10px; border-radius: 10px; }
    .hw-tile b { font-size: 12.5px; flex: 1; min-width: 0; }
    .hw-tile small { display: none; }
    .hw-tile :global(.ic) { margin: 0 -3px; }
  }
  @container (max-width: 260px) {
    .hw-tiles { grid-template-columns: minmax(0, 1fr); }
  }
</style>
