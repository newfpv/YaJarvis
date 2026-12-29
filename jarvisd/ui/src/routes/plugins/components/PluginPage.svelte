<script>
  import { goto } from "$app/navigation";
  import SettingSelect from "#components/SettingSelect.svelte";
  import ServiceEditor from "#components/ServiceEditor/ServiceEditor.svelte";
  import VpnPage from "#components/ServiceEditor/VpnPage.svelte";
  import { reload, refreshRoute } from "#state/panelState.js";
  import { api, toast } from "#helpers/core.js";
  import { removeConnectionPlugin, setConnectionPluginEnabled, updateConnectionPlugin, uploadConnectionPlugin } from "#state/connections.js";
  import { PL_KIND, plCatItem, plHasUpdate, plInstalled, plLoad, plSize, plSourceUrl } from "#state/plugins.js";
  import PluginSettings from "../../connections/[...openKey]/components/ConnectionDialog/PluginSettings.svelte";
  import PluginName from "./PluginName.svelte";
  import PluginNotes from "#components/PluginNotes.svelte";

  let { plugin, services, panel } = $props();
  let item = $derived(plugin.item);
  let source = $derived(plSourceUrl(item.x));
  let installed = $derived(item.x.inst);
  // От item, а не installed: каталог приходит позже, сам плагин при этом не меняется.
  let update = $derived(plCatItem(item.x.inst));
  let toggling = $state(false);
  let uploading = $state(false);
  let filePicker = $state();
  let changingDialogAccess = $state(false);
  let meta = $derived([
    installed.version && "версия " + installed.version,
    installed.official ? "официальный" : "неофициальный",
    PL_KIND[installed.kind] || installed.kind,
    installed.size && plSize(installed.size),
    installed.author,
  ].filter(Boolean).join(" · "));

  async function toggle(next) {
    toggling = true;
    try { await setConnectionPluginEnabled(installed.id, next); }
    finally { toggling = false; }
  }

  async function importFile(event) {
    const input = event.currentTarget;
    const file = input.files?.[0];
    input.value = "";
    if (!file || uploading) return;
    uploading = true;
    try { await uploadConnectionPlugin(file); }
    finally { uploading = false; }
  }

  async function setDialogAccess(kind, next) {
    changingDialogAccess = true;
    try {
      await api("POST", "/api/plugins/" + encodeURIComponent(installed.id) + "/dialog-" + kind + "-access", { allowed: next });
      await plLoad();
      refreshRoute();
    } catch (error) {
      toast(error.message, true);
    } finally {
      changingDialogAccess = false;
    }
  }

  async function remove(event) {
    const pluginId = installed.id;
    await removeConnectionPlugin(pluginId, event.currentTarget);
    if (!plInstalled(pluginId)) void goto("/plugins");
  }
</script>

