<script module>
  import { androidPanel } from "#helpers/platform.js";
  const stationSources = [
    ["jarvis", "Джарвис"],
    ["alice", "Алиса"],
    ["media", "Звук и музыка"],
  ];
  const sources = androidPanel ? stationSources.filter(([id]) => id === "jarvis") : stationSources;
  const preferences = { source: "jarvis", query: "", autoRefresh: true };
</script>

<script>
  import SettingSelect from "#components/SettingSelect.svelte";
  import { onMount, tick } from "svelte";
  import { api, copyText, icon, TELEGRAM_URL, toast } from "#helpers/core.js";
  import { parseLogLine } from "#helpers/logs.js";
  import { getPanel } from "#state/panelContext.js";
  import { showGate } from "#state/panelState.js";
  import styles from "./Logs.module.css";

  let source = $state(preferences.source);
  let query = $state(preferences.query);
  let autoRefresh = $state(preferences.autoRefresh);
  let lines = $state.raw([]);
  let entries = $derived(lines.map(parseLogLine));
  let emptyText = $state("Загружаю…");
  let downloading = $state(false);
  let logbox = $state();
  let unfiltered = [];
  let request;
  let reportController;
  let searchTimer;
  const taps = [];
  let hardware = $state(false);
  let samples = $state.raw([]);
  let sampleError = $state("");
  let finished = $state(false);
  let sampleTimer, sampleController;
  const { onPoll } = getPanel();

  onMount(() => {
    const unsubscribe = onPoll(refresh);
    void refresh(true);
    return () => {
      unsubscribe();
      clearTimeout(searchTimer);
      request?.abort();
      reportController?.abort();
      stopHardware();
    };
  });

  async function refresh(force = false) {
    if (!force && (!autoRefresh || searchTimer !== undefined || request)) return;

    request?.abort();
    const controller = new AbortController();
    const { signal } = controller;
    request = controller;
    try {
      const data = await api("GET", `/api/logs?src=${source}&n=400&q=${encodeURIComponent(query)}`, undefined, { signal });
      if (signal.aborted) return;

      const nextLines = data.lines || [];
      if (!query) unfiltered = nextLines;
      const nextEmptyText = data.error || (query ? "Ничего не нашлось" : "Пока пусто");
      const sameLines = nextLines.length === lines.length && nextLines.every((line, index) => line === lines[index]);
      const sameEmptyState = nextLines.length > 0 || nextEmptyText === emptyText;
      if (!force && sameLines && sameEmptyState) return;

      const pinned = force || logbox.scrollHeight - logbox.scrollTop - logbox.clientHeight < 60;
      lines = nextLines;
      emptyText = nextEmptyText;
      if (pinned) {
        await tick();
        if (!signal.aborted) logbox.scrollTop = logbox.scrollHeight;
      }
    } catch (error) {
      if (!signal.aborted && (force || !lines.length)) {
        lines = [];
        emptyText = error.message;
      }
    } finally {
      if (request === controller) request = undefined;
    }
  }

  function selectSource(nextSource) {
    source = preferences.source = nextSource;
    unfiltered = lines = [];
    clearTimeout(searchTimer);
    searchTimer = undefined;
    void refresh(true);
  }

  function search(event) {
    query = preferences.query = event.currentTarget.value;
    request?.abort();
    const needle = query.trim().toLowerCase();
    lines = needle ? unfiltered.filter(line => line.toLowerCase().includes(needle)) : unfiltered;
    emptyText = "Ищу…";
    clearTimeout(searchTimer);
    searchTimer = setTimeout(() => {
      searchTimer = undefined;
      void refresh(true);
    }, 120);
  }

  function changeAutoRefresh(event) {
    autoRefresh = preferences.autoRefresh = event.currentTarget.checked;
    if (androidPanel) return;
    const now = performance.now();
    while (taps.length && now - taps[0] > 5000) taps.shift();
    taps.push(now);
    if (taps.length < 10) return;
    taps.length = 0;
    if (hardware) {
      stopHardware();
      hardware = false;
      return;
    }
    hardware = true;
    startHardware();
  }

  function stopHardware() {
    clearTimeout(sampleTimer);
    sampleController?.abort();
    finished = true;
  }

  function startHardware() {
    stopHardware();
    samples = [];
    sampleError = "";
    finished = false;
    const controller = sampleController = new AbortController();
    const end = performance.now() + 600000;
    async function sample() {
      const { signal } = controller;
      if (signal.aborted) return;
      if (performance.now() >= end || samples.length >= 600) return stopHardware();
      try {
        const data = await api("GET", "/api/logs/hardware", undefined, {signal});
        if (signal.aborted) return;
        samples = [...samples, {time: new Date().toISOString(), ...data}];
        sampleError = "";
      } catch (error) {
        if (signal.aborted) return;
        sampleError = error.message;
      }
      sampleTimer = setTimeout(sample, 1000);
    }
    void sample();
  }

  function saveHardware() {
    const blob = new Blob([samples.map(row => JSON.stringify(row)).join("\n") + "\n"], { type: "text/plain;charset=utf-8" });
    const a = document.createElement("a");
    const url = a.href = URL.createObjectURL(blob);
    a.download = "yajarvis-hardware-" + Date.now() + ".txt";
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  async function copyLogs() {
    try {
      await copyText(logbox.innerText);
      toast("Лог скопирован");
    } catch {
      toast("Не получилось скопировать", true);
    }
  }

  function filenameFrom(response) {
    const header = response.headers.get("Content-Disposition") || "";
    const match = header.match(/filename="?([^";\s]+)"?/i);
    if (match?.[1]) return match[1];
    return `yajarvis-diag-${new Date().toISOString().slice(0, 10)}.txt`;
  }

  async function downloadReport() {
    if (downloading) return;
    downloading = true;
    const controller = new AbortController();
    reportController = controller;
    try {
      const response = await fetch("/api/logs/report", {
        credentials: "same-origin",
        signal: controller.signal,
      });
      if (response.status === 401 || response.status === 428) {
        const d = await response.json().catch(() => ({}));
        showGate(d.setup);
        throw new Error(d.error || "Нужно войти");
      }
      if (!response.ok) {
        const d = await response.json().catch(() => ({}));
        throw new Error(d.error || `Ошибка ${response.status}`);
      }
      const blob = await response.blob();
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = filenameFrom(response);
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      toast("Отчёт диагностики скачан");
    } catch (error) {
      if (!controller.signal.aborted) toast(error.message, true);
    } finally {
      if (reportController === controller) reportController = undefined;
      downloading = false;
    }
  }
