<script>
  import SettingSelect from "#components/SettingSelect.svelte";
  import { onMount } from "svelte";
  import { api, icon, toast, upload, waitRestart } from "#helpers/core.js";
  import { renderMarkdown } from "#helpers/markdown.js";
  import styles from "./Updates.module.css";

  const controller = new AbortController();
  const { signal } = controller;
  let update = $state.raw(null);
  let loadError = $state("");
  let pending = $state("");

  const AUTO = [
    ["auto", "Ядро Джарвиса", "Новая версия ставится сама, Джарвис перезапускается за 20 секунд"],
    ["auto_official", "Официальные плагины", "Погода, музыка, умный дом и другие плагины YaJarvis"],
  ];
  let releasesUrl = $derived(
    update?.repo ? `https://github.com/${update.repo}/releases` : "https://github.com/newfpv/YaJarvis/releases"
  );
  let releaseUrl = $derived(
    update?.repo && update?.latest ? `https://github.com/${update.repo}/releases/tag/v${update.latest}` : releasesUrl
  );
  let cleanNotes = $derived(stripLeadingTitle(update?.notes, update?.latest));

  onMount(() => {
    void load();
    return () => controller.abort();
  });

  function stripLeadingTitle(raw, latest) {
    const text = String(raw ?? "").trim();
    if (!text) return "";
    const lines = text.split(/\r?\n/);
    const first = lines[0]?.trim() || "";
    const ver = String(latest ?? "").trim().replace(/^v/i, "");
    if (/^#{1,3}\s+/.test(first) && ver && first.toLowerCase().includes(ver.toLowerCase())) {
      return lines.slice(1).join("\n").trim();
    }
    return text;
  }

  async function load() {
    try {
      update = await api("GET", "/api/update", undefined, { signal });
    } catch (error) {
      if (!signal.aborted) loadError = error.message;
    }
  }

  async function run(operation, action) {
    if (pending) return;
    pending = operation;
    try {
      await action();
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      pending = "";
    }
  }

  function savePreferences(changes, message) {
    void run("preferences", async () => {
      await api("PUT", "/api/update", changes);
      if (signal.aborted) return;
      update = { ...update, ...changes };
      toast(message);
    });
  }

  function setAuto(key, title, on) {
    // Без проверки нечего ставить: включая автообновление, включаем и проверку.
    savePreferences(on ? { [key]: on, check: true } : { [key]: on }, `${title}: ${on ? "обновляются сами" : "вручную"}`);
  }

  function setCheck(on) {
    savePreferences({ check: on }, on ? "Буду сообщать о новых версиях" : "Проверка обновлений выключена");
  }

  function setStats(stats) {
    savePreferences({ stats }, stats ? "Счётчик включён" : "Счётчик выключен");
  }

  function checkNow() {
    void run("check", async () => {
      const next = await api("POST", "/api/update/check");
      if (!signal.aborted) update = next;
    });
  }

  function install() {
    void run("install", async () => {
      await api("POST", "/api/update/install");
      await waitRestart("Обновление скачано — Джарвис перезапускается");
    });
  }

  function installFile(event) {
    const input = event.currentTarget;
    const file = input.files[0];
    input.value = "";
    if (!file) return;
    void run("upload", async () => {
      toast("Загружаю на колонку…");
      await upload("PUT", "/api/update/upload", file);
      await waitRestart("Файл принят — Джарвис перезапускается");
    });
  }
</script>