<header class="ph ph-row">
  <div>
    <h1><PluginName plugin={item.x} /></h1>
    {#if item.about}<p class="sub">{item.about}</p>{/if}
  </div>
  <div class="actions">
    {#if source}<a class="btn sm ghost pinned-source" href={source} target="_blank" rel="noopener noreferrer">Репозиторий</a>{/if}
    <a class="btn sm ghost" href="/plugins">Каталог плагинов</a>
  </div>
</header>

<section class="sec">
  <div class="sec-h"><h2>Плагин</h2></div>
  <div class="sec-b">
    <div class="f">
      <label for="plugin-enabled">Включён</label>
      <SettingSelect id="plugin-enabled" label="Плагин включён" value={!!installed.enabled} disabled={toggling} onchange={toggle} />
      <small>
        {#if installed.error}<span class="err">{installed.error}</span>
        {:else if installed.status && installed.enabled}{installed.status}
        {:else}{item.about || "Без описания"}{/if}
      </small>
    </div>
    <div class="f">
      <label for="plugin-update">Версия</label>
      {#if plHasUpdate(installed, update)}
        <button id="plugin-update" class="btn" type="button" onclick={(event) => updateConnectionPlugin(installed.id, event.currentTarget)}>Обновить до {update.version || update.release_tag}</button>
      {:else}
        <span class="ctl">Последняя</span>
      {/if}
      <small>{meta}</small>
    </div>
    {#if installed.kind !== "module"}
      <div class="f">
        <label for="plugin-upload">Обновить из файла</label>
        <input type="file" bind:this={filePicker} accept=".zip,application/zip" hidden onchange={importFile}>
        <button id="plugin-upload" class="btn" type="button" disabled={uploading} onclick={() => filePicker.click()}>{uploading ? "Обновляю…" : "Выбрать .zip"}</button>
        <small>Загрузите .zip-архив новой версии — текущие настройки плагина сохранятся.</small>
      </div>
    {/if}
    {#if installed.permissions?.includes("dialog.start") && (installed.kind === "lua" || (installed.kind === "rust" && installed.api === 2))}
      <div class="f">
        <label for="plugin-dialog-start">Начинать голосовой диалог</label>
        <SettingSelect id="plugin-dialog-start" label="Разрешить начинать голосовой диалог"
          value={!!installed.dialog_start_allowed} onchange={(next) => setDialogAccess("start", next)}
          disabled={changingDialogAccess || (!installed.enabled && !installed.dialog_start_allowed)} />
        <small>Плагин сможет сам задать вопрос. Когда загорится индикатор, можно ответить без слова активации. Ответ услышит выбранный ассистент.</small>
      </div>
      {#if installed.permissions.includes("dialog.prompt")}
        <div class="f">
          <label for="plugin-dialog-prompt">Задавать стиль разговора</label>
          <SettingSelect id="plugin-dialog-prompt" label="Разрешить плагину задавать стиль разговора"
            value={!!installed.dialog_prompt_allowed} onchange={(next) => setDialogAccess("prompt", next)}
            disabled={changingDialogAccess || ((!installed.enabled || !installed.dialog_start_allowed) && !installed.dialog_prompt_allowed)} />
          <small>Плагин сможет задать роль и манеру речи на один разговор. Джарвис не передаст модели историю прошлых разговоров, память и инструменты.</small>
        </div>
      {/if}
    {/if}
    {#if plHasUpdate(installed, update)}
      {#key installed.id + installed.version}<PluginNotes id={installed.id} {source} />{/key}
    {/if}
  </div>
</section>

<PluginSettings plugin={item.x} services={plugin.services} inline />

{#if item.id === "training" && installed.enabled && panel.settings.wake_training}
  <!-- Обучение живёт прямо на странице своего плагина, без отдельного раздела. -->
  {#await import("../../training/components/Training.svelte") then { default: Training }}
    <Training showRecords={Boolean(panel.settings.training_records)}
      profileId={panel.settings.wake_profile || ""} profiles={panel.wake_profiles} />
  {:catch error}
    <p class="err">{error.message}</p>
  {/await}
{/if}

{#each services as service (service.item.id)}
  {#if service.item.id === "vpn"}
    <VpnPage state={panel} refresh={reload} />
  {:else}
  <section class="sec">
    <div class="sec-h"><h2>{service.item.name}</h2><p class:err={service.status.cls === "bad"}>{service.status.text}</p></div>
    <div class="sec-b svc-inline">
      <ServiceEditor service={service.item} state={panel} refresh={reload} />
    </div>
  </section>
  {/if}
{/each}

<section class="sec">
  <div class="sec-h"><h2>Удаление</h2></div>
  <div class="sec-b">
    <div class="f">
      <label for="plugin-remove">Удалить плагин</label>
      <button id="plugin-remove" class="btn ghost danger" type="button" onclick={remove}>Удалить</button>
      <small>Плагин и его настройки сотрутся с колонки. Поставить снова можно из каталога.</small>
    </div>
  </div>
</section>

<style>
  :global(.view:not(.pinned-page)) .pinned-source {display:none}
</style>
