<script>
  import { onDestroy, onMount, tick, untrack } from "svelte";
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { api, icon, toast } from "#helpers/core.js";
  import { connDefs, NET_NAMES } from "#state/connections.js";
  import { S, reload, speaker } from "#state/panelState.js";
  import { plCatalog, plInstalled, plInstall, plLoad, plOfficial, plRepo } from "#state/plugins.js";
  import { closeWizard } from "#state/wizard.js";
  import styles from "./Wizard.module.css";

  import { placement } from "./placement.js";
  const OPTIONAL_EXTENSIONS = [
    { id: "yandex-music", label: "Яндекс Музыка" },
    { id: "youtube", label: "YouTube" },
    { id: "homeassistant", label: "Home Assistant" },
    { id: "smartlife", label: "Smart Life" },
    { id: "xiaomi", label: "Xiaomi Home" },
    { id: "weather", label: "Погода" },
    { id: "training", label: "Своё слово активации" },
  ];

  let { request = null } = $props();

  let step = $state(0);
  let collapsed = $state(false);
  let lastRequest = null;
  let hw = $state.raw(null);
  let hwLoading = $state(false);
  let hwError = $state("");
  let netBusy = $state(false);
  let netResults = $state.raw(null);
  let vpnBusy = $state(false);
  let finishing = $state(false);
  let spotlight = $state.raw(null);
  let rev = $state(0);
  let pollTimer = null;

  let snap = $derived($speaker || S);
  let isReopen = $derived(Boolean(snap?.settings?.onboarded));
  let vpnPlugin = $derived.by(() => {
    void rev;
    return plInstalled("vpn");
  });
  let vpnState = $derived(snap?.vless || {});
  let subs = $derived(snap?.vpn_subscriptions || []);

  let voiceServices = $derived.by(() => {
    void snap;
    return connDefs().filter((svc) => svc.group === "voice");
  });
  let connectedVoices = $derived(voiceServices.filter((svc) => svc.on));
  let enabledPluginCount = $derived((snap?.plugins?.enabled || []).length);

  const stepMeta = [
    { short: "Колонка", title: "Колонка и микрофоны", targets: ["#nav .open-preferences", ".phone-dock a[href='/speaker']"], route: () => "/" },
    { short: "Сеть", title: "VPN по желанию", targets: ["#vless", "#wg-file", ".vpn-choices", "#plugin-enabled", ".cat-search input"], route: () => vpnPlugin?.enabled ? "/plugins/vpn" : "/plugins" },
    { short: "Голос", title: "Подключите ассистента", targets: ["#cg-in", ".cn-body input", "#svc-chatgpt", "#svc-gemini", "#conns button"], route: () => "/connections" },
    { short: "Проверка", title: "Проверьте связь", targets: ["#conn-net"], route: () => "/connections" },
    { short: "Активация", title: "Отклик на имя", targets: ["#speaker-wake_reply_enabled", "#wake-reply-sound"], route: () => "/speaker#wake" },
    { short: "Город", title: "Укажите город", targets: ["#s-city"], route: () => "/speaker#system" },
    { short: "Время", title: "Часовой пояс", targets: ["#s-tz"], route: () => "/speaker#system" },
    { short: "Плагины", title: "Выберите плагины", targets: [".cat-search input"], route: () => "/plugins" },
    { short: "Проверка голоса", title: "Попробуйте команду", targets: ["#say", "#talk", ".chat-profile"], route: () => "/" },
  ];
  const TOTAL_STEPS = stepMeta.length;
  let card = $state();
  let position = $state.raw(null);
  let frame;
  let focusTarget = false;
  let focusAttempts = 0;
  let settleTimers = [];
  let navigatingByWizard = $state(false);
  let navSeq = 0;
  let baseline = $state({ voiceCount: 0, city: "", tz: "", netOk: false });
  let needsReturn = $derived(page.url.pathname + page.url.hash !== stepMeta[step].route()
    && !(step === 2 && page.url.pathname.startsWith("/connections/")));

  function clearSettleTimers() {
    for (const timer of settleTimers) clearTimeout(timer);
    settleTimers = [];
  }

  function scheduleSettleRefreshes() {
    clearSettleTimers();
    for (const delay of [60, 220, 550, 950]) {
      settleTimers.push(setTimeout(measureSpotlight, delay));
    }
  }

  function hasOkNet(results) {
    return Boolean(results && Object.values(results).some((r) => r?.ok));
  }

  $effect(() => {
    if (!request || request === lastRequest) return;
    lastRequest = request;
    const initial = Number.isInteger(request.step) ? request.step : 0;
    const clamped = Math.max(0, Math.min(TOTAL_STEPS - 1, initial));
    collapsed = false;
    untrack(() => void openStep(clamped));
  });

  $effect(() => {
    void step;
    void collapsed;
    void card;
    void needsReturn;
    void page.url.pathname;
    void page.url.hash;
    scheduleSpotlightRefresh();
  });

  $effect(() => {
    if (collapsed || navigatingByWizard || !lastRequest) return;
    if (step === 1 && vpnPlugin?.enabled && page.url.pathname === "/plugins") {
      focusTarget = true;
      focusAttempts = 0;
      void navigateIfNeeded("/plugins/vpn").then(() => {
        scheduleSettleRefreshes();
      });
    }
  });

  $effect(() => {
    if (collapsed || navigatingByWizard || !lastRequest) return;
    const path = page.url.pathname;
    const hash = page.url.hash;
    const voiceCount = connectedVoices.length;
    const netOk = hasOkNet(netResults);
    const city = (snap?.settings?.city || "").trim();
    const tz = snap?.settings?.timezone || "";
    if (step === 0 && path === "/speaker") {
      void openStep(1);
    } else if (step === 1 && path === "/connections") {
      void openStep(2);
    } else if (step === 2 && voiceCount > baseline.voiceCount) {
      void openStep(3);
    } else if (step === 3 && ((netOk && !baseline.netOk) || (path === "/speaker" && hash === "#wake"))) {
      void openStep(4);
    } else if (step === 4 && path === "/speaker" && hash === "#system") {
      void openStep(5);
    } else if (step === 5 && city && city !== baseline.city) {
      void openStep(6);
    } else if (step === 6 && tz && tz !== baseline.tz) {
      void openStep(7);
    } else if (step === 7 && path === "/") {
      void openStep(8);
    }
  });

  // Let the first screen and navigation settle before loading optional modules.
  let loadedPlugins = false;
  $effect(() => {
    if (collapsed || navigatingByWizard || loadedPlugins || (step !== 1 && step !== 7)) return;
    loadedPlugins = true;
    void plLoad().finally(() => { rev += 1; });
    void plCatalog(false).finally(() => { rev += 1; });
  });

  onMount(() => {
    const update = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(measureSpotlight);
    };
    const observer = new MutationObserver(records => {
      if (records.some(r => !r.target.closest?.("[data-wizard-tour]"))) update();
    });
    observer.observe(document.body, { childList: true, subtree: true });
    window.visualViewport?.addEventListener("resize", update);
    addEventListener("resize", update);
    document.addEventListener("scroll", update, { passive: true, capture: true });
    return () => {
      clearTimeout(pollTimer);
      clearSettleTimers();
      observer.disconnect();
      window.visualViewport?.removeEventListener("resize", update);
      cancelAnimationFrame(frame);
      removeEventListener("resize", update);
      document.removeEventListener("scroll", update, { capture: true });
    };
  });

  onDestroy(() => {
    clearTimeout(pollTimer);
    clearSettleTimers();
  });

  function currentUrl() {
    return page.url.pathname + page.url.hash;
  }

  async function navigateIfNeeded(targetUrl) {
    if (!targetUrl || currentUrl() === targetUrl) return;
    await goto(targetUrl).catch(() => {});
  }

  async function openStep(index) {
    const next = Math.max(0, Math.min(TOTAL_STEPS - 1, index));
    const seq = ++navSeq;
    navigatingByWizard = true;
    step = next;
    focusTarget = true;
    focusAttempts = 0;
    clearSettleTimers();
    await navigateIfNeeded(stepMeta[next].route());
    await tick();
    if (seq !== navSeq) return;
    baseline = {
      voiceCount: connectedVoices.length,
      city: (snap?.settings?.city || "").trim(),
      tz: snap?.settings?.timezone || "",
      netOk: hasOkNet(netResults),
    };
    navigatingByWizard = false;
    card?.querySelector("[data-guide-body]")?.scrollTo(0, 0);
    scheduleSpotlightRefresh();
    scheduleSettleRefreshes();
  }

  function scheduleSpotlightRefresh() {
    clearTimeout(pollTimer);
    pollTimer = setTimeout(measureSpotlight, 60);
  }

  function measureSpotlight() {
    const target = !collapsed && !needsReturn && card && stepMeta[step].targets
      .map(selector => document.querySelector(selector))
      .find(node => node instanceof HTMLElement && node.offsetWidth && node.offsetHeight
        && getComputedStyle(node).visibility !== "hidden"
        && (step !== 0 || (node.getBoundingClientRect().right > 0 && node.getBoundingClientRect().left < innerWidth)));
    if (!target) { position = spotlight = null; return; }
    const width = document.documentElement.clientWidth;
    const height = Math.min(innerHeight, window.visualViewport?.height || innerHeight);
    const container = target.closest(".settings-frame.overlay #view");
    const clip = container?.getBoundingClientRect();
    const clipLeft = clip ? Math.max(0, clip.left) : 0;
    const clipTop = clip ? Math.max(0, clip.top) : 0;
    const clipRight = clip ? Math.min(width, clip.right) : width;
    const clipBottom = clip ? Math.min(height, clip.bottom) : height;
    const fits = (r) =>
      r.top >= clipTop && r.bottom <= clipBottom && r.left >= clipLeft && r.right <= clipRight;

    let rect = target.getBoundingClientRect();
    if (focusTarget && focusAttempts < 8) {
      if (focusAttempts === 0 || !fits(rect)) {
        target.scrollIntoView({ block: "center", inline: "nearest", behavior: "instant" });
        rect = target.getBoundingClientRect();
      }
      focusAttempts += 1;
      if (fits(rect)) {
        focusTarget = false;
      }
    }
    if (!fits(rect)) {
      position = spotlight = null;
      return;
    }
    let nextPos = placement(rect, width, height, card.offsetWidth);
    if (!nextPos) {
      if (width >= 861) {
        const onRight = rect.left + rect.width / 2 > width / 2;
        nextPos = {
          left: onRight ? 10 : Math.max(10, width - 10 - card.offsetWidth),
          bottom: 10,
          maxHeight: height - 20,
          arrow: onRight ? "left" : "right",
        };
      } else {
        // Keep the controls accessible even with the mobile keyboard open.
        nextPos = { bottom: 8, left: 8, maxHeight: Math.max(100, height * .48), arrow: "bottom" };
      }
    }
    position = nextPos;
    spotlight = { top: rect.top - 4, left: rect.left - 4, width: rect.width + 8, height: rect.height + 8 };
  }

  async function checkHardware() {
    if (hwLoading) return;
    hwLoading = true;
    hwError = "";
    try {
      hw = await api("GET", "/api/logs/hardware");
    } catch (error) {
      hwError = error?.message || "Не удалось получить диагностику";
    } finally {
      hwLoading = false;
    }
  }

  async function runNetCheck() {
    if (netBusy) return;
    netBusy = true;
    try {
      netResults = await api("POST", "/api/test/net", {});
      const keys = Object.keys(netResults || {});
      if (!keys.length) {
        toast("Нет настроенных ключей для проверки", true);
      } else {
        const failed = keys.filter((k) => !netResults[k]?.ok);
        toast(failed.length ? `Нет связи: ${failed.map((k) => NET_NAMES[k] || k).join(", ")}` : "Связь со всеми сервисами есть", failed.length > 0);
      }
    } catch (error) {
      toast(error?.message || "Ошибка проверки связи", true);
    } finally {
      netBusy = false;
    }
  }

  async function installVpnPlugin() {
    if (vpnBusy) return;
    vpnBusy = true;
    try {
      const cat = plOfficial("vpn");
      await plInstall(cat?.repo || plRepo(), "vpn", async () => {
        await reload();
        await plLoad();
        rev += 1;
      });
      rev += 1;
      if (plInstalled("vpn")?.enabled) {
        await navigateIfNeeded("/plugins/vpn");
      }
    } finally {
      vpnBusy = false;
    }
  }

  async function finishTour(skipped = false) {
    if (finishing) return;
    finishing = true;
    try {
      if (!isReopen || !skipped) {
        await api("POST", "/api/onboarded");
        await reload();
      }
      toast(skipped ? "Знакомство отложено — можно открыть его позже в «Обслуживании»" : "Мастер завершён! Можно общаться с Джарвисом.");
      closeWizard();
    } catch (error) {
      toast(error?.message || "Не удалось сохранить статус", true);
    } finally {
      finishing = false;
    }
  }

  function dismiss() {
    if (isReopen) {
      closeWizard();
    } else {
      void finishTour(true);
    }
  }

  let vqeStatus = $derived.by(() => {
    if (!hw && !hwError && !hwLoading && snap?.mic?.muted) return { cls: "kvWarn", text: "Микрофон отключён" };
    if (!hw) return hwError ? { cls: "kvWarn", text: hwError } : { cls: "", text: hwLoading ? "Проверяю…" : "Не проверено" };
    if (hw.vqe?.fallback_raw) return { cls: "kvWarn", text: "Резервный RAW (без шумоподавления)" };
    if (hw.mic?.muted) return { cls: "kvWarn", text: "Микрофон отключён кнопкой" };
    if (hw.mic?.online === false) return { cls: "kvBad", text: "Поток микрофона неактивен" };
    return { cls: "kvOk", text: "VQE активен, микрофоны в норме" };
  });

  let bridgeStatus = $derived.by(() => {
    if (!hw) return snap?.settings?.standalone_no_alice ? "Без Алисы (автономно)" : "AliceBridge";
    if (hw.no_alice) return "Без Алисы (автономный режим)";
    return hw.alice_running === false ? "AliceBridge · Алиса остановлена" : "AliceBridge · штатная Алиса активна";
  });

  let vpnSummary = $derived.by(() => {
    if (vpnState?.error) return { cls: "kvBad", text: `Ошибка: ${vpnState.error}` };
    if (vpnState?.set) {
      const ok = vpnState.handshake || vpnState.tcp_tunnel_health?.status === "traffic_ok";
      return {
        cls: ok ? "kvOk" : "",
        text: ok ? `Подключён (${vpnState.name || vpnState.host || "VPN"})` : `Задан (${vpnState.name || vpnState.host || "проверка"})`,
      };
    }
    if (subs.length) return { cls: "", text: `Подписок: ${subs.length}` };
    return { cls: "", text: "Не используется (прямое соединение)" };
  });
