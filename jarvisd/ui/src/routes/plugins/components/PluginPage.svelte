<script>
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import SettingSelect from "#components/SettingSelect.svelte";
  import ServiceEditor from "#components/ServiceEditor/ServiceEditor.svelte";
  import VpnPage from "#components/ServiceEditor/VpnPage.svelte";
  import { reload, refreshRoute } from "#state/panelState.js";
  import { api, toast } from "#helpers/core.js";
  import { removeConnectionPlugin, setConnectionPluginEnabled, updateConnectionPlugin, uploadConnectionPlugin } from "#state/connections.js";
  import { PL_KIND, PL, plCatItem, plHasUpdate, plInstalled, plLoad, plSize, plSourceUrl } from "#state/plugins.js";
  import { pluginDepends } from "#helpers/pluginDepends.js";
  import PluginSettings from "../../connections/[...openKey]/components/ConnectionDialog/PluginSettings.svelte";
  import PluginName from "./PluginName.svelte";
  import PluginAccess from "#components/PluginAccess.svelte";
  import PluginNotes from "#components/PluginNotes.svelte";
  import { guidePath } from "../../training/components/Guide/guide.js";

  let { plugin, services, panel } = $props();
  let item = $derived(plugin.item);
  let source = $derived(plSourceUrl(item.x));
  let installed = $derived(item.x.inst);
  // От item, а не installed: каталог приходит позже, сам плагин при этом не меняется.
  let update = $derived(plCatItem(item.x.inst));
  let toggling = $state(false);
  let depends = $derived(pluginDepends(installed.depends, PL.data?.installed, installed.id));
  let uploading = $state(false);
  let filePicker = $state();
  let changingDialogAccess = $state(false);
  let changingAuto = $state(false);
  let access = $state.raw(null);
  // Своих репозиториев у плагинов из файла нет: обновлять их неоткуда.
  let hasRepo = $derived(!installed.official && installed.kind !== "module" && /^[\w.-]+\/[\w.-]+$/.test(installed.source || ""));
  $effect(() => {
    const url = "/api/plugins/" + encodeURIComponent(installed.id) + "/access?v=" + encodeURIComponent(installed.version || "");
    let current = true;
    access = null;
    api("GET", url).then((report) => { if (current) access = report; }).catch(() => {});
    return () => { current = false; };
  });
  let rust2 = $derived(installed.kind === "rust" && installed.api === 2);
  let has = $derived((right) => !!installed.permissions?.includes(right));
  let startsDialog = $derived((has("dialog.start") && (installed.kind === "lua" || rust2))
    || (rust2 && has("dialog") && has("dialog.listen")));
  let capturesDialog = $derived((installed.kind === "lua" || rust2) && has("dialog.capture") && has("commands"));
  let verifiedLabel = $derived(
    installed.official ? ""
    : installed.verified === "sha256sums" ? "проверен SHA256SUMS"
    : installed.verified === "github_digest" ? "только подпись GitHub"
    : installed.verified === "none" ? "без SHA256SUMS"
    : ""
  );
  let meta = $derived([
    installed.version && "версия " + installed.version,
    installed.official ? "официальный" : "неофициальный",
    verifiedLabel,
    PL_KIND[installed.kind] || installed.kind,
    installed.size && plSize(installed.size),
    installed.author,
  ].filter(Boolean).join(" · "));

  // «Обучение слова» встречает проводником. Полный вид остаётся по ссылке #all и запоминается.
  const GUIDE = "jarvis:training:view:v1";
  let guided = $derived(item.id === "training" && installed.enabled && Boolean(panel.settings.wake_training && panel.settings.training_records));
  let guideSaved = "";
  try { guideSaved = localStorage.getItem(GUIDE) || ""; } catch { /* память браузера закрыта */ }
  let path = $derived(guidePath(page.url.hash, guideSaved));
  $effect(() => {
    if (!guided || !page.url.hash) return;
    guideSaved = path === "all" || path === "better" ? path : "";
    try { localStorage.setItem(GUIDE, guideSaved); } catch { /* запомнить негде */ }
  });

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

  async function setAuto(next) {
    changingAuto = true;
    try {
      await api("POST", "/api/plugins/" + encodeURIComponent(installed.id) + "/auto-update", { on: next });
      await plLoad();
      refreshRoute();
    } catch (error) {
      toast(error.message, true);
    } finally {
      changingAuto = false;
    }
  }

  async function remove(event) {
    const pluginId = installed.id;
    await removeConnectionPlugin(pluginId, event.currentTarget);
    if (!plInstalled(pluginId)) void goto("/plugins");
  }
</script>

