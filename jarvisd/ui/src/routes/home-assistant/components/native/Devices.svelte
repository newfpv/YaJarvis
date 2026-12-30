<script>
  import { ask } from "#helpers/ask.js";
  import { api, tip, toast } from "#helpers/core.js";
  import { svg } from "../model.js";
  import { KINDS, brief, canIdentify, iconFor, isPowered, ago } from "./home.js";

  let { data, reload } = $props();

  let room = $state("all");
  let openedId = $state("");
  const show = (node) => node.showModal();
  let busy = $state("");
  let removingId = $state("");
  let permitBusy = $state(false);
  let zigbeeBusy = $state(false);
  let showLog = $state(false);
  let draftName = $state("");
  let draftRoom = $state("");

  let zigbee = $derived(data.zigbee || {});
  let ezsp = $derived(zigbee.driver === "ezsp");
  let devices = $derived([...(data.devices || [])].sort((a, b) => (a.room || "яя").localeCompare(b.room || "яя", "ru") || a.name.localeCompare(b.name, "ru")));
  let rooms = $derived([...new Set(devices.map((d) => d.room).filter(Boolean))].sort((a, b) => a.localeCompare(b, "ru")));
  let shown = $derived(room === "all" ? devices : devices.filter((d) => (d.room || "") === (room === "__none__" ? "" : room)));
  let opened = $derived(devices.find((d) => d.id === openedId) || null);
  let canForget = $derived(ezsp && opened && opened.key == null && zigbee.can_forget?.includes(opened.id));
  let searching = $derived((zigbee.permit_left || 0) > 0);

  function deviceStatus(d) {
    if (d.interviewed) return brief(d) || KINDS[d.kind] || "Устройство";
    if (!ezsp) return "Подключается…";
    if (!zigbee.running) return "Zigbee не запущен";
    const reading = brief(d);
    if (reading) return reading;
    const poll = zigbee.polls?.[d.id];
    if (poll === "active") return "Идёт опрос…";
    if (poll === "queued") return "Опрос запланирован";
    return "Ждём сообщения устройства";
  }

  function open(d) {
    openedId = d.id;
    draftName = d.name;
    draftRoom = d.room || "";
  }

  async function permit(seconds) {
    if (ezsp && seconds && !await ask(`Открыть сеть Zigbee на ${seconds} секунд? Для сопряжения используется стандартный ключ. Могут подключиться соседние устройства.`)) return;
    permitBusy = true;
    try {
      await api("POST", "/api/home/zigbee/permit", { seconds });
      await reload();
    } catch (e) {
      toast(e.message, true);
    } finally {
      permitBusy = false;
    }
  }

  async function toggleZigbee(ev) {
    const input = ev.currentTarget;
    const on = input.checked;
    zigbeeBusy = true;
    try {
      await api("PUT", "/api/settings", { zigbee_enabled: on });
      await reload();
    } catch (e) {
      input.checked = !on;
      toast(e.message, true);
    } finally {
      zigbeeBusy = false;
    }
  }

  async function control(d, cmd) {
    busy = d.id;
    try {
      await api("POST", `/api/home/devices/${encodeURIComponent(d.id)}/control`, cmd);
      await reload();
    } catch (e) {
      toast(`${d.name}: ${e.message}`, true);
    } finally {
      busy = "";
    }
  }

  async function save() {
    if (!opened) return;
    try {
      await api("PUT", `/api/home/devices/${encodeURIComponent(opened.id)}`, { name: draftName, room: draftRoom });
      await reload();
      toast("Сохранено");
    } catch (e) {
      toast(e.message, true);
    }
  }

  async function setKind(kind) {
    if (!opened) return;
    try {
      await api("PUT", `/api/home/devices/${encodeURIComponent(opened.id)}`, { kind });
      await reload();
    } catch (e) {
      toast(e.message, true);
    }
  }

  async function remove() {
    if (!opened || removingId) return;
    const { id, name, kind } = opened;
    const hint = ezsp && kind === "sensor" ? "\n\nЕсли датчик спит, коротко нажмите его кнопку перед подтверждением." : "";
    if (!await ask(`Удалить «${name}» из сети? Чтобы вернуть, его придётся подключить заново.${hint}`)) return;
    if (ezsp) removingId = id;
    try {
      await api("DELETE", `/api/home/devices/${encodeURIComponent(id)}`);
      if (!ezsp || openedId === id) openedId = "";
      await reload();
    } catch (e) {
      toast(e.message, true);
      if (ezsp && !e.offline && openedId === id) await reload();
    } finally {
      removingId = "";
    }
  }

  async function forget() {
    if (!canForget || removingId) return;
    const { id, name, nwk, last_seen } = opened;
    const keys = devices.some((d) => d.ieee === opened.ieee && d.key != null);
    const target = keys ? `«${name}» и все его клавиши` : `«${name}»`;
    if (!await ask(`Забыть ${target} в YaJarvis?\n\nУстройство не получит команду выхода из сети. Если оно выйдет на связь, карточка может появиться снова. Сценарии останутся без изменений.`)) return;
    removingId = id;
    try {
      await api("POST", `/api/home/devices/${encodeURIComponent(id)}/forget`, { confirm: true, nwk, last_seen });
      if (openedId === id) openedId = "";
      toast("Карточка удалена из YaJarvis");
    } catch (e) {
      toast(e.message, true);
    } finally {
      removingId = "";
      await reload();
    }
  }

  const TEMPS = [[2700, "Тёплый"], [4000, "Нейтральный"], [6500, "Холодный"]];
