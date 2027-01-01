<script>
  import { onMount } from "svelte";
  import { api, toast } from "#helpers/core.js";
  import { refreshOutputs } from "#components/OutputPicker.svelte";

  let bt = $state.raw(null);
  let busy = $state(false);
  let scanning = $state(false);
  let scanHint = $state("");
  let failed = $state(false);
  let name = $state("");
  let nameTouched = false;
  let revision = 0;

  let current = $derived(bt?.name || bt?.alias || "");
  let mode = $derived(bt?.mode === "source" ? "source" : "sink");
  let connected = $derived(bt?.connected || []);
  let pairing = $derived(bt?.powered && bt?.discoverable && bt?.pairable);
  let devices = $derived(bt?.devices || []);
  let savedMacs = $derived(new Set((bt?.saved || []).map((d) => String(d.mac || "").toUpperCase())));
  let savedDevices = $derived(devices.filter((d) => savedMacs.has(d.mac) || d.connected || d.paired));
  let nearbyDevices = $derived(devices.filter((d) => !savedMacs.has(d.mac) && !d.connected && !d.paired));
  let activeDevice = $derived(devices.find(d => d.connected && d.mac === bt?.active_mac && bt?.active_profile));
  let linked = $derived(devices.find(d => d.connected && d.mac === bt?.active_mac) || devices.find(d => d.connected));
  let musicReady = $derived(!!bt?.active_profile?.includes("A2DP"));
  let routes = $derived(bt?.routes || { mic: false, voice: true, music: true, sounds: true });
  let qualityOptions = $derived(
    bt?.supports_xq
      ? [
          ["auto", "Максимум (SBC-XQ+)"],
          ["xq", "SBC-XQ (высокий битрейт)"],
          ["high", "SBC High"],
          ["medium", "SBC Стандарт"],
        ]
      : [
          ["high", "Высокое (SBC High)"],
          ["medium", "SBC Стандарт"],
        ],
  );
  let headline = $derived(
    failed ? "Не удалось обновить состояние Bluetooth"
      : !bt ? "Проверяю…"
      : !bt.supported ? "Не удалось проверить состояние Bluetooth"
      : mode === "source"
        ? activeDevice
          ? musicReady ? "Подключено: " + activeDevice.name : activeDevice.name + " · доступна только гарнитура"
          : linked ? linked.name + " · нет аудиовыхода" : "Устройство не подключено"
      : !bt.powered ? "Bluetooth выключен"
      : connected.length ? `Подключено: ${connected.join(", ")}`
      : bt.connections_known === false ? "Bluetooth включён. Список подключений недоступен"
      : "Bluetooth включён. Устройств нет",
  );

  async function refresh() {
    const request = ++revision;
    try {
      const state = await api("GET", "/api/bluetooth");
      if (request !== revision) return;
      bt = state;
      failed = false;
      if (!nameTouched) name = bt.name || bt.alias || "";
    } catch {
      if (request === revision) failed = true;
    }
  }

  async function act(action, extra = {}) {
    if (busy || scanning) return;
    revision++;
    busy = true;
    try {
      const reply = await api("POST", "/api/bluetooth", { action, ...extra });
      if (action === "name") {
        nameTouched = false;
        bt = { ...bt, name: extra.name };
      }
      scanHint = "";
      if (reply.status) {
        bt = reply.status;
        failed = false;
      }
      void refreshOutputs(true);
      toast(reply.message || "Готово");
    } catch (error) {
      toast(error.message, true);
      await refresh();
    } finally {
      busy = false;
    }
  }

  async function scan() {
    if (busy || scanning) return;
    revision++;
    scanning = true;
    scanHint = "";
    try {
      const reply = await api("POST", "/api/bluetooth", { action: "scan" });
      if (reply.status) bt = reply.status;
      if (reply.nearby_count === 0) scanHint = reply.message || "Новых устройств рядом не найдено.";
      toast(reply.message || "Поиск завершён");
    } catch (error) {
      toast(error.message, true);
    } finally {
      scanning = false;
    }
  }

  function rename() {
    const value = name.trim();
    if (value && value !== current) void act("name", { name: value });
  }

  function updateRoute(key, value) {
    void act("routes", { [key]: value });
  }

  onMount(() => {
    void refresh();
    let timer = 0;
    let stopped = false;
    const loop = () => {
      if (stopped) return;
      timer = setTimeout(async () => {
        if (!document.hidden && !busy && !scanning) await refresh();
        loop();
      }, bt?.discoverable || mode === "source" ? 4000 : 10000);
    };
    loop();
    return () => { stopped = true; clearTimeout(timer); };
  });