</script>

<div class={styles.wizRoot} data-wizard-tour={collapsed ? "collapsed" : "open"}>
  {#if !collapsed && spotlight}
    <div
      class={styles.spotlight}
      data-side={position?.arrow}
      aria-hidden="true"
      style:top={`${spotlight.top}px`}
      style:left={`${spotlight.left}px`}
      style:width={`${spotlight.width}px`}
      style:height={`${spotlight.height}px`}
    ></div>
  {/if}

  {#if collapsed}
    <button
      type="button"
      class={styles.pill}
      onclick={() => {
        collapsed = false;
        void openStep(step);
      }}
    >
      <span class={styles.pillDot} aria-hidden="true"></span>
      <span>Мастер настройки · {step + 1}/{TOTAL_STEPS}</span>
    </button>
  {:else}
    <aside bind:this={card} class={styles.wizCard}
      style:left={position ? position.left + "px" : undefined}
      style:bottom={position ? position.bottom + "px" : undefined}
      style:max-height={position ? Math.min(position.maxHeight, 490) + "px" : undefined} role="region" aria-label="Интерактивный мастер настройки YaJarvis">
      <div>
        <div class={styles.top}>
          <span class={styles.stepLabel}>Шаг {step + 1} из {TOTAL_STEPS} · {stepMeta[step].short}</span>
          <div class={styles.topActions}>
            <button
              type="button"
              class={styles.iconBtn}
              title="Свернуть"
              aria-label="Свернуть мастер"
              onclick={() => { collapsed = true; }}
            >{@html icon("down")}</button>
            <button
              type="button"
              class={styles.iconBtn}
              title={isReopen ? "Закрыть" : "Настроить позже"}
              aria-label={isReopen ? "Закрыть мастер" : "Настроить позже"}
              disabled={finishing}
              onclick={dismiss}
            >{@html icon("x")}</button>
          </div>
        </div>
        <div class={styles.dots} role="tablist" aria-label="Шаги знакомства">
          {#each stepMeta as item, i (item.short)}
            <button
              type="button"
              role="tab"
              aria-selected={step === i}
              aria-label={`Шаг ${i + 1}: ${item.short}`}
              class={[styles.dotBtn, { [styles.dotDone]: i < step, [styles.dotActive]: i === step }]}
              onclick={() => void openStep(i)}
            ></button>
          {/each}
        </div>
      </div>

      <div class={styles.body} data-guide-body>
        {#if needsReturn || !spotlight}
          <button type="button" class="btn sm" onclick={() => void openStep(step)}>Показать, куда нажать</button>
        {/if}
        <h2 class={styles.title}>{stepMeta[step].title}</h2>

        {#if step === 0}
          <p class={styles.desc}>
            Откройте «Настройки» в меню, чтобы перейти к параметрам колонки. Если микрофоны отключены, проверьте кнопку на корпусе и нажмите «Проверить микрофоны».
          </p>
          <div class={styles.panel}>
            <div class={styles.kvRow}>
              <span class={styles.kvKey}>Колонка</span>
              <span class={styles.kvVal}>{snap?.speaker?.model || hw?.model || "Станция"} · v{snap?.version || hw?.version || "…"}</span>
            </div>
            <div class={styles.kvRow}>
              <span class={styles.kvKey}>Микрофоны</span>
              <span class={[styles.kvVal, vqeStatus.cls]}>{vqeStatus.text}</span>
            </div>
            <div class={styles.kvRow}>
              <span class={styles.kvKey}>Режим</span>
              <span class={styles.kvVal}>{bridgeStatus}</span>
            </div>
          </div>
          <div class={styles.inlineActions}>
            <button type="button" class="btn sm" disabled={hwLoading} onclick={() => void checkHardware()}>
              {@html icon("refresh")}{hwLoading ? "Проверяю…" : "Проверить микрофоны"}
            </button>
          </div>
        {:else if step === 1}
          <p class={styles.desc}>
            {vpnPlugin?.enabled ? "Вставьте ссылку или выберите конфигурацию. Сохраните её, отметьте нужные сервисы и нажмите «Проверить связь»." : "Введите VPN в поиске каталога. Откройте плагин и нажмите «Установить». Если сервисы уже работают, переходите дальше."}
          </p>
          <div class={styles.warnBox}>
            {@html icon("shield")}
            <span>Если VPN уже настроен на роутере (или вы не в РФ/РБ), включать VPN в Джарвисе не нужно — можно пропустить этот шаг.</span>
          </div>
          <div class={styles.panel}>
            <div class={styles.kvRow}>
              <span class={styles.kvKey}>Протоколы</span>
              <span class={styles.kvVal}>WireGuard, VLESS, SOCKS5, HTTP(S)</span>
            </div>
            <div class={styles.kvRow}>
              <span class={styles.kvKey}>Статус</span>
              <span class={[styles.kvVal, vpnSummary.cls]}>{vpnSummary.text}</span>
            </div>
          </div>
          <div class={styles.inlineActions}>
            {#if vpnPlugin?.enabled}
              <button type="button" class="btn sm" onclick={() => void navigateIfNeeded("/plugins/vpn")}>Настроить VPN</button>
            {:else}
              <button type="button" class="btn sm" disabled={vpnBusy} onclick={() => void installVpnPlugin()}>
                {vpnBusy ? "Ставлю плагин…" : "Установить плагин VPN"}
              </button>
              <button type="button" class="btn sm ghost" onclick={() => void navigateIfNeeded("/plugins")}>Каталог плагинов</button>
            {/if}
          </div>
        {:else if step === 2}
          <p class={styles.desc}>
            Нажмите «Подключить» рядом с нужным сервисом. Для ChatGPT добавьте аккаунт и подтвердите вход. Для Gemini вставьте ключ и нажмите «Сохранить».
          </p>
          <div class={styles.chips}>
            {#each voiceServices as svc (svc.id)}
              <button
                type="button"
                class={[styles.chip, styles.chipBtn, { [styles.chipOn]: svc.on }]}
                onclick={() => void navigateIfNeeded("/connections/" + encodeURIComponent(svc.id))}
              >
                {svc.name}{svc.on ? " ✓" : ""}
              </button>
            {/each}
          </div>
          {#if netResults}
            <div class={styles.panel}>
              <div class={styles.netList}>
                {#each Object.entries(netResults) as [name, res] (name)}
                  <div class={styles.netItem}>
                    <span>{NET_NAMES[name] || name}</span>
                    <span class={res?.ok ? styles.kvOk : styles.kvBad}>{res?.ok ? `OK · ${res.ms} мс` : res?.error || "Ошибка"}</span>
                  </div>
                {/each}
              </div>
            </div>
          {/if}
          <div class={styles.inlineActions}>
            <button type="button" class="btn sm" disabled={netBusy} onclick={() => void runNetCheck()}>
              {netBusy ? "Проверяю…" : "Проверить связь"}
            </button>
            <button type="button" class="btn sm ghost" onclick={() => void navigateIfNeeded("/connections")}>Открыть «Голос и ИИ»</button>
          </div>
        {:else if step === 3}
          <p class={styles.desc}>Нажмите «Проверить» под списком сервисов. Дождитесь ответа. Если видите ошибку, вернитесь к подключению и проверьте ключ и маршрут VPN.</p>
        {:else if step === 4}
          <p class={styles.desc}>
            Включите «Быстрый отклик». Ниже выберите голос или системный звук. Назовите ассистента по имени и дождитесь отклика.
          </p>
          <div class={styles.panel}>
            <div class={styles.kvRow}>
              <span class={styles.kvKey}>Слово активации</span>
              <span class={styles.kvVal}>{snap?.settings?.wake_word || "Джарвис"}</span>
            </div>
            <div class={styles.kvRow}>
              <span class={styles.kvKey}>Город / пояс</span>
              <span class={styles.kvVal}>{snap?.settings?.city || "Не задан"} · {snap?.settings?.timezone || "UTC"}</span>
            </div>
          </div>
          <div class={styles.inlineActions}>
            <button type="button" class="btn sm" onclick={() => void navigateIfNeeded("/speaker#wake")}>Микрофоны</button>
            <button type="button" class="btn sm" onclick={() => void navigateIfNeeded("/speaker#system")}>Город и язык</button>
            <button type="button" class="btn sm" onclick={() => void navigateIfNeeded("/speaker#alice")}>Режим Алисы</button>
          </div>
        {:else if step === 5}
          <p class={styles.desc}>Введите название города и нажмите вне поля. Дождитесь подтверждения сохранения. Город нужен для местных прогнозов.</p>
        {:else if step === 6}
          <p class={styles.desc}>Откройте список и выберите свой часовой пояс. Проверьте время на колонке, чтобы будильники срабатывали вовремя.</p>
        {:else if step === 7}
          <p class={styles.desc}>
            Введите название плагина, например «Погода». Откройте карточку, проверьте разрешения и нажмите «Установить». Настройки появятся в разделе «Плагины».
          </p>
          <div class={styles.chips}>
            {#each OPTIONAL_EXTENSIONS as ext (ext.id)}
              {@const inst = (void rev, plInstalled(ext.id))}
              {#if inst}
                <button
                  type="button"
                  class={[styles.chip, styles.chipBtn, styles.chipOn]}
                  onclick={() => void navigateIfNeeded("/plugins/" + encodeURIComponent(ext.id))}
                >{ext.label} ✓</button>
              {:else}
                <span class={styles.chip}>{ext.label}</span>
              {/if}
            {/each}
          </div>
          <div class={styles.inlineActions}>
            <button type="button" class="btn sm" onclick={() => void navigateIfNeeded("/plugins")}>Открыть каталог</button>
            <button type="button" class="btn sm ghost" onclick={() => void navigateIfNeeded("/player")}>Открыть плеер</button>
          </div>
        {:else}
          <p class={styles.desc}>
            Введите «Который час?» и нажмите стрелку отправки. Для голосовой проверки нажмите микрофон при пустом поле. Повторить знакомство можно в «Обслуживание → Обновления».
          </p>
          <div class={styles.panel}>
            <div class={styles.kvRow}>
              <span class={styles.kvKey}>Голос и ИИ</span>
              <span class={[styles.kvVal, connectedVoices.length ? styles.kvOk : styles.kvWarn]}>
                {connectedVoices.length ? connectedVoices.map((v) => v.name).join(", ") : "Пока не подключено"}
              </span>
            </div>
            <div class={styles.kvRow}>
              <span class={styles.kvKey}>VPN</span>
              <span class={[styles.kvVal, vpnSummary.cls]}>{vpnSummary.text}</span>
            </div>
            <div class={styles.kvRow}>
              <span class={styles.kvKey}>Плагины</span>
              <span class={styles.kvVal}>Включено: {enabledPluginCount}</span>
            </div>
          </div>
        {/if}
      </div>

      <div class={styles.foot}>
        <button type="button" class="btn sm ghost" disabled={finishing} onclick={dismiss}>
          {isReopen ? "Закрыть" : "Позже"}
        </button>
        <div class={styles.footNav}>
          {#if step > 0}
            <button type="button" class="btn sm" onclick={() => void openStep(step - 1)}>Назад</button>
          {/if}
          {#if step < TOTAL_STEPS - 1}
            <button type="button" class="btn sm primary" onclick={() => void openStep(step + 1)}>Дальше</button>
          {:else}
            <button type="button" class="btn sm primary" disabled={finishing} onclick={() => void finishTour(false)}>
              {finishing ? "Сохраняю…" : "Завершить"}
            </button>
          {/if}
        </div>
      </div>
    </aside>
  {/if}
</div>
