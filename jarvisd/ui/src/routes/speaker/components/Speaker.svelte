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

  const languages = [["ru", "Русский"], ["en", "English"], ["uk", "Українська"], ["", "Определять самому"]];
  const services = [
    ["alice", "Алиса", "Джарвис передаёт команду штатной Алисе — она умеет всё, что подключено к Яндексу", () => true],
    ["yandexmusic", "Яндекс Музыка", "«Включи музыку», «поставь песню…» Джарвис отдаёт Алисе — играет из Яндекс Музыки. Выключено — всё играет с YouTube", () => true],
    ["smartlife", "Smart Life", "Напрямую по домашней сети — быстрее всего", (state) => state.smartlife?.signed_in],
    ["xiaomi", "Xiaomi Home", "Через облако Xiaomi: пылесос, увлажнитель, лампы Mi Home", (state) => state.xiaomi?.signed_in],
    ["yandex", "Яндекс Умный дом", "Сам Джарвис через API Яндекса, без Алисы — нужен токен", (state) => !!state.keys?.yandex],
    ["homeassistant", "Home Assistant", "Ваш сервер Home Assistant", (state) => state.home_assistant?.configured],
  ];

  const ranges = [
    {
      key: "wake_sensitivity", label: "Чувствительность", min: 1, max: 10, step: 1,
      hint: "Выше — слышит издалека и тихо, но чаще срабатывает зря (например, на разговор в Discord). Ниже — реже ошибается, но звать нужно чётче.",
      low: "осторожно", high: "слышит всё", format: String, message: "Чувствительность сохранена",
    },
    {
      key: "mic_gain_db", label: "Общее усиление микрофона", min: 0, max: 30, step: 3,
      hint: "Для колонок, которые слышат вас только вблизи (так бывает на Станции Мини 2: её обработка отдаёт голос тихо). Усиливает звук для всего: слова активации, ИИ и записей для обучения. Прибавляйте по 6 дБ и проверяйте; слишком много — чаще ложные срабатывания. На Лайт обычно не нужно.",
      low: "как есть", high: "+30 дБ", format: (value) => `+${value} дБ`, message: "Общее усиление микрофона сохранено",
    },
    {
      key: "mic_boost_db", label: "Усиление микрофона для ИИ", min: 0, max: 18, step: 3,
      hint: "Если модель плохо слышит и переспрашивает, хотя вы говорите не тихо (так бывает на Станции Лайт 2: её обработка отдаёт голос тише), прибавьте 6–12 дБ. На слово активации это не влияет. Уровень голоса за каждый разговор пишется в журнал: «микрофон: за разговор голос …».",
      low: "как есть", high: "+18 дБ", format: (value) => `+${value} дБ`, message: "Усиление микрофона сохранено",
    },
  ];

  const musicVolumeRange = {
    key: "music_volume",
    label: "Громкость музыки (YouTube и плагины)",
    min: 10,
    max: 100,
    step: 5,
    hint: "Музыка из YouTube и сторонних плагинов идёт в динамик напрямую, минуя выравнивание громкости Алисы. По умолчанию 50% — примерно на уровне Яндекс Музыки и без перегруза на высокой громкости. Меняется сразу во время игры.",
    low: "тише",
    high: "100%",
    format: (value) => `${value}%`,
    message: "Громкость музыки сохранена",
  };

  const nightDefaults = { enabled: false, from: "23:00", to: "08:00", voice: 20, bright: 10, speaker: 3 };
</script>