</script>

<section class="sec" aria-labelledby="bt-title">
  <div class="sec-h">
    <h2 id="bt-title">Bluetooth</h2>
  </div>
  <div class="sec-b">
    {#if bt?.supported}
      <div class="f">
        <label for="bt-mode">Режим работы</label>
        <div class="seg" id="bt-mode" role="tablist" aria-label="Режим Bluetooth">
          <button type="button" role="tab" aria-selected={mode === "sink"} class:on={mode === "sink"}
            disabled={busy || scanning} onclick={() => mode !== "sink" && act("mode", { mode: "sink" })}>
            Колонка
          </button>
          <button type="button" role="tab" aria-selected={mode === "source"} class:on={mode === "source"}
            disabled={busy || scanning} onclick={() => mode !== "source" && act("mode", { mode: "source" })}>
            Передача (модем)
          </button>
        </div>
        <small>{mode === "source"
          ? "Колонка сама подключается к внешнему Bluetooth-устройству (аудиосистеме, гарнитуре, ресиверу и т.д.)."
          : "Колонка принимает звук с телефона или компьютера. Качество передачи выбирает подключённое устройство."}</small>
      </div>
    {/if}

    {#if mode === "sink"}
      <div class="f">
        <label for="bt-power">Приём по Bluetooth</label>
        {#if bt?.supported}
          <label class="sw">
            <input id="bt-power" type="checkbox" role="switch" aria-label="Bluetooth" disabled={busy} checked={bt.powered}
              onchange={(e) => { e.currentTarget.checked = bt.powered; void act(bt.powered ? "off" : "pair"); }}>
            <span class="tr"></span>
          </label>
        {/if}
        <small id="bt-summary" aria-live="polite">{headline}</small>
        {#if bt?.powered && !failed}
          <small id="bt-visibility">
            {#if pairing}
              Выберите «{bt.alias || bt.name || "колонку"}» на телефоне. Сопряжение открыто на 2 минуты.
            {:else if bt.discoverable}
              Колонка видна при поиске. Сопряжение закрыто.
            {:else}
              Колонка скрыта для поиска.
            {/if}
            {#if bt.idle_timeout_s && !connected.length && bt.connections_known !== false}
              Без подключённых устройств Bluetooth выключится через 2 минуты.
            {/if}
          </small>
        {/if}
      </div>
      {#if bt?.supported}
        <div class="f">
          <label for="bt-sync-volume">Громкость с телефона</label>
          <label class="sw">
            <input id="bt-sync-volume" type="checkbox" role="switch" disabled={busy} checked={!!bt.sync_volume}
              onchange={(e) => { const next = e.currentTarget.checked; e.currentTarget.checked = !!bt.sync_volume; updateRoute("sync_volume", next); }}>
            <span class="tr"></span>
          </label>
          <small>При подключении громкость не меняется. Во время музыки колонка следует за регулировкой телефона, на паузе передаёт ему свои изменения. Нужна поддержка абсолютной громкости. Если Bluetooth уже регулирует поток программно, колонка не меняет уровень повторно.</small>
        </div>
        {#if bt.powered && !pairing}
          <div class="f">
            <label for="bt-pair">{connected.length ? "Другое устройство" : "Сопряжение"}</label>
            <button id="bt-pair" class="btn" type="button" disabled={busy} onclick={() => act("pair")}>{connected.length ? "Подключить" : "Начать"}</button>
          </div>
        {/if}
        <div class="f">
          <label for="bt-name">Имя в Bluetooth</label>
          <input id="bt-name" type="text" maxlength="32" autocomplete="off" disabled={busy} bind:value={name}
            oninput={() => { nameTouched = true; }} onchange={rename} onkeydown={(event) => { if (event.key === "Enter") event.currentTarget.blur(); }}>
          <small>Так колонку увидит телефон.</small>
        </div>
      {/if}
    {:else if bt?.supported}
      <div class="f">
        <label for="bt-state">Состояние подключения</label>
        <div class="bt-stat" id="bt-state">
          <span class={["bt-dot", { on: !!activeDevice }]}></span>
          <span>{headline}</span>
          {#if bt.mic_active}<span class="bt-pill">HFP микрофон активен</span>{/if}
        </div>
      </div>

      <div class="bt-subhead">Что пускать через Bluetooth-устройство</div>

      <div class="f">
        <label for="bt-route-mic">Микрофон Bluetooth-устройства</label>
        <label class="sw">
          <input id="bt-route-mic" type="checkbox" role="switch" disabled={busy} checked={routes.mic}
            onchange={(e) => { const next = e.currentTarget.checked; e.currentTarget.checked = routes.mic; updateRoute("mic", next); }}>
          <span class="tr"></span>
        </label>
        <small>Говорите через микрофон подключённого устройства (например, из другой комнаты). Если выключено, режим звонка HFP не включается и качество звука не режется.</small>
      </div>

      <div class="f">
        <label for="bt-route-voice">Ответы Джарвиса</label>
        <label class="sw">
          <input id="bt-route-voice" type="checkbox" role="switch" disabled={busy} checked={routes.voice}
            onchange={(e) => { const next = e.currentTarget.checked; e.currentTarget.checked = routes.voice; updateRoute("voice", next); }}>
          <span class="tr"></span>
        </label>
        <small>Голос ассистента звучит через подключённое Bluetooth-устройство.</small>
      </div>

      <div class="f">
        <label for="bt-route-music">Музыка</label>
        <label class="sw">
          <input id="bt-route-music" type="checkbox" role="switch" disabled={busy} checked={routes.music}
            onchange={(e) => { const next = e.currentTarget.checked; e.currentTarget.checked = routes.music; updateRoute("music", next); }}>
          <span class="tr"></span>
        </label>
        <small>Треки и радио через встроенные музыкальные модули идут на подключённое устройство в лучшем доступном качестве.</small>
      </div>

      <div class="f">
        <label for="bt-route-sounds">Сигналы («ту-ду-дунь» и эффекты)</label>
        <label class="sw">
          <input id="bt-route-sounds" type="checkbox" role="switch" disabled={busy} checked={routes.sounds}
            onchange={(e) => { const next = e.currentTarget.checked; e.currentTarget.checked = routes.sounds; updateRoute("sounds", next); }}>
          <span class="tr"></span>
        </label>
        <small>Звук отклика, таймеров и системные сигналы.</small>
      </div>

      <div class="f">
        <label for="bt-codec">Качество передачи по A2DP</label>
        <select id="bt-codec" disabled={busy} value={bt.codec_quality || (bt.supports_xq ? "auto" : "high")}
          onchange={(e) => act("routes", { codec_quality: e.currentTarget.value })}>
          {#each qualityOptions as [val, label] (val)}
            <option value={val}>{label}</option>
          {/each}
        </select>
        <small>{bt.supports_xq
          ? "SBC-XQ+ повышает битрейт при передаче с колонки. Если звук прерывается, выберите SBC High."
          : "Для передачи с колонки доступны стандартный и высокий битрейт SBC."}</small>
      </div>

      <div class="f">
        <label for="bt-autoconnect">Автоподключение</label>
        <label class="sw">
          <input id="bt-autoconnect" type="checkbox" role="switch" disabled={busy} checked={bt.auto_connect}
            onchange={(e) => { const next = e.currentTarget.checked; e.currentTarget.checked = bt.auto_connect; updateRoute("auto_connect", next); }}>
          <span class="tr"></span>
        </label>
        <small>Автоматически подключаться к сохранённым Bluetooth-устройствам, когда они появляются рядом.</small>
      </div>

      <div class="f">
        <label for="bt-scan">Устройства поблизости</label>
        <button id="bt-scan" class="btn" type="button" disabled={busy || scanning} onclick={scan}>
          {scanning || bt?.scanning ? "Ищу…" : "Найти устройства"}
        </button>
        <small>{scanHint || "Переведите Bluetooth-устройство в режим сопряжения и нажмите «Найти устройства»."}</small>
      </div>

      {#if savedDevices.length}
        <div class="bt-subhead">Сохранённые устройства</div>
        <div class="bt-list">
          {#each savedDevices as dev (dev.mac)}
            {@const active = activeDevice?.mac === dev.mac}
            <div class={["bt-dev", { on: active }]}>
              <div class="bt-dev-info">
                <b>{dev.name || dev.mac}</b>
                <small>{dev.mac}{active ? musicReady ? " · подключено" : " · гарнитура" : dev.connected ? " · без аудиовыхода" : dev.paired ? " · сопряжено" : ""}</small>
              </div>
              <div class="bt-dev-acts">
                <label class="sw bt-auto" title="Автоподключение для этого устройства">
                  <input type="checkbox" role="switch" aria-label={`Автоподключение ${dev.name || dev.mac}`}
                    disabled={busy} checked={dev.auto_connect !== false}
                    onchange={(e) => {
                      const next = e.currentTarget.checked;
                      e.currentTarget.checked = dev.auto_connect !== false;
                      void act("device_auto", { mac: dev.mac, name: dev.name, auto_connect: next });
                    }}>
                  <span class="tr"></span>
                </label>
                {#if !active || (routes.music && !musicReady)}
                  <button type="button" class="btn sm primary" disabled={busy} onclick={() => act("connect", { mac: dev.mac, name: dev.name })}>{dev.connected ? "Подключить звук" : "Подключить"}</button>
                {/if}
                {#if dev.connected}
                  <button type="button" class="btn sm" disabled={busy} onclick={() => act("disconnect", { mac: dev.mac })}>Отключить</button>
                {/if}
                <button type="button" class="btn sm ghost" disabled={busy} onclick={() => act("forget", { mac: dev.mac })}>Забыть</button>
              </div>
            </div>
          {/each}
        </div>
      {/if}

      {#if nearbyDevices.length}
        <div class="bt-subhead">Найденные устройства</div>
        <div class="bt-list">
          {#each nearbyDevices as dev (dev.mac)}
            <div class="bt-dev">
              <div class="bt-dev-info">
                <b>{dev.name || dev.mac}</b>
                <small>{dev.mac}{dev.a2dp_sink ? " · A2DP" : ""}{typeof dev.rssi === "number" ? ` · ${dev.rssi} дБм` : ""}</small>
              </div>
              <div class="bt-dev-acts">
                <button type="button" class="btn sm primary" disabled={busy} onclick={() => act("connect", { mac: dev.mac, name: dev.name })}>Подключить</button>
              </div>
            </div>
          {/each}
        </div>
      {/if}
    {/if}
  </div>
</section>

<style>
  .bt-stat {display:flex;align-items:center;gap:8px;flex-wrap:wrap;font-size:13.5px}
  .bt-dot {width:8px;height:8px;border-radius:50%;background:var(--fg3)}
  .bt-dot.on {background:#62d697;box-shadow:0 0 0 4px #62d69722}
  .bt-pill {font-size:11.5px;padding:2px 8px;border-radius:999px;background:var(--raise);color:var(--fg2)}
  .bt-subhead {margin:14px 0 4px;padding-top:10px;border-top:1px solid var(--soft-line);font-size:12px;font-weight:700;text-transform:uppercase;letter-spacing:.04em;color:var(--fg3)}
  .bt-list {display:grid;gap:8px;margin-top:6px}
  .bt-dev {display:flex;align-items:center;justify-content:space-between;gap:12px;padding:10px 12px;border-radius:12px;background:var(--raise);border:1px solid var(--soft-line);flex-wrap:wrap}
  .bt-dev.on {border-color:color-mix(in srgb,var(--acc) 45%,transparent)}
  .bt-dev-info {display:grid;gap:2px;min-width:0}
  .bt-dev-info b {font-size:13.5px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
  .bt-dev-info small {font-size:12px;color:var(--fg3)}
  .bt-dev-acts {display:flex;align-items:center;gap:8px;flex-wrap:wrap}
  .bt-auto {margin:0}
</style>
