<script>
  import SettingRange from "#components/SettingRange.svelte";
  import SettingSelect from "#components/SettingSelect.svelte";
  import { ask } from "#helpers/ask.js";
  import { shownFor, neededFor } from "#helpers/conditions.js";
  import YouTubeReplacements from "../../../../plugins/components/YouTubeReplacements.svelte";
  import CardActions from "./CardActions.svelte";
  import PluginCollection from "./PluginCollection.svelte";
  import PluginNotes from "#components/PluginNotes.svelte";
  import RichHint from "#components/RichHint.svelte";
  import { onDestroy, untrack } from "svelte";
  import { livePage, optionList } from "#state/pluginPage.svelte.js";
  import { atDefault, canReset, conditionValues, displayValue, isCollection, resetValue } from "#helpers/pluginSettings.js";
  import { settingRows } from "#helpers/pluginOptions.js";
  import {
    installConnectionPlugin, openRelatedService, removeConnectionPlugin, saveConnectionPlugin,
    setConnectionPluginEnabled, updateConnectionPlugin,
  } from "#state/connections.js";
  import { api, icon, toast } from "#helpers/core.js";
  import { reload, speaker, profileWakeWords } from "#state/panelState.js";
  import { PL_KIND, plCatItem, plHasUpdate, plSize, plSourceUrl } from "#state/plugins.js";

  let { plugin, services, training, inline = false } = $props();
  let installed = $derived(plugin.inst);
  let item = $derived(installed || plugin);
  let guidedYandex = $derived(installed?.id === "yandex-music" && services.some((service) => service.id === "yandex-music"));
  const live = livePage(() => installed, () => draft);
  onDestroy(() => live.stop());
  let fields = $derived(guidedYandex ? [] : live.fields(installed?.settings || []));
  const cloneJson = (v) => (v == null ? [] : JSON.parse(JSON.stringify(v)));

  let draft = $state(untrack(() => Object.fromEntries(fields.filter((field) => !field.readonly).map((field) => [field.key, initialValue(field)]))));
  // Filtering controls presentation and submission only. The draft spans every section.
  let conditions = $derived(conditionValues(installed?.settings || [], installed?.values, draft));
  let visible = $derived(fields.filter((field) => shownFor(field, conditions)));
  let topFields = $derived(visible.filter((field) => !field.section));
  let sectionGroups = $derived.by(() => {
    const groups = [];
    const byName = new Map();
    for (const field of visible) {
      if (!field.section) continue;
      let group = byName.get(field.section);
      if (!group) {
        group = { name: field.section, fields: [] };
        byName.set(field.section, group);
        groups.push(group);
      }
      group.fields.push(field);
    }
    return groups;
  });
  let update = $derived(plugin.inst && plCatItem(plugin.inst));
  let url = $derived(installed ? installed.homepage : plugin.url);
  let metadata = $derived([
    item.version && `v${item.version}`, PL_KIND[item.kind] || item.kind, item.size && plSize(item.size), item.author,
    !installed && plugin.stars ? `★ ${plugin.stars}` : "",
  ].filter(Boolean));
  let wakeWords = $derived.by(() => {
    if (!fields.some((f) => f.options_source === "wake_profiles")) return [];
    const settings = $speaker.settings;
    const words = new Map();
    for (const { id, phrase } of $speaker.wake_profiles || []) {
      if (!id) continue;
      const owner = $speaker.profiles.find(p => profileWakeWords(p).includes("profile:" + id));
      const enabled = settings.wake_profile === id || !!owner;
      if (owner || !words.get(phrase)?.enabled) words.set(phrase, { id, owner, enabled });
    }
    return [...words];
  });
  let assistant = $derived($speaker?.profiles?.find(p => p.id === $speaker.active));
  let binding = $state(false);

  async function bindWord(word, phrase) {
    const profile = assistant;
    if (!await ask(`Добавить «${phrase}» ассистенту «${profile.name}»? Остальные слова активации сохранятся.`)) return;
    binding = true;
    try {
      await api("PUT", "/api/profile/wake-word", { profile: profile.id, word: word.id });
      await reload();
      toast(`«${phrase}» добавлено`);
    } catch (error) {
      toast(error.message, true);
    } finally {
      binding = false;
    }
  }
  let shown = $state({});
  let toggling = $state(false);
  let installing = $state(false);
  let saving = $state(false);

  function isRangeField(field) {
    if (!field) return false;
    if (field.type === "range") return true;
    if (field.type !== "number") return false;
    if (field.min == null || field.max == null || field.min === "" || field.max === "") return false;
    const min = Number(field.min);
    const max = Number(field.max);
    return Number.isFinite(min) && Number.isFinite(max) && max > min;
  }

  function rangeBounds(field) {
    const min = Number.isFinite(Number(field.min)) ? Number(field.min) : 0;
    const rawMax = Number.isFinite(Number(field.max)) ? Number(field.max) : 100;
    const max = rawMax > min ? rawMax : min + 100;
    const rawStep = Number(field.step);
    const step = Number.isFinite(rawStep) && rawStep > 0 ? rawStep : 1;
    return { min, max, step };
  }

  function rangeValue(field, value) {
    const { min, max } = rangeBounds(field);
    const fallback = Number.isFinite(Number(field.default)) ? Number(field.default) : min;
    const num = value === "" || value == null ? fallback : Number(value);
    if (!Number.isFinite(num)) return Math.min(max, Math.max(min, fallback));
    return Math.min(max, Math.max(min, num));
  }

  function initialValue(field) {
    const value = installed?.values?.[field.key];
    if (field.type === "password") return "";
    if (field.type === "bool") return Boolean(value);
    if (isRangeField(field)) return rangeValue(field, value);
    if (field.type === "select") {
      // Варианты приходят от плагина позже: сохранённое значение до этого не теряем.
      if (installed?.live_page) return value ?? "";
      return field.options?.includes(value) ? value : field.options?.[0] ?? "";
    }
    if (isCollection(field.type)) return Array.isArray(value) ? cloneJson(value) : [];
    return value ?? "";
  }

  let revisions = $state({});

  function resetField(field) {
    if (!canReset(field)) return;
    draft[field.key] = resetValue(field);
    // Закрываем редактор старой строки при сбросе всей таблицы.
    if (isCollection(field.type)) revisions[field.key] = (revisions[field.key] || 0) + 1;
  }

  function readonlyText(field) {
    const value = live.readonlyValue(field.key) ?? installed?.values?.[field.key] ?? field.default;
    return displayValue(field, value);
  }

  $effect.pre(() => {
    for (const field of fields) {
      if (!field.readonly && !Object.hasOwn(draft, field.key)) draft[field.key] = initialValue(field);
    }
  });

  // Плагин подставил значение в поле: показываем его, сохранит человек сам.
  $effect(() => {
    for (const [key, value] of Object.entries(live.values)) untrack(() => { draft[key] = cloneValue(value); });
  });
  const cloneValue = (v) => (v && typeof v === "object" ? JSON.parse(JSON.stringify(v)) : v);
  $effect(() => {
    if (installed?.live_page && installed.running) live.watch(JSON.stringify(draft), installed.values);
  });

  async function toggle(next) {
    toggling = true;
    try { await setConnectionPluginEnabled(installed.id, next); }
    finally { toggling = false; }
  }

  function settingValue(type, value) {
    if (type === "number" || type === "range") return value === "" || value == null ? null : Number(value);
    if (type === "password") return (value ?? "").trim();
    if (isCollection(type)) return Array.isArray(value) ? value : [];
    return value;
  }

  let changes = $derived(Object.fromEntries(visible.flatMap((field) => {
    const { key, type } = field;
    if (field.readonly || !Object.hasOwn(draft, key)) return [];
    const value = settingValue(type, draft[key]);
    const initial = settingValue(type, initialValue(field));
    if (isCollection(type)) {
      return JSON.stringify(value) === JSON.stringify(initial) ? [] : [[key, value]];
    }
    return Object.is(value, initial) ? [] : [[key, value]];
  })));

  async function save() {
    if (saving || !Object.keys(changes).length) return;
    const values = $state.snapshot(changes);
    let saved = false;
    saving = true;
    try {
      await saveConnectionPlugin(installed.id, values, null, () => {
        saved = true;
        for (const { key, type } of fields) {
          if (type === "password" && Object.hasOwn(values, key)) {
            if (settingValue(type, draft[key]) === values[key]) draft[key] = "";
            shown[key] = false;
          }
        }
      });
      // Колонка могла поправить значение (например, вернуть число в границы) — показываем то, что сохранено.
      if (saved) for (const field of fields) {
        const { key, type } = field;
        if (type === "password" || !Object.hasOwn(values, key)) continue;
        if (JSON.stringify(settingValue(type, draft[key])) === JSON.stringify(values[key])) draft[key] = initialValue(field);
      }
    } finally {
      saving = false;
    }
  }

  async function install() {
    installing = true;
    try { await installConnectionPlugin(plugin); }
    finally { installing = false; }
  }
