<script>
  import { onDestroy } from "svelte";
  import styles from "./InstallSettings.module.css";

  const baseTimeZones = [
    ["Europe/Moscow", "Москва (UTC+3)"],
    ["Europe/Minsk", "Минск (UTC+3)"],
    ["Europe/Kaliningrad", "Калининград (UTC+2)"],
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
    ["Europe/Kyiv", "Киев"],
    ["Asia/Tbilisi", "Тбилиси (UTC+4)"],
    ["Asia/Yerevan", "Ереван (UTC+4)"],
    ["Asia/Tashkent", "Ташкент (UTC+5)"],
    ["Europe/Berlin", "Берлин"],
    ["UTC", "UTC (время по Гринвичу, без сдвига)"],
  ];

  function detectBrowserTimeZone() {
    try {
      const raw = Intl.DateTimeFormat().resolvedOptions().timeZone;
      if (!raw) return "";
      const normalized = raw === "Europe/Kiev" ? "Europe/Kyiv" : raw;
      if (/^(UTC|Etc\/UTC|Etc\/GMT(?:[+-]0)?)$/i.test(normalized)) return "";
      return normalized;
    } catch {
      return "";
    }
  }

  function formatZoneTime(tz, tick) {
    if (!tz) return "";
    try {
      return new Intl.DateTimeFormat("ru-RU", {
        timeZone: tz,
        hour: "2-digit",
        minute: "2-digit",
      }).format(new Date(tick));
    } catch {
      return "";
    }
  }

  const detectedZone = detectBrowserTimeZone();
  const timeZones =
    detectedZone && !baseTimeZones.some(([zone]) => zone === detectedZone)
      ? [[detectedZone, `${detectedZone} (как на этом ПК)`], ...baseTimeZones]
      : baseTimeZones;

  let { api, upload, selectedSpeaker, onBack, onStarted } = $props();
  let adbAddress = $derived($selectedSpeaker?.adb_address ?? $selectedSpeaker?.ip);
  let updating = $derived(Boolean($selectedSpeaker?.installed));
  let password = $state("");
  let confirmation = $state("");
  let timezone = $state("");
  let tzTouched = $state(false);
  let utcConfirmed = $state(false);
  let tzAttention = $state(false);
  let tzSelect = $state();
  let error = $state("");
  let submitting = $state(false);
  let backup = $state(null);
  let checkingBackup = $state(false);
  let nowTick = $state(Date.now());

  const clockTimer = setInterval(() => {
    nowTick = Date.now();
  }, 30_000);
  onDestroy(() => clearInterval(clockTimer));

  let detectedLabel = $derived(
    timeZones.find(([zone]) => zone === detectedZone)?.[1] ?? detectedZone
  );
  let detectedTime = $derived(formatZoneTime(detectedZone, nowTick));
  let selectedTime = $derived(formatZoneTime(timezone, nowTick));
  let utcTime = $derived(formatZoneTime("UTC", nowTick));

  $effect(() => {
    if (!adbAddress) return;

    password = "";
    confirmation = "";
    timezone = "";
    tzTouched = false;
    utcConfirmed = false;
    tzAttention = false;
    error = "";
    backup = null;
  });

  function onTimeZoneChange() {
    tzTouched = true;
    tzAttention = false;
    error = "";
    if (timezone !== "UTC") {
      utcConfirmed = false;
    }
  }

  function applyDetectedTimeZone() {
    if (!detectedZone || submitting) return;
    timezone = detectedZone;
    tzTouched = true;
    tzAttention = false;
    utcConfirmed = false;
    error = "";
  }

  async function pickBackup(event) {
    const input = event.currentTarget;
    const file = input.files?.[0];
    input.value = "";
    if (!file || checkingBackup || submitting) return;
    error = "";
    tzAttention = false;
    checkingBackup = true;
    try {
      backup = await upload("/api/backup/inspect", file);
      if (!password && !updating) {
        timezone = "";
        tzTouched = false;
        utcConfirmed = false;
      }
    } catch (failure) {
      error = failure.message;
    } finally {
      checkingBackup = false;
    }
  }

  function clearBackup() {
    backup = null;
    if (!updating) {
      timezone = "";
      tzTouched = false;
      utcConfirmed = false;
      tzAttention = false;
    }
  }

  async function install(event) {
    event.preventDefault();
    if (submitting || checkingBackup || !adbAddress) return;

    error = "";
    tzAttention = false;
    if (!updating && !backup && password.length < 6) {
      error = "Придумайте пароль — минимум 6 символов";
      return;
    }
    if (password && password.length < 6) {
      error = "Пароль должен быть от 6 символов";
      return;
    }
    if (password && password !== confirmation) {
      error = "Пароли не совпадают";
      return;
    }
    if (!updating && !backup && (!timezone || !tzTouched)) {
      tzAttention = true;
      error = "Сначала выберите ваш часовой пояс — иначе время, будильники и ночной режим на колонке будут сбиты";
      tzSelect?.focus();
      return;
    }
    if (timezone === "UTC" && !utcConfirmed) {
      tzAttention = true;
      error = "Подтвердите, что ваш часовой пояс точно UTC, или выберите свой город в списке";
      tzSelect?.focus();
      return;
    }

    submitting = true;
    try {
      await api("POST", "/api/install", {
        ip: adbAddress,
        password,
        timezone,
        backup_id: backup?.id ?? "",
      });
      password = "";
      confirmation = "";
      onStarted();
    } catch (failure) {
      error = failure.message;
    } finally {
      submitting = false;
    }
  }
