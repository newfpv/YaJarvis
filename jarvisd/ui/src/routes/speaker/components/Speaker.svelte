<script module>
  const timezones = [
    ["Europe/Kaliningrad", "Калининград (UTC+2)"],
    ["Europe/Moscow", "Москва (UTC+3)"],
    ["Europe/Minsk", "Минск (UTC+3)"],
    ["Europe/Kyiv", "Киев"],
    ["Europe/Samara", "Самара (UTC+4)"],
    ["Asia/Yekaterinburg", "Екатеринбург (UTC+5)"],
    ["Asia/Almaty", "Алматы (UTC+5)"],
    ["Asia/Omsk", "Омск (UTC+6)"],
    ["Asia/Novosibirsk", "Новосибирск (UTC+7)"],
    ["Asia/Krasnoyarsk", "Красноярск (UTC+7)"],
    ["Asia/Irkutsk", "Иркутск (UTC+8)"],
    ["Asia/Yakutsk", "Якутск (UTC+9)"],
    ["Asia/Vladivostok", "Владивосток (UTC+10)"],
    ["Asia/Magadan", "Магадан (UTC+11)"],
    ["Asia/Kamchatka", "Камчатка (UTC+12)"],
    ["Europe/Berlin", "Берлин"],
    ["Europe/London", "Лондон"],
    ["UTC", "UTC"],
  ];

  const languages = [["ru", "Русский"], ["en", "English"], ["uk", "Українська"], ["kk", "Қазақша"], ["", "Определять самому"]];
  const services = [
    ["alice", "Алиса", "Команды умного дома Яндекса выполняет Алиса", () => true],
    ["yandexmusic", "Яндекс Музыка", "Музыку включает Алиса. Выключено — YouTube", () => true],
    ["smartlife", "Smart Life", "Напрямую по домашней сети — быстрее всего", (state) => state.smartlife?.signed_in],
    ["xiaomi", "Xiaomi Home", "Через облако Xiaomi: пылесос, увлажнитель, лампы Mi Home", (state) => state.xiaomi?.signed_in],
    ["yandex", "Яндекс Умный дом", "Сам Джарвис через API Яндекса, без Алисы — нужен токен", (state) => !!state.keys?.yandex],
    ["homeassistant", "Home Assistant", "Ваш сервер Home Assistant", (state) => state.home_assistant?.configured],
  ];

  const ranges = [
    {
      key: "wake_sensitivity", label: "Чувствительность", min: 1, max: 10, step: 1,
      hint: "Выше — слышит издалека, но чаще срабатывает зря. Ниже — звать нужно чётче.",
      format: String, message: "Чувствительность сохранена",
    },
    {
      key: "mic_gain_db", label: "Общее усиление микрофона", min: 0, max: 42, step: 3,
      hint: "Если колонка слышит только вблизи. Прибавляйте по 6 дБ: слишком много — больше ложных срабатываний.",
      format: (value) => `+${value} дБ`, message: "Общее усиление микрофона сохранено",
    },
    {
      key: "mic_boost_db", label: "Усиление микрофона для ИИ", min: 5, max: 24, step: 1,
      hint: "Минимум +5 дБ. Если ассистент переспрашивает, прибавьте ещё. На слово активации не влияет.",
      format: (value) => `+${value} дБ`, message: "Усиление микрофона сохранено",
    },
  ];

  const musicVolumeRange = {
    key: "music_volume",
    label: "Громкость музыки",
    min: 10,
    max: 100,
    step: 5,
    hint: "Для YouTube и плагинов. Громкость Яндекс Музыки задаёт сама колонка.",
    format: (value) => `${value}%`,
    message: "Громкость музыки сохранена",
  };

  const aliceDuckRange = {
    key: "alice_duck_db",
    label: "Насколько приглушать",
    min: 6,
    max: 30,
    step: 2,
    format: (value) => `−${value} дБ`,
    message: "Глубина приглушения сохранена",
  };

  const nightDefaults = { enabled: false, from: "23:00", to: "08:00", voice: 20, bright: 10, speaker: 3 };
</script>