</script>

{#snippet details()}
  <div class="plg-meta">
    <span class="plg-b">{item.official ? "официальный" : "сообщество"}</span>
    {#each metadata as value}<span>{value}</span>{/each}
    {#if url}<a class="lnk" href={url} target="_blank" rel="noopener">{@html icon("ext")}код</a>{/if}
  </div>
{/snippet}

{#snippet fieldControl(field, id)}
  {@const value = installed.values?.[field.key]}
  {#if field.type === "text" && field.options_source === "time"}
    <input {id} type="time" required data-k={field.key} data-type={field.type} bind:value={draft[field.key]}>
  {:else if field.type === "text" && field.options_source === "assistant_profiles"}
    {@const profiles = $speaker?.profiles || []}
    {@const current = draft[field.key]}
    <select {id} data-k={field.key} data-type={field.type} bind:value={draft[field.key]}>
      <option value="">Активный ассистент</option>
      {#if current && !profiles.some(p => p.id === current)}
        {@const named = profiles.find(p => p.name.toLowerCase() === current.trim().toLowerCase())}
        <option value={current} disabled={!named}>{named ? `${named.name} — по имени` : `${current} — не найден`}</option>
      {/if}
      {#each profiles as profile (profile.id)}
        <option value={profile.id}>{profile.name}</option>
      {/each}
    </select>
  {:else if field.type === "text" && field.options_source === "wake_profiles"}
    {@const current = draft[field.key]}
    <select {id} data-k={field.key} data-type={field.type} bind:value={draft[field.key]}>
      <option value="">Выключено</option>
      {#if current && !wakeWords.some(([phrase]) => phrase === current)}
        <option value={current} disabled>{current} — не найдено</option>
      {/if}
      {#each wakeWords as [phrase, word] (phrase)}
        <option value={phrase}>{phrase}</option>
      {/each}
    </select>
    {#if current}
      {@const word = wakeWords.find(([phrase]) => phrase === current)?.[1]}
      {#if !word}
        <small role="status">Слово удалено. Выберите другое или выключите активацию.</small>
      {:else if !$speaker.settings.wake_training}
        <small role="status">Включите плагин «Обучение слова».</small>
      {:else if !$speaker.settings.wake_enabled || !$speaker.speaker.wake_model}
        <small role="status">Распознавание недоступно. Проверьте активацию голосом в настройках колонки.</small>
      {:else}
        {#if word.enabled}
          <small role="status" class="tone-ok">● Активно · {word.owner?.name || "для всей колонки"}</small>
        {:else}
          <small role="status">Слово не активно. Включите его для ассистента.</small>
        {/if}
        {#if !word.owner && assistant}
          <button type="button" class="btn sm" disabled={binding || saving} onclick={() => bindWord(word, current)}>
            {word.enabled ? "Закрепить за ассистентом" : "Включить для ассистента"} «{assistant.name}»
          </button>
        {/if}
      {/if}
    {:else if !wakeWords.length}<small>Добавьте слово в плагине «Обучение слова».</small>{/if}
  {:else if field.type === "select"}
    <select {id} data-k={field.key} data-type={field.type} bind:value={draft[field.key]}>
      {#each optionList(field, draft[field.key]) as option (option.value)}<option value={option.value}>{option.label}</option>{/each}
    </select>
  {:else if field.type === "textarea"}
    <textarea {id} rows="4" data-k={field.key} data-type={field.type} bind:value={draft[field.key]}></textarea>
  {:else if field.type === "password"}
    <input {id} type="password" autocomplete="off" autocorrect="off" autocapitalize="off" spellcheck="false"
      data-k={field.key} data-type={field.type}
      placeholder={value ? "задан — пусто, чтобы не менять" : "ключ или токен"} bind:value={draft[field.key]}>
  {:else if isRangeField(field)}
    {@const bounds = rangeBounds(field)}
    <SettingRange {id} label={field.label || field.key} min={bounds.min} max={bounds.max} step={bounds.step}
      value={rangeValue(field, draft[field.key])}
      format={(v) => `${v}${field.unit || ""}`}
      onchange={(next) => { draft[field.key] = next; }} />
  {:else if field.type === "number"}
    <input {id} type="number" data-k={field.key} data-type={field.type} bind:value={draft[field.key]}>
  {:else}
    <input {id} type="text" autocomplete="off" autocapitalize="off" spellcheck="false" data-k={field.key} data-type={field.type} bind:value={draft[field.key]}>
  {/if}
{/snippet}

{#snippet hint(field, extra = "")}
  {#if field.hint}<small class={["rich", extra, field.tone && "tone-" + field.tone]}><RichHint text={field.hint} /></small>{/if}
{/snippet}

{#snippet resetButton(field)}
  {#if canReset(field)}
    {@const title = "Сбросить поле «" + (field.label || field.key) + "» к значению по умолчанию"}
    <button type="button" class="btn sm ghost pl-reset" data-reset={field.key}
      disabled={saving || atDefault(field, draft[field.key])} {title} aria-label={title}
      onclick={() => resetField(field)}>↺</button>
  {/if}
{/snippet}

{#snippet readonlyControl(field, id)}
  <input {id} type="text" readonly value={readonlyText(field)}
    data-k={field.key} data-type={field.type} data-readonly="true">
{/snippet}

{#snippet rowField(cells)}
  <!-- Несколько простых полей в одну строку (row). На узком экране переносятся. -->
  <div class="f plg-row">
    <div class="plg-cells">
      {#each cells as field (field.key)}
        {@const id = "pl-setting-" + field.key}
        <div class="plg-cell" class:plg-bool={field.type === "bool"}>
          {#if field.readonly}
            <label for={id}>{field.label || field.key}</label>
            {@render readonlyControl(field, id)}
          {:else if field.type === "bool"}
            <span class="pl-ctl pl-bool plg-check-row">
              <label class="plg-check"><input {id} type="checkbox" data-k={field.key} data-type={field.type} bind:checked={draft[field.key]}>{field.label || field.key}{neededFor(field, conditions) ? " *" : ""}</label>
              {@render resetButton(field)}
            </span>
          {:else if canReset(field)}
            <label for={id}>{field.label || field.key}{neededFor(field, conditions) ? " *" : ""}</label>
            <span class="ctl pl-ctl" class:pl-range={isRangeField(field)}>
              {@render fieldControl(field, id)}
              {@render resetButton(field)}
            </span>
          {:else}
            <label for={id}>{field.label || field.key}{neededFor(field, conditions) ? " *" : ""}</label>
            {@render fieldControl(field, id)}
          {/if}
        </div>
      {/each}
    </div>
    {#each cells as field (field.key)}{@render hint(field, "muted")}{/each}
  </div>
{/snippet}

{#snippet inlineField(field)}
  {@const id = "pl-setting-" + field.key}
  <div class="f" class:wide={field.type === "textarea" || isCollection(field.type)}>
    <label for={id}>{field.label || field.key}{field.readonly ? "" : neededFor(field, conditions) ? " *" : ""}</label>
    {#if field.readonly}
      {@render readonlyControl(field, id)}
    {:else if field.type === "bool"}
      {#if canReset(field)}
        <span class="ctl pl-ctl">
          <SettingSelect {id} label={field.label || field.key} value={!!draft[field.key]}
            onchange={(next) => { draft[field.key] = next; }} />
          {@render resetButton(field)}
        </span>
      {:else}
        <SettingSelect {id} label={field.label || field.key} value={!!draft[field.key]}
          onchange={(next) => { draft[field.key] = next; }} />
      {/if}
    {:else if isCollection(field.type)}
      {#if canReset(field)}
        <div class="pl-ctl pl-col-ctl">
          {#key revisions[field.key]}
            <PluginCollection {field} value={draft[field.key] || []} idPrefix={id}
              onchange={(next) => { draft[field.key] = next; }} />
          {/key}
          {@render resetButton(field)}
        </div>
      {:else}
        <PluginCollection {field} value={draft[field.key] || []} idPrefix={id}
          onchange={(next) => { draft[field.key] = next; }} />
      {/if}
    {:else if canReset(field)}
      <span class="ctl pl-ctl" class:pl-range={isRangeField(field)}>
        {@render fieldControl(field, id)}
        {@render resetButton(field)}
      </span>
    {:else}
      {@render fieldControl(field, id)}
    {/if}
    {@render hint(field)}
  </div>
{/snippet}

{#snippet dialogField(field)}
  {@const value = installed.values?.[field.key]}
  {@const id = "pl-setting-" + field.key}
  {#snippet label()}
    {field.label || field.key}{field.readonly ? "" : neededFor(field, conditions) ? " *" : ""}
  {/snippet}
  {#if field.readonly}
    <div class="f">
      <label for={id}>{@render label()}</label>
      {@render readonlyControl(field, id)}
      {@render hint(field, "muted")}
    </div>
  {:else if field.type === "bool"}
    <div class="f">
      {#if canReset(field)}
        <div class="pl-ctl pl-bool">
          <label class="sw"><input type="checkbox" data-k={field.key} data-type={field.type} bind:checked={draft[field.key]}><span class="tr"></span>{@render label()}</label>
          {@render resetButton(field)}
        </div>
      {:else}
        <label class="sw"><input type="checkbox" data-k={field.key} data-type={field.type} bind:checked={draft[field.key]}><span class="tr"></span>{@render label()}</label>
      {/if}
      {@render hint(field, "muted")}
    </div>
  {:else if isCollection(field.type)}
    <div class="f wide">
      <label for={id}>{@render label()}</label>
      {#if canReset(field)}
        <div class="pl-ctl pl-col-ctl">
          {#key revisions[field.key]}
            <PluginCollection {field} value={draft[field.key] || []} idPrefix={id}
              onchange={(next) => { draft[field.key] = next; }} />
          {/key}
          {@render resetButton(field)}
        </div>
      {:else}
        <PluginCollection {field} value={draft[field.key] || []} idPrefix={id}
          onchange={(next) => { draft[field.key] = next; }} />
      {/if}
      {@render hint(field, "muted")}
    </div>
  {:else}
    <div class="f">
      <label for={id}>{@render label()}</label>
      {#if field.type === "password"}
        <div class="row">
          <input {id} type={shown[field.key] ? "text" : "password"} autocomplete="off" autocorrect="off" autocapitalize="off" spellcheck="false"
            data-k={field.key} data-type={field.type}
            placeholder={value ? `задан ${value} — оставьте пустым, чтобы не менять` : "вставьте токен или ключ"} bind:value={draft[field.key]}>
          <button class="btn sm ghost" type="button" onclick={() => { shown[field.key] = !shown[field.key]; }}>
            {shown[field.key] ? "Скрыть" : "Показать"}
          </button>
        </div>
      {:else if canReset(field)}
        <div class="pl-ctl" class:pl-range={isRangeField(field)}>
          {@render fieldControl(field, id)}
          {@render resetButton(field)}
        </div>
      {:else}
        {@render fieldControl(field, id)}
      {/if}
      {@render hint(field, "muted")}
    </div>
  {/if}
{/snippet}

{#if inline}
  {#if visible.length}
    <section class="sec">
      <div class="sec-h"><h2>Настройки</h2></div>
      <div class="sec-b">
        {#if live.error}<p class="note bad" role="status">{live.error}</p>{/if}
        {#each settingRows(topFields) as item (item.key)}
          {#if item.row}
            {@render rowField(item.fields)}
          {:else}
            {@const field = item.fields[0]}
            {@render inlineField(field)}
            {#if installed?.id === "youtube" && installed.enabled && field.key === "uncensored_enabled" && draft[field.key]}
              <YouTubeReplacements />
            {/if}
          {/if}
        {/each}
        {#each sectionGroups as group (group.name)}
          <details class="plg-spoiler">
            <summary>{group.name} ({group.fields.length})</summary>
            <div class="sec-b plg-spoiler-body">
              {#each settingRows(group.fields) as item (item.key)}
                {#if item.row}{@render rowField(item.fields)}{:else}{@render inlineField(item.fields[0])}{/if}
              {/each}
            </div>
          </details>
        {/each}
        {#if Object.keys(changes).length}
          <div class="f">
            <label for="pl-save">Есть несохранённые изменения</label>
            <button id="pl-save" class="btn primary save" type="button" data-pl-save={installed.id} disabled={saving} onclick={save}>Сохранить</button>
          </div>
        {/if}
      </div>
    </section>
  {/if}
  {#if training !== undefined && training}
    <section class="sec">
      <div class="sec-h"><h2>Обучение</h2></div>
      <div class="sec-b">
        <div class="f"><label for="pl-training">Записи и дообучение</label><a id="pl-training" class="btn" href="/training">Открыть</a></div>
      </div>
    </section>
  {/if}
  {#if installed.running && installed.actions?.length}
    <section class="sec">
      <div class="sec-h"><h2>Действия</h2></div>
      <div class="sec-b svc-inline">
        {#key installed.id + ":" + installed.version}
          <CardActions id={installed.id} actions={installed.actions} dynamic={installed.provides?.includes("panel_state")} settings={installed.values} onDone={live.refresh} />
        {/key}
      </div>
    </section>
  {/if}
{:else if !installed}
  <p class="cn-about">{plugin.description || "Без описания"}</p>
  {@render details()}
  <div class="row cn-foot"><span class="spacer"></span>
    <button class="btn primary" type="button" data-pl-install={plugin.repo} data-id={plugin.id} data-official={plugin.official ? 1 : ""}
      disabled={installing} onclick={install}>
      {#if installing}<span class="spin"></span>Ставлю…{:else}{@html icon("plus")}Установить{/if}
    </button>
  </div>
{:else}
  <p class="cn-about">{training !== undefined ? "Меняет фразу активации или дообучает «Джарвис» по вашим записям." : plugin.description || ""}</p>
  {#if visible.length}
    <div class="cn-body plg-form">
      {#each settingRows(topFields) as item (item.key)}
        {#if item.row}{@render rowField(item.fields)}{:else}{@render dialogField(item.fields[0])}{/if}
      {/each}
      {#each sectionGroups as group (group.name)}
        <details>
          <summary>{group.name} ({group.fields.length})</summary>
          <div class="inner">
            {#each settingRows(group.fields) as item (item.key)}
              {#if item.row}{@render rowField(item.fields)}{:else}{@render dialogField(item.fields[0])}{/if}
            {/each}
          </div>
        </details>
      {/each}
    </div>
    <div class="row"><span class="spacer"></span><button class="btn primary save" type="button"
      data-pl-save={installed.id} disabled={saving || !Object.keys(changes).length} onclick={save}>Сохранить</button></div>
  {/if}
  {#if live.error}<p class="note bad" role="status">{live.error}</p>{/if}
  {#if services.length}
    <div class="cx-links">
      <b>{services.length > 1 ? "Входы и ключи этого плагина" : "Вход и настройки"}</b>
      {#each services as service (service.id)}
        <button class="cx-link" type="button" data-goto={"svc:" + service.id} onclick={() => openRelatedService(service.id)}>
          <span class="char-av cn-av">{#if service.icon}{@html icon(service.icon)}{:else}{service.mono}{/if}</span>
          <span>{guidedYandex && !service.on ? "Подключить Яндекс Музыку" : service.name}<small>{service.state}</small></span>{@html icon("right")}
        </button>
      {/each}
    </div>
  {:else if training !== undefined}
    {#if training}<div><a class="btn primary" href="/plugins/training">Открыть обучение</a></div>{/if}
  {:else if !guidedYandex && !fields.length && !installed.actions?.length}
    <p class="note">У этого плагина нет настроек: он просто работает. Выключить или удалить его можно ниже.</p>
  {/if}
  {#if !guidedYandex && installed.running && installed.actions?.length}
    {#key installed.id + ":" + installed.version}
      <CardActions id={installed.id} actions={installed.actions} dynamic={installed.provides?.includes("panel_state")} settings={installed.values} onDone={live.refresh} />
    {/key}
  {/if}
  <div class="cx-plug">
    <div class="cx-plug-h">
      <span class="cx-plug-n">{@html icon("puzzle")}<b>О плагине</b></span>
      <div class="plg-state"><SettingSelect label="Состояние плагина" value={!!installed.enabled} disabled={toggling} onchange={toggle} /></div>
    </div>
    {@render details()}
    {#if installed.error}<p class="note bad">{installed.error}</p>
    {:else if installed.status && installed.enabled}<p class="note">{installed.status}</p>{/if}
    {#if !inline && plHasUpdate(installed, update)}
      {#key installed.id + installed.version}<PluginNotes id={installed.id} source={plSourceUrl(plugin)} />{/key}
    {/if}
    <div class="row">
      {#if plHasUpdate(installed, update)}
        <button class="btn sm" type="button" data-pl-update={installed.id} onclick={(event) => updateConnectionPlugin(installed.id, event.currentTarget)}>Обновить до {update.version || update.release_tag}</button>
      {/if}
      <span class="spacer"></span>
      <button class="btn sm ghost danger" type="button" data-pl-del={installed.id} onclick={(event) => removeConnectionPlugin(installed.id, event.currentTarget)}>Удалить плагин</button>
    </div>
  </div>
{/if}

<style>
  :global(#view.settings-list) .sec-b > details.plg-spoiler {
    padding-block: 0;
  }
  details.plg-spoiler > summary {
    width: 100%;
    padding-block: 13px;
    font-size: 14px;
    font-weight: 520;
    color: var(--fg);
  }
  details.plg-spoiler[open] > summary {
    margin-bottom: 0;
  }
  .plg-spoiler-body {
    border-top: var(--pref-line, 1px solid var(--line));
    max-width: none;
    padding: 0;
  }
  .plg-state {
    width: 8.5rem;
    max-width: 100%;
  }
  /* Поля строки делят ширину, галочка занимает сколько нужно. Не влезли — переносятся. */
  .plg-cells {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: 10px 12px;
  }
  .plg-cell {
    display: grid;
    gap: 6px;
    flex: 1 1 140px;
    min-width: 0;
  }
  .plg-cell.plg-bool {
    flex: 0 1 auto;
  }
  .plg-cell > label {
    color: var(--fg2);
    font-size: 13px;
  }
  .plg-cell > .plg-check,
  .plg-check-row {
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 36px;
    color: var(--fg);
    font-size: 14px;
    cursor: pointer;
  }
  .plg-check-row .plg-check {
    cursor: pointer;
  }
  .plg-check input {
    width: 18px;
    height: 18px;
    margin: 0;
    accent-color: var(--acc-ink);
  }
  .pl-ctl {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .pl-ctl > :global(:not(button)) {
    flex: 1 1 auto;
    min-width: 0;
  }
  .pl-ctl > :global(input),
  .pl-ctl > :global(select),
  .pl-ctl > :global(textarea) {
    width: auto;
  }
  .pl-ctl > :global(.ctl.rng) {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .pl-ctl > :global(.ctl.rng) > :global(.jelly) {
    flex: 1 1 0;
    min-width: 0;
  }
  .pl-col-ctl {
    align-items: flex-start;
  }
  .pl-bool {
    justify-content: space-between;
  }
  .pl-bool > :global(.sw) {
    flex: 0 1 auto;
  }
  .pl-reset {
    flex: none;
    width: 28px;
    min-width: 28px;
    height: 28px;
    padding: 0;
    font-size: 15px;
    line-height: 1;
  }
  .pl-reset:disabled {
    opacity: 0.45;
    cursor: default;
  }
  :global(#view.settings-list) .sec-b > .f > .pl-ctl.pl-range {
    width: var(--pref-ctl, 280px);
    flex-wrap: nowrap;
    justify-content: flex-end;
  }
  :global(#view.settings-list) .sec-b > .f > .pl-ctl > .pl-reset {
    min-height: 28px;
    width: 28px;
    padding: 0;
  }
</style>
