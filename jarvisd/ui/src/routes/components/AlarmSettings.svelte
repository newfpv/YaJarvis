<script module>
  const MINUTES = [5, 10, 15, 20, 30, 45, 60].map((n) => [n, `за ${n} мин`]);
  // Ворота, гараж и замок в списке не появляются; ядро проверяет это же перед выполнением.
  const GATE = /gate|garage|ворот|гараж|калитк|замок/i;
  const nameOf = (e) => e.attributes?.friendly_name || e.entity_id;

  function fits(e) {
    const domain = e.entity_id.split(".")[0];
    if (!["cover", "light", "switch", "input_boolean"].includes(domain)) return false;
    if (domain === "cover" && ["garage", "gate", "door"].includes(e.attributes?.device_class)) return false;
    return domain === "light" || !GATE.test(`${e.entity_id} ${nameOf(e)}`);
  }

  function provider(id) {
    return id === "youtube" ? "YouTube" : id === "yandex-music" ? "Яндекс Музыка" : id || "Ссылка";
  }
</script>

<script>
  // Общие настройки будильников: мелодия, повтор, свет заранее и сводка после.
  import SettingSelect from "#components/SettingSelect.svelte";
  import { onMount } from "svelte";
  import { ask } from "#helpers/ask.js";
  import { api, icon, plural, toast, upload } from "#helpers/core.js";

  let { settings, pending, saveToggle, sound, providers, onChange } = $props();

  let picker;
  let testTimer;
  let busy = $state(false);
  let testing = $state(false);
  let chosen = $state("");
  let draft = $state(null);
  let opened = $state(false);
  let query = $state("");
  let found = $state.raw(null);
  let configured = $state(true);

  let saved = $derived(sound.stream_url ? "link" : sound.custom ? "file" : "default");
  let mode = $derived(chosen || saved);
  let url = $derived(draft ?? sound.stream_url ?? "");
  let urlChanged = $derived(!!url.trim() && url.trim() !== (sound.stream_url || ""));
  let soundText = $derived(
    saved === "link" ? provider(sound.stream_provider) + (sound.stream_available === false ? ": плагин выключен, прозвучит стандартная" : "")
      : saved === "file" ? sound.name : "Если у будильника нет своей");
  let sources = $derived([["default", "Стандартная"], ["file", "Свой файл"],
    ...(providers.length || mode === "link" ? [["link", "Ссылка"]] : [])]);

  let prep = $derived({ minutes: 15, devices: [], summary: false, ...settings.alarm_prep });
  let prepBusy = $derived(pending.has("alarm_prep"));
  let shown = $derived((found || []).filter((e) => nameOf(e).toLowerCase().includes(query.trim().toLowerCase())));

  onMount(() => () => clearTimeout(testTimer));

  async function run(action, done) {
    if (busy) return;
    busy = true;
    try {
      await action();
      if (done) { chosen = ""; draft = null; await onChange(); toast(done); }
    } catch (error) { toast(error.message, true); }
    finally { busy = false; }
  }

  async function choose(next) {
    if (next !== "default" || saved === "default") { chosen = next; if (next === "file" && saved !== "file") picker.click(); return; }
    if (await ask("Вернуть стандартную мелодию будильника?")) void run(() => api("DELETE", "/api/timers/alarm-sound"), "Возвращена стандартная мелодия");
  }

  function pick(event) {
    const file = event.currentTarget.files?.[0];
    event.currentTarget.value = "";
    if (!file) return;
    if (file.size > 8 * 1024 * 1024) { toast("Файл больше 8 МБ: выберите покороче или сожмите в MP3", true); return; }
    void run(() => upload("POST", "/api/timers/alarm-sound?name=" + encodeURIComponent(file.name), file), "Мелодия сохранена");
  }

  const saveUrl = () => run(() => api("PUT", "/api/timers/alarm-sound", { stream_url: url.trim() }), "Мелодия сохранена");

  const test = () => run(async () => {
    const body = testing ? { stream_url: "" } : mode === "link" ? { stream_url: url.trim() } : undefined;
    const res = await api("POST", "/api/timers/alarm-sound/test", body);
    testing = !!res?.playing;
    clearTimeout(testTimer);
    if (testing) testTimer = setTimeout(() => testing = false, 10500);
  });

  const savePrep = (patch) => saveToggle("alarm_prep", { ...prep, ...patch });

  async function expand() {
    opened = !opened;
    if (!opened || found) return;
    try {
      const data = await api("GET", "/api/home-assistant");
      configured = data.configured;
      // Отмеченные — первыми, чтобы их не искать.
      const on = (e) => Number(prep.devices.includes(e.entity_id));
      found = (data.entities || []).filter(fits).sort((a, b) => on(b) - on(a) || nameOf(a).localeCompare(nameOf(b), "ru"));
    } catch (error) {
      opened = false;
      toast(error.message, true);
    }
  }