<script>
  import SettingSelect from "#components/SettingSelect.svelte";
  import SettingRange from "#components/SettingRange.svelte";
  import { onMount } from "svelte";
  import { SvelteSet } from "svelte/reactivity";
  import { page } from "$app/state";
  import { goto } from "$app/navigation";
  import { ask } from "#helpers/ask.js";
  import { settingFor } from "#helpers/preferences.js";
  import House from "./House.svelte";
  import VoiceGlobal from "./VoiceGlobal.svelte";
  import Rooms from "./Rooms.svelte";
  import MicTest from "./MicTest.svelte";
  import SystemSounds from "./SystemSounds.svelte";
  import HearingWizard from "./HearingWizard.svelte";
  import BluetoothCard from "./BluetoothCard/BluetoothCard.svelte";
  import { untilText } from "#helpers/clock.js";
  import { api, toast } from "#helpers/core.js";
  import { S, reload } from "#state/panelState.js";
  import { musicData } from "#state/player.js";
  import Lighting from "./Lighting/Lighting.svelte";
  import NightMode from "./NightMode/NightMode.svelte";
  import { DNS_PROVIDERS, bestKind, findPreset, kindOf, kindsFor, presetValue, providerLabel } from "./dnsPresets.js";

  const controller = new AbortController();
  const { signal } = controller;
  const pending = new SvelteSet();
  let writes = Promise.resolve();
  let state = $state.raw(S);
  let rangesInEdit = $state({});
  let settings = $derived(state.settings);
  let word = $derived(settings.wake_word || "Джарвис");
  let timezone = $derived(settings.timezone || "UTC");
  let bargePaused = $derived(state.speaker?.barge_in_paused_until || 0);
  let language = $derived(settings.language ?? "ru");
  let current = $derived(settingFor(page.url));
  let section = $derived(current?.[2].split("#")[1] || "audio");
  let supportsBattery = $derived(state.speaker?.model_id === "mini3pro");
  let dnsBackend = $derived(state.dns?.backend || "none");
  let dnsDot = $derived(!!state.dns?.dot);
  let dnsDoh = $derived(!!state.dns?.doh);
  let dnsMode = $derived(settings.dns_mode || "auto");
  let dnsCaps = $derived({ dot: dnsDot, doh: dnsDoh });
  let dnsKinds = $derived(kindsFor(dnsCaps));
  // Готовый сервер считается выбранным, только пока действуют свои серверы.
  let dnsPreset = $derived(dnsMode === "custom" ? findPreset(settings.dns_servers) : null);
  let dnsProvider = $derived(DNS_PROVIDERS.find((p) => p.id === dnsPreset?.provider));
  // Шифрование, выбранное раньше сервера: сохранится вместе с ним.
  let dnsKindPick = $state("");
  let dnsKind = $derived.by(() => {
    const kind = dnsPreset?.kind || dnsKindPick || (dnsMode === "custom" && kindOf(settings.dns_servers)) || bestKind(dnsCaps);
    return dnsKinds.some((k) => k.id === kind) ? kind : "plain";
  });
  // Режим и серверы применяются на колонке по очереди, поэтому второй выбор ждёт первого.
  let dnsBusy = $derived(pending.has("dns_servers") || pending.has("dns_mode"));
  let battery = $state.raw(null);
  let readingBattery = $state(false);
  async function readBattery() {
    readingBattery = true;
    try {
      battery = await api("POST", "/api/hw/battery", {}, { signal });
    } catch (e) {
      if (!signal.aborted) toast(e.message);
    } finally {
      readingBattery = false;
    }
  }
  $effect(() => {
    if (section === "system" && supportsBattery) void readBattery();
    else battery = null;
  });
  $effect(() => {
    if (section === "wake") void checkMics();
  });
  // Расписание открывается окном на главной; старые ссылки ведут туда.
  $effect(() => {
    const hash = page.url.hash;
    if (hash === "#alarms" || hash === "#reminders") void goto("/" + hash, { replaceState: true });
  });

  let modes = $derived(settings.modes || {});
  let vqe = $state.raw(null);
  function patchMode(key,value) {
    // Только изменённое: остальное с тех пор могли поменять голосом.
    return save("modes."+key,()=>({modes:{[key]:value}}),"Настройки сохранены");
  }
  async function checkMics() {
    try { vqe = await api("GET","/api/hw/vqe",undefined,{signal}); }
    catch { vqe = null; }
  }
  let night = $derived({ ...nightDefaults, ...settings.night });
  let tapScenes = $state.raw([]);
  let haOn = $derived(!!state.home_assistant?.configured);
  $effect(() => {
    if (section !== "modes" || !haOn) return;
    api("GET", "/api/home-assistant", undefined, { signal })
      .then((data) => tapScenes = (data.entities || []).filter((e) => e.entity_id.startsWith("scene.")))
      .catch(() => {});
  });
  // Двойное касание занято сценарием умного дома — старая настройка не действует.
  let tapScenario = $state(false);
  $effect(() => {
    if (section !== "modes") return;
    api("GET", "/api/home", undefined, { signal })
      .then((data) => tapScenario = !!data.double_tap_used)
      .catch(() => {});
  });

  onMount(() => () => controller.abort());

  async function refresh() {
    await reload();
    state = S;
  }

  function enqueue(key, write) {
    pending.add(key);
    const operation = writes.then(write).catch((error) => {
      if (!signal.aborted) {
        toast(error.message, true);
        void refresh().catch(() => {});
      }
    }).finally(() => pending.delete(key));
    writes = operation;
    return operation;
  }

  function saveCueText(key, value) {
    const lines = value.split("\n").map((line) => line.trim()).filter(Boolean);
    if (!lines.length || lines.length > 20 || lines.some((line) => [...line].length > 60)) {
      toast("Введите от 1 до 20 фраз по 60 символов");
      return;
    }
    return save(key, () => ({ [key]: lines.join("\n") }), "Фразы сохранены");
  }

  function save(key, getChanges, message) {
    return enqueue(key, async () => {
      const changes = getChanges();
      await api("PUT", "/api/settings", changes);
      const next = { ...settings, ...changes };
      for (const part of ["home_use", "modes", "night"]) {
        if (changes[part]) next[part] = { ...settings[part], ...changes[part] };
      }
      state = { ...state, settings: next };
      await refresh();
      if (key === "hybrid_alice" && state.standalone?.local_wake) {
        void followWake(changes.hybrid_alice);
      }
      if (!signal.aborted) toast(typeof message === "function" ? message(changes) : message);
    });
  }

  const presets = [["Ровно",[0,0,0]],["Бас",[4,0,-1]],["Вокал",[-2,3,1]],["Рок",[3,-1,3]],["Подкаст",[-4,3,0]]];
  let eqIndex = $derived(presets.findIndex(([,bands])=>bands.every((n,i)=>settings.music_eq?.[i]===n)));

  async function saveEq(index, value) {
    const next = index < 0 ? [0, 0, 0] : [...(settings.music_eq || [0, 0, 0])];
    if (index >= 0) next[index] = value;
    await save("music_eq", () => ({ music_eq: next }), index < 0 ? "Эквалайзер сброшен" : "Эквалайзер сохранён");
  }

  let wakeCheck = 0;
  async function followWake(value) {
    const id = ++wakeCheck;
    const desired = value && !state.standalone?.factory_input ? "yandex" : "alice";
    for (let attempt = 0; attempt < 26; attempt++) {
      await new Promise(resolve => setTimeout(resolve, 2000));
      if (signal.aborted || id !== wakeCheck) return;
      try { await refresh(); } catch { continue; }
      if (signal.aborted || id !== wakeCheck || settings.hybrid_alice !== value) return;
      if (state.standalone?.factory_wake === desired && state.speaker?.mic) {
        toast(value ? "«Алиса» вызывает Джарвиса" : "Штатная «Алиса» снова включена");
        return;
      }
    }
    if (!signal.aborted && id === wakeCheck) toast("Смена имени не подтверждена. Проверьте микрофон и журнал.", true);
  }

  function saveToggle(key, value, onMessage, offMessage) {
    void save(key, () => ({ [key]: value }), value ? onMessage : offMessage);
  }

  function setPrefixes(owner, enabled) {
    return enqueue("prefix-" + owner.id, async () => {
      await api("POST", "/api/plugins/" + encodeURIComponent(owner.id) + "/voice-prefixes", enabled ? owner.prefixes : []);
      await refresh();
    });
  }

  function setWakeAccess(owner, recognizer) {
    return enqueue("wake-" + owner.id, async () => {
      const grant = recognizer ? { phrase: owner.phrase, stt: recognizer } : null;
      await api("POST", "/api/plugins/" + encodeURIComponent(owner.id) + "/wake-access", { grant });
      await refresh();
    });
  }

  let rebooting = $state(false);
  let wifiApStarting = $state(false);
  async function startWifiAp() {
    if (wifiApStarting) return;
    if (!await ask("Включить точку доступа YaJarvis-Setup? Колонка временно отключится от текущего Wi-Fi (до 10 минут или до выбора новой сети).")) {
      return;
    }
    wifiApStarting = true;
    try {
      const res = await api("POST", "/api/wifi/setup/start");
      toast(`Точка доступа ${res?.ssid || "YaJarvis-Setup"} запускается — подключитесь с телефона к ней`);
    } catch (error) {
      toast(error.message, true);
    } finally {
      wifiApStarting = false;
    }
  }
  async function saveNoAlice(value) {
    if (value && !await ask("Выключить Алису? Таймеры и громкость перейдут к Джарвису. Вместе с Алисой на колонке остановится хаб умного дома Яндекса: устройства Zigbee и Matter, подключённые через эту колонку, будут не в сети, пока режим включён. Джарвис перезапустится, это займёт около 20 секунд.")) {
      return;
    }
    void enqueue("standalone_no_alice", async () => {
      const res = await api("POST", "/api/standalone/no-alice", { enabled: value });
      state = { ...state, settings: { ...settings, standalone_no_alice: value } };
      if (res?.reboot_required) {
        void refresh();
        if (!signal.aborted) toast("Флаг переключён — перезагрузите колонку кнопкой ниже");
      } else if (!signal.aborted) {
        toast(value ? "Выключаю Алису — Джарвис перезапустится" : "Возвращаю Алису — Джарвис перезапустится");
      }
    });
  }
  async function rebootSpeaker() {
    if (rebooting || !await ask("Перезагрузить колонку сейчас?")) return;
    rebooting = true;
    try {
      await api("POST", "/api/standalone/reboot");
      toast("Колонка перезагружается…");
    } catch (error) {
      toast(error.message, true);
    } finally {
      rebooting = false;
    }
  }

  function saveService(id, name, value) {
    void save(id, () => ({ home_use: { [id]: value } }), `${name}: ${value ? "используется" : "не используется"}`);
  }

  function saveText(event, key) {
    const input = event.currentTarget;
    const value = input.value.trim();
    input.value = value;
    const message = key === "city"
      ? "Город сохранён"
      : key === "local_domain"
        ? (value ? `Локальный домен сохранён: http://${value.replace(/\.local\.?$/i, "").toLowerCase()}.local` : "Локальный домен по умолчанию: http://yajarvis.local")
        : key === "dns_servers"
          ? (value ? `DNS сохранён: ${value}` : "DNS снова берётся из системы")
          : value ? `Колонка стоит: ${value}` : "Комната колонки не задана";
    if (key === "dns_servers") {
      // Свои серверы вписаны руками: прежний выбор шифрования к ним не относится.
      dnsKindPick = "";
      void save("dns_servers", () => ({ dns_servers: value, dns_mode: value ? "custom" : "auto" }), message);
      return;
    }
    void save(key, () => ({ [key]: value }), message);
  }

  function applyDnsPreset(select, providerId, kind, shown) {
    const provider = DNS_PROVIDERS.find((p) => p.id === providerId);
    const value = presetValue(providerId, kind);
    if (!provider || !value) return;
    void save("dns_servers", () => ({ dns_servers: value, dns_mode: "custom" }), `DNS: ${provider.title}`)
      // Колонка могла отказать (сервер не ответил): список показывает то, что действует на самом деле.
      .finally(() => { select.value = shown(); });
  }

  function pickDnsProvider(event) {
    const select = event.currentTarget;
    applyDnsPreset(select, select.value, dnsKind, () => dnsPreset?.provider || "");
  }

  function pickDnsKind(event) {
    const select = event.currentTarget;
    // Выбор запоминаем всегда: он пригодится, когда сервер выберут заново.
    dnsKindPick = select.value;
    if (dnsPreset) applyDnsPreset(select, dnsPreset.provider, select.value, () => dnsKind);
  }

  function saveDnsMode(event) {
    const mode = event.currentTarget.value;
    if (mode === "custom" && !(settings.dns_servers || "").trim()) {
      toast("Сначала укажите DNS-серверы в поле ниже", true);
      event.currentTarget.value = dnsMode;
      return;
    }
    const message = mode === "dhcp"
      ? "DNS берётся только из DHCP"
      : mode === "custom"
        ? "Применяются свои DNS-серверы"
        : "DNS как настроено сетью";
    void save("dns_mode", () => ({ dns_mode: mode }), message);
  }

  function saveTimezone(event) {
    const input = event.currentTarget;
    const value = input.value;
    input.value = timezone;
    void save("timezone", () => ({ timezone: value }), "Часовой пояс сохранён — время в журнале тоже по нему");
  }

  function saveLanguage(value, label) {
    void save("language", () => ({ language: value }), value ? `Язык: ${label}` : "Язык определяется сам");
  }

  function saveRange(range, value) {
    const { key, message } = range;
    return save(key, () => ({ [key]: value }), message);
  }

  function saveNight(key, value) {
    return save("night." + key, () => ({ night: { [key]: value } }), () =>
      night.enabled ? `Ночной режим: ${night.from}–${night.to}` : "Ночной режим выключен");
  }
