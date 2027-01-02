<script>
  import { onDestroy } from "svelte";
  import { api } from "#helpers/core.js";
  import { telemetryReply } from "./telemetry-model.js";
  let { providerId, deviceId, name, disabled = false, unavailable = false } = $props();
  let reading = $state(null);
  let error = $state("");
  let busy = $state(false);
  let controller = null;
  let generation = 0;
  function clear() { generation++; controller?.abort(); controller = null; busy = false; reading = null; error = ""; }
  onDestroy(clear);
  $effect(() => { if (unavailable) clear(); });
  async function refresh() {
    if (busy || disabled || unavailable) return;
    const seq = ++generation, current = new AbortController(); controller = current; busy = true;
    // Never present a stale last reading as a fresh result after failed refresh.
    reading = null; error = "";
    try {
      const result = await api("POST", `/api/home/providers/${encodeURIComponent(providerId)}/devices/${encodeURIComponent(deviceId)}/telemetry`, {}, { signal: current.signal });
      if (!current.signal.aborted && seq === generation) reading = telemetryReply(result, deviceId);
    } catch (e) {
      if (!current.signal.aborted && seq === generation) error = e.message;
    } finally { if (seq === generation) { busy = false; controller = null; } }
  }
</script>

<section class="meter" aria-label={"Измерения: " + name} aria-busy={busy}>
  <div class="head"><strong>Измерения</strong><button class="btn ghost sm" type="button" disabled={disabled || unavailable || busy} onclick={refresh}>Измерить</button></div>
  {#if busy}<p class="note" role="status">Читаем показания…</p>
  {:else if error}<p class="failed" role="alert">{error}</p>
  {:else if reading}
    <p class="note" role="status">{reading.status === "ready" ? "Последнее измерение" : reading.status === "partial" ? "Часть показаний недоступна" : reading.status === "unsupported" ? "Устройство не сообщает показания" : "Показания недоступны"}</p>
    {#if (reading.status === "ready" || reading.status === "partial") && reading.readings.length}
      <dl>{#each reading.readings as item (item.metric)}<dt>{item.label}</dt><dd>{item.value === null ? "—" : item.value + " " + item.unit}</dd>{/each}</dl>
    {/if}
  {:else}<p class="note">{unavailable ? "Плагин или устройство недоступно." : "Нажмите «Измерить», чтобы прочитать показания."}</p>{/if}
</section>
<style>
  .meter { display: grid; gap: 7px; padding-top: 12px; border-top: 1px solid var(--line2); min-width: 0; }
  .head { display: flex; justify-content: space-between; align-items: center; gap: 6px; font-size: 13px; }
  .head button { flex: none; }
  .note, .failed { margin: 0; font-size: 12px; color: var(--fg3); overflow-wrap: anywhere; }
  .failed { color: var(--bad); }
  dl { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, auto); gap: 7px; margin: 0; align-items: baseline; font-size: 12px; }
  dt { color: var(--fg2); overflow-wrap: anywhere; }
  dd { margin: 0; color: var(--fg); text-align: right; overflow-wrap: anywhere; font-variant-numeric: tabular-nums; }
</style>
