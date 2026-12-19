<script>
  import { onDestroy, onMount } from "svelte";
  import ServiceEditor from "#components/ServiceEditor/ServiceEditor.svelte";
  import VpnSubscriptions from "#components/ServiceEditor/VpnSubscriptions.svelte";
  import { api, icon, toast } from "#helpers/core.js";
  import { getService, NET_NAMES } from "#state/connections.js";
  import { PL, plCatalog, plEnable, plInstall, plInstalled, plLoad, plOfficial, plRepo } from "#state/plugins.js";
  import { S, reload, speaker, voicePlugin } from "#state/panelState.js";
  import { closeWizard } from "#state/wizard.js";
  import styles from "./Wizard.module.css";

  const STEPS = ["Старт", "VPN", "Голос", "Проверка", "Готово"];

  const VOICES = [
    {
      id: "gemini",
      serviceId: "gemini",
      title: "Google Gemini",
      subtitle: "Бесплатный старт по API-ключу",
      note: "В РФ и РБ работает через VPN",
    },
    {
      id: "chatgpt",
      serviceId: "chatgpt",
      title: "ChatGPT (подписка)",
      subtitle: "Вход в аккаунт Plus / Pro / Go без оплаты API",
      note: "В РФ и РБ работает через VPN",
    },
    {
      id: "openai",
      serviceId: "openai",
      title: "OpenAI API",
      subtitle: "Прямой GPT-Live по API-ключу",
      note: "В РФ и РБ работает через VPN",
    },
    {
      id: "grok",
      serviceId: "grok",
      title: "xAI Grok",
      subtitle: "Голос Grok по API-ключу",
      note: "В РФ и РБ работает через VPN",
    },
    {
      id: "eleven_realtime",
      serviceId: "elevenlabs",
      title: "ElevenLabs Live",
      subtitle: "Реалистичный голос по ключу ElevenLabs",
      note: "В РФ и РБ работает через VPN",
    },
  ];

  // «Голос станции»: штатный голос Яндекса без ключей. Это только озвучка: разговору нужны ещё «мозг» и распознавание речи.
  const STATION = {
    title: "Голос станции (Яндекс, Захар)",
    subtitle: "Озвучка и распознавание речи без ключей",
    note: "Озвучивает и слушает без ключей; для разговора остаётся подключить только «мозг» — ниже",
  };
  const BRAINS = [
    { id: "gemini", name: "Google Gemini", note: "бесплатный старт по ключу" },
    { id: "openai", name: "OpenAI", note: "ключ API" },
    { id: "grok", name: "xAI Grok", note: "ключ API" },
    { id: "chatgpt", name: "ChatGPT (подписка)", note: "вход в аккаунт" },
  ];
  const EARS = [
    { id: "elevenlabs", name: "ElevenLabs Scribe", note: "по ключу ElevenLabs" },
    { id: "openai", name: "OpenAI", note: "по ключу API" },
  ];

  const OPTIONAL_EXTRAS = [
    { id: "yandex-music", plugin: "yandex-music", title: "Яндекс Музыка", desc: "Треки, Моя волна и лайки напрямую на колонке." },
    { id: "youtube", plugin: "youtube", title: "YouTube", desc: "Клипы и подкасты голосом, вход для плейлистов." },
    { id: "homeassistant", plugin: "home", title: "Home Assistant", desc: "Свет, розетки и сценарии локального умного дома." },
    { id: "smartlife", plugin: "home", title: "Smart Life", desc: "Устройства Tuya напрямую по локальной сети." },
  ];

  let { request } = $props();

  let rev = $state(0);
  let step = $state(0);
  let lastRequest = null;

  let vpnMode = $state("");
  let directConfirmed = $state(false);
  let vpnManualLink = $state("");
  let vpnManualBusy = $state(false);
  let vpnSwitchOpen = $state(false);
  let vpnCheck = $state.raw(null);
  let vpnCheckSig = $state("");
  let vpnPluginBusy = $state(false);
  let pluginsLoading = $state(PL.data === null);

  let selectedVoice = $state("");
  let netCheck = $state.raw(null);
  let netCheckSig = $state("");
  let savingProfile = $state(false);
  let finishing = $state(false);

  // «Голос станции» + свой «мозг» и распознавание речи (профиль «Свой пайплайн»)
  let pipeline = $state(false);
  let stationVoice = $state("zahar");
  let stationVoices = $state.raw([]);
  let stationVoicesError = $state("");
  let previewing = $state("");
  let brainChoice = $state("");
  let earChoice = $state("");
  let pipeEditor = $state("");
  let installingVosk = $state(false);

  let optionalServiceId = $state("");
  let installingOpt = $state("");

  let pollTimer = null;

  let snapshot = $derived.by(() => {
    void rev;
    return $speaker || S;
  });

  let isReopen = $derived(Boolean(snapshot.settings?.onboarded));

  let vpnPluginInstalled = $derived.by(() => {
    void rev;
    return plInstalled("vpn");
  });

  let vpnPluginActive = $derived(Boolean(vpnPluginInstalled?.enabled));

  let vpnSig = $derived.by(() => {
    const v = snapshot.vless || {};
    return `${vpnMode}|${v.set ? 1 : 0}|${v.host || ""}|${v.port || 0}|${v.name || ""}|${vpnPluginActive ? 1 : 0}`;
  });

  let voiceServiceEntries = $derived.by(() => {
    void rev;
    void snapshot;
    return VOICES.map((v) => ({
      ...v,
      service: getService(v.serviceId),
    }));
  });

  let configuredVoiceIds = $derived(
    voiceServiceEntries.filter((v) => Boolean(v.service?.item?.on)).map((v) => v.serviceId),
  );

  let activeVoiceEntry = $derived.by(() => {
    if (selectedVoice) {
      return voiceServiceEntries.find((v) => v.id === selectedVoice) || null;
    }
    const profile = (snapshot.profiles || []).find((p) => p.id === snapshot.active) || snapshot.profiles?.[0];
    const fromProfile = voiceServiceEntries.find((v) => (v.id === profile?.engine || v.serviceId === profile?.engine) && v.service?.item?.on);
    if (fromProfile) return fromProfile;
    return voiceServiceEntries.find((v) => v.service?.item?.on) || null;
  });

  let brainOptions = $derived.by(() => {
    void rev;
    void snapshot;
    return [
      ...BRAINS.map((b) => ({ ...b, kind: "service", ready: Boolean(getService(b.id)?.item?.on) })),
      ...(snapshot.text_plugins || []).map((p) => ({ id: p.id, name: p.name || p.id, note: "плагин", kind: "plugin", ready: true })),
    ];
  });

  let earOptions = $derived.by(() => {
    void rev;
    void snapshot;
    return [
      { id: "station", name: "Распознавание станции (Яндекс)", note: "без ключей", kind: "builtin", ready: true },
      ...EARS.map((b) => ({ ...b, kind: "service", ready: Boolean(getService(b.id)?.item?.on) })),
      ...(snapshot.stt_plugins || []).map((p) => ({ id: p.id, name: p.name || p.id, note: "локальный плагин", kind: "plugin", ready: true })),
    ];
  });

  let brainPick = $derived(
    brainOptions.find((o) => o.id === brainChoice && o.ready) || brainOptions.find((o) => o.ready) || null,
  );
  let earPick = $derived(
    earOptions.find((o) => o.id === earChoice && o.ready) || earOptions.find((o) => o.ready) || null,
  );
  let pipelineReady = $derived(Boolean(brainPick && earPick));
  let voskPlugin = $derived.by(() => {
    void rev;
    return { installed: plInstalled("vosk"), official: plOfficial("vosk") };
  });
  let stationVoiceInfo = $derived(stationVoices.find((v) => v.id === stationVoice) || null);
  // Сервисы по ключу, которые входят в цепочку: их проверяем живым запросом. Локальные плагины сети не требуют.
  let chainServiceIds = $derived(
    [...new Set([brainPick, earPick].filter((o) => o?.kind === "service").map((o) => o.id))],
  );
  let checkIds = $derived(pipeline ? chainServiceIds : configuredVoiceIds);

  let pipelineEditor = $derived.by(() => {
    void rev;
    void snapshot;
    return pipeEditor ? getService(pipeEditor) : null;
  });

  let selectedServiceEditor = $derived.by(() => {
    void rev;
    void snapshot;
    if (!selectedVoice) return null;
    return getService(voicePlugin(selectedVoice));
  });

  let optionalEditor = $derived.by(() => {
    void rev;
    void snapshot;
    return optionalServiceId ? getService(optionalServiceId) : null;
  });

  let checkSig = $derived.by(() => {
    const v = snapshot.vless || {};
    const vpnFlag = vpnMode === "need" ? "need" : "direct";
    const keysSig = checkIds.map((id) => {
      const svc = getService(id);
      const useVpn = snapshot.vpn?.[id] !== false ? "1" : "0";
      return `${id}:${svc?.item?.state || ""}:v${useVpn}`;
    }).join(",");
    return `${vpnFlag}|${v.set ? 1 : 0}|${v.host || ""}|${v.port || 0}|${keysSig}`;
  });

  let vpnFreshOk = $derived(
    vpnMode === "need"
      && Boolean(snapshot.vless?.set)
      && Boolean(vpnCheck && !vpnCheck.pending && vpnCheck.ok && vpnCheckSig === vpnSig),
  );

  let step1Unlocked = $derived(
    vpnMode === "need"
      ? vpnFreshOk
      : vpnMode === "direct"
        ? directConfirmed
        : false,
  );

  let step2Unlocked = $derived(pipeline ? pipelineReady : configuredVoiceIds.length > 0);

  let verifiedVoiceEntries = $derived.by(() => {
    const results = netCheck && !netCheck.pending && netCheckSig === checkSig ? netCheck.results : null;
    if (!results) return [];
    return checkIds.map((id) => [id, results[id] || null]);
  });

  // Цепочка только из локальных частей (плагины): проверять по сети нечего.
  let step3Unlocked = $derived(
    pipeline && pipelineReady && checkIds.length === 0
      ? true
      : verifiedVoiceEntries.length > 0
        && verifiedVoiceEntries.every(([, r]) => Boolean(r && r.ok === true)),
  );

  let highestUnlocked = $derived.by(() => {
    if (!step1Unlocked) return 1;
    if (!step2Unlocked) return 2;
    if (!step3Unlocked) return 3;
    return 4;
  });

  $effect(() => {
    if (!request || request === lastRequest) return;
    lastRequest = request;
    const target = Number.isInteger(request.step) ? request.step : 0;
    step = Math.max(0, Math.min(STEPS.length - 1, target));
  });

  $effect(() => {
    if (vpnMode === "" && (snapshot.vless?.set || (snapshot.vpn_subscriptions || []).length > 0)) {
      vpnMode = "need";
    }
  });

  $effect(() => {
    if (vpnCheck && !vpnCheck.pending && vpnCheckSig !== vpnSig) {
      vpnCheck = null;
    }
  });

  $effect(() => {
    if (netCheck && !netCheck.pending && netCheckSig !== checkSig) {
      netCheck = null;
    }
  });

  $effect(() => {
    const waitingAuth = Boolean(snapshot.chatgpt?.login?.code)
      || Boolean(snapshot.youtube?.account?.code)
      || Boolean(snapshot.smartlife?.login?.code)
      || Boolean(snapshot.xiaomi?.login?.code)
      || Boolean(snapshot.vless?.set && !snapshot.vless?.host && !snapshot.vless?.error);
    clearInterval(pollTimer);
    if (waitingAuth) {
      pollTimer = setInterval(() => {
        void refreshWizard();
      }, 2500);
    }
    return () => clearInterval(pollTimer);
  });

  $effect(() => {
    if (step === 4 && !PL.official.items?.length) {
      void plCatalog(true).finally(() => {
        rev += 1;
      });
    }
  });

  onMount(() => {
    const current = (snapshot.profiles || []).find((p) => p.id === snapshot.active) || snapshot.profiles?.[0];
    if (current?.engine === "classic" && current.tts_engine === "station") {
      pipeline = true;
      stationVoice = current.tts_voice || "zahar";
      brainChoice = current.llm_engine || "";
      earChoice = current.stt_engine || "";
      void loadStationVoices();
    }
    void plLoad().finally(() => {
      pluginsLoading = false;
      rev += 1;
    });
    void plCatalog(false).finally(() => {
      rev += 1;
    });
  });

  onDestroy(() => {
    clearInterval(pollTimer);
  });

  async function refreshWizard() {
    await reload();
    await plLoad();
    rev += 1;
  }

  function pickVpnMode(mode) {
    vpnMode = mode;
    vpnCheck = null;
    if (mode === "direct") {
      directConfirmed = false;
    }
  }

  async function ensureVpnPlugin() {
    if (vpnPluginBusy) return;
    vpnPluginBusy = true;
    try {
      if (vpnPluginInstalled && !vpnPluginInstalled.enabled) {
        await plEnable("vpn", true, refreshWizard);
      } else {
        const repo = plOfficial("vpn")?.repo || plRepo();
        await plInstall(repo, "vpn", refreshWizard);
      }
    } finally {
      vpnPluginBusy = false;
    }
  }

  async function saveManualVpnLink() {
    const link = vpnManualLink.trim();
    if (!link) {
      toast("Вставьте ссылку vless://, socks5:// или http://", true);
      return;
    }
    vpnManualBusy = true;
    try {
      await api("PUT", "/api/vless", { link });
      vpnManualLink = "";
      vpnSwitchOpen = false;
      vpnCheck = null;
      toast("Ссылка VPN сохранена — теперь нажмите «Проверить VPN»");
      await refreshWizard();
    } catch (error) {
      toast(error.message, true);
    } finally {
      vpnManualBusy = false;
    }
  }

  async function clearVpnLink() {
    vpnManualBusy = true;
    try {
      await api("PUT", "/api/vless", { link: "" });
      vpnCheck = null;
      toast("VPN отключён");
      await refreshWizard();
    } catch (error) {
      toast(error.message, true);
    } finally {
      vpnManualBusy = false;
    }
  }

  async function runVpnTest() {
    const sig = vpnSig;
    vpnCheck = { pending: true };
    vpnCheckSig = sig;
    try {
      const results = await api("POST", "/api/test/net", { only: "vpn" });
      const vpn = results?.vpn || { ok: false, error: "Колонка не вернула результат проверки VPN" };
      if (vpnCheckSig !== sig || vpnSig !== sig) return;
      vpnCheck = { pending: false, ...vpn };
      if (vpn.ok) {
        toast(`VPN работает (${vpn.ms} мс)`);
      } else {
        toast(vpn.error || "VPN не отвечает", true);
      }
    } catch (error) {
      if (vpnCheckSig !== sig) return;
      vpnCheck = { pending: false, ok: false, error: error.message };
      toast(error.message, true);
    }
  }

  async function loadStationVoices() {
    if (stationVoices.length) return;
    try {
      const data = await api("GET", "/api/tts/voices?provider=station");
      stationVoices = data.voices || [];
      stationVoicesError = "";
    } catch (error) {
      stationVoicesError = error.message;
    }
  }

  function pickStationTile() {
    pipeline = true;
    selectedVoice = "";
    void loadStationVoices();
  }

  function pickServiceTile(id) {
    pipeline = false;
    selectedVoice = id;
  }

  // Клик по голосу выбирает его и сразу проигрывает пробу («Привет, я Джарвис.» + об эмоциях): тот же механизм, что в профиле.
  async function pickStationVoice(id) {
    stationVoice = id;
    previewing = id;
    try {
      await api("POST", "/api/preview", { voice: id, engine: "classic", mode: "classic", tts_engine: "station", tts_model: "" });
    } catch (error) {
      if (previewing === id) toast(error.message, true);
    } finally {
      if (previewing === id) previewing = "";
    }
  }

  function chooseBrain(option) {
    if (option.ready) {
      brainChoice = option.id;
      pipeEditor = "";
    } else {
      pipeEditor = option.id;
    }
  }

  function chooseEar(option) {
    if (option.ready) {
      earChoice = option.id;
      pipeEditor = "";
    } else {
      pipeEditor = option.id;
    }
  }

  async function setupVosk() {
    installingVosk = true;
    try {
      const installed = plInstalled("vosk");
      if (!installed && voskPlugin.official) {
        await plInstall(voskPlugin.official.repo || plRepo(), "vosk", refreshWizard);
      } else if (installed && !installed.enabled) {
        await plEnable("vosk", true, refreshWizard);
      }
    } finally {
      installingVosk = false;
    }
  }

  async function applyPipelineAndGoVerify() {
    if (!pipelineReady) {
      toast("Подключите «мозг» и распознавание речи", true);
      return;
    }
    savingProfile = true;
    try {
      const current = snapshot.profiles?.find((p) => p.id === snapshot.active) || snapshot.profiles?.[0];
      if (!current) throw new Error("Нет профиля ассистента");
      await api("PUT", "/api/profile", {
        ...current,
        mode: "classic",
        engine: "classic",
        stt_engine: earPick.id,
        stt_model: "",
        llm_engine: brainPick.id,
        llm_plugin: brainPick.kind === "plugin" ? brainPick.id : "",
        llm_model: "",
        tts_engine: "station",
        tts_model: "",
        tts_voice: stationVoice,
        voice: stationVoice,
        live_model: "",
        gemini_models: [],
      });
      await reload();
      rev += 1;
      netCheck = null;
      step = 3;
    } catch (error) {
      toast(error.message, true);
    } finally {
      savingProfile = false;
    }
  }

  async function applyProfileAndGoVerify(preferredEngine) {
    if (pipeline) return applyPipelineAndGoVerify();
    const chosen = preferredEngine || activeVoiceEntry?.id || "";
    const entry = voiceServiceEntries.find((v) => v.id === chosen && v.service?.item?.on)
      || voiceServiceEntries.find((v) => v.service?.item?.on);
    if (!entry) {
      toast("Сначала настройте хотя бы одного голосового ассистента", true);
      return;
    }
    savingProfile = true;
    try {
      const current = snapshot.profiles?.find((p) => p.id === snapshot.active) || snapshot.profiles?.[0];
      if (current && current.engine !== entry.id) {
        await api("PUT", "/api/profile", {
          ...current,
          engine: entry.id,
          mode: "live",
          voice: "",
          live_model: "",
        });
        await reload();
        rev += 1;
      }
      netCheck = null;
      step = 3;
    } catch (error) {
      toast(error.message, true);
    } finally {
      savingProfile = false;
    }
  }

  async function runVoiceTest() {
    const sig = checkSig;
    netCheck = { pending: true };
    netCheckSig = sig;
    try {
      const results = await api("POST", "/api/test/net", {});
      if (netCheckSig !== sig || checkSig !== sig) return;
      netCheck = { pending: false, results: results || {} };
      const allOk = checkIds.length > 0
        && checkIds.every((id) => results?.[id]?.ok === true);
      if (allOk) {
        toast("Проверка пройдена — колонка готова!");
      } else {
        const failed = checkIds.filter((id) => !results?.[id]?.ok);
        toast(`Проблема со связью: ${failed.map((id) => NET_NAMES[id] || id).join(", ")}`, true);
      }
    } catch (error) {
      if (netCheckSig !== sig) return;
      const errMap = {};
      for (const id of checkIds) {
        errMap[id] = { ok: false, error: error.message };
      }
      netCheck = { pending: false, results: errMap };
      toast(error.message, true);
    }
  }

  function isRegionOrProxyError(msg) {
    const text = String(msg || "").toLowerCase();
    return text.includes("регион")
      || text.includes("location is not supported")
      || text.includes("country")
      || text.includes("403")
      || text.includes("vpn")
      || text.includes("vless")
      || text.includes("proxy")
      || text.includes("туннел")
      || text.includes("соединен")
      || text.includes("таймаут");
  }

  function jumpToFixVpn() {
    vpnMode = "need";
    vpnSwitchOpen = true;
    vpnCheck = null;
    step = 1;
  }

  function jumpToFixVoice(serviceId) {
    if (pipeline) {
      pipeEditor = serviceId;
      step = 2;
      return;
    }
    const match = VOICES.find((v) => v.serviceId === serviceId);
    selectedVoice = match ? match.id : serviceId;
    step = 2;
  }

  async function handleOptionalAction(opt) {
    void rev;
    const installed = plInstalled(opt.plugin);
    if (!installed) {
      const cat = plOfficial(opt.plugin);
      if (!cat) {
        toast("Откройте раздел «Подключения» после мастера, чтобы поставить этот плагин", true);
        return;
      }
      installingOpt = opt.id;
      try {
        await plInstall(cat.repo || plRepo(), opt.plugin, refreshWizard);
        if (getService(opt.id)) {
          optionalServiceId = opt.id;
        }
      } finally {
        installingOpt = "";
      }
      return;
    }
    if (!installed.enabled) {
      installingOpt = opt.id;
      try {
        await plEnable(opt.plugin, true, refreshWizard);
      } finally {
        installingOpt = "";
      }
    }
    optionalServiceId = opt.id;
  }

  async function finishWizard(skipped = false) {
    if (finishing) return;
    finishing = true;
    try {
      await api("POST", "/api/onboarded");
      await reload();
      toast(skipped ? "Настройку можно продолжить в разделе «Подключения»." : "Всё готово! Можете общаться с Джарвисом.");
      closeWizard();
    } catch (error) {
      toast(error.message, true);
    } finally {
      finishing = false;
    }
  }

  function goToStep(target) {
    if (target <= step || target <= highestUnlocked) {
      step = target;
    }
  }