</script>

<form id="install-settings" class={["step-body", styles.body]} onsubmit={install}>
  <span class="eyebrow">Последний штрих</span>
  <h1>Почти готово.</h1>
  <p class="lead">Придумайте пароль. Сервисы и голос можно добавить позже.</p>

  <div class={styles.field}>
    <label for="pw">Пароль панели · от 6 символов</label>
    <div class={styles.passwordRow}>
      <input
        id="pw"
        type="password"
        autocomplete="new-password"
        placeholder={backup ? "Из бэкапа (или новый)" : updating ? "Не менять" : "Пароль"}
        bind:value={password}
        disabled={submitting}
      >
      <input
        id="pw2"
        type="password"
        autocomplete="new-password"
        placeholder="Повторите"
        aria-label="Повторите пароль"
        bind:value={confirmation}
        disabled={submitting}
      >
    </div>
  </div>

  <div class={styles.field}>
    <label for="tz">Часовой пояс</label>
    <select
      id="tz"
      class={[tzAttention && styles.tzAttention]}
      bind:this={tzSelect}
      bind:value={timezone}
      onchange={onTimeZoneChange}
      disabled={submitting}
    >
      {#if updating || backup}
        <option id="tz-keep" value="">{backup ? "Оставить из бэкапа" : "Оставить как есть"}</option>
      {:else}
        <option value="" disabled>— Выберите ваш часовой пояс —</option>
      {/if}
      {#each timeZones as [value, label] (value)}
        <option {value}>{label}</option>
      {/each}
    </select>

    {#if !updating && !backup && !timezone && detectedZone}
      <button
        class={styles.tzSuggest}
        type="button"
        onclick={applyDetectedTimeZone}
        disabled={submitting}
      >
        На компьютере сейчас {detectedLabel}{detectedTime ? ` · ${detectedTime}` : ""} — выбрать
      </button>
    {/if}

    {#if timezone && timezone !== "UTC" && selectedTime}
      <p class={styles.tzTime}>Сейчас в выбранном поясе: {selectedTime}</p>
    {/if}

    {#if timezone === "UTC"}
      <div class={styles.utcWarn} role="alert">
        <p>
          <strong>Вы точно живёте по UTC?</strong> Сейчас по UTC {utcTime || "—"}. Для России,
          Беларуси и СНГ время, будильники и ночной режим будут сбиты на несколько часов — лучше
          выберите свой город выше.
        </p>
        <label class={styles.utcCheck}>
          <input
            type="checkbox"
            bind:checked={utcConfirmed}
            disabled={submitting}
            onchange={() => {
              error = "";
              tzAttention = false;
            }}
          >
          <span>Да, я уверен — мой часовой пояс точно UTC</span>
        </label>
      </div>
    {/if}
  </div>

  <div class={styles.field}>
    <label for="backup-file">Восстановить из бэкапа (необязательно)</label>
    {#if backup}
      <div class={styles.backupBox}>
        <span>Бэкап v{backup.app_version || "?"} · {backup.files} файлов{backup.secrets_included ? " · с ключами и токенами" : " · без ключей"}</span>
        <button class="btn ghost" type="button" onclick={clearBackup} disabled={submitting}>Убрать</button>
      </div>
    {:else}
      <label class={["btn", styles.backupBtn]}>
        {checkingBackup ? "Проверяю файл…" : "Выбрать файл бэкапа (.zip)…"}
        <input id="backup-file" type="file" accept=".zip,application/zip" disabled={submitting || checkingBackup} onchange={pickBackup}>
      </label>
    {/if}
  </div>

  <p class="hint">После установки панель предложит выбрать и настроить плагины.</p>
  <p class={styles.error} role="alert" hidden={!error}>{error}</p>
</form>

<div class="step-footer">
  <div class="actions">
    <button class="btn ghost" type="button" onclick={onBack} disabled={submitting}>Назад</button>
    <button class="btn accent" type="submit" form="install-settings" disabled={submitting}>
      Установить <span aria-hidden="true">→</span>
    </button>
  </div>
</div>