{#if guided && path !== "all"}
  {#await import("../../training/components/Guide/Guide.svelte") then { default: Guide }}
    <Guide {path} profileId={panel.settings.wake_profile || ""}
      phrase={panel.wake_profiles?.find((p) => p.id === (panel.settings.wake_profile || ""))?.phrase || "Джарвис"} />
  {:catch error}
    <p class="err">{error.message}</p>
  {/await}
{:else}
<header class="ph ph-row">
  <div>
    <h1><PluginName plugin={item.x} /></h1>
    {#if item.about}<p class="sub">{item.about}</p>{/if}
  </div>
  <div class="actions">
    {#if source}<a class="btn sm ghost pinned-source" href={source} target="_blank" rel="noopener noreferrer">Репозиторий</a>{/if}
    <a class="btn sm ghost" href="/plugins">Каталог плагинов</a>
    {#if guided}<a class="btn sm" href="#choose">По шагам</a>{/if}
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
    {#each depends as dep (dep.id)}
      <p class="note"><a class="lnk" href={dep.href}>{dep.text}</a></p>
    {/each}
    <div class="f">
      <label for="plugin-update">Версия</label>
      {#if plHasUpdate(installed, update)}
        <button id="plugin-update" class="btn" type="button" onclick={(event) => updateConnectionPlugin(installed.id, event.currentTarget)}>Обновить до {update.version || update.release_tag}</button>
      {:else}
        <span class="ctl">Последняя</span>
      {/if}
      <small>{#if installed.access_note}<span class="err">{installed.access_note}</span> {/if}{meta}</small>
    </div>
    {#if hasRepo}
      <div class="f">
        <label for="plugin-auto">Обновлять самому</label>
        <SettingSelect id="plugin-auto" label="Обновлять плагин автоматически" value={!!installed.auto_update} disabled={changingAuto} onchange={setAuto} />
        <small>Ночью колонка поставит новую версию от автора, только если в релизе есть SHA256SUMS. Если плагину понадобится больше доступа, Джарвис сначала спросит вас.</small>
      </div>
    {/if}
    {#if installed.kind !== "module"}
      <div class="f">
        <label for="plugin-upload">Обновить из файла</label>
        <input type="file" bind:this={filePicker} accept=".zip,application/zip" hidden onchange={importFile}>
        <button id="plugin-upload" class="btn" type="button" disabled={uploading} onclick={() => filePicker.click()}>{uploading ? "Обновляю…" : "Выбрать .zip"}</button>
        <small>Загрузите .zip-архив новой версии — текущие настройки плагина сохранятся.</small>
      </div>
    {/if}
    {#if startsDialog}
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
          <small>Плагин сможет задать роль и манеру речи на один разговор. Доступ к памяти и инструментам разрешается отдельно.</small>
        </div>
        {#if has("dialog.start") && has("dialog.memory")}
          <div class="f">
            <label for="plugin-dialog-memory">Использовать память Джарвиса</label>
            <SettingSelect id="plugin-dialog-memory" label="Разрешить использование памяти"
              value={!!installed.dialog_memory_allowed} onchange={(next) => setDialogAccess("memory", next)}
              disabled={changingDialogAccess || ((!installed.enabled || !installed.dialog_start_allowed || !installed.dialog_prompt_allowed) && !installed.dialog_memory_allowed)} />
            <small>Выбранная модель получит сохранённые факты о собеседнике без истории разговоров. Плагин не сможет читать или менять память через этот вызов.</small>
          </div>
        {/if}
        {#if has("dialog.start") && has("dialog.tools")}
          <div class="f">
            <label for="plugin-dialog-tools">Использовать инструменты Джарвиса</label>
            <SettingSelect id="plugin-dialog-tools" label="Разрешить использование инструментов"
              value={!!installed.dialog_tools_allowed} onchange={(next) => setDialogAccess("tools", next)}
              disabled={changingDialogAccess || ((!installed.enabled || !installed.dialog_start_allowed || !installed.dialog_prompt_allowed) && !installed.dialog_tools_allowed)} />
            <small>После голосового ответа модель сможет вызывать доступные ассистенту инструменты, включая сторонние сервисы и отправку сообщений. Архив, изменение памяти и инструменты самого плагина недоступны.</small>
          </div>
        {/if}
      {/if}
    {/if}
    {#if capturesDialog}
      <div class="f">
        <label for="plugin-dialog-capture">Временный приоритет голосовых команд</label>
        <SettingSelect id="plugin-dialog-capture" label="Разрешить временный приоритет голосовых команд"
          value={!!installed.dialog_capture_allowed} onchange={(next) => setDialogAccess("capture", next)}
          disabled={changingDialogAccess || (!installed.enabled && !installed.dialog_capture_allowed)} />
        <small>Во время своего сценария плагин сможет получать ваши фразы раньше основного ассистента. Системное «стоп» всегда главнее, а посторонние фразы вернутся ассистенту.</small>
      </div>
    {/if}
    {#if plHasUpdate(installed, update)}
      {#key installed.id + installed.version}<PluginNotes id={installed.id} {source} />{/key}
    {/if}
    {#if access?.access?.length || access?.found?.length}<PluginAccess consent={access} inline />{/if}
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
{/if}

<style>
  :global(.view:not(.pinned-page)) .pinned-source {display:none}
</style>
