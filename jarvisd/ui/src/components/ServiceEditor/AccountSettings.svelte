<script>
  import SettingSelect from "#components/SettingSelect.svelte";
  import { api, icon, tip, toast } from "#helpers/core.js";
  import VpnSwitch from "./VpnSwitch.svelte";
  import ChatGptAccount from "./ChatGptAccount.svelte";
  import YandexMusicAccount from "./YandexMusicAccount.svelte";

  let { id, state: snapshot, action, keydown, refresh } = $props();
  let account = $derived(snapshot[id] || {});
  let ym = $derived(snapshot.yandex_music || {});
  let ymAccounts = $derived(Array.isArray(ym.accounts) ? ym.accounts : []);
  let ymActiveId = $derived(ym.default_account_id || ym.active_id || ym.active_account_id || "");
  let voiceprints = $derived(Array.isArray(snapshot.bio?.voiceprints) ? snapshot.bio.voiceprints : []);
  let bioEnabled = $derived(Boolean(snapshot.settings?.bio_enabled));
  const ymAuthUrl = "https://oauth.yandex.ru/authorize?response_type=token&client_id=23cabbbdc6cd418abb4b39c32c41195d";
  let login = $derived(account.login || {});
  let devices = $derived(account.devices || []);
  let local = $derived(devices.filter((device) => device.local).length);
  let youtube = $derived(account.account || {});
  let ytName = $derived(youtube.name && youtube.name !== "Аккаунт Google" ? youtube.name : "");
  let ytIdentity = $derived(
    [youtube.handle, youtube.email]
      .filter((v, i, arr) => v && arr.indexOf(v) === i && v !== ytName)
      .join(" · "),
  );
  let smartLife = $derived(id === "smartlife");
  let youtubeCookies = $state("");
  let savingVoiceTransport = $state(false);

  async function setVoiceTransport(mode) {
    savingVoiceTransport = true;
    try {
      await api("PUT", "/api/settings", { chatgpt_voice_transport: mode });
      await refresh();
    } catch (error) {
      toast(error.message, true);
    } finally {
      savingVoiceTransport = false;
    }
  }
</script>

