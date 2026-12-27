<script>
  import { androidPanel } from "#helpers/platform.js";
  import SettingSelect from "#components/SettingSelect.svelte";
  import { page } from "$app/state";
  import { settingFor } from "#helpers/preferences.js";
  let current = $derived(settingFor(page.url));
  import { act, api, icon } from "#helpers/core.js";
  import { S, reload } from "#state/panelState.js";
  import { wizOpen } from "#state/wizard.js";
  import Backup from "./Backup/Backup.svelte";
  import SalePrep from "./SalePrep/SalePrep.svelte";
  import Updates from "./Updates/Updates.svelte";

  let currentPassword = $state("");
  let newPassword = $state("");
  let changingPassword = $state(false);
  let lanOnly = $state(!!S.settings.lan_only);
  let changingAccess = $state(false);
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
    if (!confirm(serviceWarning(check))) return;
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
      await api("PUT", "/api/password", { old: currentPassword, new: newPassword });
      currentPassword = "";
      newPassword = "";
    }, "Пароль сменён");
    changingPassword = false;
  }

  async function changeAccess(allowedOnlyFromLan) {
    if (!allowedOnlyFromLan && !confirm("Разрешить вход в настройки не только из домашней сети?")) {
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
</script>

<header class="ph"><h1>{current?.[1] || (androidPanel ? "Безопасность" : "")}</h1></header>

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
    {#if !androidPanel}<a class="btn ghost" href="/security#reset">Сброс и подготовка к продаже</a>{/if}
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

{#if !androidPanel}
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

{/if}