</script>

<section class="zb" class:on={zigbee.running}>
  <span class="zb-ic">{@html svg("bolt")}</span>
  <div class="zb-b">
    {#if zigbee.running}
      <b>Zigbee на колонке</b>
      <p>Канал {zigbee.channel || "—"}{zigbee.pan ? ` · сеть ${zigbee.pan}` : ""}. Устройства работают без Алисы, облака и Home Assistant.</p>
      {#if zigbee.trial}<p>Zigbee на Станции 2 появился недавно и ещё проверяется. Если устройство не подключается, расскажите об этом на GitHub.</p>{/if}
    {:else if zigbee.available}
      <b>Zigbee не запущен</b>
      <p>{zigbee.note || "Запускается…"}</p>
    {:else}
      <b>Zigbee недоступен</b>
      <p>{zigbee.note || "На этой колонке нет модуля Zigbee."} Устройства других систем подключаются через Home Assistant или плагинами.</p>
    {/if}
    {#if searching}
      <p class="pair"><span class="dot"></span>Ищу новые устройства — ещё {zigbee.permit_left} с. Переведите устройство в режим сопряжения: обычно это долгое нажатие кнопки до мигания, у ламп — 5–6 раз включить и выключить.</p>
    {/if}
    <div class="zb-ctl">
      <label class="sw">
        <input type="checkbox" checked={zigbee.enabled !== false} disabled={zigbeeBusy} onchange={toggleZigbee}>
        <span class="tr"></span>
        <span>Встроенный Zigbee</span>
      </label>
      {@html tip("Настройка применяется после перезагрузки Джарвиса.")}
    </div>
    {#if zigbee.restart_required}
      <p class="zb-restart">Изменение применится после перезапуска Джарвиса.</p>
    {/if}
  </div>
  {#if zigbee.running}
    <div class="zb-acts">
      {#if searching}
        <button type="button" class="btn sm" disabled={permitBusy} onclick={() => permit(0)}>Остановить поиск</button>
      {:else}
        <button type="button" class="btn primary sm" disabled={permitBusy} onclick={() => permit(ezsp ? 90 : 180)}>{@html svg("plus", "ti")} Добавить устройство</button>
      {/if}
    </div>
  {/if}
</section>

{#if rooms.length}
  <div class="fchips" role="group" aria-label="Комнаты">
    <button type="button" class="fchip" class:on={room === "all"} onclick={() => room = "all"}>Все <span>{devices.length}</span></button>
    {#each rooms as r (r)}
      <button type="button" class="fchip" class:on={room === r} onclick={() => room = r}>{r} <span>{devices.filter((d) => d.room === r).length}</span></button>
    {/each}
    {#if devices.some((d) => !d.room)}
      <button type="button" class="fchip" class:on={room === "__none__"} onclick={() => room = "__none__"}>Без комнаты <span>{devices.filter((d) => !d.room).length}</span></button>
    {/if}
  </div>
{/if}

{#if devices.length === 0}
  <div class="empty">
    <b>Устройств пока нет</b>
    <p>{zigbee.running ? "Нажмите «Добавить устройство» и переведите лампу, розетку, датчик или кнопку в режим сопряжения." : "Когда Zigbee заработает, здесь появятся подключённые устройства."}</p>
  </div>
{:else}
  <div class="grid">
    {#each shown as d (d.id)}
      {@const on = d.state?.on === true}
      <div class="tile" class:on class:stale={!d.interviewed}>
        <button type="button" class="hit" aria-label={"Настроить: " + d.name} onclick={() => open(d)}></button>
        <div class="top">
          <span class="bubble">{@html svg(iconFor(d))}</span>
          {#if isPowered(d)}
            <label class="sw" title={on ? "Выключить" : "Включить"}>
              <input type="checkbox" checked={on} disabled={busy === d.id} aria-label={(on ? "Выключить " : "Включить ") + d.name}
                onchange={() => control(d, { on: !on })}><span class="tr"></span>
            </label>
          {/if}
        </div>
        <b class="name">{d.name}</b>
        <span class="st-line">{deviceStatus(d)}{room === "all" && d.room ? " · " + d.room : ""}</span>
        {#if d.kind === "light" && on && d.endpoints?.some((e) => e.inputs.includes(8))}
          <input class="rng" type="range" min="1" max="100" value={d.state?.brightness ?? 100} aria-label={"Яркость: " + d.name}
            onchange={(ev) => control(d, { brightness: Number(ev.currentTarget.value) })}>
        {/if}
      </div>
    {/each}
  </div>
{/if}

{#if data.log?.length}
  <button type="button" class="btn ghost sm log-btn" onclick={() => showLog = !showLog}>{showLog ? "Скрыть журнал" : "Журнал"}</button>
  {#if showLog}
    <ul class="log">
      {#each data.log as l, i (i)}
        <li><span>{ago(l.at)}</span>{l.text}</li>
      {/each}
    </ul>
  {/if}
{/if}

{#if opened}
  <dialog class="sheet" aria-label={opened.name} use:show onclose={() => openedId = ""}
    onclick={(ev) => { if (ev.target === ev.currentTarget) ev.currentTarget.close(); }}>
    <div class="sh-h">
      <span class="bubble">{@html svg(iconFor(opened))}</span>
      <div>
        <b>{opened.name}</b>
        <span>{[opened.manufacturer, opened.model].filter(Boolean).join(" ") || "Zigbee"}</span>
      </div>
      <button type="button" class="x" aria-label="Закрыть" onclick={() => openedId = ""}>{@html svg("x")}</button>
    </div>

    {#if isPowered(opened) || canIdentify(opened)}
      <div class="row">
        {#if isPowered(opened)}
          <button type="button" class="btn sm" class:primary={opened.state?.on !== true} onclick={() => control(opened, { on: true })}>Включить</button>
          <button type="button" class="btn sm" class:primary={opened.state?.on === true} onclick={() => control(opened, { on: false })}>Выключить</button>
        {/if}
        {#if canIdentify(opened)}
          <button type="button" class="btn sm" disabled={busy === opened.id} title="Устройство помигает 5 секунд, чтобы его было легко узнать"
            onclick={() => control(opened, { identify: 5 })}>Найти</button>
        {/if}
      </div>
    {/if}
    {#if opened.endpoints?.some((e) => e.inputs.includes(8))}
      <label class="fld">Яркость
        <input class="rng" type="range" min="1" max="100" value={opened.state?.brightness ?? 100} onchange={(ev) => control(opened, { brightness: Number(ev.currentTarget.value) })}>
      </label>
    {/if}
    {#if opened.endpoints?.some((e) => e.inputs.includes(0x300))}
      <div class="fld">Свет
        <div class="row">
          {#each TEMPS as [k, label] (k)}
            <button type="button" class="btn sm" onclick={() => control(opened, { temperature_k: k })}>{label}</button>
          {/each}
          <label class="color-pick" title="Цвет">
            <input type="color" value={opened.state?.color || "#ffb020"} aria-label="Цвет" onchange={(ev) => control(opened, { color: ev.currentTarget.value })}>
          </label>
        </div>
      </div>
    {/if}

    {#if brief(opened)}
      <p class="now">{brief(opened)}</p>
    {/if}

    <label class="fld">Название
      <input type="text" bind:value={draftName} maxlength="60" placeholder="Например, Торшер">
    </label>
    <label class="fld">Комната
      <input type="text" bind:value={draftRoom} maxlength="40" list="nh-rooms" placeholder="Например, Спальня">
      <datalist id="nh-rooms">{#each rooms as r (r)}<option value={r}></option>{/each}</datalist>
    </label>
    <p class="hint">{"Голосом: «Джарвис, включи " + (draftName.toLowerCase() || "устройство") + "»."}{draftRoom ? " Комната нужна для команд вроде «выключи свет в спальне»." : ""}</p>
    <label class="fld">Это
      <select value={opened.kind || "other"} onchange={(ev) => setKind(ev.currentTarget.value)}>
        {#each Object.entries(KINDS) as [k, label] (k)}<option value={k}>{label}</option>{/each}
      </select>
    </label>

    <div class="row end">
      <button type="button" class="btn ghost sm danger" disabled={!!removingId} onclick={remove}>{@html svg("trash", "ti")} {removingId === opened.id ? "Удаление…" : "Удалить"}</button>
      <button type="button" class="btn primary sm" onclick={save}>Сохранить</button>
    </div>
    {#if canForget}
      <div class="forget">
        <p>Выход из сети не подтверждён. Можно удалить карточку только из YaJarvis.</p>
        <button type="button" class="btn ghost sm danger" disabled={!!removingId} onclick={forget}>Забыть в YaJarvis</button>
      </div>
    {/if}
    <p class="tech">IEEE {opened.ieee} · адрес {opened.nwk?.toString(16).padStart(4, "0")}{opened.lqi != null ? " · сигнал " + opened.lqi : ""}{opened.last_seen ? " · на связи " + ago(opened.last_seen) : ""}</p>
  </dialog>
{/if}

<style>
  .zb { display: flex; gap: 14px; align-items: flex-start; padding: 16px 18px; margin-bottom: 18px; border-radius: 16px;
    background: var(--card); border: 1px solid var(--line2); }
  .zb-ic { display: grid; place-items: center; flex: none; width: 40px; height: 40px; border-radius: 12px; background: var(--raise); color: var(--fg3); }
  .zb.on .zb-ic { color: var(--acc-ink); background: var(--acc-soft); }
  .zb-ic :global(.i) { width: 20px; height: 20px; }
  .zb-b { flex: 1; display: grid; gap: 4px; min-width: 0; }
  .zb-b p { margin: 0; color: var(--fg2); font-size: 13px; }
  .zb-acts { flex: none; }
  .zb-acts :global(.ti) { width: 14px; height: 14px; }
  .pair { display: flex; gap: 8px; align-items: baseline; color: var(--fg) !important; }
  .dot { flex: none; width: 8px; height: 8px; border-radius: 50%; background: var(--acc); animation: pulse 1.2s ease-in-out infinite; }
  .zb-ctl { display: flex; align-items: center; gap: 8px; margin-top: 6px; }
  .zb-ctl .sw { font-size: 13px; }
  .zb-b .zb-restart { color: var(--warn); }
  @keyframes pulse { 50% { opacity: .3; } }

  .fchips { display: flex; flex-wrap: wrap; gap: 6px; margin-bottom: 14px; }
  .fchip { display: inline-flex; align-items: center; gap: 6px; height: 30px; padding: 0 12px; border-radius: 999px;
    border: 1px solid var(--line2); background: var(--card); color: var(--fg2); font: inherit; font-size: 13px; cursor: pointer; }
  .fchip.on { background: var(--raise2); color: var(--fg); border-color: var(--fg3); }
  .fchip span { font-size: 12px; color: var(--fg3); }

  .grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(220px, 1fr)); gap: 12px; }
  .tile { position: relative; display: grid; gap: 4px; padding: 14px; border-radius: 16px; background: var(--card); border: 1px solid var(--line2); }
  .tile.on { border-color: color-mix(in srgb, var(--acc) 45%, var(--line2)); }
  .tile.stale { opacity: .7; }
  .hit { position: absolute; inset: 0; border: 0; background: none; border-radius: inherit; cursor: pointer; }
  .top { display: flex; justify-content: space-between; align-items: center; margin-bottom: 6px; }
  .top .sw, .tile .rng { position: relative; z-index: 1; }
  .bubble { display: grid; place-items: center; width: 36px; height: 36px; border-radius: 11px; background: var(--raise); color: var(--fg3); }
  .tile.on .bubble { background: var(--acc-soft); color: var(--acc-ink); }
  .bubble :global(.i) { width: 18px; height: 18px; }
  .name { font-size: 14px; line-height: 19px; }
  .st-line { font-size: 12px; color: var(--fg2); }
  .rng { width: 100%; margin-top: 6px; }

  .empty { padding: 36px 20px; border-radius: 16px; border: 1px dashed var(--line2); text-align: center; display: grid; gap: 6px; color: var(--fg2); }
  .empty b { color: var(--fg); font-size: 15px; }
  .empty p { margin: 0; font-size: 13px; }

  .log-btn { margin-top: 18px; }
  .log { list-style: none; margin: 8px 0 0; padding: 0; display: grid; gap: 4px; font-size: 13px; color: var(--fg2); }
  .log span { display: inline-block; min-width: 96px; color: var(--fg3); font-variant-numeric: tabular-nums; }

  .sheet::backdrop { background: color-mix(in srgb, #000 45%, transparent); }
  .sheet { position: fixed; inset: 0; margin: auto; width: min(440px, calc(100vw - 24px)); height: fit-content;
    max-height: calc(100vh - 32px); overflow: auto; display: grid; gap: 14px; padding: 18px; border-radius: 18px;
    color: var(--fg); background: var(--bg2, var(--card)); border: 1px solid var(--line2); box-shadow: 0 20px 60px rgb(0 0 0 / .35); }
  .sh-h { display: flex; gap: 12px; align-items: center; }
  .sh-h > div { flex: 1; display: grid; min-width: 0; }
  .sh-h span:not(.bubble) { font-size: 12px; color: var(--fg3); }
  .x { width: 32px; height: 32px; border: 0; border-radius: 8px; background: none; color: var(--fg3); display: grid; place-items: center; cursor: pointer; }
  .x:hover { background: var(--raise); color: var(--fg); }
  .x :global(.i) { width: 16px; height: 16px; }
  .row { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; }
  .forget { border-top: 1px solid var(--line2); padding-top: 12px; }
  .forget p { margin: 0 0 8px; color: var(--fg2); font-size: 13px; }
  .row.end { justify-content: space-between; }
  .row :global(.ti) { width: 14px; height: 14px; }
  .fld { display: grid; gap: 6px; font-size: 13px; color: var(--fg2); }
  .now { margin: 0; font-size: 14px; }
  .hint { margin: -6px 0 0; font-size: 12px; color: var(--fg3); }
  .tech { margin: 0; font: 11px/16px var(--mono); color: var(--fg3); word-break: break-all; }
  .danger { color: var(--bad); }
  .color-pick input { width: 36px; height: 30px; padding: 0; border: 1px solid var(--line2); border-radius: 8px; background: none; cursor: pointer; }
  @media (max-width: 600px) {
    .zb { flex-wrap: wrap; } .zb-acts { width: 100%; }
    .grid { grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 8px; }
    .tile { padding: 12px; }
  }
</style>