<script>
  import { onMount } from "svelte";
  import { SvelteSet } from "svelte/reactivity";
  import { api, tip, toast } from "#helpers/core.js";
  import { S, reload } from "#state/panelState.js";
  import Alarms from "./Alarms/Alarms.svelte";
  import MaxAssistant from "./MaxAssistant.svelte";
  import MaxLighting from "./MaxLighting.svelte";
  import MaxWifi from "./MaxWifi.svelte";

  const maxControls = $derived(state.plugins?.enabled?.includes("max-display-preview"));
  import Lighting from "./Lighting/Lighting.svelte";
  import NightMode from "./NightMode/NightMode.svelte";
  import styles from "./Speaker.module.css";

  const controller = new AbortController();
  const { signal } = controller;
  const pending = new SvelteSet();
  let writes = Promise.resolve();
  let state = $state.raw(S);
  let rangesInEdit = $state({});
  let wakeReplies = $state.raw(S.wake_replies || null);
  let showWakeConfirm = $state(false);
  let wakeBusy = $state(false);
  let wakeTimer = null;
  let settings = $derived(state.settings);
  let word = $derived(settings.wake_word || "Джарвис");
  let alarmSound = $derived(state.standalone?.alarm_sound || { custom: false });
  let timezone = $derived(settings.timezone || "UTC");
  let language = $derived(settings.language ?? "ru");
  let night = $derived({ ...nightDefaults, ...settings.night });

  function stopWakePoll() {
    if (wakeTimer) {
      clearTimeout(wakeTimer);
      wakeTimer = null;
    }
  }

  async function pollWakeReplies() {
    stopWakePoll();
    try {
      const next = await api("GET", "/api/wake-replies", undefined, { signal });
      if (signal.aborted) return;
      wakeReplies = next;
      if (next?.running) {
        wakeTimer = setTimeout(() => void pollWakeReplies(), 1200);
      } else {
        await refresh();
      }
    } catch {
      if (!signal.aborted) wakeTimer = setTimeout(() => void pollWakeReplies(), 2500);
    }
  }

  onMount(() => {
    if (wakeReplies?.running) {
      wakeTimer = setTimeout(() => void pollWakeReplies(), 1000);
    }
    return () => {
      stopWakePoll();
      controller.abort();
    };
  });

  async function refresh() {
    await reload();
    state = S;
    if (S.wake_replies) wakeReplies = S.wake_replies;
  }

  async function toggleWakeReply(value) {
    await save("wake_reply_enabled", () => ({ wake_reply_enabled: value }), value ? "Быстрый отклик включён" : "Быстрый отклик выключен");
    if (value && settings.wake_reply_sound !== "alice" && wakeReplies && wakeReplies.can_generate && wakeReplies.ready < wakeReplies.total && !wakeReplies.running) {
      showWakeConfirm = true;
    } else if (!value) {
      showWakeConfirm = false;
    }
  }

  async function startWakeGenerate() {
    if (wakeBusy) return;
    wakeBusy = true;
    showWakeConfirm = false;
    try {
      wakeReplies = await api("POST", "/api/wake-replies/generate", undefined, { signal });
      if (wakeReplies?.running) {
        toast("Генерация откликов запущена");
        wakeTimer = setTimeout(() => void pollWakeReplies(), 1000);
      } else {
        toast("Все отклики уже готовы в кеше");
      }
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      wakeBusy = false;
    }
  }

  async function cancelWakeGenerate() {
    if (wakeBusy) return;
    wakeBusy = true;
    try {
      wakeReplies = await api("POST", "/api/wake-replies/cancel", undefined, { signal });
      toast("Останавливаю генерацию откликов");
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      wakeBusy = false;
    }
  }

  async function clearWakeCache() {
    if (wakeBusy || !confirm("Очистить сохранённые быстрые отклики для текущего ассистента?")) return;
    wakeBusy = true;
    showWakeConfirm = false;
    try {
      wakeReplies = await api("DELETE", "/api/wake-replies", undefined, { signal });
      toast("Кеш откликов очищен");
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      wakeBusy = false;
    }
  }

  function enqueue(key, write) {
    if (pending.has(key)) return writes;
    pending.add(key);
    const operation = writes.then(write).catch((error) => {
      if (!signal.aborted) toast(error.message, true);
    }).finally(() => pending.delete(key));
    writes = operation;
    return operation;
  }

  function save(key, getChanges, message) {
    return enqueue(key, async () => {
      const changes = getChanges();
      await api("PUT", "/api/settings", changes);
      const next = { ...settings, ...changes };
      if (changes.home_use) next.home_use = { ...settings.home_use, ...changes.home_use };
      state = { ...state, settings: next };
      await refresh();
      if (!signal.aborted) toast(typeof message === "function" ? message(changes) : message);
    });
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
    if (!confirm("Включить точку доступа YaJarvis-Setup? Колонка временно отключится от текущего Wi-Fi (до 10 минут или до выбора новой сети).")) {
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
  function saveNoAlice(value) {
    if (value && !confirm("Отключить передачу команд Алисе? После перезагрузки колонки таймеры, громкость и умный дом будут работать напрямую через Джарвис.")) {
      return;
    }
    void enqueue("standalone_no_alice", async () => {
      await api("POST", "/api/standalone/no-alice", { enabled: value });
      state = { ...state, settings: { ...settings, standalone_no_alice: value } };
      await refresh();
      if (!signal.aborted) {
        const needsReboot = Boolean(value) !== Boolean(state.standalone?.vqe_socket);
        toast(value
          ? (needsReboot ? "Режим без Алисы включён — перезагрузите колонку, чтобы отключить Алису" : "Режим без Алисы включён")
          : (needsReboot ? "Алиса вернётся после перезагрузки колонки" : "Алиса снова подключена"));
      }
    });
  }
  async function rebootSpeaker() {
    if (rebooting || !confirm("Перезагрузить колонку сейчас?")) return;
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
        : value ? `Колонка стоит: ${value}` : "Комната колонки не задана";
    void save(key, () => ({ [key]: value }), message);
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

  function liveRange(event, key) {
    rangesInEdit[key] = event.currentTarget.valueAsNumber;
  }

  async function saveRange(event, range) {
    const { key, message } = range;
    const value = event.currentTarget.valueAsNumber;
    rangesInEdit[key] = value;
    await save(key, () => ({ [key]: value }), message);
    delete rangesInEdit[key];
  }

  function saveNight(key, value) {
    return save("night." + key, () => ({ night: { ...night, [key]: value } }), ({ night }) =>
      night.enabled ? `Ночной режим: ${night.from}–${night.to}` : "Ночной режим выключен");
  }
</script>

{#snippet settingSection(title, description, fields)}
  <section class="sec">
    <div class="sec-h"><h2>{title}</h2><p>{description}</p></div>
    <div class="sec-b">{@render fields()}</div>
  </section>
{/snippet}

{#snippet toggle(label, key, checked, onChange, hint = "")}
  <label class="sw">
    <input type="checkbox" {checked} disabled={pending.has(key)} onchange={(event) => {
      const input = event.currentTarget;
      const next = input.checked;
      input.checked = checked;
      onChange(next);
    }}>
    <span class="tr"></span>
    {label} {#if hint}{@html tip(hint)}{/if}
  </label>
{/snippet}

<header class="ph">
  <h1>Колонка</h1>
  <p class="sub">Изменения сохраняются сразу</p>
</header>

{#snippet wakeAccess()}
  {#each state.plugin_wakes.commands as owner (owner.id)}
    <div class="f">
      {@render toggle(owner.name + " · после «" + word + "»", "prefix-" + owner.id,
        owner.approved.length > 0, (enabled) => setPrefixes(owner, enabled))}
      <small>Начало команды: {owner.prefixes.join(", ")}</small>
      {#if owner.approved.length && owner.approved.join() !== owner.prefixes.join()}
        <small>Список изменился. Для нового списка выключите доступ и включите снова.</small>
      {/if}
    </div>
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
{#if state.plugin_wakes?.owners?.length || state.plugin_wakes?.commands?.length}
  {@render settingSection("Голосовой доступ плагинов",
    "Для команд после имени плагин получает подходящий текст. Для отдельного слова выберите, кому передавать звук на распознавание.", wakeAccess)}
{/if}

{#snippet homeFields()}
  {@const yandexMusicPluginReady = (state.plugins?.enabled || []).includes("yandex-music")}
  <div class={styles.services}>
    {#each services as [id, name, description, ready] (id)}
      {@const disabledByStandalone = !!settings.standalone_no_alice && (id === "alice" || (id === "yandexmusic" && !yandexMusicPluginReady))}
      {@const available = !!ready(state) && !disabledByStandalone}
      {@const checked = available && settings.home_use?.[id] !== false}
      <label class={["sw hu", { off: !available }]}>
        <input type="checkbox" {checked} disabled={!available || pending.has(id)}
          onchange={(event) => {
            const input = event.currentTarget;
            const next = input.checked;
            input.checked = checked;
            saveService(id, name, next);
          }}>
        <span class="tr"></span>
        <span class="hu-t">
          <b>{name}</b>
          <small>{description}{#if id === "yandexmusic" && settings.standalone_no_alice}{#if yandexMusicPluginReady} · через плагин «Яндекс Музыка» (без Алисы){:else} · без Алисы нужен <a href="/connections">плагин «Яндекс Музыка»</a>{/if}{:else if disabledByStandalone} · отключено режимом «Без Алисы»{:else if !ready(state)} · <a href="/connections">сначала подключите</a> — тогда галочка включится сама{/if}</small>
        </span>
      </label>
    {/each}
  </div>
  {@const musicVol = rangesInEdit[musicVolumeRange.key] ?? settings[musicVolumeRange.key] ?? 50}
  <div class="f">
    <label for={"speaker-" + musicVolumeRange.key}>
      <span id={"label-" + musicVolumeRange.key}>{musicVolumeRange.label}</span>
      {@html tip(musicVolumeRange.hint)}
      <b class="val" aria-hidden="true">{musicVolumeRange.format(musicVol)}</b>
    </label>
    <input type="range" id={"speaker-" + musicVolumeRange.key} min={musicVolumeRange.min} max={musicVolumeRange.max} step={musicVolumeRange.step}
      aria-labelledby={"label-" + musicVolumeRange.key} value={musicVol} disabled={pending.has(musicVolumeRange.key)}
      oninput={(event) => liveRange(event, musicVolumeRange.key)} onchange={(event) => saveRange(event, musicVolumeRange)}>
    <div class={styles.scale}><span>{musicVolumeRange.low}</span><span>{musicVolumeRange.high}</span></div>
  </div>
{/snippet}
{@render settingSection("Умный дом и музыка",
  "Через что Джарвис может управлять домом и откуда включать музыку. Можно оставить несколько: быстрые команды сначала пробуют Smart Life по домашней сети, потом Алису, а сложные просьбы модель решает сама теми способами, что здесь включены",
  homeFields)}

{#snippet maxAssistantFields()}<MaxAssistant />{/snippet}
{#if state.standalone?.max_assistant}
  {@render settingSection("Кто слушает микрофон", "Переключение между штатной Алисой и Джарвисом", maxAssistantFields)}
{/if}

{#snippet standaloneFields()}
  {#if !state.standalone?.max_assistant}
  {@render toggle("Режим без Алисы", "standalone_no_alice", !!settings.standalone_no_alice,
    saveNoAlice,
    "Отключает передачу команд штатной Алисе: таймеры, громкость, Bluetooth и умный дом выполняются силами Джарвиса и локальных интеграций.")}
  {#if state.standalone?.reboot_required}
    <div class="f">
      <p class="note">
        {#if settings.standalone_no_alice}
          Штатная Алиса ещё работает до перезагрузки колонки. Перезагрузите колонку, чтобы полностью отключить Алису, переключить микрофон на локальный jarvis-vqe и активировать Джарвиса по слову «Алиса».
        {:else}
          Чтобы вернуть штатную Алису и её звук, перезагрузите колонку.
        {/if}
      </p>
      <div class="row">
        <button type="button" class="btn primary" disabled={rebooting} onclick={rebootSpeaker}>
          {rebooting ? "Перезагружаю…" : "Перезагрузить колонку"}
        </button>
      </div>
    </div>
  {/if}
  {#if settings.standalone_no_alice}
    <p class="muted">Слова активации («Джарвис», «Алиса», «Яндекс» и свои фразы) выбираются галочками отдельно для каждого ассистента в меню слева.</p>
  {/if}
  {/if}
  {@render toggle("Локальные таймеры и будильники", "native_timers", settings.native_timers !== false,
    (value) => saveToggle("native_timers", value, "Локальные таймеры и будильники включены", "Локальные таймеры и будильники выключены"),
    "Джарвис сам ведёт таймеры, будильники и напоминания прямо на колонке, не отдавая их Алисе.")}
  {#if state.standalone?.offline_commands_available === false}
    <p class="muted">Офлайн-команды умного дома недоступны на этой прошивке.</p>
  {:else}
    {@render toggle("Офлайн-команды умного дома", "offline_home_commands", !!settings.offline_home_commands,
      (value) => saveToggle("offline_home_commands", value, "Офлайн-команды умного дома включены", "Офлайн-команды умного дома выключены"),
      "Встроенный распознаватель слушает быстрые команды («включи свет», «закрой шторы») постоянно, даже без вызова Алисы и LLM.")}
  {/if}
  {#if state.speaker.leds}
    {@render toggle("Локальные часы на индикаторе", "standalone_clock", !!settings.standalone_clock,
      (value) => saveToggle("standalone_clock", value, "Локальные часы на индикаторе включены", "Локальные часы на индикаторе выключены"),
      "На колонках с часами Джарвис рисует время в режиме ожидания, когда штатная Алиса выключена.")}
  {/if}
{/snippet}
{@render settingSection("Автономный режим (без Алисы)",
  "Работа колонки без штатного ассистента Яндекса: свои таймеры, громкость, часы и офлайн-распознавание команд умного дома",
  standaloneFields)}

<Alarms {settings} {pending} {saveToggle} defaultSound={alarmSound} onRefresh={refresh} />

{#snippet wifiSetupFields()}
  <p class="note">
    Чтобы подключить колонку к другой сети Wi-Fi, запустите точку доступа <b>YaJarvis-Setup</b> или нажмите кнопку микрофона на колонке 5 раз подряд.
  </p>
  <div class="f">
    <label for="s-local-domain">Локальный домен (.local)</label>
    <input id="s-local-domain" type="text" value={settings.local_domain || ""} disabled={pending.has("local_domain")}
      placeholder="yajarvis" autocomplete="off" spellcheck="false" onchange={(event) => saveText(event, "local_domain")}>
    <p class="note">
      Адрес панели в домашней сети: <b>http://{state.speaker?.local_domain || "yajarvis.local"}{state.speaker?.panel_port && state.speaker.panel_port !== 80 ? `:${state.speaker.panel_port}` : ""}</b> (или <b>http://{state.speaker?.local_domain || "yajarvis.local"}</b>, если порт 80 свободен).
    </p>
  </div>
  <div class="row">
    <button type="button" class="btn" disabled={wifiApStarting} onclick={startWifiAp}>
      {wifiApStarting ? "Включаю точку доступа…" : "Включить точку доступа YaJarvis-Setup"}
    </button>
  </div>
{/snippet}
{#snippet maxWifiFields()}<MaxWifi />{/snippet}
{#if state.standalone?.max_network}
  {@render settingSection("Wi-Fi", "Подключение Макса к сети из панели", maxWifiFields)}
{:else}
{@render settingSection("Смена Wi-Fi",
  "Переключение колонки на новую сеть с телефона без Алисы (страница 192.168.4.1)",
  wifiSetupFields)}

{/if}

{#snippet locationFields()}
  <div class="f">
    <label for="s-room">Комната, где стоит колонка {@html tip("«Выключи свет», «включи кондиционер» без названия комнаты — Джарвис сделает это здесь, как Алиса.")}</label>
    <input id="s-room" type="text" list="s-rooms" value={settings.speaker_room || ""} disabled={pending.has("speaker_room")}
      placeholder="Например, Зал" autocomplete="off" onchange={(event) => saveText(event, "speaker_room")}>
    <datalist id="s-rooms">
      {#each state.rooms || [] as room}<option value={room}></option>{/each}
    </datalist>
  </div>
  <div class="grid g2">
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
  </div>
{/snippet}
{@render settingSection("Где вы",
  "Комната колонки — для команд без комнаты («выключи свет»). Город и пояс — для погоды, новостей и времени: часы колонки идут по Гринвичу",
  locationFields)}

{#snippet wakeFields()}
  <p class="muted">Слова активации («Джарвис», «Алиса», «Яндекс» и свои фразы) включаются в настройках каждого ассистента.{#if settings.wake_training} Записать и обучить новую фразу можно в разделе <a href="/training">Обучение</a>.{/if}</p>
  {@render toggle("Откликаться на слово активации", "wake_enabled", !!settings.wake_enabled,
    (value) => saveToggle("wake_enabled", value, "Джарвис снова слушает", "Джарвис больше не откликается на слово"),
    "Выключите, если Джарвис нужен только по кнопке «Поговорить». Алиса работает в любом случае.")}
  {@render toggle("Перебивать ответ словом активации", "wake_interrupt", settings.wake_interrupt !== false,
    (value) => saveToggle("wake_interrupt", value, "Слово активации перебивает ответ", "Слово активации не перебивает ответ"),
    "Если колонка иногда обрывает свой ответ на первом слове при высоком усилении микрофона, выключите этот тумблер. Команда «стоп» продолжает работать.")}
  {@render toggle("Перебивать голосом", "voice_barge_in", settings.voice_barge_in !== false,
    (value) => saveToggle("voice_barge_in", value, "Джарвиса можно перебить голосом", "Перебивание голосом выключено"),
    "Пока Джарвис отвечает, микрофон продолжает слушать: начните говорить, и он замолчит и выслушает. Эхо своего голоса колонка вычитает сама, но если Gemini начнёт обрывать сам себя, выключите. Влияет на Gemini и классический режим: ChatGPT слушает всегда.")}
  {@render toggle("Быстрый голосовой отклик", "wake_reply_enabled", settings.wake_reply_enabled !== false,
    (value) => void toggleWakeReply(value),
    "После слова активации Джарвис сразу говорит «слушаю», «угу» или другую короткую фразу из локального кеша. В фоне фразы автоматически не генерируются, чтобы не тратить лимит API.")}
  {#if settings.wake_reply_enabled !== false}
    <div class="seg" role="group" aria-label="Чем откликаться">
      {#each [["voice", "Голосом («угу»)"], ["alice", "Звуком Алисы"]] as [id, label] (id)}
        {@const on = (settings.wake_reply_sound || "voice") === id}
        <button type="button" class:on aria-pressed={on} disabled={pending.has("wake_reply_sound")}
          onclick={() => void save("wake_reply_sound", () => ({ wake_reply_sound: id }), id === "alice" ? "Отклик звуком Алисы" : "Отклик голосом")}>{label}</button>
      {/each}
    </div>
    {@render toggle("Мгновенный отклик", "wake_reply_instant", !!settings.wake_reply_instant,
      (value) => saveToggle("wake_reply_instant", value, "Отклик сразу вместе с кольцом", "Отклик после короткой паузы"),
      "Включено: звук играет сразу, вместе с кольцом, даже если вы говорите фразу слитно. Выключено: Джарвис ждёт 0,15 с, и если вы продолжаете говорить («Джарвис, выключи свет»), не перебивает вас откликом.")}
  {/if}
  {#if wakeReplies && settings.wake_reply_sound !== "alice" && (settings.wake_reply_enabled !== false || wakeReplies.ready > 0 || wakeReplies.running)}
    {@const missingCount = Math.max(0, (wakeReplies.total || 12) - (wakeReplies.ready || 0))}
    <div class="wr-box">
      <div class="wr-head">
        <span>
          {#if wakeReplies.running}
            Генерирую отклики: <b>{wakeReplies.done} из {wakeReplies.total}</b> ({wakeReplies.engine_name} · {wakeReplies.voice})
          {:else}
            В кеше: <b>{wakeReplies.ready} из {wakeReplies.total}</b> фраз ({wakeReplies.engine_name} · {wakeReplies.voice})
          {/if}
        </span>
      </div>
      {#if wakeReplies.error}
        <p class="err" role="alert">{wakeReplies.error}</p>
      {/if}
      {#if !wakeReplies.can_generate && wakeReplies.missing}
        <p class="note">{wakeReplies.missing}</p>
      {:else if wakeReplies.running}
        <div class="row">
          <button type="button" class="btn sm ghost" disabled={wakeBusy} onclick={cancelWakeGenerate}>Остановить</button>
        </div>
      {:else if showWakeConfirm && missingCount > 0}
        <div class="wr-warn">
          <p>
            Будет сгенерировано <b>{missingCount}</b> коротких фраз голосом «{wakeReplies.voice}» через <b>{wakeReplies.engine_name}</b>.
            Это потратит запросы и может затронуть лимит (особенно на бесплатном Gemini или подписке ChatGPT).
            При достижении лимита генерация сразу остановится, а готовые фразы сохранятся и переживут обновления.
          </p>
          <div class="row">
            <button type="button" class="btn sm primary" disabled={wakeBusy} onclick={startWakeGenerate}>Сгенерировать сейчас</button>
            <button type="button" class="btn sm ghost" disabled={wakeBusy} onclick={() => { showWakeConfirm = false; }}>Не сейчас</button>
          </div>
        </div>
      {:else}
        <div class="row">
          {#if missingCount > 0}
            <button type="button" class="btn sm" disabled={wakeBusy} onclick={() => { showWakeConfirm = true; }}>
              {wakeReplies.ready > 0 ? `Догенерировать (${missingCount} фраз)` : `Сгенерировать отклики (${missingCount} фраз)`}
            </button>
          {/if}
          {#if wakeReplies.ready > 0}
            <button type="button" class="btn sm ghost" disabled={wakeBusy} onclick={clearWakeCache}>Очистить кеш</button>
          {/if}
        </div>
      {/if}
    </div>
  {/if}
  {@render toggle("Озвучивать ошибки Алисой", "voice_error_alice", settings.voice_error_alice !== false,
    (value) => saveToggle("voice_error_alice", value, "Алиса сообщит, если голосовой ИИ не ответит", "Голосовые уведомления об ошибках выключены"),
    "Если голосовой движок не смог подключиться или упёрся в лимит после всех автопереключений, штатная Алиса коротко назовёт причину. Ночью и при команде «Стоп» не срабатывает.")}
  {@render toggle("Проверять имя перед ответом", "wake_check", !!settings.wake_check,
    (value) => saveToggle("wake_check", value, "Сначала проверяю имя, потом отвечаю", "Отклик сразу, как у Алисы"),
    "Выключено — как у Алисы: услышал слово, сразу загорается кольцо и Джарвис слушает. Включено — сначала облако проверяет, что прозвучало именно «Джарвис»: ложных разговоров меньше, но отклик на полсекунды-секунду позже.")}
  {#each ranges as range (range.key)}
    {@const value = rangesInEdit[range.key] ?? settings[range.key] ?? range.min}
    <div class="f">
      <label for={"speaker-" + range.key}>
        <span id={"label-" + range.key}>{range.label}</span>
        {@html tip(range.hint)}
        <b class="val" aria-hidden="true">{range.format(value)}</b>
      </label>
      <input type="range" id={"speaker-" + range.key} min={range.min} max={range.max} step={range.step}
        aria-labelledby={"label-" + range.key} {value} disabled={pending.has(range.key)}
        oninput={(event) => liveRange(event, range.key)} onchange={(event) => saveRange(event, range)}>
      <div class={styles.scale}><span>{range.low}</span><span>{range.high}</span></div>
    </div>
  {/each}
  {#if !state.speaker.wake_model}
    <p class="note">Модель слова ещё не установлена — пока Джарвиса можно позвать только кнопкой «Поговорить» на главной.</p>
  {/if}
{/snippet}
{@render settingSection("Слово активации", "Колонка распознаёт его без интернета", wakeFields)}

{#snippet languageFields()}
  <div class="seg" role="group" aria-label="Язык общения">
    {#each languages as [id, label] (id)}
      <button type="button" class:on={language === id} aria-pressed={language === id}
        disabled={pending.has("language")} onclick={() => saveLanguage(id, label)}>{label}</button>
    {/each}
  </div>
{/snippet}
{@render settingSection("Язык",
  "На каком языке вы говорите с Джарвисом. Распознавание речи и ответы будут на нём — так он не «услышит» испанский там, где был русский",
  languageFields)}

<NightMode {night} now={settings.night_now} leds={!maxControls && state.speaker.leds} {pending} save={saveNight} />

{#snippet lightingFields()}<Lighting />{/snippet}
{#snippet maxLightingFields()}<MaxLighting />{/snippet}
{#if maxControls}
  {@render settingSection("Подсветка", "Табло и кольцо Макса", maxLightingFields)}
{:else}
{#snippet lightingFields()}
  <Lighting />
{/snippet}
{@render settingSection("Подсветка",
  "Кольцо Джарвиса. Цвета у каждого ассистента свои — в его настройках. У Алисы подсветка своя и не меняется",
  lightingFields)}
{/if}