</script>

{#snippet settingSection(title, description, fields)}
  <section class="sec">
    <div class="sec-h"><h2>{title}</h2>{#if description}<p>{description}</p>{/if}</div>
    <div class="sec-b">{@render fields()}</div>
  </section>
{/snippet}

{#snippet toggle(label, key, checked, onChange, hint = "", blocked = false)}
  <div class="f">
    <label for={"speaker-" + key}>{label}</label>
    <SettingSelect id={"speaker-" + key} {label} value={checked} disabled={blocked || pending.has(key)} onchange={onChange} />
    {#if hint}<small>{hint}</small>{/if}
  </div>
{/snippet}

<header class="ph"><h1>{current?.[1]}</h1></header>



{#snippet wakeAccess()}
  {#each state.plugin_wakes.commands as owner (owner.id)}
    {@render toggle(owner.name + " · после «" + word + "»", "prefix-" + owner.id,
      owner.approved.length > 0, (enabled) => setPrefixes(owner, enabled),
      "Начало команды: " + owner.prefixes.join(", ") + (owner.approved.length && owner.approved.join() !== owner.prefixes.join() ? ". Список изменился: для нового списка выключите доступ и включите снова." : ""))}
  {/each}
  {#each state.plugin_wakes.owners as owner (owner.id)}
    <div class="f">
      <label for={"wake-" + owner.id}>{owner.name} · «{owner.phrase || owner.grant?.phrase}»</label>
      <select id={"wake-" + owner.id} value={owner.grant?.stt || ""}
        disabled={pending.has("wake-" + owner.id)}
        onchange={(event) => {
          const field = event.currentTarget;
          const selected = field.value;
          field.value = owner.grant?.stt || "";
          void setWakeAccess(owner, selected);
        }}>
        <option value="">Доступ выключен</option>
        {#if owner.grant && !state.plugin_wakes.recognizers.some((r) => r.id === owner.grant.stt)}
          <option value={owner.grant.stt} disabled>{owner.grant.stt} · недоступен</option>
        {/if}
        {#each state.plugin_wakes.recognizers as recognizer}
          <option value={recognizer.id} disabled={!owner.running || !owner.available}>
            Разрешить через {recognizer.name}
          </option>
        {/each}
      </select>
      {#if !state.spotcmd_available}<small>На колонке недоступен распознаватель коротких команд.</small>
      {:else if !owner.available}<small>Фраза недоступна на этой колонке или занята системной командой.</small>
      {:else if !owner.running}<small>Для вызова включите плагин.</small>
      {:else if !state.plugin_wakes.recognizers.length}<small>Включите плагин локального распознавания речи.</small>
      {:else if owner.grant && !owner.ready}<small>Назначение недоступно. Проверьте фразу и распознаватель.</small>{/if}
    </div>
  {/each}
{/snippet}

{#snippet homeFields()}
  {@const yandexMusicPluginReady = (state.plugins?.enabled || []).includes("yandex-music")}
    {#each services as [id, name, description, ready] (id)}
      {@const disabledByStandalone = !!settings.standalone_no_alice && (id === "alice" || (id === "yandexmusic" && !yandexMusicPluginReady))}
      {@const available = !!ready(state) && !disabledByStandalone}
      {@const checked = available && settings.home_use?.[id] !== false}
      <div class="f">
        <label for={"home-" + id}>{name}</label>
        <SettingSelect id={"home-" + id} label={name} value={checked} disabled={!available || pending.has(id)}
          onchange={(next) => saveService(id, name, next)} />
        <small>{description}{#if id === "yandexmusic" && settings.standalone_no_alice}{#if yandexMusicPluginReady} · через плагин «Яндекс Музыка» (без Алисы){:else} · без Алисы нужен <a href="/connections">плагин «Яндекс Музыка»</a>{/if}{:else if disabledByStandalone} · отключено режимом «Без Алисы»{:else if !ready(state)} · <a href="/connections">сначала подключите</a>{/if}</small>
      </div>
    {/each}
{/snippet}

{#snippet aliceModeFields()}
  {@render toggle("Режим без Алисы", "standalone_no_alice", !!settings.standalone_no_alice,
    saveNoAlice,
    settings.hybrid_alice ? "Сначала отключите вызов Джарвиса по имени «Алиса»." : "Таймеры, громкость и Bluetooth — у Джарвиса. Хаб умного дома Яндекса на этой колонке тоже выключается: устройства Zigbee и Matter, подключённые через неё, будут не в сети. Переключается сразу; если микрофоны или часы не подхватятся, перезагрузите колонку.",
    !settings.standalone_no_alice && (!!settings.hybrid_alice || pending.has("hybrid_alice") || state.standalone?.factory_wake === "switching"))}
  {@render toggle("Использовать «Алиса» в контуре Джарвиса", "hybrid_alice", !!settings.hybrid_alice,
    (value) => saveToggle("hybrid_alice", value, state.standalone?.factory_input ? "Подключаю Джарвиса к штатной «Алисе»" : state.standalone?.local_wake ? "Переключаю модель на «Яндекс»" : "Проверяю имя", state.standalone?.local_wake ? "Возвращаю штатную «Алису»" : "Дополнительный вызов отключён"),
    settings.standalone_no_alice ? "Сначала выключите режим без Алисы."
      : state.standalone?.factory_wake === "switching" ? "Переключаю модель. Микрофон скоро подключится."
      : state.standalone?.factory_input ? "Штатная «Алиса» распознаёт вопрос, отвечает Джарвис. Вызов по имени «Яндекс» отключён."
      : state.standalone?.alice_wake_available === false ? "На колонке нет модели «Алиса»."
      : !state.standalone?.local_wake && state.standalone?.factory_wake !== "yandex" ? "Выберите имя «Яндекс» в приложении «Дом с Алисой», затем обновите страницу."
      : "«Алиса» вызывает активный профиль Джарвиса, «Яндекс» — штатного ассистента. Имя профиля тоже работает.",
    !settings.hybrid_alice && (!!settings.standalone_no_alice || pending.has("standalone_no_alice") || state.standalone?.alice_wake_available === false))}
  {#if state.standalone?.reboot_required}
    <div class="f">
      <label for="speaker-reboot">{settings.standalone_no_alice ? "Алиса ещё работает" : "Алиса ещё не вернулась"}</label>
      <button id="speaker-reboot" type="button" class="btn" disabled={rebooting} onclick={rebootSpeaker}>
        {rebooting ? "Перезагружаю…" : "Перезагрузить"}
      </button>
      <small>Если через минуту ничего не изменилось, перезагрузите колонку.</small>
    </div>
  {/if}
  {#if settings.standalone_no_alice && state.standalone?.alice_running === false && !state.speaker?.mic && !state.speaker?.muted}
    <p class="muted">Алиса выключена. Микрофон пока не передаёт звук. Джарвис пробует восстановить захват. Подробности в разделе «Логи».</p>
  {:else if state.standalone?.vqe_fallback_raw}
    <p class="muted">Микрофон работает в резервном режиме без штатного VQE/шумоподавления — на громкой музыке распознавание может ухудшаться.</p>
  {/if}

{/snippet}

{#snippet standaloneFields()}
  {#if !settings.standalone_no_alice}
  {@render toggle("Локальные таймеры и будильники", "native_timers", settings.native_timers !== false,
    (value) => saveToggle("native_timers", value, "Локальные таймеры и будильники включены", "Локальные таймеры и будильники выключены"),
    "Таймеры, будильники и напоминания ведёт Джарвис, а не Алиса.")}
  {/if}
  {#if state.standalone?.rnnt_available}
    {@render modeSwitch("offline_speech","Распознавать команды на колонке","Быстрые команды без интернета. Фразы для ответов — в разделе «Голос» ассистента.")}
  {/if}
  {#if state.standalone?.alice_confirmations_available}
    {@render modeSwitch("alice_confirmations","Короткие ответы Алисы","После команды для света или таймера колонка сразу скажет «Есть» или «Хорошо».")}
  {/if}
  {#if state.standalone?.offline_commands_available === false}
    <p class="muted">Офлайн-команды умного дома недоступны на этой прошивке.</p>
  {:else}
    {@render toggle("Офлайн-команды умного дома", "offline_home_commands", !!settings.offline_home_commands,
      (value) => saveToggle("offline_home_commands", value, "Офлайн-команды умного дома включены", "Офлайн-команды умного дома выключены"),
      "«Включи свет», «закрой шторы» — без слова активации и без интернета.")}
  {/if}
  <div class="f">
    <label for="command-model">Обработчик офлайн-команд</label>
    <select id="command-model" value={settings.command_model || "command"} disabled={pending.has("command_model")}
      onchange={(event) => {
        const mode = event.currentTarget.value;
        void save("command_model", () => ({ command_model: mode }), "Модель команд сохранена");
      }}>
      <option value="command">Command</option>
      <option value="compare" disabled={!state.standalone?.recognizer_ready}>Сравнить обе</option>
      <option value="recognizer" disabled={!state.standalone?.recognizer_ready}>SpotterRecognizer</option>
    </select>
    <small>{#if !state.standalone?.recognizer_ready}Доступен только Command.{:else if settings.command_model === "compare"}Command выполняет короткие команды. Результаты обеих моделей можно сравнить в логах.{:else}Распознаёт короткие команды для музыки, громкости и умного дома.{/if}</small>
  </div>
{/snippet}


{#snippet wifiSetupFields()}
  <div class="f">
    <label for="s-local-domain">Локальный домен (.local)</label>
    <input id="s-local-domain" type="text" value={settings.local_domain || ""} disabled={pending.has("local_domain")}
      placeholder="yajarvis" autocomplete="off" spellcheck="false" onchange={(event) => saveText(event, "local_domain")}>
    <small>Адрес панели: http://{state.speaker?.local_domain || "yajarvis.local"}{state.speaker?.panel_port && state.speaker.panel_port !== 80 ? `:${state.speaker.panel_port}` : ""}</small>
  </div>
  <div class="f">
    <label for="s-dns-mode">DNS</label>
    <select id="s-dns-mode" value={dnsMode} disabled={pending.has("dns_mode") || dnsBackend === "none"} onchange={saveDnsMode}>
      <option value="auto">Автоматически (как в системе)</option>
      {#if dnsBackend === "unbound"}
        <option value="dhcp">Только DNS из DHCP (без серверов Яндекса)</option>
      {/if}
      <option value="custom">Свои серверы</option>
    </select>
    {#if dnsBackend === "none"}
      <small>Штатный Unbound на этой модели не найден — настройка DNS недоступна.</small>
    {:else if dnsBackend === "android"}
      <small>Системный DNS Android. Пусто — автоматически от сети; пустое поле и режим «Автоматически» возвращают DNS от Wi-Fi. Только IP-адреса.</small>
    {:else if dnsMode === "dhcp"}
      <small>Используется только DNS из DHCP/роутера, облачные серверы Яндекса убираются. Подходит для AdGuard Home по DHCP.</small>
    {:else if dnsMode === "custom"}
      <small>Через запятую или пробел, до трёх адресов одного вида: 1.1.1.1, 8.8.8.8. {#if dnsDot}DoT: tls://1.1.1.1#cloudflare-dns.com.{/if} {#if dnsDoh}DoH: https://cloudflare-dns.com/dns-query; для своего DoH-сервера добавьте его IP после #: https://dns.example/dns-query#203.0.113.1. Если DoH-сервер не ответит, колонка спросит DNS роутера или найдёт адрес сама, уже без шифрования.{/if} Локальные домены из DHCP идут через DNS из DHCP.</small>
    {:else}
      <small>Штатный DNS колонки: серверы из облака и DHCP, локальные домены работают как настроено сетью. Если на роутере свои правила DNS и какой-то сервис с колонки не открывается, выберите «Только DNS из DHCP».</small>
    {/if}
    {#if state.dns?.error}
      <p class="err" role="alert">{state.dns.error}</p>
    {/if}
  </div>
  {#if dnsBackend !== "none"}
    <div class="f">
      <label for="s-dns-preset">Готовые DNS-серверы</label>
      <select id="s-dns-preset" value={dnsPreset?.provider || ""} disabled={dnsBusy} onchange={pickDnsProvider}>
        {#if !dnsPreset}
          <option value="">{dnsMode === "custom" ? "Свои серверы" : "Выбрать…"}</option>
        {/if}
        {#each DNS_PROVIDERS as provider (provider.id)}
          <option value={provider.id}>{providerLabel(provider)}</option>
        {/each}
      </select>
      {#if dnsProvider}
        <small>{dnsProvider.note} Адреса: {dnsProvider.ips.join(", ")}.</small>
      {:else}
        <small>Выбор сразу сохранит серверы и включит «Свои серверы». Сначала колонка проверит, что сервер отвечает: это занимает до 20 секунд.</small>
      {/if}
    </div>
    {#if dnsKinds.length > 1}
      <div class="f">
        <label for="s-dns-kind">Шифрование DNS</label>
        <select id="s-dns-kind" value={dnsKind} disabled={dnsBusy} onchange={pickDnsKind}>
          {#each dnsKinds as kind (kind.id)}
            <option value={kind.id}>{kind.title}</option>
          {/each}
        </select>
        <small>С шифрованием провайдер обычно не видит, какие адреса запрашивает колонка. DoT надёжнее. DoH выручает, если DoT в вашей сети закрыт; когда сервер DoH медлит или недоступен, колонка спрашивает DNS роутера без шифрования, чтобы не остаться без интернета.{#if !dnsPreset}{" "}Действует для готовых серверов: применится, когда выберете сервер выше.{/if}</small>
      </div>
    {/if}
  {/if}
  <div class="f">
    <label for="s-dns-servers">Свои DNS-серверы</label>
    <input id="s-dns-servers" type="text" value={settings.dns_servers || ""} disabled={pending.has("dns_servers") || dnsBackend === "none"}
      placeholder={dnsDoh ? "1.1.1.1, tls://1.1.1.1#cloudflare-dns.com или https://cloudflare-dns.com/dns-query" : dnsDot ? "1.1.1.1 или tls://1.1.1.1#cloudflare-dns.com" : "1.1.1.1, 8.8.8.8"} autocomplete="off" spellcheck="false" onchange={(event) => saveText(event, "dns_servers")}>
  </div>
  <div class="f">
    <label for="wifi-ap">Другая сеть Wi-Fi</label>
    <button id="wifi-ap" type="button" class="btn" disabled={wifiApStarting} onclick={startWifiAp}>
      {wifiApStarting ? "Включаю…" : "Включить точку доступа"}
    </button>
    <small>Колонка включит сеть YaJarvis-Setup для настройки. То же — 5 нажатий кнопки микрофона.</small>
  </div>
{/snippet}

{#snippet locationFields()}
  <div class="f">
    <label for="s-room">Комната</label>
    <input id="s-room" type="text" list="s-rooms" value={settings.speaker_room || ""} disabled={pending.has("speaker_room")}
      placeholder="Например, Зал" autocomplete="off" onchange={(event) => saveText(event, "speaker_room")}>
    <datalist id="s-rooms">
      {#each state.rooms || [] as room}<option value={room}></option>{/each}
    </datalist>
    <small>«Выключи свет» без названия комнаты Джарвис выполнит здесь.</small>
  </div>
  <div class="f">
    <label for="s-city">Город</label>
    <input id="s-city" type="text" value={settings.city || ""} disabled={pending.has("city")}
      placeholder="Например, Москва" onchange={(event) => saveText(event, "city")}>
  </div>
  <div class="f">
    <label for="s-tz">Часовой пояс</label>
    <select id="s-tz" value={timezone} disabled={pending.has("timezone")} onchange={saveTimezone}>
      {#if !timezones.some(([id]) => id === timezone)}
        <option value={timezone}>{timezone}</option>
      {/if}
      {#each timezones as [id, label] (id)}<option value={id}>{label}</option>{/each}
    </select>
  </div>
{/snippet}

{#snippet wakeFields()}

  {@render toggle("Откликаться на слово активации", "wake_enabled", !!settings.wake_enabled,
    (value) => saveToggle("wake_enabled", value, "Джарвис снова слушает", "Джарвис больше не откликается на слово"),
    "Выключите, если Джарвис нужен только по кнопке «Поговорить». Алиса работает в любом случае.")}
  {@render toggle("Перебивать ответ словом активации", "wake_interrupt", settings.wake_interrupt !== false,
    (value) => saveToggle("wake_interrupt", value, "Слово активации перебивает ответ", "Слово активации не перебивает ответ"),
    "Отключите, если колонка обрывает свой ответ на первом слове. «Стоп» работает всегда.")}
  {@render toggle("Перебивать голосом", "voice_barge_in", settings.voice_barge_in !== false,
    (value) => saveToggle("voice_barge_in", value, "Джарвиса можно перебить голосом", "Перебивание голосом выключено"),
    bargePaused
      ? `Колонка три раза оборвала ответ сама, поэтому до ${untilText(bargePaused, new Date(), timezone)} её прерывают только «стоп» и имя. Чтобы вернуть сразу, выключите и включите этот пункт.`
      : "Начните говорить во время ответа — Джарвис замолчит и выслушает. Если колонка обрывает себя, она сама отключит это на время.")}
  {@render toggle("Не отвечать, когда говорят о нём", "ignore_mentions", settings.ignore_mentions !== false,
    (value) => saveToggle("ignore_mentions", value, "Джарвис не вмешивается, когда говорят о нём", "Джарвис отвечает на любое упоминание"),
    "Имя прозвучало в чужом разговоре («Джарвис вчера не понял») — колонка промолчит.")}
  {@render toggle("Не отвлекаться на имена других ассистентов", "keep_assistant", settings.keep_assistant !== false,
    (value) => saveToggle("keep_assistant", value, "Во время разговора чужое имя не сработает", "Имя другого ассистента переключит разговор на него"),
    "Говорите с Яндексом и вспомнили Джарвиса — Джарвис не вмешается. Закончите разговор, и имена снова работают у всех.")}
  {@render toggle("Отвечать шёпотом на шёпот", "whisper_reply", settings.whisper_reply !== false,
    (value) => saveToggle("whisper_reply", value, "На шёпот Джарвис ответит шёпотом", "Джарвис всегда отвечает в голос"),
    "Позовите и спросите шёпотом. Шепчет голос Gemini, у остальных — свой голос, но совсем тихо.")}
  <div class="f">
    <label for="chat-quiet">Режим общения</label>
    <SettingSelect id="chat-quiet" label="Когда закончить режим общения" value={settings.chat_quiet_min || 5}
      options={[[1, "до минуты тишины"], [3, "до 3 минут тишины"], [5, "до 5 минут тишины"], [10, "до 10 минут тишины"], [20, "до 20 минут тишины"]]} disabled={pending.has("chat_quiet_min")}
      onchange={(minutes) => save("chat_quiet_min", () => ({ chat_quiet_min: Number(minutes) }), "Режим общения настроен")} />
    <small>Скажите «Джарвис, давай пообщаемся»: дальше имя не нужно, паузы и рассуждения вслух разговор не закроют. Закончить — «стоп» или «пока». Всё это время звук уходит голосовому ИИ, а кольцо светится.</small>
  </div>
  {@render toggle("Звук окончания", "end_chime", settings.end_chime === true,
    (value) => saveToggle("end_chime", value, "Звук окончания включён", "Звук окончания выключен"),
    "Короткий нисходящий сигнал, когда Джарвис перестал слушать после ответа.")}
  {@render toggle("Быстрый отклик", "wake_reply_enabled", settings.wake_reply_enabled !== false,
    (value) => saveToggle("wake_reply_enabled", value, "Отклик включён", "Отклик выключен"),
    "После слова активации Джарвис отвечает голосом или коротким сигналом.")}
  {#if settings.wake_reply_enabled !== false}
    <div class="f">
      <label for="wake-reply-sound">Чем откликаться</label>
      <SettingSelect id="wake-reply-sound" label="Чем откликаться" value={settings.wake_reply_sound || "voice"}
        options={[["voice", "Голосом из кеша"], ["alice", "Системным звуком"], ["factory", "Заводские отклики Станции"], ["native", "Алиса произносит фразу"]]} disabled={pending.has("wake_reply_sound")}
        onchange={(id) => save("wake_reply_sound", () => ({ wake_reply_sound: id }), "Способ отклика сохранён")} />
    </div>
    {#if settings.wake_reply_sound === "native"}
      <div class="f">
        <label for="alice-wake">Фразы вызова, по одной на строку</label>
        <textarea id="alice-wake" rows="4" value={settings.alice_wake_phrases}
          onchange={(e) => saveCueText("alice_wake_phrases", e.currentTarget.value)}></textarea>
        <small>Алиса произнесёт текст после паузы. При музыке и в режиме без Алисы отклик пропускается.</small>
      </div>
    {:else}
    {#if settings.wake_reply_sound === "factory"}
      <small>Используются записи из прошивки Станции. Если их нет, колонка пропустит отклик.</small>
    {/if}
    {@render toggle("Мгновенный отклик", "wake_reply_instant", !!settings.wake_reply_instant,
      (value) => saveToggle("wake_reply_instant", value, "Отклик сразу вместе с кольцом", "Отклик после короткой паузы"),
      "Звук сразу, вместе с кольцом. Выключено — ждёт четверть секунды и не перебивает слитную фразу.")}
    {/if}
  {/if}
  {@render toggle("Фраза во время ожидания", "wait_reply_enabled", !!settings.wait_reply_enabled,
    (value) => saveToggle("wait_reply_enabled", value, "Фразы ожидания включены", "Фразы ожидания выключены"),
    "Алиса произнесёт одну фразу, пока вы ждёте ответ. В своём пайплайне отсчёт идёт от конца речи, в онлайн-разговоре от расшифровки. При музыке отклика нет.")}
  {#if settings.wait_reply_enabled}
    <div class="f">
      <label for="wait-ms">Задержка отклика, мс</label>
      <input id="wait-ms" type="number" min="500" max="5000" step="100" value={settings.wait_reply_ms}
        onchange={(e) => {
          const ms = e.currentTarget.valueAsNumber;
          if (e.currentTarget.checkValidity() && Number.isFinite(ms)) save("wait_reply_ms", () => ({ wait_reply_ms: ms }), "Задержка сохранена");
          else e.currentTarget.value = String(settings.wait_reply_ms);
        }} />
      <label for="wait-lines">Фразы ожидания, по одной на строку</label>
      <textarea id="wait-lines" rows="4" value={settings.wait_reply_phrases}
        onchange={(e) => saveCueText("wait_reply_phrases", e.currentTarget.value)}></textarea>
      <small>До 20 фраз по 60 символов. Используется голос штатной Алисы независимо от голоса ассистента.</small>
    </div>
  {/if}
  {@render toggle("Озвучка Алисой по предложениям", "alice_stream_sentences", !!settings.alice_stream_sentences,
    (value) => saveToggle("alice_stream_sentences", value, "Озвучка по предложениям включена", "Алиса дождётся полного ответа"),
    "Эксперимент для своего пайплайна с озвучкой Алисой. При потоковом ответе модели первое предложение может прозвучать раньше.")}
  {@render toggle("Озвучивать ошибки Алисой", "voice_error_alice", settings.voice_error_alice !== false,
    (value) => saveToggle("voice_error_alice", value, "Алиса сообщит, если голосовой ИИ не ответит", "Голосовые уведомления об ошибках выключены"),
    "Если голосовой движок недоступен, Алиса коротко назовёт причину. Ночью молчит.")}
  {@render toggle("Проверять имя перед ответом", "wake_check", !!settings.wake_check,
    (value) => saveToggle("wake_check", value, "Сначала проверяю имя, потом отвечаю", "Отклик сразу, как у Алисы"),
    "Меньше ложных срабатываний: если имя расслышано неуверенно, колонка молчит, пока не найдёт его в расшифровке. Для Gemini, OpenAI, Grok и ElevenLabs.")}
  {#each ranges as range (range.key)}
    <div class="f">
      <label for={"speaker-" + range.key}>{range.label}</label>
      <SettingRange id={"speaker-" + range.key} label={range.label} min={range.min} max={range.max} step={range.step}
        value={settings[range.key] ?? range.min} format={range.format} disabled={pending.has(range.key)}
        onchange={(value) => saveRange(range, value)} />
      {#if range.hint}<small>{range.hint}</small>{/if}
      {#if range.key === "mic_gain_db" && settings.standalone_no_alice && (settings.mic_gain_db ?? 0) > 12}
        <small>Без Алисы звук уже усилен обработкой: больше +12 дБ обычно перегружает микрофон и мешает узнавать имя.</small>
      {/if}
    </div>
  {/each}
  {#if state.speaker?.wake_model}
    <HearingWizard {settings} {save} {pending} />
  {/if}
  {#if !settings.standalone_no_alice}
    {@render toggle("Лучше слышать имя рядом с Алисой", "alice_wake_channels", !!settings.alice_wake_channels,
      (value) => saveToggle("alice_wake_channels", value, "Имя ищется в тех же каналах, что и у Алисы", "Имя ищется только в основном канале"),
      "Колонка ищет имя ещё в двух каналах, по которым слушает сама Алиса. Издалека и при телевизоре находит чаще, но процессор занят сильнее. Если вы только что обновились, один раз перезапустите колонку.")}
  {/if}
  {@render toggle("Сильнее убирать своё эхо", "echo_raw_mic", !!settings.echo_raw_mic,
    (value) => saveToggle("echo_raw_mic", value, "Эхо убирается по сырому микрофону", "Микрофон снова идёт через шумодав прошивки"),
    "Включите, если Джарвис слышит сам себя и отвечает на свои же слова. Во время разговора звук пойдёт без шумодава прошивки, поэтому в шумной комнате он может понимать хуже.")}
{/snippet}

{#snippet voiceGlobalFields()}
  <VoiceGlobal {settings} assistants={state.profiles || []} active={state.active || ""} {pending} {save} />
{/snippet}

{#snippet batteryFields()}
  <div class="f">
    <label for="battery-refresh" aria-live="polite">
      {battery.battery_percent == null ? "Заряд недоступен" : `Уровень заряда · ${battery.battery_percent}%`}
    </label>
    <button id="battery-refresh" type="button" class="btn" disabled={readingBattery} onclick={readBattery}>
      {readingBattery ? "Обновляю…" : "Обновить"}
    </button>
    {#if battery.charger_connected != null}
      <small>{battery.charger_connected ? "Внешнее питание подключено" : "Работа от аккумулятора"}</small>
    {/if}
  </div>
{/snippet}

{#snippet diagnosticsFields()}
  <div class="f">
    <label for="classic-mic">Звук для распознавания в Classic</label>
    <select id="classic-mic" value={settings.classic_mic || "auto"} disabled={pending.has("classic_mic")}
      onchange={(event) => {
        const value = event.currentTarget.value;
        void save("classic_mic", () => ({classic_mic: value}), "Обработка изменится со следующего диалога");
      }}>
      <option value="auto">Авто · обработка Джарвиса</option>
      <option value="vqe">Только штатный звук VQE</option>
      <option value="compare">Сравнить VQE и Авто в логах</option>
    </select>
    <small>В режиме сравнения распознаётся только «Авто». В логах появятся уровни обоих сигналов без записи звука. Выбор действует со следующего диалога. Защита от собственного голоса остаётся включённой.</small>
    {#if settings.echo_raw_mic}
      <small>В «Авто» включено усиленное эхоподавление с сырого микрофона. Отключите его для сравнения с обработкой после VQE.</small>
    {/if}
  </div>
  {@render toggle("Проверять речь перед распознаванием", "classic_native_vad", settings.classic_native_vad !== false,
    (value) => saveToggle("classic_native_vad", value, "Проверка речи со следующего диалога включена", "Проверка речи со следующего диалога выключена"),
    "В классическом режиме штатный детектор Станции отсеивает шум до отправки звука в STT. Может пропустить тихие слова. Действует со следующего диалога при наличии модели.")}
  {@render toggle("Учитывать конец речи по сигналу Алисы", "classic_native_end", !!settings.classic_native_end,
    (value) => saveToggle("classic_native_end", value, "Конец речи будет проверять и Алиса", "Оставлена обычная пауза"),
    "Эксперимент для Classic. Нужна проверка речи выше. При паузе до 700 мс Джарвис ждёт как минимум 420 мс тишины и отменяет раннее завершение при продолжении речи. Действует со следующего диалога.")}
  {@render toggle("Текст распознанных фраз в логах", "log_stt_text", !!settings.log_stt_text,
    (value) => saveToggle("log_stt_text", value, "Запись распознанных фраз включена", "Запись распознанных фраз выключена"),
    "В «Логи → Джарвис» по фильтру STT будут видны слова, которые услышал ассистент, в том числе случайные разговоры. Аудио не сохраняется этой настройкой. Выключение не удаляет старые записи.")}
  {@render toggle("Защита от ложных срабатываний", "counteractivation_enabled", !!settings.counteractivation_enabled,
    (value) => saveToggle("counteractivation_enabled", value, "Защита от ложных срабатываний включена", "Защита от ложных срабатываний выключена"),
    "Отличает живой голос от телевизора. Нужен модуль jarvis-bio.")}
  <div class="f">
    <label for={settings.standalone_no_alice ? "mic-check" : "mic-sample"}>Микрофоны</label>
    {#if settings.standalone_no_alice}<button id="mic-check" type="button" class="btn" onclick={checkMics}>Проверить</button>{/if}
    <small>
      {#if vqe?.mic_health?.length}
        {#each vqe.mic_health as value,i}<span class:err={value<0.5}>{i ? " · " : ""}№{i+1} {Math.round(value*100)}%</span>{/each}{#if vqe.degraded || vqe.mic_health.some(v=>v<0.5)}<span class="err"> · низкая оценка, повторите проверку во время речи</span>{/if}
      {:else if !settings.standalone_no_alice}При включённой Алисе нет отдельных оценок микрофонов. Проверьте голос по общему сигналу ниже.
      {:else}Служба обработки звука пока не передала оценки микрофонов. Доступна проверка голоса ниже.{/if}
      {#if state.speaker?.mics?.levels?.length}
        {@const mics = state.speaker.mics}
        Всего: {mics.levels.length}{#if mics.broken?.length}, <b class="err">похоже, не работает №{mics.broken.join(", №")}</b>{/if}{#if mics.ambient_spl != null} · шум в комнате ≈ {Math.round(mics.ambient_spl)} дБ{/if}.
      {/if}
    </small>
  </div>
  <MicTest />
  {#if !state.speaker.wake_model}
    <p class="note">Модель слова ещё не установлена — пока Джарвиса можно позвать только кнопкой «Поговорить» на главной.</p>
  {/if}
{/snippet}

{#snippet maintenanceFields()}
  {@render toggle("Ночное обслуживание","maintenance",!!settings.maintenance,
    (value)=>save("maintenance",()=>({maintenance:value}),value?"Колонка будет проверять себя раз за ночь":"Ночное обслуживание выключено"),
    "Раз за ночь, без звука: копия настроек на самой колонке, проверка микрофона и места, запуск упавших плагинов. Итог в отчёте диагностики.")}
  {@render toggle("Сторож","watchdog",!!settings.watchdog,
    (value)=>save("watchdog",()=>({watchdog:value}),value?"Сторож включён":"Сторож выключен"),
    "Если микрофон пропал на три минуты или панель не отвечает, Джарвис перезапускает сам себя (не чаще раза в полчаса и трёх раз за загрузку; не во время будильника). Алису и саму колонку не трогает.")}
{/snippet}

{#snippet languageFields()}
  <div class="f">
    <label for="speaker-language">Язык общения</label>
    <SettingSelect label="Язык общения" id="speaker-language" options={languages} value={language}
      disabled={pending.has("language")} onchange={saveLanguage} />
  </div>
{/snippet}


{#snippet hearingFields()}
  <div class="f">
    <label for={"speaker-" + musicVolumeRange.key}>{musicVolumeRange.label}</label>
    <SettingRange id={"speaker-" + musicVolumeRange.key} label={musicVolumeRange.label} min={musicVolumeRange.min} max={musicVolumeRange.max} step={musicVolumeRange.step}
      value={settings[musicVolumeRange.key] ?? 50} format={musicVolumeRange.format} disabled={pending.has(musicVolumeRange.key)}
      onchange={(value) => saveRange(musicVolumeRange, value)} />
    {#if musicVolumeRange.hint}<small>{musicVolumeRange.hint}</small>{/if}
  </div>
  {@render toggle("Любое стоп-слово останавливает музыку", "stop_pauses_music", !!settings.stop_pauses_music,
    (value) => saveToggle("stop_pauses_music", value, "«Хватит» и «замолчи» будут ставить музыку на паузу", "«Хватит» и «замолчи» закрывают только разговор"),
    "«Стоп», «остановись» и «пауза» во время разговора всегда останавливают и ответ, и музыку. «Хватит», «замолчи», «заткнись» и «тихо» закрывают только разговор, музыка играет дальше. Включите, чтобы и они ставили музыку на паузу.")}
  {@render toggle("Приглушать музыку Алисы при разговоре", "alice_duck", settings.alice_duck !== false,
    (value) => saveToggle("alice_duck", value, "Музыка Алисы будет приглушаться при разговоре", "Музыка Алисы больше не приглушается"),
    "Когда играет музыка Алисы и вы зовёте Джарвиса, громкость колонки на время разговора уменьшается. Голос Джарвиса остаётся прежним.")}
  <div class="f" class:off={settings.alice_duck === false}>
    <label for={"speaker-" + aliceDuckRange.key}>{aliceDuckRange.label}</label>
    <SettingRange id={"speaker-" + aliceDuckRange.key} label={aliceDuckRange.label} min={aliceDuckRange.min} max={aliceDuckRange.max} step={aliceDuckRange.step}
      value={settings[aliceDuckRange.key] ?? 14} format={aliceDuckRange.format} disabled={settings.alice_duck === false || pending.has(aliceDuckRange.key)}
      onchange={(value) => saveRange(aliceDuckRange, value)} />
  </div>
  <div class="f">
    <label for="volume-mode">Автогромкость</label>
    <select id="volume-mode" value={settings.smart_speaker_volume ? "speaker" : settings.smart_volume ? "voice" : "off"}
      onchange={e=>{const v=e.currentTarget.value; void save("auto_volume",()=>({smart_volume:v==="voice",smart_speaker_volume:v==="speaker"}),"Автогромкость сохранена")}}>
      <option value="off">Выключена</option><option value="voice">Только голос</option><option value="speaker">Вся колонка</option>
    </select>
  </div>
  {#if (state.music_providers || []).length + (!settings.standalone_no_alice ? 1 : 0) > 1 || settings.music_source === "alice"}
  <div class="f">
    <label for="music-source">Основной источник музыки</label>
    <select id="music-source" value={settings.standalone_no_alice && settings.music_source === "alice" ? "" : (settings.music_source || "")} disabled={pending.has("music_source")}
      onchange={e=>{const v=e.currentTarget.value; void save("music_source",()=>({music_source:v}),"Источник музыки сохранён").then(()=>musicData())}}>
      <option value="">Автоматически</option>
      {#if !settings.standalone_no_alice}<option value="alice">Алиса (Яндекс Музыка)</option>{/if}
      {#each state.music_providers as p (p.id)}<option value={p.id}>{p.name}{p.ready ? "" : " (не подключено)"}</option>{/each}
    </select>
  </div>
  {/if}
{/snippet}

{#snippet equalizerFields()}
  <div class="f">
    <label for="music-tone">Пресет</label>
    <select id="music-tone" value={eqIndex} disabled={pending.has("music_eq")}
      onchange={e=>{const [title,bands]=presets[e.currentTarget.value];void save("music_eq",()=>({music_eq:bands}),title)}}>
      {#each presets as [title],i}<option value={i}>{title}</option>{/each}
      {#if eqIndex===-1}<option value={-1} disabled>Свой</option>{/if}
    </select>
  </div>
  {#each [["Бас", 0], ["Середина", 1], ["Верха", 2]] as [label, i] (i)}
    <div class="f">
      <label for={"eq-" + i}>{label}</label>
      <SettingRange id={"eq-" + i} {label} min={-12} max={12} step={1} value={(settings.music_eq || [0, 0, 0])[i] ?? 0}
        format={(value) => (value > 0 ? "+" : "") + value + " дБ"} disabled={pending.has("music_eq")}
        onchange={(value) => saveEq(i, value)} />
    </div>
  {/each}
{/snippet}

{#snippet modeSwitch(key,title,help)}
  {@render toggle(title,"modes."+key,!!modes[key],v=>patchMode(key,v),help)}
{/snippet}

{#snippet modeFields()}
  {@render modeSwitch("lock_buttons","Блокировка кнопок","Кнопка микрофона и остановка сигнала остаются доступны.")}
  {#if tapScenes.length || settings.double_tap_scene}
    <div class="f">
      <label for="double-tap">Двойное касание «Алисы»</label>
      <select id="double-tap" value={settings.double_tap_scene || ""} disabled={pending.has("double_tap_scene")}
        onchange={e=>{const v=e.currentTarget.value; void save("double_tap_scene",()=>({double_tap_scene:v}),"Жест сохранён")}}>
        <option value="">Слушать без имени</option>
        {#each tapScenes as scene (scene.entity_id)}<option value={scene.entity_id}>{scene.attributes?.friendly_name || scene.entity_id}</option>{/each}
        {#if settings.double_tap_scene && !tapScenes.some(s=>s.entity_id===settings.double_tap_scene)}<option value={settings.double_tap_scene}>{settings.double_tap_scene}</option>{/if}
      </select>
      <small>{#if tapScenario}Сейчас касание запускает <a href="/home-assistant">сценарий умного дома</a>, этот выбор не действует.{:else}Больше действий — в <a href="/home-assistant">сценариях умного дома</a>.{/if}</small>
    </div>
  {:else if tapScenario}
    <div class="f">
      <span class="lbl">Двойное касание «Алисы»</span>
      <small>Запускает <a href="/home-assistant">сценарий умного дома</a>.</small>
    </div>
  {/if}
  {@render modeSwitch("dnd","Не беспокоить","Напоминания и объявления молчат, их можно спросить: «что я пропустил». Таймеры и будильники прозвучат.")}
  {#if modes.dnd}
    <div class="f">
      <label for="dnd-from">Время</label>
      <span class="ctl">
        <input id="dnd-from" type="time" aria-label="С" value={modes.from} onchange={e=>patchMode("from",e.currentTarget.value)}>
        <span>–</span>
        <input type="time" aria-label="До" value={modes.to} onchange={e=>patchMode("to",e.currentTarget.value)}>
      </span>
      <small>{modes.from===modes.to ? "Круглосуточно" : settings.dnd_now ? "Сейчас включён" : "Сейчас выключен"}</small>
    </div>
    {@render modeSwitch("clock_in_dnd","Часы в режиме «Не беспокоить»","")}
  {/if}
{/snippet}

{#snippet clockFields(manual)}
  {@render modeSwitch("clock","Показывать время","Таймер отображается даже при выключенных часах.")}
  {#if manual}
  <div class="f">
    <label for="clock-bright">Яркость дисплея</label>
    <SettingRange id="clock-bright" label="Яркость дисплея" min={1} max={100} value={modes.brightness ?? 100}
      format={(value) => value + "%"} oninput={(value) => rangesInEdit.clock = value}
      onchange={async (value) => { await patchMode("brightness", value); delete rangesInEdit.clock; }} />
  </div>
  {/if}
{/snippet}
<div class="device-body" data-section={section}>
{#if section==="audio"}
{@render settingSection("Воспроизведение",
  "",
  hearingFields)}
  {@render settingSection("Эквалайзер", "", equalizerFields)}
  <Rooms {settings} {pending} {save}/>

{:else if section==="sounds"}
  <SystemSounds {settings} {pending} {save} />
{:else if section==="bluetooth"}
  {@render settingSection("Wi-Fi", "", wifiSetupFields)}
  <BluetoothCard />
{:else if section==="house"}
  <House />
{:else if section==="wake"}
{@render settingSection("Активация", "Общие настройки для всех ассистентов", wakeFields)}
{#if state.standalone?.bio_available}
  {@render settingSection("Голоса", "Колонка узнаёт, кто говорит, и может выбрать его ассистента", voiceGlobalFields)}
{/if}
{@render settingSection("Диагностика", "Состояние микрофонов и защита от ложных срабатываний", diagnosticsFields)}

{#if state.plugin_wakes?.owners?.length || state.plugin_wakes?.commands?.length}
  {@render settingSection("Голосовой доступ плагинов",
    "Для команд после имени плагин получает подходящий текст. Для отдельного слова выберите, кому передавать звук на распознавание.", wakeAccess)}
{/if}

{:else if section==="light"}
  <Lighting {clockFields} clockOn={modes.clock} brightness={rangesInEdit.clock ?? modes.brightness ?? 100} />

{:else if section==="modes"}
  {@render settingSection("Кнопки и уведомления","Ограничения и расписание",modeFields)}
<NightMode {night} now={settings.night_now} leds={state.speaker.leds} {pending} save={saveNight} />

{:else if section==="alice"}
  {@render settingSection("Режимы работы с Алисой", "Если оба режима выключены, Алиса и Джарвис откликаются каждый на своё имя.", aliceModeFields)}
  {@render settingSection("Кто выполняет команды","Выберите, какие задачи Джарвис выполняет на колонке.",standaloneFields)}
{:else if section==="system"}
  {#if supportsBattery && battery?.present}
    {@render settingSection("Аккумулятор", "", batteryFields)}
  {/if}
  {@render settingSection("Местоположение","Для часов, погоды и умного дома",locationFields)}
  {@render settingSection("Язык","Распознавание и ответы",languageFields)}
  {@render settingSection("Умный дом и музыка", "", homeFields)}
  {@render settingSection("Обслуживание", "", maintenanceFields)}
{/if}

</div>

<style>
  .f.off :global(.rng) {opacity:.4}
</style>
