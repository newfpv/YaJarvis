<script>
  import SettingSelect from "#components/SettingSelect.svelte";
  import { page } from "$app/state";
  import { ask } from "#helpers/ask.js";
  import { settingFor } from "#helpers/preferences.js";
  let current = $derived(settingFor(page.url));
  import { act, api, icon, toast } from "#helpers/core.js";
  import { S, reload, showGate } from "#state/panelState.js";
  import { wizOpen } from "#state/wizard.js";
  import Backup from "./Backup/Backup.svelte";
  import SalePrep from "./SalePrep/SalePrep.svelte";
  import Updates from "./Updates/Updates.svelte";

  let currentPassword = $state("");
  let newPassword = $state("");
  let changingPassword = $state(false);
  let lanOnly = $state(!!S.settings.lan_only);
  let changingAccess = $state(false);
  let httpsInfo = $state.raw(S.https || null);
  let httpsBusy = $state(false);
  let isHttpsNow = $derived(typeof location !== "undefined" ? location.protocol === "https:" : !!httpsInfo?.active);
  let httpsUrl = $derived(typeof location !== "undefined" ? `https://${location.host}${location.pathname}${location.hash}` : "");
  let checks = $state.raw(S.security);
  let serviceBusy = $state("");

  // Предупреждаем в обе стороны: открытый вход небезопасен, а закрытый трудно вернуть.
  function serviceWarning(check) {
    const name = check.title || check.id.toUpperCase();
    if (check.open) {
      return `Закрыть ${name}?\n\nВернуть его можно будет только из этой панели. Если панель перестанет открываться (сбой, забытый пароль), без ${name} колонку будет очень трудно восстановить.`;
    }
    return check.id === "adb"
      ? "Открыть ADB?\n\nЛюбое устройство в домашней сети сможет подключиться к колонке без пароля."
      : `Открыть ${name}?\n\nК колонке смогут подключаться из домашней сети. Держите открытым, только пока он нужен.`;
  }

  async function changeService(check) {
    if (serviceBusy) return;
    if (!await ask(serviceWarning(check))) return;
    serviceBusy = check.id;
    try {
      await act(null, async () => {
        const result = await api("PUT", "/api/security/access/" + check.id, { open: !check.open });
        checks = result.security;
      });
    } finally {
      serviceBusy = "";
    }
  }

  async function changePassword(event) {
    event.preventDefault();
    if (changingPassword) return;
    changingPassword = true;
    await act(null, async () => {
      const result = await api("PUT", "/api/password", { old: currentPassword, new: newPassword });
      currentPassword = "";
      newPassword = "";
      if (result.login_required) showGate(result.setup);
      toast(result.message || "Пароль сменён");
    });
    changingPassword = false;
  }

  async function changeAccess(allowedOnlyFromLan) {
    if (!allowedOnlyFromLan && !await ask("Разрешить вход в настройки не только из домашней сети?")) {
      return;
    }
    changingAccess = true;
    await act(null, async () => {
      await api("PUT", "/api/settings", { lan_only: allowedOnlyFromLan });
      lanOnly = allowedOnlyFromLan;
      await reload();
      checks = S.security;
    });
    changingAccess = false;
  }

  async function setHttpsOnly(next) {
    if (httpsBusy) return;
    if (next && !isHttpsNow) return;
    if (next && !await ask("Закрыть вход в панель по HTTP?\n\nОстальные браузеры выйдут из настроек, а открывать панель нужно будет по https://. При сбросе пароля кнопками колонки режим выключится сам.")) return;
    httpsBusy = true;
    try {
      await act(null, async () => {
        const res = await api("PUT", "/api/security/https", { only: next });
        httpsInfo = res.https;
        if (res.login_required) {
          showGate(res.setup);
          toast(res.message);
          return;
        }
        await reload();
        toast(next ? "Включён режим только HTTPS" : "HTTP снова разрешён");
      });
    } finally {
      httpsBusy = false;
    }
  }

  async function rotateHttpsCert() {
    if (httpsBusy) return;
    if (!await ask("Перевыпустить сертификат панели?\n\nБраузеры попросят заново подтвердить новый сертификат при следующем открытии по HTTPS.")) return;
    httpsBusy = true;
    try {
      await act(null, async () => {
        const res = await api("POST", "/api/security/https/rotate");
        httpsInfo = res.https;
        await reload();
      }, "Сертификат обновлён");
    } finally {
      httpsBusy = false;
    }
  }
</script>

<header class="ph"><h1>{current?.[1]}</h1></header>

