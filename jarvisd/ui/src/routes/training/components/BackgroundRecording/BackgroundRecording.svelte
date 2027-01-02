<script module>
  function formatSpace(mb) {
    if (!Number.isFinite(mb) || mb <= 0) return "";
    if (mb >= 1024) return `${(mb / 1024).toFixed(1)} ГБ`;
    return `${Math.round(mb)} МБ`;
  }
</script>

<script>
  import { onMount, untrack } from "svelte";
  import { ask } from "#helpers/ask.js";
  import { icon } from "#helpers/core.js";
  import { backgroundUrl, yandexDisk } from "./disk.svelte.js";
  import styles from "./BackgroundRecording.module.css";

  let { onconnection } = $props();
  const disk = yandexDisk(untrack(() => onconnection));

  let minutes = $state(60);
  let result = $derived(disk.result);
  let pending = $derived(disk.pending);
  let error = $derived(disk.error);
  let account = $derived(result?.account || null);
  let login = $derived(result?.login || null);
  let accountTitle = $derived(account?.name || account?.login || "Яндекс Диск");
  let accountMeta = $derived.by(() => {
    if (!account) return "";
    const parts = [];
    if (account.login && account.login !== accountTitle) parts.push(account.login);
    const free = formatSpace(account.free_mb);
    const total = formatSpace(account.total_mb);
    if (free && total) parts.push(`свободно ${free} из ${total}`);
    else if (free) parts.push(`свободно ${free}`);
    parts.push("папка Приложения / YaJarvis");
    return parts.join(" · ");
  });

  let status = $derived.by(() => {
    if (!result) return "";
    if (result.error) return result.error;
    const { running, uploading, left_sec, sent, discarded } = result;
    if (!running && !sent && !discarded) return "";
    let activity = "";
    if (running) activity = uploading ? "Отправляю запись. " : `Записываю. Осталось ${Math.ceil(left_sec / 60)} мин. `;
    return `${activity}Архивов отправлено: ${sent}. Фрагментов пропущено: ${discarded}.`;
  });

  onMount(() => {
    void disk.refresh();
    return disk.stop;
  });

  async function disconnect() {
    if (result?.connected && !await ask("Отключить Яндекс Диск? Уже загруженные записи на Диске останутся.")) return;
    void disk.disconnect();
  }

  function start(event) {
    event.preventDefault();
    void disk.change("POST", backgroundUrl, { minutes });
  }
</script>

<section class="sec">
  <div class="sec-h">
    <h2>Яндекс Диск и запись фона</h2>
    <p>Колонка выгружает короткие записи и длительный фон в отдельную папку «Приложения / YaJarvis» на вашем Яндекс Диске.</p>
  </div>
  <div class="sec-b">
    {#if result?.connected}
      <div class="f">
        <label for="bg-logout" class="bg-ok">{@html icon("done")}<span>Яндекс Диск · {accountTitle}</span></label>
        {#if !result.running}
          <button id="bg-logout" type="button" class="btn ghost" disabled={pending} onclick={disconnect}>Выйти</button>
        {/if}
        {#if accountMeta}<small>{accountMeta}</small>{/if}
      </div>
      <form class="f" onsubmit={start}>
        <label for="bg-length">Длительная запись фона</label>
        <span class="ctl">
          <select id="bg-length" bind:value={minutes} disabled={pending || result.running}>
            <option value={15}>15 минут</option>
            <option value={60}>1 час</option>
            <option value={240}>4 часа</option>
            <option value={480}>8 часов</option>
          </select>
          {#if result.running}
            <button type="button" class="btn" disabled={pending} onclick={() => disk.change("DELETE", backgroundUrl)}>Остановить</button>
          {:else}
            <button type="submit" class="btn primary" disabled={pending}>Записать</button>
          {/if}
        </span>
        <small>Минутные порции сразу уходят на Диск, флешка колонки не изнашивается.</small>
      </form>
    {:else if login?.code}
      <div class={styles.activation}>
        <span>Войдите под тем же Яндекс ID, что и на Диске. Введите код ниже и разрешите доступ к папке приложения.</span>
        <b class="code-big" role="button" tabindex="0" title="Нажмите, чтобы скопировать"
          onkeydown={(event) => {
            if (event.key === "Enter" || event.key === " ") {
              event.preventDefault();
              event.currentTarget.click();
            }
          }}>{login.code}</b>
        <div class="row">
          <a class={["btn primary", styles.activationLink]} href={disk.page.href} target="_blank" rel="noopener noreferrer">
            <span>Войти в Яндекс ID</span>
            <small>{disk.page.host}{disk.page.pathname}</small>
          </a>
          <button type="button" class="btn ghost" disabled={pending} onclick={disconnect}>Отмена</button>
        </div>
        <small class="muted">Статус подключения обновится автоматически.</small>
      </div>
    {:else if result}
      {#if login?.error}<p class="note err" role="status">{login.error}</p>{/if}
      <div class="f">
        <label for="bg-connect">Яндекс Диск не подключён</label>
        <span class="ctl">
          <a class="btn ghost" href="https://disk.yandex.ru/" target="_blank" rel="noopener noreferrer">Открыть Диск</a>
          <button id="bg-connect" type="button" class="btn primary" disabled={pending} onclick={disk.connect}>Подключить</button>
        </span>
        <small>Колонка получит доступ только к папке «Приложения / YaJarvis». Если вы ещё не пользовались Диском, сначала откройте его и пройдите первый вход.</small>
      </div>
    {:else if !error}
      <p class="note" role="status">Проверяю подключение…</p>
    {/if}
    {#if error || status}
      <p class="note" class:err={Boolean(error || result?.error)} role="status">{error || status}</p>
    {/if}
    {#if error && !result}
      <div><button type="button" class="btn" disabled={disk.reading} onclick={disk.refresh}>Повторить</button></div>
    {/if}
  </div>
</section>

<style>
  .bg-ok { display: inline-flex; align-items: center; gap: 8px; }
  .bg-ok :global(svg) { flex: none; width: 16px; height: 16px; color: var(--ok, #3ccf7a); }
</style>
