<script>
  import { newPeopleDraft, savePeopleDraft } from "./houseConsent.js";
  import SettingSelect from "#components/SettingSelect.svelte";
  import { ask } from "#helpers/ask.js";

  let { share, speakers, busy, run } = $props();
  let target = $state("");
  let draft = $state(null);
  // После исчезновения колонки из сети её настройки по-прежнему можно отключить.
  let links = $derived(share.links ?? (share.peer ? [share] : []));
  let partners = $derived([...speakers, ...links.map(l => l.peer).filter(p => !speakers.some(s => s.id === p.id))]);
  let partner = $derived(partners.find(p => p.id === (target || links[0]?.peer.id)) ?? partners[0]);
  let link = $derived(links.find(l => l.peer.id === partner?.id) ?? share.current ?? share);
  let editing = $derived(draft && draft.id === partner?.id && !link.people);
  let outdated = $derived(partner?.online && partner.sync_v2 === false);
  let selected = $derived(link.selected ?? []);
  let available = $derived(share.available ?? []);
  let plugins = $derived([...available, ...selected.filter(id => !available.some(p => p.id === id))
    .map(id => ({ id, name: id, missing: true }))]);

  function status(kind, plugin) {
    if (kind === "facts" && !link.name) return "Обмен приостановлен. Проверьте режим памяти и профиль.";
    if (!partner.online) return "Колонка не в сети. Обмен продолжится после подключения.";
    if (link.synced?.[kind]) return "Синхронизировано";
    const message = plugin ? link.status?.plugins?.[plugin.id] : link.status?.[kind];
    return message || "Ожидание. Проверьте версию и разрешение на второй колонке.";
  }

  async function toggle(kind, on, plugin) {
    const recipient = partner;
    target = recipient.id;
    if (kind === "people" && on) {
      // Сначала выбираем состав данных, затем одним запросом разрешаем обмен.
      draft = newPeopleDraft(recipient);
      return;
    }
    const extra = kind === "facts" ? { scope: link.scope } : plugin ? { plugin: plugin.id } : {};
    if (on) {
      let text = "";
      if (kind === "voices") text = "Передаются голосовые слепки взрослых.";
      else if (kind === "personal") text = "Передаются личные факты взрослых.";
      else if (plugin || (kind === "plugins" && selected.length)) {
        const names = plugin ? [plugin] : plugins.filter(p => selected.includes(p.id));
        text = (plugin ? "Плагин" : "Ранее выбранные плагины") + " — " +
          names.map(p => p.name + " (" + p.id + ")").join(", ") + ". Будут переданы только поддерживаемые настройки. Вход в аккаунты останется на каждой колонке.";
      }
      if (text && !await ask({
        title: "Включить обмен с колонкой «" + recipient.name + "»?",
        text: text + " Изменения и удаления передаются в обе стороны и могут попасть на другие подключённые колонки.",
        ok: "Включить", danger: true
      })) return;
    }
    return run("sync_" + kind, on ? "on" : "off", recipient, extra);
  }

  async function enablePeople() {
    if (!editing || !partner.online || outdated) return;
    const pending = draft;
    if (await savePeopleDraft(run, partner, pending) && draft === pending) draft = null;
  }

  async function resolve(conflict, choice) {
    const recipient = partner;
    const source = choice === "local" ? "этой колонки" : "колонки «" + recipient.name + "»";
    if (await ask({ title: conflict.label, text: "Сохранить версию с " + source +
      "? При обмене она заменит другую версию.", ok: "Заменить", danger: true })) {
      return run("sync_resolve", choice, recipient, { token: conflict.token });
    }
  }
</script>