</script>

<section aria-label="Настройки будильников">
  <h3>Для всех будильников</h3>
  <div class="rows">
    <div class="row">
      <span class="ic-wrap">{@html icon("music")}</span>
      <span class="what">Мелодия<small title={soundText}>{soundText}</small></span>
      <button type="button" class="play" disabled={busy || (mode === "link" && !url.trim()) || (mode === "file" && saved !== "file")}
        aria-label={testing ? "Остановить" : "Послушать мелодию"} title={testing ? "Остановить" : "Послушать"} onclick={test}>{@html icon(testing ? "pause" : "play")}</button>
      <SettingSelect id="alarm-default-mode" label="Мелодия по умолчанию" value={mode} options={sources} disabled={busy} onchange={choose} />
    </div>
    {#if mode === "file"}
      <div class="row sub">
        <button type="button" class="link" disabled={busy} onclick={() => picker.click()}>{@html icon("upload")}{saved === "file" ? "Заменить файл" : "Выбрать файл"}</button>
        <small>MP3, WAV или Ogg до 8 МБ</small>
      </div>
    {:else if mode === "link"}
      <form class="row sub" onsubmit={(e) => { e.preventDefault(); void saveUrl(); }}>
        <input id="alarm-default-stream-url" type="url" required placeholder="https://music.yandex.ru/… или youtube.com/…"
          aria-label="Ссылка на трек или плейлист" value={url} oninput={(e) => draft = e.currentTarget.value}>
        {#if urlChanged}<button class="link" disabled={busy}>Сохранить</button>{/if}
      </form>
    {/if}
    <input type="file" hidden bind:this={picker} accept=".mp3,.wav,.ogg,.opus,audio/mpeg,audio/wav,audio/x-wav,audio/ogg,audio/opus" onchange={pick}>

    <div class="row">
      <span class="ic-wrap">{@html icon("mic")}</span>
      <span class="what">Выключать только кнопкой<small>Для новых, поставленных голосом</small></span>
      <SettingSelect id="alarm-button-only" label="Выключать только кнопкой" value={!!settings.alarm_button_only}
        disabled={pending.has("alarm_button_only")} onchange={(next) => saveToggle("alarm_button_only", next)} />
    </div>
    <div class="row">
      <span class="ic-wrap">{@html icon("repeat")}</span>
      <span class="what">Повторять, если не выключили<small>Ещё три раза через 5 минут. Опоздавший на полчаса не звонит, а сообщает о пропуске</small></span>
      <SettingSelect id="alarm-repeat" label="Повторять, если не выключили" value={!!settings.alarm_repeat}
        disabled={pending.has("alarm_repeat")} onchange={(next) => saveToggle("alarm_repeat", next)} />
    </div>
    <div class="row">
      <span class="ic-wrap">{@html icon("repeat")}</span>
      <span class="what">Повторять напоминание<small>Второй раз через 5 секунд, если вы не остановили</small></span>
      <SettingSelect id="reminder-repeat" label="Повторять напоминание" value={settings.reminder_repeat !== false}
        disabled={pending.has("reminder_repeat")} onchange={(next) => saveToggle("reminder_repeat", next)} />
    </div>
    <button type="button" class="row" aria-expanded={opened} onclick={expand}>
      <span class="ic-wrap">{@html icon("sun")}</span>
      <span class="what">Свет и шторы заранее<small>{prep.devices.length
        ? `${prep.devices.length} ${plural(prep.devices.length, "устройство", "устройства", "устройств")} за ${prep.minutes} мин` : "Выключено"}</small></span>
      <span class="chevron">{@html icon("down")}</span>
    </button>
    {#if opened}
      <div class="prep">
        {#if !found}
          <p>Загружаю устройства…</p>
        {:else if !found.length}
          <p>{configured ? "Подходящих устройств в Home Assistant нет." : "Появится после подключения Home Assistant."}</p>
        {:else}
          <div class="tools">
            <input type="text" placeholder="Найти устройство" aria-label="Найти устройство" bind:value={query}>
            <SettingSelect id="prep-minutes" label="За сколько включить" value={prep.minutes} options={MINUTES} disabled={prepBusy}
              onchange={(minutes) => savePrep({ minutes })} />
          </div>
          <div class="devices">
            {#each shown as e (e.entity_id)}
              <label>
                <input type="checkbox" checked={prep.devices.includes(e.entity_id)} disabled={prepBusy}
                  onchange={(event) => savePrep({ devices: event.currentTarget.checked ? [...prep.devices, e.entity_id] : prep.devices.filter((d) => d !== e.entity_id) })}>
                <span>{nameOf(e)}</span>
              </label>
            {:else}<p>Ничего не нашлось.</p>{/each}
          </div>
        {/if}
      </div>
    {/if}
    <div class="row">
      <span class="ic-wrap">{@html icon("voice")}</span>
      <span class="what">Сводка после выключения<small>Время, погода и напоминания на сегодня</small></span>
      <SettingSelect id="prep-summary" label="Сводка после выключения" value={prep.summary} disabled={prepBusy}
        onchange={(summary) => savePrep({ summary })} />
    </div>
    <div class="row sub">
      <small>Музыка, фразы и любые устройства до и после будильника — в <a href="/home-assistant">сценариях умного дома</a>. Если включить и то и другое, сработают оба.</small>
    </div>
  </div>
</section>

<style>
  h3 {margin:0 0 8px 4px;color:var(--fg2);font:650 13px/1.4 var(--sans)}
  .rows {display:grid;grid-template-columns:minmax(0,1fr);border-radius:18px;background:var(--bg);box-shadow:inset 0 0 0 1px var(--line);overflow:hidden}
  .row {display:flex;align-items:center;gap:12px;min-width:0;min-height:56px;margin:0;padding:8px 12px 8px 14px}
  .rows > :is(.row,.prep) + .row:not(.sub), .rows > input + .row {border-top:1px solid var(--soft-line)}
  button.row {width:100%;border:0;border-radius:0;background:none;color:var(--fg);text-align:left;cursor:pointer}
  .rows > button.row {border-top:1px solid var(--soft-line)}
  button.row:hover {background:color-mix(in srgb,var(--fg) 3%,transparent)}
  .row.sub {min-height:0;padding-top:0;padding-left:54px;gap:8px;flex-wrap:wrap}
  .row.sub small {color:var(--fg3);font-size:12px}
  .ic-wrap {display:grid;place-items:center;flex:none;width:28px;height:28px;border-radius:9px;background:var(--acc-soft);color:var(--acc-ink)}
  .ic-wrap :global(.ic) {width:15px;height:15px}
  .what {flex:1;min-width:0;display:grid;font:600 14px/1.35 var(--sans)}
  .what small {color:var(--fg2);font:500 12px/1.4 var(--sans);overflow-wrap:anywhere}
  .row :global(select) {flex:none;width:auto;max-width:46%;height:36px;min-height:36px;font-size:13px}
  .row :global(.sw) {flex:none}
  .play {
    display:grid;place-items:center;flex:none;width:36px;height:36px;padding:0;border:0;border-radius:50%;
    background:var(--acc-soft);color:var(--acc-ink);cursor:pointer;
  }
  .play :global(.ic) {width:14px;height:14px}
  .link {
    display:inline-flex;align-items:center;gap:6px;min-height:36px;padding:0 12px;border:0;border-radius:10px;
    background:var(--raise);color:var(--ink2);font:600 13px var(--sans);cursor:pointer;
  }
  .link:hover {background:var(--raise2)}
  .link :global(.ic) {width:14px;height:14px}
  .row.sub input {flex:1 1 180px;min-width:0;height:36px;font-size:13px;background:var(--card)}
  .chevron {display:grid;flex:none;color:var(--fg3);transition:transform .15s}
  .chevron :global(.ic) {width:16px;height:16px}
  [aria-expanded=true] .chevron {transform:rotate(180deg)}
  .prep {display:grid;gap:8px;padding:0 12px 12px 14px}
  .prep p {margin:0;padding:4px 0;color:var(--fg2);font-size:13px}
  .tools {display:flex;gap:8px}
  .tools input {flex:1;min-width:0;height:36px;font-size:13px;background:var(--card)}
  .tools :global(select) {flex:none;width:auto;height:36px;font-size:13px}
  .devices {display:grid;max-height:216px;overflow:auto;overscroll-behavior:contain;scrollbar-width:thin}
  .devices label {display:flex;align-items:center;gap:10px;min-height:36px;color:var(--ink2);font:500 13.5px/1.35 var(--sans);cursor:pointer}
  .devices input {flex:none;width:17px;height:17px;margin:0;accent-color:var(--acc)}
  .devices span {min-width:0;overflow-wrap:anywhere}
  button:disabled {opacity:.55;cursor:default}
  button:focus-visible {outline-offset:-2px}
  @media(max-width:390px) {
    .row {gap:10px;padding-inline:10px}
    .row.sub {padding-left:48px}
    .prep {padding-inline:10px}
  }
</style>