</script>

<header class="ph ph-row">
  <div>
    <h1>Логи</h1>
    <p class="sub">{androidPanel ? "Последние 400 строк журнала Джарвиса" : "Что делали Джарвис и Алиса — последние 400 строк. Тексты разговоров пишутся только в журнал Джарвиса"}</p>
  </div>
  {#if !androidPanel}
  <div class="actions">
    <SettingSelect label="Источник логов" value={source} options={sources} onchange={selectSource} />
  </div>
  {/if}
</header>

<section class={["card", styles.card]} data-surface="1">
  <div class={styles.toolbar}>
    <label class={styles.search}>
      {@html icon("search")}
      <input type="search" aria-label="Найти в логе" placeholder="Найти в логе" value={query} oninput={search} autocomplete="off">
    </label>
    <label class="sw">
      <input type="checkbox" checked={autoRefresh} onchange={changeAutoRefresh}>
      <span class="tr"></span>
      Автообновление
    </label>
    <button class="btn sm" type="button" onclick={copyLogs}>{@html icon("link")}Скопировать</button>
    <button class="btn sm" type="button" title="Отчёт для баг-репорта" disabled={downloading} onclick={downloadReport}>{@html icon("download")}{downloading ? "Собираю…" : "Отчёт"}</button>
    <a class="btn sm" href={TELEGRAM_URL} target="_blank" rel="noopener noreferrer">{@html icon("telegram")}Поддержка</a>
  </div>
  {#if hardware}
    {@const latest = samples.at(-1)}
    <div class={styles.hardware}>
      <strong>Диагностика оборудования · {finished ? "остановлена" : "идёт сбор"} · {samples.length}</strong>
      <small>До 10 минут, пока открыта вкладка. Только параметры оборудования и уровни сигнала, без речи и переписки. Скачайте до выхода из раздела.</small>
      {#if latest}
        <small>{latest.model} · {latest.mic?.muted ? "Микрофон выключен" : latest.mic?.online ? "Сигнал есть" : "Нет сигнала"} · {latest.vqe?.fallback_raw ? "Резервный вход" : latest.vqe?.preset || (latest.alice_running ? "Алиса" : "VQE не отвечает")}</small>
      {/if}
      {#if sampleError}<small class="err">{sampleError}</small>{/if}
      <div class="row">
        <button type="button" class="btn sm" onclick={finished ? startHardware : stopHardware}>{finished ? "Начать заново" : "Остановить"}</button>
        <button type="button" class="btn sm" disabled={!samples.length} onclick={saveHardware}>Скачать TXT</button>
      </div>
    </div>
  {/if}
  <div class={styles.logbox} bind:this={logbox}>
    {#each entries as { time, message, level }}
      <div class={[styles.line, styles[level]]}><span class={styles.time}>{time}</span>{message}</div>
    {:else}
      <p class={["empty", styles.empty]}>{emptyText}</p>
    {/each}
  </div>
</section>