{#snippet option(kind, label, description, plugin = null)}
  {@const id = "house-" + kind + (plugin ? "-" + plugin.id : "")}
  {@const preparing = editing && (kind === "voices" || kind === "personal")}
  {@const enabled = preparing ? draft[kind] : plugin ? selected.includes(plugin.id) : !!link[kind]}
  {@const legacy = kind === "facts" || kind === "characters"}
  <div class="f" class:suboption={plugin || kind === "voices" || kind === "personal"}>
    <label for={id}>{label}</label>
    <SettingSelect {id} {label} value={enabled} description={id + "-help"}
      disabled={!!busy || (editing && kind === "people") || (!enabled && (!partner.online ||
        (!legacy && outdated) || (kind === "facts" && !link.name) || (plugin && selected.length >= 64)))}
      onchange={on => { if (preparing) draft[kind] = on; else toggle(kind, on, plugin); }} />
    <small id={id + "-help"}>{description}
      {#if enabled && !plugin?.missing && ["facts", "characters", "people", "plugin"].includes(kind)}
        {status(kind, plugin)}
      {/if}
    </small>
  </div>
{/snippet}

{#if partner}
  <section class="sec">
    <div class="sec-h">
      <h2>Синхронизация</h2>
      <p>Включите нужные пункты на обеих колонках. Изменения и удаления передаются в обе стороны и могут попасть на другие подключённые колонки. При отключении полученные записи сохраняются.</p>
    </div>
    <div class="sec-b">
      <div class="f">
        <label for="house-sync-peer">С какой колонкой синхронизировать</label>
        <select id="house-sync-peer" value={partner.id} disabled={!!busy || (!share.links && !!share.peer)}
          onchange={e => { draft = null; target = e.currentTarget.value; }}>
          {#each partners as p (p.id)}
            <option value={p.id}>{p.name} · {p.online ? "на связи" : "не в сети"}</option>
          {/each}
        </select>
        {#if share.links}
          <small>Для людей и плагинов версии ядра должны совпадать. На этой колонке установлена версия {share.version}.</small>
        {:else if share.peer && speakers.length > 1}
          <small>Чтобы выбрать другую пару, отключите оба пункта.</small>
        {/if}
      </div>
      {@render option("facts", "Факты о пользователе", (link.name ? link.name + ". " : link.facts ? "" : "Сначала включите память. ") + "Конспекты, летопись и архив остаются здесь.")}
      {@render option("characters", "Свои характеры", "Передаются названия и тексты. Каждый ассистент сохраняет свой выбор.")}
      {#if share.links}
        {#if outdated}
          <p class="muted">Чтобы синхронизировать людей и плагины, обновите ядро на колонке «{partner.name}» до версии {share.version}.</p>
        {/if}
        {@render option("people", "Люди", "Имена взрослых и идентификаторы карточек. Детские карточки, профили ассистентов и настройки распознавания остаются здесь.")}
        {#if link.people || editing}
          {@render option("voices", "Голосовые слепки", "Для взрослых передаются слепки и их архив по моделям. Для узнавания модель и размер вектора должны совпадать.")}
          {@render option("personal", "Личные факты", "Личные факты взрослых передаются только с разрешения на обеих колонках. История разговоров остаётся здесь.")}
          {#if editing}
            <div class="f">
              <strong>Разрешить обмен карточками взрослых и выбранными данными с колонкой «{partner.name}»?</strong>
              <div class="choices">
                <button type="button" class="btn primary" disabled={!!busy || !partner.online || outdated} onclick={enablePeople}>Включить обмен</button>
                <button type="button" class="btn ghost" disabled={!!busy} onclick={() => draft = null}>Отмена</button>
              </div>
            </div>
          {/if}
        {/if}
        {@render option("plugins", "Синхронизация плагинов", "Для выбранных официальных плагинов передаются только настройки качества звука, «Моей волны», поиска музыки, погоды и курсов. Сеансы входа остаются здесь. Версии плагина должны совпадать.")}
        {#if link.plugins}
          {#if selected.length >= 64}
            <p class="muted">Выбрано 64 плагина. Чтобы добавить другой, отключите один из выбранных.</p>
          {/if}
          {#each plugins as plugin (plugin.id)}
            {@render option("plugin", plugin.name, plugin.missing ? "Плагин не установлен на этой колонке." : plugin.id + " · Версия " + (plugin.version || "неизвестна") + ".", plugin)}
          {:else}
            <p class="muted">Нет установленных плагинов для синхронизации.</p>
          {/each}
        {/if}
        {#each link.conflicts ?? [] as conflict (conflict.token)}
          <div class="f">
            <strong>{conflict.kind === "plugin" ? plugins.find(p => p.id === conflict.plugin)?.name || conflict.plugin : "Люди"} · {conflict.label}</strong>
            <small>Обе колонки изменили данные. Выберите версию, которую нужно сохранить.</small>
            <div class="choices">
              <button type="button" class="btn ghost" disabled={!!busy || !partner.online} onclick={() => resolve(conflict, "local")}>С этой колонки</button>
              <button type="button" class="btn ghost" disabled={!!busy || !partner.online} onclick={() => resolve(conflict, "remote")}>С колонки «{partner.name}»</button>
            </div>
          </div>
        {/each}
      {/if}
    </div>
  </section>
{/if}

<style>
  .suboption { margin-inline-start: 18px; overflow-wrap: anywhere; }
  .choices { display: flex; flex-wrap: wrap; gap: 8px; }
  .choices button { white-space: normal; overflow-wrap: anywhere; }
</style>