{#if id === "chatgpt"}
  <div class="cg-accounts">
    {#each account.accounts || [] as item, index (item.id)}
      <ChatGptAccount {item} {index} {action} />
    {/each}
  </div>
  <label class="f">
    <span class="lbl">Автоматически переключать аккаунт</span>
    <select id="cg-auto" value={String(Boolean(account.auto_switch))} onchange={action}>
      <option value="true">Включено</option>
      <option value="false">Выключено</option>
    </select>
  </label>
  <p class="note">При подтверждённом лимите или недействительном входе пробовать следующий доступный аккаунт. Сетевая ошибка не переключает аккаунты. Порядок — как в списке.</p>
  {#if login.code}
    <ol class="how cn-steps">
      <li>Откройте <a href={login.url} target="_blank" rel="noopener">{login.url?.replace("https://", "")}</a> и выберите нужный аккаунт ChatGPT.</li>
      <li>Введите код: <b class="code-big">{login.code}</b></li>
      <li>После входа аккаунт появится здесь. Уже добавленные сохранятся.</li>
    </ol>
  {:else}
    {#if login.error}<p class="err">{login.error}</p>{/if}
    <div class="row"><button type="button" class="btn primary" id="cg-in" onclick={action}>Добавить аккаунт</button></div>
  {/if}
  <p class="note">Повторный вход в тот же аккаунт обновляет его авторизацию. Переключение закрывает текущий разговор. Локальная память колонки общая; облачные сессии разделены по аккаунтам.</p>
  <div class="f">
    <label for="cg-voice-transport">Протокол голосовых звонков</label>
    <SettingSelect id="cg-voice-transport" label="Протокол голосовых звонков" description="cg-voice-transport-note"
      value={snapshot.chatgpt_voice_transport || "auto"} options={[["auto", "Авто"], ["tcp", "Только TCP"], ["udp", "Только UDP"]]}
      disabled={savingVoiceTransport} onchange={setVoiceTransport} />
    <small class="note" id="cg-voice-transport-note">Применяется со следующего звонка.</small>
  </div>
  <VpnSwitch {id} state={snapshot} {action} />
{:else if id === "youtube"}
  {#if youtube.code}
    <div class="ycode">
      <span>Откройте <a href={youtube.url} target="_blank" rel="noopener">{youtube.url?.replace("https://", "")}</a> и введите</span>
      <b class="code-big" role="button" tabindex="0" title="Нажмите, чтобы скопировать" onkeydown={(event) => {
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          event.currentTarget.click();
        }
      }}>{youtube.code}</b>
      <small class="muted">окно само увидит вход</small>
    </div>
  {:else if youtube.signed_in}
    <div class="cn-ok">
      {@html icon("done")}
      <span>
        Колонка вошла в YouTube{#if ytName} · <b>{ytName}</b>{:else if youtube.name} · <b>{youtube.name}</b>{/if}
        <small>{[ytIdentity, "ваши рекомендации, лайки, плейлисты и больше возможностей"].filter(Boolean).join(" · ")}</small>
      </span>
    </div>
  {:else}
    {#if account.set}
      <div class="cn-ok">
        {@html icon("done")}
        <span>
          Куки YouTube загружены{#if ytName} · <b>{ytName}</b>{/if}
          <small>{[ytIdentity, "вход по кукам браузера"].filter(Boolean).join(" · ")}</small>
        </span>
      </div>
    {/if}
    {#if youtube.error}<p class="err">{youtube.error}</p>{/if}
    <div class="row"><button type="button" class="btn primary" id="ya-in" onclick={action}>Войти в YouTube</button><small class="muted">кодом, как на телевизоре — пароль колонка не видит</small></div>
    <section class="pref-group">
      <h3 class="pref-title">Не получается кодом? Куки браузера</h3>
      <ol class="how"><li>Расширение «Get cookies.txt LOCALLY» → окно инкогнито → войдите на youtube.com.</li><li>Export (Netscape) → скопируйте весь текст сюда → закройте окно, не выходя из аккаунта.</li></ol>
      <textarea id="yt-cookies" class="code" placeholder="# Netscape HTTP Cookie File…" spellcheck="false" aria-label="Куки YouTube" bind:value={youtubeCookies}></textarea>
      <div class="row"><button type="button" class="btn sm primary save" id="yt-save" disabled={!youtubeCookies.trim()} onclick={action}>{account.set ? "Заменить" : "Сохранить и проверить"}</button></div>
    </section>
  {/if}
  {#if !youtube.code}
    <VpnSwitch {id} state={snapshot} {action} />
  {/if}
{:else if id === "yandex-music"}
  {#if ymAccounts.length > 0}
    <div class="ym-accounts">
      {#each ymAccounts as item, index (item.id)}
        <YandexMusicAccount {item} {index} active={item.id === ymActiveId} {voiceprints} {action} />
      {/each}
    </div>
    <div class="row">
      <button type="button" class="btn primary" id="ym-wave" onclick={action}>Моя волна основного</button>
      <button type="button" class="btn" id="ym-check" onclick={action}>Проверить вход</button>
    </div>
    <p class="note">Голосом: «переключи аккаунт Яндекс Музыки на Аню» или «включи Мою волну для Димы».</p>
    <section class="pref-group">
      <h3 class="pref-title">Добавить аккаунт</h3>
      {@render yandexSignIn()}
    </section>
    <section class="pref-group">
      <h3 class="pref-title">Автовыбор по голосу</h3>
      <div class="f">
        <label for="ym-bio-enabled">Узнавать по голосу</label>
        <select id="ym-bio-enabled" value={String(bioEnabled)} onchange={action}>
          <option value="true">Включено</option>
          <option value="false">Выключено</option>
        </select>
      </div>
      <p class="note">Когда колонка уверенно узнает голос, она автоматически включит волну и лайки нужного аккаунта. Записать и проверить слепки можно в разделе <a href="/speaker#wake">Настройки, Микрофоны, Голоса</a>.</p>
    </section>
    <section class="pref-group">
      <h3 class="pref-title">Качество звука</h3>
      <div class="f">
        <label for="ym-quality">Качество звука</label>
        <select id="ym-quality" value={ym.quality || "high"} onchange={action}>
          <option value="high">Высокое (до 320 кбит/с)</option>
          <option value="normal">Обычное (192 кбит/с)</option>
        </select>
      </div>
    </section>
  {:else if ym.configured}
    <div class="cn-ok">
      {@html icon("done")}
      <span>
        Данные входа сохранены
        {#if ym.status}<small>{ym.status}</small>{/if}
      </span>
    </div>
    <div class="row">
      <button type="button" class="btn primary" id="ym-wave" onclick={action}>Включить Мою волну</button>
      <button type="button" class="btn" id="ym-check" onclick={action}>Проверить вход</button>
    </div>
    <section class="pref-group">
      <h3 class="pref-title">Войти в другой аккаунт</h3>
      {@render yandexSignIn(false)}
    </section>
    <section class="pref-group">
      <h3 class="pref-title">Качество звука</h3>
      <div class="f">
        <label for="ym-quality">Качество звука</label>
        <select id="ym-quality" value={ym.quality || "high"} onchange={action}>
          <option value="high">Высокое (до 320 кбит/с)</option>
          <option value="normal">Обычное (192 кбит/с)</option>
        </select>
      </div>
    </section>
  {:else}
    {@render yandexSignIn()}
  {/if}
{:else if account.signed_in}
  <div class="cn-ok">{@html icon("done")}<span>Колонка вошла в {smartLife ? "Smart Life" : "Xiaomi Home"}{#if !smartLife && account.region}
    <small>{account.region.includes(",") ? "серверы" : "сервер"} {account.region}</small>
  {/if}</span></div>
  {#if devices.length}
    <div class="xm-devs">
      {#each devices as device}
        <div class={["xm-dev", { "sl-dev": smartLife, off: !device.online }]}>
          {#if smartLife}
            <span class={["sl-way", device.local ? "lan" : "cloud"]} data-tip={device.local ? "По домашней сети — мгновенно" : "Через облако Tuya — около полсекунды. Устройства Zigbee (через шлюз) всегда идут так"}>{@html icon(device.local ? "wifi" : "cloud")}</span>
          {/if}
          <b>{device.name}</b>
          <small>{(smartLife ? [device.room, device.product] : [device.room, device.type || device.model, device.region && "сервер " + device.region]).filter(Boolean).join(" · ")}{device.online ? "" : " · не в сети"}</small>
        </div>
      {/each}
    </div>
    {#if smartLife}
      <p class="note">{local ? `По домашней сети, мгновенно: ${local} из ${devices.length}. Остальные — через облако Tuya.` : "Устройства в домашней сети ещё не откликнулись — пока команды идут через облако Tuya. Обычно они находятся за минуту."}</p>
    {/if}
  {:else}
    <p class="note">Устройств не нашлось. Если они есть в {smartLife ? "Smart Life" : "Mi Home"} — нажмите «Обновить устройства».</p>
  {/if}
  <div class="row"><button type="button" class="btn" id={smartLife ? "sl-refresh" : "xm-refresh"} onclick={action}>Обновить устройства</button></div>
  <VpnSwitch {id} state={snapshot} {action} />
{:else if login.code}
  <div class="xm-qr">
    <img src={`/api/${id}/qr?t=${login.at || 0}`} alt={`QR-код для входа в ${smartLife ? "Smart Life" : "Xiaomi"}`} width="220" height="220">
    <ol class="how cn-steps">
      {#if smartLife}
        <li>Откройте Smart Life → значок сканера в правом верхнем углу.</li><li>Отсканируйте код и подтвердите вход.</li>
      {:else}
        <li>Отсканируйте код камерой телефона или в приложении Mi Home: <b>+</b> → <b>Сканировать</b>.</li>
        <li>Войдите в свой аккаунт Xiaomi и подтвердите вход.</li>
      {/if}
      <li>Это окно само увидит вход и найдёт устройства.</li>
    </ol>
  </div>
  {#if !smartLife && login.url}
    <p class="note">Открыли эту страницу на телефоне? <a href={login.url} target="_blank" rel="noopener">Войти по ссылке</a></p>
  {/if}
{:else}
  {#if login.error}<p class="err">{login.error}</p>{/if}
  {#if smartLife}
    <div class="f">
      <label for="sl-code">Код пользователя {@html tip("В Smart Life: «Я» → шестерёнка «Настройки» → «Аккаунт и безопасность» → «Код пользователя». Это не пароль.")}</label>
      <div class="row">
        <input type="text" id="sl-code" placeholder="Например, AbC123x" autocomplete="off" spellcheck="false" onkeydown={keydown}>
        <button type="button" class="btn primary" id="sl-in" onclick={action}>Получить QR-код</button>
      </div>
    </div>
    <p class="note">Код пользователя — в Smart Life: «Я» → «Настройки» → «Аккаунт и безопасность». Потом отсканируете QR в самом приложении. Пароль колонка не видит.</p>
  {:else}
    <div class="row"><button type="button" class="btn primary" id="xm-in" onclick={action}>Войти по QR-коду</button></div>
    <p class="note">Пароль колонка не видит: вы подтверждаете вход на телефоне. Устройства берутся из того же аккаунта, что и в Mi Home.</p>
  {/if}
  <VpnSwitch {id} state={snapshot} {action} />
{/if}

{#snippet yandexSignIn(several = true)}
  {#if ym.login?.code}
    <ol class="how cn-steps">
      <li>Откройте <a href={ym.login.url} target="_blank" rel="noopener noreferrer">{ym.login.url.replace("https://", "")}</a> и войдите в свой аккаунт.</li>
      <li>Введите код: <b class="code-big">{ym.login.code}</b></li>
    </ol>
    <div class="row"><button type="button" class="btn" id="ym-cancel" onclick={action}>Отмена</button></div>
  {:else}
    {#if ym.login?.error}<p class="err">{ym.login.error}</p>{/if}
    <!-- Плагин до 1.1.4 помнит один аккаунт: имя и голос ему задать нельзя. -->
    {#if several}
      <div class="f">
        <label for="ym-label">Имя владельца (необязательно)</label>
        <input type="text" id="ym-label" maxlength="40" placeholder="Например, Аня или Дима" autocomplete="off">
      </div>
      {#if voiceprints.length > 0}
        <div class="f">
          <label for="ym-voiceprint">Голосовой слепок (необязательно)</label>
          <select id="ym-voiceprint">
            <option value="">Не привязан</option>
            {#each voiceprints as vp (vp.id)}
              <option value={vp.id}>{vp.name}</option>
            {/each}
          </select>
        </div>
      {/if}
    {/if}
    <div class="row"><button type="button" class="btn primary" id="ym-login" onclick={action}>Войти по коду</button></div>
    <details class="ym-link">
      <summary>Войти по ссылке</summary>
      <div class="row">
        <a class="btn" href={ymAuthUrl} target="_blank" rel="noopener noreferrer">Открыть Яндекс</a>
      </div>
      <p class="note">Разрешите доступ, скопируйте всю ссылку из адресной строки и вставьте её сюда.</p>
      <div class="f">
        <label for="ym-token">Ссылка после входа</label>
        <div class="row">
          <input type="password" id="ym-token" placeholder="Вставьте ссылку" autocomplete="off" spellcheck="false" onkeydown={keydown}>
          <button type="button" class="btn" id="ym-save" onclick={action}>Подключить</button>
        </div>
      </div>
    </details>
  {/if}
{/snippet}

<style>
.cg-accounts,.ym-accounts {display:grid;gap:8px;margin-bottom:18px}
.ym-link {margin-top:12px}
.ym-link summary {cursor:pointer;margin-bottom:10px}
</style>
