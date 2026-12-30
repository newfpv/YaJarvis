<script>
  import { onMount } from "svelte";
  import { ask } from "#helpers/ask.js";
  import { api, toast } from "#helpers/core.js";
  import { askLeave, trackDraft } from "#helpers/drafts.js";
  import { svg } from "../model.js";
  import { ACTIONS, PROPS, ago, isPowered } from "./home.js";

  let { data, reload } = $props();

  const DAYS = ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"];
  const TRIGGERS = { phrase: "Фраза", time: "Время", button: "Кнопка", device: "Датчик или устройство", alarm: "Будильник", double_tap: "Двойное касание" };
  const ACTION_TYPES = { device: "Устройства", ha: "Устройства Home Assistant", say: "Сказать", music: "Включить музыку", music_control: "Управлять музыкой", command: "Команда дома", plugin: "Команда плагина", delay: "Пауза", volume: "Громкость", scenario: "Другой сценарий" };
  const OPS = { eq: "равно", ne: "не равно", gt: "больше", lt: "меньше", changed: "изменилось" };
  // Подписи булевых состояний датчиков: дверь «открыто/закрыто», движение «движение/тихо».
  const BOOL_LABELS = {
    contact_open: ["открыто", "закрыто"],
    motion: ["движение", "тихо"],
    leak: ["протечка", "сухо"],
    smoke: ["дым", "чисто"],
    gas: ["газ", "чисто"],
    vibration: ["вибрация", "тихо"],
  };
  const boolText = (property, value) => BOOL_LABELS[property]?.[value ? 0 : 1] ?? String(value);
  const MUSIC = ["пауза", "продолжи", "стоп", "следующее", "включи похожее"];

  let commandPlugins = $derived(data.command_plugins || []);
  let scenarios = $derived(data.scenarios || []);
  let devices = $derived(data.devices || []);
  let powered = $derived(devices.filter(isPowered));
  let buttons = $derived(devices.filter((d) => d.kind === "button"));
  let draft = $state(null);
  let origin = "";
  const changed = () => Boolean(draft) && JSON.stringify(draft) !== origin;
  onMount(() => trackDraft(changed, (url) => url.pathname === "/home-assistant"));

  function open(scenario) {
    for (const t of scenario.triggers || []) if (t.type === "device" && t.for == null) t.for = 0;
    origin = JSON.stringify(scenario);
    draft = scenario;
  }

  async function cancel() {
    if (!changed() || await askLeave()) draft = null;
  }
  let saving = $state(false);
  let trying = $state(false);
  let haQuery = $state("");
  let haEntities = $state.raw([]);

  // Что из Home Assistant можно включить или выключить сценарием. Замки — нет.
  const HA_DOMAINS = ["light", "switch", "input_boolean", "fan", "humidifier", "media_player", "climate", "cover", "vacuum", "scene", "script"];
  const domainOf = (id) => id.split(".")[0];

  onMount(async () => {
    try {
      const panel = await api("GET", "/api/home-assistant/panel");
      haEntities = (panel.entities || [])
        .filter((e) => HA_DOMAINS.includes(domainOf(e.entity_id)) && !e.excluded)
        .sort((a, b) => (a.area || "").localeCompare(b.area || "", "ru") || (a.name || "").localeCompare(b.name || "", "ru"));
    } catch { /* не подключён — действие просто не предлагаем */ }
  });

  function haShown(chosen) {
    const q = haQuery.trim().toLowerCase();
    return haEntities.filter((e) => !q || chosen.includes(e.entity_id) || `${e.name} ${e.area || ""}`.toLowerCase().includes(q));
  }

  // Отмеченные, которых сервер сейчас не отдаёт: показываем, чтобы их можно было снять.
  const haGone = (chosen) => chosen.filter((id) => !haEntities.some((e) => e.entity_id === id));

  async function tryAction(a) {
    trying = true;
    try {
      await api("POST", "/api/home/scenarios/try", a);
      toast("Выполнено");
    } catch (e) {
      toast(e.message, true);
    } finally {
      trying = false;
    }
  }

  const blank = () => ({ id: "", name: "", enabled: true, triggers: [{ type: "phrase", phrases: [""] }], conditions: [], actions: [], reply: "" });

  function edit(s) {
    open(JSON.parse(JSON.stringify(s || blank())));
  }

  function fromTemplate(t) {
    const s = { ...blank(), ...JSON.parse(JSON.stringify(t)) };
    for (const a of s.actions) if (a.type === "device" && !a.devices.length) a.devices = powered.filter((d) => d.kind === "light").map((d) => d.id);
    // Своих ламп нет — в заготовке появятся устройства Home Assistant, отметить останется вручную.
    if (!powered.length && haEntities.length) s.actions = s.actions.map((a) => a.type === "device" ? { type: "ha", entities: [], command: a.command } : a);
    open(s);
  }

  function newTrigger(type) {
    if (type === "phrase") return { type, phrases: [""] };
    if (type === "time") return { type, at: "07:30", days: [] };
    if (type === "button") return { type, device: buttons[0]?.id || "", action: "" };
    if (type === "alarm") return { type, when: "before", minutes: 10 };
    if (type === "double_tap") return { type };
    const d = devices[0];
    const property = d ? propsOf(d.id)[0] : "on";
    const cur = d?.state?.[property];
    const value = typeof cur === "boolean" || typeof cur === "number" ? cur : true;
    return { type: "device", device: d?.id || "", property, op: "eq", value, for: 0 };
  }

  // Сменили устройство в триггере — свойство из старого списка сбрасываем на доступное.
  function setTriggerDevice(t, id) {
    t.device = id;
    const props = propsOf(id);
    if (!props.includes(t.property)) {
      t.property = props[0];
      const cur = devices.find((d) => d.id === id)?.state?.[t.property];
      t.value = typeof cur === "boolean" || typeof cur === "number" ? cur : true;
    }
  }

  function newAction(type) {
    if (type === "device") return { type, devices: [], command: { on: true } };
    if (type === "ha") return { type, entities: [], command: { on: true } };
    if (type === "delay") return { type, seconds: 5 };
    if (type === "volume") return { type, level: 5 };
    if (type === "music_control") return { type, command: "пауза" };
    if (type === "scenario") return { type, id: scenarios.find((s) => s.id !== draft.id)?.id || "" };
    if (type === "plugin") return { type, id: commandPlugins[0]?.id || "", text: "" };
    if (type === "say") return { type, text: "" };
    if (type === "music") return { type, query: "" };
    return { type: "command", text: "" };
  }

  function cmdMode(c) {
    if (c.toggle) return "toggle";
    if (c.color) return "color";
    if (c.temperature_k) return "temp";
    if (c.brightness != null) return "brightness";
    return c.on === false ? "off" : "on";
  }

  function setMode(a, mode) {
    a.command = mode === "off" ? { on: false } : mode === "toggle" ? { toggle: true } : mode === "brightness" ? { on: true, brightness: 50 }
      : mode === "temp" ? { on: true, temperature_k: 2700 } : mode === "color" ? { on: true, color: "#ff7a00" } : { on: true };
  }

  function propsOf(id) {
    const d = devices.find((x) => x.id === id);
    const keys = Object.keys(d?.state || {}).filter((k) => k in PROPS);
    return keys.length ? keys : ["on"];
  }

  async function save() {
    saving = true;
    try {
      const s = JSON.parse(JSON.stringify(draft));
      for (const t of s.triggers) if (t.type === "phrase") t.phrases = t.phrases.flatMap((p) => p.split("\n")).map((p) => p.trim()).filter(Boolean);
      for (const t of s.triggers) if (t.type === "device" && typeof t.value === "string" && t.value !== "" && !Number.isNaN(Number(t.value))) t.value = Number(t.value);
      for (const t of s.triggers) if (t.type === "device") { const n = Number(t.for); t.for = Number.isFinite(n) && n > 0 ? n : 0; }
      for (const t of s.triggers) if (t.type === "alarm") { const n = Math.round(Number(t.minutes)); t.minutes = t.when === "before" && Number.isFinite(n) ? Math.min(60, Math.max(1, n)) : 0; }
      await api("POST", "/api/home/scenarios", s);
      draft = null;
      await reload();
      toast("Сценарий сохранён");
    } catch (e) {
      toast(e.message, true);
    } finally {
      saving = false;
    }
  }

  async function run(s) {
    try {
      await api("POST", `/api/home/scenarios/${s.id}/run`);
      toast(`«${s.name}» запущен`);
      setTimeout(reload, 800);
    } catch (e) {
      toast(e.message, true);
    }
  }

  async function toggle(s) {
    try {
      await api("POST", "/api/home/scenarios", { ...s, enabled: !s.enabled });
      await reload();
    } catch (e) {
      toast(e.message, true);
    }
  }

  async function remove(s) {
    if (!await ask(`Удалить сценарий «${s.name}»?`)) return;
    try {
      await api("DELETE", `/api/home/scenarios/${s.id}`);
      draft = null;
      await reload();
    } catch (e) {
      toast(e.message, true);
    }
  }

  function when(s) {
    return s.triggers.map((t) => {
      if (t.type === "phrase") return t.phrases.map((p) => `«${p}»`).join(", ");
      if (t.type === "time") return `в ${t.at}${t.days?.length ? " · " + t.days.map((d) => DAYS[d - 1]).join(", ") : ""}`;
      if (t.type === "button") return `${devices.find((d) => d.id === t.device)?.name || "кнопка"}: ${(ACTIONS[t.action] || t.action).toLowerCase()}`;
      if (t.type === "alarm") return t.when === "before" ? `за ${t.minutes} мин до будильника` : "после будильника";
      if (t.type === "double_tap") return "двойное касание";
      const hold = t.for > 0 ? ` ${Math.round(t.for)} с подряд` : "";
      return `${devices.find((d) => d.id === t.device)?.name || "устройство"}: ${(PROPS[t.property] || t.property).toLowerCase()} ${OPS[t.op] || ""} ${t.op === "changed" ? "" : boolText(t.property, t.value)}${hold}`;
    }).join(" или ") || "только вручную";
  }
