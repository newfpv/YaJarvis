<script>
  // «Голос и ИИ»: ключи и аккаунты, которыми Джарвис говорит и думает.
  // Сервисы плагинов (умный дом, музыка, VPN) живут на страницах своих плагинов.
  import { onMount } from "svelte";
  import { page } from "$app/state";
  import { goto } from "$app/navigation";
  import { bindConnections, closeConnectionDialog, connNetTest, connOpen } from "#state/connections.js";
  import { icon } from "#helpers/core.js";
  import { plIcon } from "#state/plugins.js";
  import PluginSettings from "./ConnectionDialog/PluginSettings.svelte";
  import ServiceEditor from "#components/ServiceEditor/ServiceEditor.svelte";

  let { openKey } = $props();
  let modal = $state();
  let dialog = $state.raw(null);
  let phase = $state("hidden");
  let catalog = $state.raw(null);
  let services = $derived((catalog?.services || []).filter((service) => service.group === "voice"));
  let connected = $derived(services.filter((service) => service.on).length);

  onMount(() => {
    // Старые ссылки на вкладку плагинов ведут в каталог.
    if ((!openKey && page.url.hash === "#plugins") || openKey === "plugins") {
      void goto("/plugins", { replaceState: true });
      return;
    }
    return bindConnections(modal,
      (next) => { catalog = next; },
      (next) => { dialog = next; },
      (next) => { phase = next; },
      openKey,
    );
  });
</script>

<header class="ph"><h1>Голос и ИИ</h1><p class="sub">Чем Джарвис говорит и думает. Хватит одного сервиса.</p></header>

{#if catalog}
  <section class="sec" id="conns">
    <div class="sec-h">
      <h2>Сервисы</h2>
      <p>{connected ? `Подключено ${connected} из ${services.length}.` : "Пока ничего не подключено."}</p>
    </div>
    <div class="sec-b">
      {#each services as service (service.key)}
        <div class="f" data-item={service.key}>
          <label for={"svc-" + service.key}>{service.name}</label>
          <span class="ctl svc-ctl">
            {#if service.on || service.status.cls === "bad"}<span class="st {service.status.cls}" title={service.status.text}>{service.status.cls === "bad" ? service.status.text : "готово"}</span>{/if}
            <button id={"svc-" + service.key} class="btn" type="button" onclick={() => connOpen(service.key)}>
              {service.on ? "Настроить" : "Подключить"}
            </button>
          </span>
          <small>{service.about}</small>
        </div>
      {/each}
    </div>
  </section>

  <section class="sec">
    <div class="sec-h"><h2>Проверка</h2></div>
    <div class="sec-b">
      <div class="f">
        <label for="conn-net">Связь с облаками</label>
        <button id="conn-net" class="btn" type="button" data-net onclick={(event) => connNetTest(event.currentTarget)}>Проверить</button>
        <small>Колонка обратится к сервисам с вашими ключами и покажет время ответа.</small>
      </div>
      <div class="f">
        <label for="conn-plugins">Умный дом, музыка, VPN</label>
        <a id="conn-plugins" class="btn" href="/plugins">Каталог</a>
        <small>Эти сервисы ставятся как плагины, их настройки — на странице плагина.</small>
      </div>
    </div>
  </section>
{:else}
  <p class="muted">Загружаю…</p>
{/if}

<div class="modal" class:hidden={phase === "hidden"} class:in={phase === "in"} class:out={phase === "out"}
  id="cn-modal" role="dialog" aria-modal="true" aria-labelledby="cn-mt" bind:this={modal}>
  <div class="modal-bg" role="presentation" data-close onclick={closeConnectionDialog}></div>
  <div class="modal-card cn-card" id="cn-card">
    {#if dialog?.item}
      {@const item = dialog.item}
      {#key item.key}
        <div class="cn-mh">
          <span class="char-av cn-av">
            {#if item.kind === "pl"}{@html plIcon(item.icon, item.x?.inst ? item.id : "")}{:else if item.icon}{@html icon(item.icon)}{:else}{item.mono}{/if}
          </span>
          <div class="char-n"><h2 id="cn-mt">{item.x?.inst?.name || item.name}</h2><span class={["st", dialog.status.cls]}>{dialog.status.text}</span></div>
          <button class="ib" type="button" data-close aria-label="Закрыть" onclick={closeConnectionDialog}>{@html icon("x")}</button>
        </div>
        {#if item.kind === "svc"}
          <ServiceEditor service={item} state={dialog.state} refresh={dialog.refresh} />
        {:else}
          <PluginSettings plugin={item.x} services={dialog.services}
            training={item.id === "training" ? dialog.state.settings.wake_training : undefined} />
        {/if}
      {/key}
    {/if}
  </div>
</div>

<style>
  .svc-ctl {flex-wrap:nowrap !important}
  .svc-ctl .btn {min-width:112px;justify-content:center}
</style>