{#if current?.[2] === "/security#updates"}
<Updates />

<section class="sec">
  <div class="sec-h"><h2>Знакомство</h2><p>Что такое Джарвис, что он умеет, кто думает и какие плагины поставить</p></div>
  <div class="sec-b">
    <div class="f">
      <label for="sec-wizard">Мастер знакомства</label>
      <button id="sec-wizard" class="btn" type="button" onclick={() => wizOpen(0)}>Показать</button>
      <small>Повторно открывает пошаговое знакомство с настройками и плагинами.</small>
    </div>
    <div class="f">
      <label for="sec-github">Проект на GitHub</label>
      <a id="sec-github" class="btn" href="https://github.com/newfpv/YaJarvis" target="_blank" rel="noopener noreferrer">
        Поставить звезду {@html icon("ext")}
      </a>
      <small>Исходный код, обсуждения и новые релизы YaJarvis.</small>
    </div>
  </div>
</section>
{:else if current?.[2] === "/security#backup"}
<section class="sec">
  <div class="sec-b">
    <Backup />
    <a class="btn ghost" href="/security#reset">Сброс и подготовка к продаже</a>
  </div>
</section>

{:else if current?.[2] === "/security#reset"}
<section class="sec">
  <div class="sec-h"><h2>Подготовка к продаже</h2><p>Другой аккаунт Алисы или передача колонки новому владельцу.</p></div>
  <div class="sec-b"><SalePrep /></div>
</section>

{:else}
<section class="sec">
  <div class="sec-h"><h2>Доступ к настройкам</h2></div>
  <div class="sec-b">
    <div class="f">
      <label for="lan-only">Только из домашней сети</label>
      <SettingSelect id="lan-only" label="Только из домашней сети" value={lanOnly} disabled={changingAccess} onchange={changeAccess} />
      <small>Настройки открываются только с устройств в вашей Wi‑Fi сети. После 5 неверных паролей вход временно блокируется.</small>
    </div>
  </div>
</section>

<section class="sec">
  <div class="sec-h"><h2>Шифрование (HTTPS)</h2><p>Защищённое подключение к панели в домашней сети.</p></div>
  <div class="sec-b">
    <div class="f">
      <label for="https-status">Текущее подключение</label>
      <span class="ctl">
        <span id="https-status" class={["st", isHttpsNow ? "ok" : ""]}>{isHttpsNow ? "HTTPS" : "HTTP"}</span>
        {#if !isHttpsNow && httpsUrl}
          <a class="btn sm" href={httpsUrl}>Открыть по HTTPS</a>
        {/if}
      </span>
      <small>Используется собственный сертификат колонки — при первом открытии по HTTPS браузер попросит его подтвердить.</small>
    </div>
    <div class="f">
      <label for="https-only">Только HTTPS</label>
      <SettingSelect id="https-only" label="Только HTTPS" value={!!httpsInfo?.only}
        disabled={httpsBusy || (!isHttpsNow && !httpsInfo?.only)} onchange={setHttpsOnly} />
      <small>
        {#if !isHttpsNow && !httpsInfo?.only}Сначала откройте панель по HTTPS и сверьте отпечаток сертификата, потом включите этот режим.
        {:else}Вход и запросы по HTTP блокируются, cookie сеанса помечаются флагом Secure.{/if}
      </small>
    </div>
    {#if httpsInfo?.fingerprint}
      <div class="f">
        <label for="https-fp">Отпечаток SHA-256</label>
        <code id="https-fp" class="tls-fp">{httpsInfo.fingerprint}</code>
        <small>{httpsInfo.valid_until ? `Действует до ${httpsInfo.valid_until}. ` : ""}{httpsInfo.sans?.length ? `Адреса: ${httpsInfo.sans.join(", ")}.` : ""}</small>
      </div>
      <div class="f">
        <label for="https-cert">Сертификат</label>
        <span class="ctl">
          <a id="https-cert" class="btn" href="/api/security/https/cert" download="yajarvis-panel.crt">Скачать (.crt)</a>
          <button class="btn ghost" type="button" disabled={httpsBusy} onclick={rotateHttpsCert}>Перевыпустить</button>
        </span>
      </div>
    {/if}
  </div>
</section>

<section class="sec">
  <div class="sec-h"><h2>Пароль настроек</h2></div>
  <form class="sec-b" onsubmit={changePassword}>
    <div class="f">
      <label for="pw-old">Текущий пароль</label>
      <input type="password" id="pw-old" autocomplete="current-password" bind:value={currentPassword} disabled={changingPassword}>
    </div>
    <div class="f">
      <label for="pw-new">Новый пароль</label>
      <input type="password" id="pw-new" autocomplete="new-password" bind:value={newPassword} disabled={changingPassword}>
      <small>Минимум 6 символов. Остальные браузеры выйдут из настроек.</small>
    </div>
    <div class="f">
      <label for="pw-save">Сменить пароль</label>
      <button id="pw-save" class="btn" type="submit" disabled={changingPassword || !currentPassword || newPassword.length < 6}>Сменить</button>
    </div>
  </form>
</section>

<section class="sec">
  <div class="sec-h"><h2>Сетевые службы</h2><p>Служебные входы в колонку из домашней сети.</p></div>
  <div class="sec-b">
    {#each checks as check (check.id)}
      <div class="f">
        <label for={"svc-" + check.id}>{check.title}</label>
        {#if check.managed}
          <SettingSelect id={"svc-" + check.id} label={check.title} value={!!check.open}
            disabled={!!serviceBusy} onchange={() => changeService(check)} />
        {:else}
          <span class="ctl"><span class={["st", check.open ? "warn" : "ok"]}>{check.open ? "открыт" : "закрыт"}</span></span>
        {/if}
        <small>{check.hint}</small>
      </div>
    {:else}
      <p class="muted">Проверять нечего.</p>
    {/each}
  </div>
</section>

{/if}

<style>
  .tls-fp {font-family:var(--mono,monospace);font-size:12px;line-height:1.5;word-break:break-all;color:var(--fg)}
</style>