</script>

{#snippet commandRow(a)}
  <div class="row">
    <select value={cmdMode(a.command)} onchange={(e) => setMode(a, e.currentTarget.value)}>
      <option value="on">Включить</option><option value="off">Выключить</option><option value="toggle">Переключить</option>
      <option value="brightness">Яркость</option><option value="temp">Белый свет</option><option value="color">Цвет</option>
    </select>
    {#if cmdMode(a.command) === "brightness"}
      <input type="number" min="1" max="100" class="num" bind:value={a.command.brightness}> %
    {:else if cmdMode(a.command) === "temp"}
      <select bind:value={a.command.temperature_k}><option value={2700}>Тёплый</option><option value={4000}>Нейтральный</option><option value={6500}>Холодный</option></select>
    {:else if cmdMode(a.command) === "color"}
      <input type="color" bind:value={a.command.color} aria-label="Цвет">
    {/if}
  </div>
{/snippet}

{#if !draft}
  <div class="bar">
    <p class="lead"><b>На колонке</b> — работают без Home Assistant и интернета.</p>
    <button type="button" class="btn sm" onclick={() => edit(null)}>{@html svg("plus", "ti")} Новый сценарий</button>
  </div>

  {#if scenarios.length === 0}
    <div class="tpl">
      <span class="lead">Готовые:</span>
      {#each data.templates || [] as t (t.name)}
        <button type="button" class="btn ghost sm" onclick={() => fromTemplate(t)}>{t.name}</button>
      {/each}
    </div>
  {:else}
    <div class="list">
      {#each scenarios as s (s.id)}
        <div class="sc" class:off={!s.enabled}>
          <button type="button" class="hit" aria-label={"Изменить: " + s.name} onclick={() => edit(s)}></button>
          <div class="sc-b">
            <b>{s.name}</b>
            <span>{when(s)}</span>
            {#if s.last_run}<small>Запускался {ago(s.last_run)}</small>{/if}
          </div>
          <div class="sc-a">
            <button type="button" class="btn sm" onclick={() => run(s)}>{@html svg("play", "ti")} Запустить</button>
            <label class="sw" title={s.enabled ? "Выключить" : "Включить"}>
              <input type="checkbox" checked={s.enabled} aria-label={(s.enabled ? "Выключить " : "Включить ") + s.name} onchange={() => toggle(s)}><span class="tr"></span>
            </label>
          </div>
        </div>
      {/each}
    </div>
  {/if}
{:else}
  <div class="ed">
    <label class="fld">Название
      <input type="text" bind:value={draft.name} maxlength="80" placeholder="Например, Спокойной ночи">
    </label>

    <section class="blk">
      <h2>Когда</h2>
      {#each draft.triggers as t, i (i)}
        <div class="item">
          <div class="item-h">
            <b>{TRIGGERS[t.type]}</b>
            <button type="button" class="x" aria-label="Убрать" onclick={() => draft.triggers.splice(i, 1)}>{@html svg("x")}</button>
          </div>
          {#if t.type === "phrase"}
            <textarea rows="2" value={t.phrases.join("\n")} placeholder="спокойной ночи" oninput={(e) => t.phrases = e.currentTarget.value.split("\n")}></textarea>
            <small>Каждая фраза — с новой строки. Говорите «Джарвис, спокойной ночи».</small>
          {:else if t.type === "time"}
            <div class="row">
              <input type="time" bind:value={t.at} class="time">
              <div class="days">
                {#each DAYS as d, k (d)}
                  <button type="button" class="day" class:on={t.days.includes(k + 1)} onclick={() => t.days = t.days.includes(k + 1) ? t.days.filter((x) => x !== k + 1) : [...t.days, k + 1].sort()}>{d}</button>
                {/each}
              </div>
            </div>
            <small>{t.days.length ? "В выбранные дни" : "Каждый день"}</small>
          {:else if t.type === "button"}
            <div class="row">
              <select bind:value={t.device}>
                {#each buttons as d (d.id)}<option value={d.id}>{d.name}</option>{/each}
                {#if !buttons.length}<option value="">Нет кнопок</option>{/if}
              </select>
              <select bind:value={t.action}>
                {#each Object.entries(ACTIONS) as [k, label] (k)}<option value={k}>{label}</option>{/each}
              </select>
            </div>
          {:else if t.type === "alarm"}
            <div class="row">
              <select bind:value={t.when}>
                <option value="before">До будильника</option><option value="dismissed">Когда будильник выключили</option>
              </select>
              {#if t.when === "before"}<input type="number" min="1" max="60" class="num" bind:value={t.minutes}> минут{/if}
            </div>
            <small>{t.when === "before"
              ? "Если будильник завели меньше чем за эти минуты, сценарий не сработает."
              : "Только когда будильник выключили. Если его отложили, сценарий подождёт."}
              Свет и сводка из настроек будильника работают отдельно.</small>
          {:else if t.type === "double_tap"}
            <small>Дважды коснитесь кнопки «Алисы» на колонке. Пока звонит будильник или таймер, касание, как и раньше, откладывает будильник или выключает таймер. Сценарий заменяет выбор жеста в настройках колонки.</small>
          {:else}
            <div class="row">
              <select value={t.device} onchange={(e) => setTriggerDevice(t, e.currentTarget.value)}>
                {#each devices as d (d.id)}<option value={d.id}>{d.name}</option>{/each}
              </select>
              <select bind:value={t.property}>
                {#each propsOf(t.device) as p (p)}<option value={p}>{PROPS[p] || p}</option>{/each}
              </select>
              <select bind:value={t.op}>
                {#each Object.entries(OPS) as [k, label] (k)}<option value={k}>{label}</option>{/each}
              </select>
              {#if t.op !== "changed"}
                {#if typeof devices.find((d) => d.id === t.device)?.state?.[t.property] === "boolean"}
                  <select value={String(t.value)} onchange={(e) => t.value = e.currentTarget.value === "true"}>
                    {#if BOOL_LABELS[t.property]}
                      <option value="true">{BOOL_LABELS[t.property][0]}</option><option value="false">{BOOL_LABELS[t.property][1]}</option>
                    {:else}
                      <option value="true">да</option><option value="false">нет</option>
                    {/if}
                  </select>
                {:else}
                  <input type="number" step="any" class="num" bind:value={t.value}>
                {/if}
              {/if}
            </div>
            {#if t.op !== "changed"}
              <div class="row">
                <input type="number" min="0" max="86400" class="num" bind:value={t.for}> секунд подряд
                <small>Сработает, только если состояние держится всё это время (0 — сразу).</small>
              </div>
            {/if}
          {/if}
        </div>
      {/each}
      <div class="adds">
        {#each Object.entries(TRIGGERS) as [k, label] (k)}
          {#if (k !== "button" || buttons.length) && (k !== "device" || devices.length)}
            <button type="button" class="btn ghost sm" onclick={() => draft.triggers.push(newTrigger(k))}>+ {label}</button>
          {/if}
        {/each}
      </div>
    </section>

    <section class="blk">
      <h2>Если</h2>
      {#each draft.conditions as c, i (i)}
        <div class="item">
          <div class="item-h">
            <b>{c.type === "time" ? "Время между" : "Дни недели"}</b>
            <button type="button" class="x" aria-label="Убрать" onclick={() => draft.conditions.splice(i, 1)}>{@html svg("x")}</button>
          </div>
          {#if c.type === "time"}
            <div class="row"><input type="time" class="time" bind:value={c.from}> — <input type="time" class="time" bind:value={c.to}></div>
          {:else}
            <div class="days">
              {#each DAYS as d, k (d)}
                <button type="button" class="day" class:on={c.days.includes(k + 1)} onclick={() => c.days = c.days.includes(k + 1) ? c.days.filter((x) => x !== k + 1) : [...c.days, k + 1].sort()}>{d}</button>
              {/each}
            </div>
          {/if}
        </div>
      {/each}
      <div class="adds">
        <button type="button" class="btn ghost sm" onclick={() => draft.conditions.push({ type: "time", from: "22:00", to: "07:00" })}>+ Время суток</button>
        <button type="button" class="btn ghost sm" onclick={() => draft.conditions.push({ type: "days", days: [1, 2, 3, 4, 5] })}>+ Дни недели</button>
      </div>
      {#if !draft.conditions.length}<small>Без условий — сценарий срабатывает всегда.</small>{/if}
    </section>

    <section class="blk">
      <h2>Сделать</h2>
      {#each draft.actions as a, i (i)}
        <div class="item">
          <div class="item-h">
            <b>{ACTION_TYPES[a.type]}</b>
            <span class="mv">
              {#if i > 0}<button type="button" class="x" aria-label="Выше" onclick={() => { const [x] = draft.actions.splice(i, 1); draft.actions.splice(i - 1, 0, x); }}>{@html svg("up")}</button>{/if}
              <button type="button" class="x" aria-label="Убрать" onclick={() => draft.actions.splice(i, 1)}>{@html svg("x")}</button>
            </span>
          </div>
          {#if a.type === "device"}
            <div class="checks">
              {#each powered as d (d.id)}
                <label class="chk"><input type="checkbox" checked={a.devices.includes(d.id)}
                  onchange={(e) => a.devices = e.currentTarget.checked ? [...a.devices, d.id] : a.devices.filter((x) => x !== d.id)}>
                  {d.name}{#if d.room} <small>{d.room}</small>{/if}</label>
              {/each}
              {#if !powered.length}<small>Нет устройств, которыми можно управлять.</small>{/if}
            </div>
            {@render commandRow(a)}
          {:else if a.type === "ha"}
            {#if haEntities.length > 8}
              <input type="text" bind:value={haQuery} placeholder="Найти по названию или комнате" aria-label="Найти устройство">
            {/if}
            <div class="checks ha-list">
              {#each haShown(a.entities) as e (e.entity_id)}
                <label class="chk"><input type="checkbox" checked={a.entities.includes(e.entity_id)}
                  onchange={(ev) => a.entities = ev.currentTarget.checked ? [...a.entities, e.entity_id] : a.entities.filter((x) => x !== e.entity_id)}>
                  {e.name}{#if e.area} <small>{e.area}</small>{/if}</label>
              {/each}
              {#each haGone(a.entities) as id (id)}
                <label class="chk"><input type="checkbox" checked onchange={() => a.entities = a.entities.filter((x) => x !== id)}>
                  {id} <small>сейчас не найдено</small></label>
              {/each}
            </div>
            {@render commandRow(a)}
            <div class="row">
              <button type="button" class="btn sm" disabled={trying || !a.entities.length} onclick={() => tryAction(a)}>{@html svg("play", "ti")} {trying ? "Выполняю…" : "Проверить"}</button>
              <small>Выполнит это действие прямо сейчас.</small>
            </div>
          {:else if a.type === "say"}
            <input type="text" bind:value={a.text} placeholder="Доброе утро! Пора вставать.">
          {:else if a.type === "music"}
            <input type="text" bind:value={a.query} placeholder="моя волна, или исполнитель и песня">
          {:else if a.type === "music_control"}
            <select bind:value={a.command}>{#each MUSIC as m (m)}<option value={m}>{m}</option>{/each}</select>
          {:else if a.type === "plugin"}
            <select aria-label="Плагин" bind:value={a.id}>
              {#if !commandPlugins.some((p) => p.id === a.id)}
                <option value={a.id}>{a.id ? a.id + " · недоступен" : "Выберите плагин"}</option>
              {/if}
              {#each commandPlugins as p (p.id)}<option value={p.id}>{p.name || p.id}</option>{/each}
            </select>
            <input aria-label="Фраза для плагина" type="text" maxlength="300" bind:value={a.text} placeholder="Включи мою волну">
            <small>{commandPlugins.length ? "Команду получит только выбранный плагин." : "Включите плагин с поддержкой команд в разделе подключений."}</small>
          {:else if a.type === "command"}
            <input type="text" bind:value={a.text} placeholder="закрой шторы">
            <small>Для устройств Home Assistant, Яндекса, Xiaomi и Smart Life — как сказали бы голосом.</small>
          {:else if a.type === "delay"}
            <div class="row"><input type="number" min="0" max="3600" class="num" bind:value={a.seconds}> секунд</div>
          {:else if a.type === "volume"}
            <div class="row"><input type="number" min="0" max="10" class="num" bind:value={a.level}> из 10</div>
          {:else if a.type === "scenario"}
            <select bind:value={a.id}>{#each scenarios.filter((s) => s.id !== draft.id) as s (s.id)}<option value={s.id}>{s.name}</option>{/each}</select>
          {/if}
        </div>
      {/each}
      <div class="adds">
        {#each Object.entries(ACTION_TYPES) as [k, label] (k)}
          {#if (k !== "scenario" || scenarios.some((s) => s.id !== draft.id)) && (k !== "ha" || haEntities.length) && (k !== "device" || powered.length)}
            <button type="button" class="btn ghost sm" onclick={() => draft.actions.push(newAction(k))}>+ {label}</button>
          {/if}
        {/each}
      </div>
    </section>

    {#if draft.triggers.some((t) => t.type === "phrase")}
      <label class="fld">Ответ голосом после фразы
        <input type="text" bind:value={draft.reply} maxlength="200" placeholder="Пусто — короткий звук">
      </label>
    {/if}

    <div class="row end">
      {#if draft.id}
        <button type="button" class="btn ghost sm danger" onclick={() => remove(draft)}>{@html svg("trash", "ti")} Удалить</button>
      {:else}<span></span>{/if}
      <div class="row">
        <button type="button" class="btn sm" onclick={cancel}>Отмена</button>
        <button type="button" class="btn primary sm" disabled={saving} onclick={save}>{saving ? "Сохраняю…" : "Сохранить"}</button>
      </div>
    </div>
  </div>
{/if}

<style>
  .bar { display: flex; align-items: center; justify-content: space-between; gap: 12px 16px; flex-wrap: wrap; margin-bottom: 12px; }
  .bar :global(.ti), .sc-a :global(.ti), .row :global(.ti) { width: 14px; height: 14px; }
  .lead { margin: 0; color: var(--fg2); font-size: 13px; max-width: 560px; }
  .tpl { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; }
  .list { display: grid; gap: 10px; padding: 0; }
  .sc { position: relative; display: flex; align-items: center; gap: 12px; padding: 14px 16px; border-radius: 14px; background: var(--card); border: 1px solid var(--line2); }
  .sc.off { opacity: .6; }
  .hit { position: absolute; inset: 0; border: 0; background: none; border-radius: inherit; cursor: pointer; }
  .sc-b { flex: 1; display: grid; gap: 2px; min-width: 0; }
  .sc-b span { font-size: 13px; color: var(--fg2); overflow-wrap: anywhere; }
  .sc-b small { font-size: 12px; color: var(--fg3); }
  .sc-a { position: relative; z-index: 1; display: flex; align-items: center; gap: 10px; flex: none; }

  .ed { display: grid; gap: 18px; max-width: 720px; }
  .fld { display: grid; gap: 6px; font-size: 13px; color: var(--fg2); }
  .blk { display: grid; gap: 10px; }
  .blk h2 { margin: 0; font-size: 15px; }
  .blk > small, .item small { font-size: 12px; color: var(--fg3); }
  .item { display: grid; gap: 8px; padding: 12px 14px; border-radius: 12px; background: var(--card); border: 1px solid var(--line2); }
  .item-h { display: flex; align-items: center; justify-content: space-between; gap: 8px; font-size: 13px; }
  .mv { display: flex; gap: 2px; }
  .x { width: 28px; height: 28px; border: 0; border-radius: 8px; background: none; color: var(--fg3); display: grid; place-items: center; cursor: pointer; }
  .x:hover { background: var(--raise); color: var(--fg); }
  .x :global(.i) { width: 14px; height: 14px; }
  .row { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; }
  .row.end { justify-content: space-between; }
  .row select { width: auto; min-width: 0; max-width: 100%; }
  .num { width: 90px; }
  .time { width: 120px; }
  .adds { display: flex; flex-wrap: wrap; gap: 6px; }
  .days { display: flex; flex-wrap: wrap; gap: 4px; }
  .day { min-width: 36px; height: 30px; border-radius: 8px; border: 1px solid var(--line2); background: var(--card); color: var(--fg2); font: inherit; font-size: 12px; cursor: pointer; }
  .day.on { background: var(--acc-soft); color: var(--acc-ink); border-color: color-mix(in srgb, var(--acc) 50%, var(--line2)); }
  .ha-list { max-height: 240px; overflow-y: auto; }
  .checks { display: grid; grid-template-columns: repeat(auto-fill, minmax(180px, 1fr)); gap: 6px; }
  .chk { display: flex; align-items: center; gap: 8px; font-size: 13px; }
  .chk input[type="checkbox"] { flex: none; width: 17px; height: 17px; margin: 0; accent-color: var(--acc); }
  .chk small { color: var(--fg3); }
  .danger { color: var(--bad); }
  textarea { resize: vertical; }
</style>
