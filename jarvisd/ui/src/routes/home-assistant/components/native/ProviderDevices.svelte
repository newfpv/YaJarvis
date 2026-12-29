<script>
  import { svg } from "../model.js";
  import ProviderDevice from "./ProviderDevice.svelte";
  import { deviceKey } from "./provider-model.js";

  let { providers, error, loading, busy, queued = [], confirmations = {}, observationTimes = {}, notices, control, reload } = $props();
</script>

{#if providers.length || error}
  <div class="providers">
    {#if error}<div class="banner" role="alert"><span>Не удалось обновить локальные устройства: {error}</span><button type="button" class="btn ghost sm" disabled={loading || !!busy || queued.length > 0} onclick={reload}>Повторить</button></div>{/if}
    {#each providers as p (p.id)}
      <section class="provider" aria-label={p.name}>
        <header class="provider-head">
          <div class="heading"><span class="mark">{@html svg("home")}</span><div><h2>{p.name}</h2><p>{p.locked ? "Хранилище закрыто" : p.error ? "Плагин недоступен" : "Локальные устройства"}</p></div></div>
          <a class="btn sm ghost" href={"/plugins/" + encodeURIComponent(p.id)}>{@html svg("gear", "ti")} {p.locked ? "Разблокировать" : "Добавить / настройки"}</a>
        </header>
        {#if p.locked}
          <p class="provider-note">Откройте настройки плагина и разблокируйте хранилище через защищённый доступ. После разблокировки управление устройствами доступно здесь.</p>
        {:else if p.error}
          <p class="provider-note" role="alert">{p.error}</p>
        {/if}
        {#if p.devices.length}
          <div class="grid">
            {#each p.devices as device (device.id)}
              {@const key = deviceKey(p.id, device.id)}
              <ProviderDevice {device} providerId={p.id} telemetryAvailable={Array.isArray(p.telemetry_devices) && p.telemetry_devices.includes(device.id)} locked={p.locked} unavailable={!!(error || p.error)} busy={busy === key || queued.includes(key)} active={busy === key} queued={queued.includes(key)} confirmedAt={confirmations[key] || 0} observedAt={observationTimes[key] ?? null}
                notice={notices[key]} control={(cmd) => control(p.id, device.id, cmd)} />
            {/each}
          </div>
        {:else if !p.locked && !p.error}
          <p class="provider-note">Нет доступных устройств. Подключите устройство в настройках плагина или обновите список.</p>
          <button type="button" class="btn sm ghost" disabled={loading || !!busy || queued.length > 0} onclick={reload}>{@html svg("refresh", "ti")} Обновить список</button>
        {/if}
      </section>
    {/each}
  </div>
{/if}

<style>
  .providers { display: grid; gap: 20px; margin: 20px 0; }
  .provider { display: grid; gap: 12px; min-width: 0; }
  .provider-head { display: flex; align-items: center; justify-content: space-between; gap: 12px; flex-wrap: wrap; padding: 14px 16px; border-radius: 16px; background: var(--card); border: 1px solid var(--line2); }
  .heading { display: flex; align-items: center; gap: 12px; min-width: 0; }
  .heading h2 { margin: 0; font-size: 15px; overflow-wrap: anywhere; }
  .heading p { color: var(--fg2); margin: 4px 0 0; font-size: 12px; }
  .mark { flex: none; display: grid; place-items: center; width: 40px; height: 40px; border-radius: 12px; background: var(--acc-soft); color: var(--acc-ink); }
  .mark :global(.i) { width: 20px; height: 20px; }
  .provider-head :global(.ti), .provider > button :global(.ti) { width: 14px; height: 14px; }
  .grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(min(100%, 240px), 1fr)); gap: 12px; align-items: start; }
  .provider-note { margin: 0; padding: 12px 14px; border-radius: 12px; border: 1px solid var(--line2); color: var(--fg2); font-size: 13px; overflow-wrap: anywhere; }
  .provider > button { justify-self: start; }
  .banner { display: flex; align-items: center; justify-content: space-between; gap: 10px; flex-wrap: wrap; padding: 10px 14px; border-radius: 10px; background: var(--bad-soft); color: var(--bad); border: 1px solid color-mix(in srgb, var(--bad) 40%, transparent); font-size: 13px; }
  @media (max-width: 500px) { .provider-head { padding: 12px; } .provider-head > a { margin-left: 52px; } }
</style>