<div class="updates">
  {#if loadError}
    <p class="err" role="alert">{loadError}</p>
  {:else if update}
    <section class="sec">
      <div class="sec-h"><h2>Версия Джарвиса</h2><p>Прошивка колонки, ручное обновление и проверка релизов</p></div>
      <div class="sec-b">
        <div class="f">
          <label for="upd-check">Текущая версия</label>
          <span class="ctl upd-ctl">
            <button id="upd-check" class="btn" type="button" disabled={!!pending} onclick={checkNow}>
              {@html icon("refresh")}
              {pending === "check" ? "Проверяю…" : "Проверить"}
            </button>
            <label class={["btn ghost upd-file", styles.file]} data-tip={`Поставить файл ${update.asset} с компьютера`}>
              {@html icon("upload")}
              Файлом…
              <input type="file" disabled={!!pending} onchange={installFile}>
            </label>
            <a class="btn ghost" href={releasesUrl} target="_blank" rel="noopener noreferrer" data-tip="Все релизы на GitHub">
              GitHub {@html icon("ext")}
            </a>
          </span>
          <small class="upd-ver">
            <strong class="mono">{update.version}</strong>
            {#if update.busy}
              <span class={[styles.pill, styles.pillBusy]}><span class="spin"></span>{update.busy}…</span>
            {:else if update.available}
              <span class={[styles.pill, styles.pillAccent]}>Доступна {update.latest}</span>
            {:else if update.latest}
              <span class={[styles.pill, styles.pillOk]}>Актуальная</span>
            {/if}
            {#if update.checked}<span>· проверено {update.checked}</span>{/if}
          </small>
          <small>Через «Файлом…» можно установить новую сборку или откатиться на прошлую версию (скачайте <span class="mono">{update.asset}</span> из релизов GitHub).</small>
        </div>

        {#if update.error}
          <p class="err" role="alert">{update.error}</p>
        {/if}

        {#if update.available}
          <div class="f">
            <label for="upd-install">Доступна версия {update.latest}</label>
            <button id="upd-install" class="btn primary" type="button" disabled={!!pending} onclick={install}>
              {pending === "install" ? "Скачиваю…" : `Обновить до ${update.latest}`}
            </button>
            <small>Обновление по воздуху · <a href={releaseUrl} target="_blank" rel="noopener noreferrer">Страница релиза ↗</a></small>
          </div>
        {/if}

        {#if cleanNotes}
          <div class="f upd-notes-row">
            <span class="lbl">Что нового{update.latest ? ` в ${update.latest}` : ""}</span>
            <div class={styles.notes}>{@html renderMarkdown(cleanNotes)}</div>
          </div>
        {/if}
      </div>
    </section>

    <section class="sec">
      <div class="sec-h"><h2>Автообновление</h2><p>Проверка расписания и ночная установка с 3 до 6 утра</p></div>
      <div class="sec-b">
        <div class="f">
          <label for="upd-notify">Сообщать о новых версиях</label>
          <SettingSelect id="upd-notify" label="Сообщать о новых версиях" value={!!update.check} disabled={!!pending}
            onchange={setCheck} />
          <small>{update.repo ? "Раз в 6 часов колонка смотрит GitHub и показывает на главной, что вышло." : "Укажите репозиторий обновлений или выберите файл с компьютера."}</small>
        </div>
        {#each AUTO as [key, title, hint] (key)}
          <div class="f">
            <label for={"upd-" + key}>{title}</label>
            <SettingSelect id={"upd-" + key} label={title} value={!!update.check && !!update[key]} disabled={!!pending}
              onchange={(on) => setAuto(key, title, on)} />
            <small>{hint}</small>
          </div>
        {/each}
        <div class="f">
          <label for="upd-stats">Счётчик установок</label>
          <SettingSelect id="upd-stats" label="Счётчик установок" value={update.stats} disabled={!!pending}
            onchange={setStats} />
          <small>При первом запуске и обновлении колонка один раз запрашивает пустой файл на GitHub по модели и версии — без IP-адресов, ключей и идентификаторов.</small>
        </div>
      </div>
    </section>
  {:else}
    <p class="note">Загружаю сведения об обновлениях…</p>
  {/if}
</div>

<style>
  .updates {display:grid;gap:0}
  .upd-ctl {width:auto !important;flex-wrap:wrap !important}
  .upd-ver {display:flex;align-items:center;gap:8px;flex-wrap:wrap}
  .upd-ver strong {color:var(--fg);font-size:13px}
  .upd-file {position:relative;cursor:pointer}
  .upd-notes-row {display:grid !important;gap:8px}
</style>