</script>

<div class="wiz" role="dialog" aria-modal="true" aria-label="Мастер настройки YaJarvis">
  <div class="wiz-card">
    <div class="wz-top">
      <div class="wz-dots" role="tablist" aria-label="Шаги настройки">
        {#each STEPS as label, index}
          {@const locked = index > step && index > highestUnlocked}
          <button
            type="button"
            class={["wz-dot", { on: step === index, done: index < step && (index !== 1 || step1Unlocked) && (index !== 2 || step2Unlocked) && (index !== 3 || step3Unlocked), [styles.dotLocked]: locked }]}
            disabled={locked}
            onclick={() => goToStep(index)}
          >
            <i></i><span>{label}</span>
          </button>
        {/each}
      </div>
      {#if isReopen}
        <button type="button" class="btn sm ghost" onclick={closeWizard}>Закрыть</button>
      {:else}
        <button type="button" class="btn sm ghost" disabled={finishing} onclick={() => finishWizard(true)}>Настроить позже</button>
      {/if}
    </div>

    <div class="wz-body">
      {#if step === 0}
        <div class={styles.heroCard}>
          <span class="orb big" aria-hidden="true"><i></i></span>
          <h1>Настроим Джарвиса за 3 понятных шага</h1>
          <p class={styles.heroSub}>
            Спокойно пройдём всё по очереди: сначала сеть и VPN, затем голос и ключ ИИ, а в конце сразу проверим, что колонка отвечает.
          </p>
        </div>

        <div class={styles.milestones}>
          <div class={styles.milestone}>
            <span class={styles.stepNum}>1</span>
            <b>Сеть и VPN</b>
            <span>Подключим обход блокировок для РФ и РБ или выберем прямой выход, если вы в другой стране.</span>
          </div>
          <div class={styles.milestone}>
            <span class={styles.stepNum}>2</span>
            <b>Голос и ключ ИИ</b>
            <span>Выберете одного ассистента — например Gemini или ChatGPT — и вставите ключ или войдёте в аккаунт.</span>
          </div>
          <div class={styles.milestone}>
            <span class={styles.stepNum}>3</span>
            <b>Живая проверка</b>
            <span>Нажмёте «Проверить» — колонка сама убедится, что ключ принят и регион не блокируется.</span>
          </div>
        </div>

        <div class={styles.guardNote}>
          {@html icon("shield")}
          <span>Лишних настроек здесь нет — только самое нужное. Кнопка «Далее» откроется на каждом шаге только после проверки.</span>
        </div>

      {:else if step === 1}
        <h1>Шаг 1 из 3 · Нужен ли колонке VPN?</h1>
        <p>Зарубежные ИИ (Gemini, ChatGPT, OpenAI, Grok, ElevenLabs) блокируют запросы из России и Беларуси.</p>

        <div class={styles.choiceGrid}>
          <button
            type="button"
            class={[styles.choiceCard, { [styles.selected]: vpnMode === "need" }]}
            onclick={() => pickVpnMode("need")}
          >
            <div class={styles.choiceHead}>
              <b>Да, нужен VPN</b>
              <span class={styles.badge}>Для РФ и РБ</span>
            </div>
            <small>Вставлю ссылку подписки или свой сервер VLESS / SOCKS.</small>
          </button>

          <button
            type="button"
            class={[styles.choiceCard, { [styles.selected]: vpnMode === "direct" }]}
            onclick={() => pickVpnMode("direct")}
          >
            <div class={styles.choiceHead}>
              <b>Нет, VPN не нужен</b>
            </div>
            <small>Колонка за пределами РФ/РБ, ИИ открываются напрямую без прокси.</small>
          </button>
        </div>

        {#if vpnMode === "need"}
          <div class={styles.panel}>
            {#if pluginsLoading && !vpnPluginInstalled}
              <div class="row"><span class="spin"></span><span class="muted">Проверяю установленный модуль VPN…</span></div>
            {:else if !vpnPluginActive}
              <div class={styles.panelHead}>
                <b>Модуль VPN на колонке</b>
              </div>
              <p class="muted">
                {vpnPluginInstalled ? "Модуль VPN установлен, но сейчас выключен." : "Для работы VLESS нужно установить официальный модуль VPN (займёт пару секунд)."}
              </p>
              <button
                type="button"
                class={["btn primary", styles.bigBtn, styles.bigBtnWide]}
                disabled={vpnPluginBusy}
                onclick={ensureVpnPlugin}
              >
                {vpnPluginBusy ? "Применяю…" : vpnPluginInstalled ? "Включить модуль VPN" : "Установить модуль VPN"}
              </button>
            {:else}
              {#if snapshot.vless?.set}
                <div class={styles.panelHead}>
                  <b>Выбран сервер: {snapshot.vless.name || snapshot.vless.host || "VPN"}</b>
                  <button type="button" class="btn sm ghost" onclick={() => { vpnSwitchOpen = !vpnSwitchOpen; }}>
                    {vpnSwitchOpen ? "Свернуть список" : "Выбрать другой сервер"}
                  </button>
                </div>
                {#if snapshot.vless.host}
                  <p class="muted">{snapshot.vless.host}:{snapshot.vless.port} · {snapshot.vless.network} + {snapshot.vless.security}</p>
                {:else}
                  <p class="muted">{snapshot.vless.error || "VPN запускается, подождите пару секунд…"}</p>
                {/if}
              {:else}
                <div class={styles.panelHead}>
                  <b>Подключите сервер VPN</b>
                </div>
                <p class="muted">Вставьте ссылку подписки ниже — если там один сервер, он включится сам, если несколько — появятся задержки и кнопка «Выбрать».</p>
              {/if}

              {#if !snapshot.vless?.set || vpnSwitchOpen}
                <VpnSubscriptions state={snapshot} refresh={refreshWizard} />
                <details class={styles.manualBox}>
                  <summary>Нет ссылки на подписку? Вставить один сервер вручную (vless://, socks5://)</summary>
                  <div class={styles.manualInner}>
                    <textarea
                      bind:value={vpnManualLink}
                      class="code"
                      placeholder="vless://… · socks5://… · http://…"
                      spellcheck="false"
                      aria-label="Ссылка VPN или прокси"
                    ></textarea>
                    <div class="row">
                      <button
                        type="button"
                        class="btn primary save"
                        disabled={vpnManualBusy || !vpnManualLink.trim()}
                        onclick={saveManualVpnLink}
                      >
                        {vpnManualBusy ? "Сохраняю…" : "Сохранить ссылку"}
                      </button>
                    </div>
                  </div>
                </details>
              {/if}

              {#if snapshot.vless?.set}
                <button
                  type="button"
                  class={["btn", vpnFreshOk ? "" : "primary", styles.bigBtn, styles.bigBtnWide]}
                  disabled={Boolean(vpnCheck?.pending)}
                  onclick={runVpnTest}
                >
                  {#if vpnCheck?.pending}
                    <span class="spin"></span>Проверяю VPN…
                  {:else}
                    {@html icon("refresh")} {vpnCheck ? "Проверить VPN ещё раз" : "Проверить VPN"}
                  {/if}
                </button>
              {/if}

              {#if vpnFreshOk}
                <div class={styles.bannerOk}>
                  {@html icon("done")}
                  <div>
                    <b>VPN работает · {vpnCheck.ms} мс</b>
                    <small>Туннель проверен — теперь можно переходить к выбору голоса.</small>
                  </div>
                </div>
              {:else if vpnCheck && !vpnCheck.pending && !vpnCheck.ok}
                <div class={styles.bannerBad}>
                  <b>VPN не прошёл проверку</b>
                  <span>{vpnCheck.error || "Трафик через выбранный сервер не прошёл."}</span>
                  <span>Выберите другой сервер в списке выше и снова нажмите «Проверить VPN».</span>
                </div>
              {/if}
            {/if}
          </div>
        {:else if vpnMode === "direct"}
          <div class={styles.bannerWarn}>
            <b>Внимание: режим без VPN</b>
            <p>
              Если колонка находится в России или Беларуси, серверы Google, OpenAI и ElevenLabs отклонят ключ с ошибкой региона.
              Если это так — выберите слева вариант «Да, нужен VPN».
            </p>
            {#if snapshot.vless?.set}
              <div class="row">
                <button type="button" class="btn sm ghost" disabled={vpnManualBusy} onclick={clearVpnLink}>
                  Отключить сохранённый VPN ({snapshot.vless.name || snapshot.vless.host})
                </button>
              </div>
            {/if}
            <label class={styles.confirmCheck}>
              <input type="checkbox" bind:checked={directConfirmed}>
              <span>Подтверждаю: моя сеть вне РФ/РБ и сервисы работают напрямую без VPN.</span>
            </label>
          </div>
        {/if}

      {:else if step === 2}
        <h1>Шаг 2 из 3 · Выберите голосового ассистента</h1>
        <p>Достаточно подключить хотя бы один сервис. Нажмите на него — ниже сразу откроется поле для ключа или вход.</p>

        {#if vpnMode === "need" && !snapshot.vless?.set}
          <div class={styles.bannerWarn}>
            <b>VPN выбран, но сервер ещё не подключён</b>
            <p>Без рабочего сервера VPN ключ Gemini или OpenAI может не сохраниться или сразу выдать ошибку региона.</p>
            <div class="row">
              <button type="button" class="btn sm" onclick={jumpToFixVpn}>← Вернуться и выбрать VPN</button>
            </div>
          </div>
        {/if}

        <div class={styles.engineGrid}>
          <button
            type="button"
            class={[styles.engineCard, { [styles.selected]: pipeline, [styles.ready]: pipeline && pipelineReady }]}
            data-engine="station"
            onclick={pickStationTile}
          >
            <div class={styles.choiceHead}>
              <b>{STATION.title}</b>
              {#if pipeline && pipelineReady}<span class={styles.badgeOk}>Готов</span>{:else}<span class={styles.badge}>Без ключей</span>{/if}
            </div>
            <small>{STATION.subtitle}</small>
            <small>{STATION.note}</small>
          </button>
          {#each voiceServiceEntries as v (v.id)}
            {@const ready = Boolean(v.service?.item?.on)}
            {@const active = !pipeline && selectedVoice === v.id}
            <button
              type="button"
              class={[styles.engineCard, { [styles.selected]: active, [styles.ready]: ready }]}
              onclick={() => pickServiceTile(v.id)}
            >
              <div class={styles.choiceHead}>
                <b>{v.title}</b>
                {#if ready}<span class={styles.badgeOk}>Готов</span>{/if}
              </div>
              <small>{v.subtitle}</small>
            </button>
          {/each}
        </div>

        {#if pipeline}
          <div class={styles.editorPanel} id="wz-station">
            <div class={styles.editorHead}>
              <b>{STATION.title}</b>
              <span class="st ok"><i></i>озвучка работает без ключей</span>
            </div>
            <p class="muted">{STATION.note}. Нужны три части: голос, распознавание речи (уже есть, без ключей) и «мозг».</p>

            <div class={styles.pipeSection}>
              <b>1. Голос <span class={styles.badgeOk}>готов</span></b>
              <small class="muted">Нажмите на голос — колонка сразу скажет «Привет, я Джарвис.» и честно назовёт, умеет ли он эмоции.</small>
              {#if stationVoicesError}
                <span class={styles.probeMsg}>{stationVoicesError}</span>
              {:else if !stationVoices.length}
                <div class="row"><span class="spin"></span><span class="muted">Загружаю голоса…</span></div>
              {:else}
                <div class={styles.voiceList}>
                  {#each stationVoices as v (v.id)}
                    <button
                      type="button"
                      class={[styles.voiceItem, { [styles.selected]: stationVoice === v.id }]}
                      aria-pressed={stationVoice === v.id}
                      disabled={previewing === v.id}
                      title={v.emotions?.length ? "Умеет: " + v.emotions.map((e) => e.name).join(", ") : "Этот голос не меняет эмоции"}
                      onclick={() => pickStationVoice(v.id)}
                    >
                      <b>{v.name}</b>
                      <small>{v.note || ""}</small>
                      <small class={styles.emotionTag}>эмоции: {v.emotion_support ? "есть" : "нет"}</small>
                      {#if previewing === v.id}<span class="spin"></span>{/if}
                    </button>
                  {/each}
                </div>
              {/if}
            </div>

            <div class={styles.pipeSection}>
              <b>2. «Мозг» {#if brainPick}<span class={styles.badgeOk}>готов · {brainPick.name}</span>{:else}<span class={styles.badge}>не подключён</span>{/if}</b>
              <small class="muted">Кто думает и отвечает. Gemini — бесплатный старт по ключу; подойдут также OpenAI, Grok, ChatGPT по подписке и текстовые плагины.</small>
              <div class={styles.optRow}>
                {#each brainOptions as o (o.kind + o.id)}
                  <button
                    type="button"
                    class={["btn sm", brainPick?.id === o.id && o.ready ? "primary" : o.ready ? "" : "ghost"]}
                    aria-pressed={brainPick?.id === o.id && o.ready}
                    onclick={() => chooseBrain(o)}
                  >{o.name}{o.ready ? "" : " — подключить"}</button>
                {/each}
              </div>
            </div>

            <div class={styles.pipeSection}>
              <b>3. Распознавание речи {#if earPick}<span class={styles.badgeOk}>готово · {earPick.name}</span>{:else}<span class={styles.badge}>не подключено</span>{/if}</b>
              <small class="muted">Превращает вашу речь в текст. По умолчанию — распознавание станции (то же, что у Алисы, без ключей); можно взять ключ ElevenLabs или OpenAI либо локальный плагин (например, Vosk).</small>
              <div class={styles.optRow}>
                {#each earOptions as o (o.kind + o.id)}
                  <button
                    type="button"
                    class={["btn sm", earPick?.id === o.id && o.ready ? "primary" : o.ready ? "" : "ghost"]}
                    aria-pressed={earPick?.id === o.id && o.ready}
                    onclick={() => chooseEar(o)}
                  >{o.name}{o.ready ? "" : " — подключить"}</button>
                {/each}
                {#if voskPlugin.official || voskPlugin.installed}
                  {#if !(snapshot.stt_plugins || []).some((p) => p.id === "vosk")}
                    <button type="button" class="btn sm ghost" disabled={installingVosk} onclick={setupVosk}>
                      {installingVosk ? "Ставлю…" : voskPlugin.installed ? "Включить Vosk (локально)" : "Установить Vosk (локально)"}
                    </button>
                  {/if}
                {/if}
              </div>
            </div>

            {#if pipelineEditor}
              <div class={styles.editorPanel}>
                <div class={styles.editorHead}>
                  <b>{pipelineEditor.item.name}</b>
                  <span class={["st", pipelineEditor.status.cls]}><i></i>{pipelineEditor.status.text}</span>
                </div>
                <ServiceEditor service={pipelineEditor.item} state={snapshot} refresh={refreshWizard} />
                <div class={styles.editorFoot}>
                  <button type="button" class="btn ghost" onclick={() => { pipeEditor = ""; }}>Свернуть</button>
                </div>
              </div>
            {/if}

            <ul class={styles.checklist} aria-label="Что готово">
              <li class={styles.ok}>Озвучка: голос станции · {stationVoiceInfo?.name || stationVoice}</li>
              <li class={brainPick ? styles.ok : styles.bad}>«Мозг»: {brainPick ? brainPick.name : "не хватает — подключите Gemini, OpenAI или плагин"}</li>
              <li class={earPick ? styles.ok : styles.bad}>Распознавание речи: {earPick ? earPick.name : "не хватает — выберите распознавание станции, ключ ElevenLabs/OpenAI или плагин Vosk"}</li>
            </ul>

            <div class={styles.editorFoot}>
              <button type="button" class="btn ghost" onclick={() => { pipeline = false; }}>Свернуть настройки</button>
              <button
                type="button"
                class={["btn primary", styles.bigBtn]}
                disabled={!pipelineReady || savingProfile}
                onclick={applyPipelineAndGoVerify}
              >
                {savingProfile ? "Сохраняю…" : "Готово — перейти к проверке →"}
              </button>
            </div>
          </div>
        {:else if selectedServiceEditor}
          {@const currentMeta = VOICES.find((v) => v.id === selectedVoice)}
          <div class={styles.editorPanel}>
            <div class={styles.editorHead}>
              <b>{currentMeta?.title || selectedServiceEditor.item.name}</b>
              <span class={["st", selectedServiceEditor.status.cls]}><i></i>{selectedServiceEditor.status.text}</span>
            </div>
            <ServiceEditor
              service={selectedServiceEditor.item}
              state={snapshot}
              refresh={refreshWizard}
            />
            <div class={styles.editorFoot}>
              <button type="button" class="btn ghost" onclick={() => { selectedVoice = ""; }}>
                Свернуть настройки
              </button>
              {#if selectedServiceEditor.item.on}
                <button
                  type="button"
                  class={["btn primary", styles.bigBtn]}
                  disabled={savingProfile}
                  onclick={() => applyProfileAndGoVerify(selectedVoice)}
                >
                  {savingProfile ? "Сохраняю…" : "Готово — перейти к проверке →"}
                </button>
              {/if}
            </div>
          </div>
        {/if}

        {#if step2Unlocked}
          <div class={styles.bannerOk}>
            {@html icon("done")}
            <div>
              <b>{pipeline
                ? `Цепочка собрана: голос станции · ${brainPick?.name} · ${earPick?.name}`
                : `Подключено: ${configuredVoiceIds.map((id) => NET_NAMES[id] || id).join(", ")}`}</b>
              <small>Нажмите «Далее к проверке», чтобы колонка сама убедилась, что ключ и регион работают.</small>
            </div>
          </div>
        {/if}

      {:else if step === 3}
        <h1>Шаг 3 из 3 · Финальная проверка связи</h1>
        <p>Колонка прямо сейчас выполнит настоящий запрос к выбранному ИИ и проверит и сам ключ, и ваш регион/VPN.</p>

        <div class={styles.panel}>
          <div class={styles.panelHead}>
            <b>Что проверяем: {checkIds.length ? checkIds.map((id) => NET_NAMES[id] || id).join(", ") : "локальные части цепочки"}</b>
            <span class="muted">
              {vpnMode === "need" && snapshot.vless?.set
                ? `через VPN (${snapshot.vless.name || snapshot.vless.host})`
                : "напрямую (без VPN)"}
            </span>
          </div>

          {#if pipeline}
            <p class="muted">Голос и распознавание станции по сети не проверяются: голос уже прозвучал при выборе на прошлом шаге. Проверяем «мозг» (и распознавание, если выбрано по ключу).</p>
          {/if}
          {#if !(pipeline && checkIds.length === 0)}
            <button
              type="button"
              class={["btn", step3Unlocked ? "" : "primary", styles.bigBtn, styles.bigBtnWide]}
              disabled={Boolean(netCheck?.pending)}
              onclick={runVoiceTest}
            >
              {#if netCheck?.pending}
                <span class="spin"></span>Проверяю подключение к ИИ…
              {:else}
                {@html icon("bolt")} {netCheck ? "Проверить ещё раз" : "Проверить подключение и голос"}
              {/if}
            </button>
          {/if}

          {#if verifiedVoiceEntries.length > 0}
            <div class={styles.probeList}>
              {#each verifiedVoiceEntries as [id, res] (id)}
                {@const ok = Boolean(res?.ok)}
                {@const errText = res?.error || "нет ответа"}
                <div class={[styles.probeRow, ok ? styles.ok : styles.bad]}>
                  <div class={styles.probeTop}>
                    <b>{NET_NAMES[id] || id}</b>
                    <span class={["st", ok ? "ok" : "bad"]}>
                      <i></i>{ok ? `работает · ${res.ms} мс` : "ошибка"}
                    </span>
                  </div>
                  {#if !ok}
                    <span class={styles.probeMsg}>{errText}</span>
                    <div class="row">
                      {#if isRegionOrProxyError(errText)}
                        <button type="button" class="btn sm primary" onclick={jumpToFixVpn}>
                          Починить VPN (шаг 1) →
                        </button>
                      {/if}
                      <button type="button" class="btn sm" onclick={() => jumpToFixVoice(id)}>
                        Изменить ключ / вход →
                      </button>
                    </div>
                  {/if}
                </div>
              {/each}
            </div>
          {/if}

          {#if step3Unlocked}
            <div class={styles.bannerOk}>
              {@html icon("done")}
              <div>
                <b>Проверка успешно пройдена!</b>
                <small>Ключ принят и регион подходит — кнопка «Далее» внизу открыта.</small>
              </div>
            </div>
          {/if}
        </div>

      {:else}
        <h1>Всё готово! Джарвис настроен и проверен</h1>
        <p>Колонка подключена, прошла проверку и готова к разговору.</p>

        <div class={styles.summaryGrid}>
          <div class={styles.summaryItem}>
            <small>Сеть</small>
            <b>{vpnMode === "need" && snapshot.vless?.set ? `VPN · ${snapshot.vless.name || snapshot.vless.host}` : "Напрямую (без VPN)"}</b>
          </div>
          <div class={styles.summaryItem}>
            <small>Главный ассистент</small>
            <b>{pipeline
              ? `Свой пайплайн · голос станции (${stationVoiceInfo?.name || stationVoice}) · ${brainPick?.name || "—"} · ${earPick?.name || "—"}`
              : activeVoiceEntry?.title || configuredVoiceIds.map((id) => NET_NAMES[id] || id).join(", ")}</b>
          </div>
        </div>

        <div class={styles.panel}>
          <div class={styles.panelHead}>
            <b>По желанию — музыка и умный дом</b>
            <span class="muted">Необязательно, можно подключить позже</span>
          </div>

          {#if optionalEditor}
            <div class={styles.editorPanel}>
              <div class={styles.editorHead}>
                <b>{optionalEditor.item.name}</b>
                <span class={["st", optionalEditor.status.cls]}><i></i>{optionalEditor.status.text}</span>
              </div>
              <ServiceEditor service={optionalEditor.item} state={snapshot} refresh={refreshWizard} />
              <div class={styles.editorFoot}>
                <button type="button" class="btn primary" onclick={() => { optionalServiceId = ""; }}>
                  ← Готово, вернуться к завершению
                </button>
              </div>
            </div>
          {:else}
            <div class={styles.optGrid}>
              {#each OPTIONAL_EXTRAS as opt (opt.id)}
                {@const svc = getService(opt.id)}
                {@const installed = plInstalled(opt.plugin)}
                {@const ready = Boolean(svc?.item?.on)}
                <div class={[styles.optCard, { [styles.on]: ready }]}>
                  <div>
                    <div class={styles.choiceHead}>
                      <b>{opt.title}</b>
                      {#if ready}<span class={styles.badgeOk}>Подключено</span>{/if}
                    </div>
                    <p>{opt.desc}</p>
                  </div>
                  <button
                    type="button"
                    class={["btn sm", ready ? "ghost" : ""]}
                    disabled={installingOpt === opt.id}
                    onclick={() => handleOptionalAction(opt)}
                  >
                    {#if installingOpt === opt.id}
                      Ставлю…
                    {:else if !installed}
                      Установить
                    {:else if !installed.enabled}
                      Включить
                    {:else}
                      {ready ? "Изменить" : "Подключить"}
                    {/if}
                  </button>
                </div>
              {/each}
            </div>
          {/if}
        </div>
      {/if}
    </div>

    {#if step === 1 && !step1Unlocked}
      <div class={styles.gateHint}>
        {#if vpnMode === ""}
          Выберите один из вариантов выше: нужен ли колонке VPN.
        {:else if vpnMode === "need"}
          {#if pluginsLoading && !vpnPluginInstalled}
            Проверяю состояние модуля VPN…
          {:else if !vpnPluginActive}
            Установите или включите модуль VPN, чтобы настроить сервер.
          {:else if !snapshot.vless?.set}
            Добавьте подписку и нажмите «Выбрать» у сервера (или вставьте ссылку), затем проверьте VPN.
          {:else if vpnCheck?.pending}
            Дождитесь окончания проверки VPN…
          {:else if vpnCheck && !vpnCheck.ok}
            Текущий сервер не отвечает — выберите другой сервер и повторите «Проверить VPN».
          {:else}
            Нажмите кнопку «Проверить VPN» выше — только после зелёного ответа откроется «Далее».
          {/if}
        {:else}
          Отметьте подтверждение выше, чтобы продолжить без VPN.
        {/if}
      </div>
    {:else if step === 2 && !step2Unlocked}
      <div class={styles.gateHint}>
        {#if pipeline}
          Станция озвучивает и слушает без ключей, но думать ей нечем. Не хватает: {[!brainPick && "«мозга»", !earPick && "распознавания речи"].filter(Boolean).join(" и ")} — подключите выше.
        {:else}
          Выберите одного ассистента выше и вставьте рабочий ключ или войдите в аккаунт.
        {/if}
      </div>
    {:else if step === 3 && !step3Unlocked}
      <div class={styles.gateHint}>
        {#if netCheck?.pending}
          Проверяю связь с ИИ…
        {:else if netCheck && !netCheck.pending}
          Исправьте ошибку выше (почините VPN или ключ) и снова нажмите «Проверить».
        {:else}
          Нажмите большую кнопку «Проверить подключение и голос» — без успешной проверки «Далее» закрыто.
        {/if}
      </div>
    {/if}

    <div class={["wz-foot", styles.footBar]}>
      {#if step === 0}
        <button
          type="button"
          class={["btn primary", styles.bigBtn, styles.bigBtnWide]}
          onclick={() => { step = 1; }}
        >
          Начать настройку →
        </button>
      {:else if step === 1}
        <button type="button" class="btn ghost" onclick={() => { step = 0; }}>← Назад</button>
        <span class="spacer"></span>
        <button
          type="button"
          class={["btn primary", styles.bigBtn]}
          disabled={!step1Unlocked}
          onclick={() => { step = 2; }}
        >
          Далее: выбор голоса →
        </button>
      {:else if step === 2}
        <button type="button" class="btn ghost" onclick={() => { step = 1; }}>← Назад</button>
        <span class="spacer"></span>
        <button
          type="button"
          class={["btn primary", styles.bigBtn]}
          disabled={!step2Unlocked || savingProfile}
          onclick={() => applyProfileAndGoVerify()}
        >
          {savingProfile ? "Сохраняю…" : "Далее: к проверке →"}
        </button>
      {:else if step === 3}
        <button type="button" class="btn ghost" onclick={() => { step = 2; }}>← Назад</button>
        <span class="spacer"></span>
        <button
          type="button"
          class={["btn primary", styles.bigBtn]}
          disabled={!step3Unlocked}
          onclick={() => { step = 4; }}
        >
          Далее: завершение →
        </button>
      {:else}
        <button type="button" class="btn ghost" onclick={() => { step = 3; }}>← Назад</button>
        <span class="spacer"></span>
        <button
          type="button"
          class={["btn primary", styles.bigBtn]}
          disabled={finishing}
          onclick={() => finishWizard()}
        >
          {finishing ? "Завершаю…" : "Готово — открыть панель"}
        </button>
      {/if}
    </div>
  </div>
</div>
