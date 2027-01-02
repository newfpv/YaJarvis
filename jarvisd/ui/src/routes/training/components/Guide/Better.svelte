<script module>
  const BOT = "https://t.me/YajarvisSupportBot?start=records";
  const SENT = "jarvis:training:sent:v1";
  const FILE = "jarvis:training:file:v1";

  // Память браузера может быть закрыта: тогда путь работает, просто не помнит отправленное.
  function read(store, key) {
    try { return globalThis[store].getItem(key) || ""; } catch { return ""; }
  }
  function write(store, key, value) {
    try { value ? globalThis[store].setItem(key, value) : globalThis[store].removeItem(key); } catch { /* ничего */ }
  }
</script>

<script>
  import { onMount, untrack } from "svelte";
  import { api, copyText, plural, toast } from "#helpers/core.js";
  import { selectWakeProfile } from "#helpers/wake-training.js";
  import { reload } from "#state/panelState.js";
  import { yandexDisk } from "../BackgroundRecording/disk.svelte.js";
  import TrainingRecords from "../TrainingRecords/TrainingRecords.svelte";
  import { recordsUrl } from "../TrainingRecords/records.js";
  import CheckWord from "./CheckWord.svelte";
  import Go from "./Go.svelte";
  import MicOff from "./MicOff.svelte";
  import Points from "./Points.svelte";
  import { micSwitch } from "./mic.svelte.js";
  import { BATCH, canRefine, collectLimit, collectStage, progress, readSent, sentAfter } from "./guide.js";

  let { phrase, profileId, data, refresh, onback, onrefined } = $props();
  const id = untrack(() => profileId);
  const own = Boolean(id);
  const mic = micSwitch();
  const scope = "?profile_id=" + encodeURIComponent(id);
  // Отправка просит записи только для «Джарвиса»: его модель общая, своё слово дообучает сама колонка.
  const disk = yandexDisk((connected) => { if (connected && !data.offload?.connected) void refresh(true); });

  let sent = $state.raw(readSent(read("localStorage", SENT)));
  let noDisk = $state(false);
  let early = $state("");
  let file = $state(own ? "" : read("sessionStorage", FILE));
  let busy = $state(false);
  let error = $state("");
  let praised = $state(false);
  // Порция разобрана: "count" — колонка пересчитывает, "ask" — спрашиваем, продолжать ли.
  let pause = $state("");
  let rest = $state(false);
  let refined = $state.raw(null);
  let heard = $state(false);
  let finished = $state(false);

  let options = $derived({ own, sent: own ? null : sent, noDisk });
  let count = $derived(progress(data, options));
  let more = $derived(Math.min(count.todo, BATCH));
  let stage = $derived.by(() => {
    if (early) return early;
    const next = file ? "finish" : collectStage(data, options);
    return rest && next === "sort" ? "wait" : next;
  });
  let current = $derived.by(() => {
    if (finished) return "";
    if (stage !== "finish") return stage;
    if (own) return refined ? "enable" : "refine";
    return file ? "send" : "file";
  });
  let onDisk = $derived(Boolean(data.offload?.connected));
  let points = $derived([
    { id: "disk", title: "Подключите Яндекс Диск", done: onDisk ? "Диск подключён" : "Без Диска, записи лежат на колонке" },
    { id: "start", title: "Включите сбор записей", done: "Колонка собирает записи" },
    { id: "wait", title: "Поживите так день-два", done: "Записи накопились" },
    { id: "sort", title: "Разберите записи", done: "Записи разобраны" },
    ...(own ? [
      { id: "refine", title: `Дообучите «${phrase}»` },
      { id: "enable", title: "Проверьте и включите" },
    ] : [
      { id: "file", title: "Скачайте файл", done: "Файл скачан" },
      { id: "send", title: "Отправьте файл боту", done: "Файл отправлен" },
    ]),
  ]);

  onMount(() => {
    void disk.refresh();
    // Пока человек ждёт, число записей растёт само.
    const look = () => { if (!document.hidden && stage === "wait") void refresh(); };
    const timer = setInterval(look, 30000);
    document.addEventListener("visibilitychange", look);
    return () => {
      disk.stop();
      clearInterval(timer);
      document.removeEventListener("visibilitychange", look);
    };
  });

  async function run(action) {
    if (busy) return;
    busy = true;
    error = "";
    try { await action(); }
    catch (failure) { error = failure.message; }
    finally { busy = false; }
  }

  const collect = (mode) => run(async () => {
    const limit = mode ? collectLimit(data) : null;
    await api("PUT", recordsUrl, limit ? { mode, limit_mb: limit } : { mode });
    early = "";
    praised = false;
    await refresh();
  });

  async function sorted() {
    pause = "count";
    praised = true;
    await refresh(true);
    rest = false;
    early = "";
    pause = stage === "sort" ? "ask" : "";
  }

  function sortMore() {
    pause = "";
    early = "sort";
  }

  function enough() {
    pause = "";
    rest = true;
  }

  function remember(value) {
    file = value;
    write("sessionStorage", FILE, value);
  }

  async function copyCode() {
    try { await copyText(disk.result.login.code); toast("Код скопирован"); }
    catch { toast("Не получилось скопировать. Введите код руками", true); }
  }

  const done = () => run(async () => {
    await refresh();
    sent = sentAfter(data);
    write("localStorage", SENT, JSON.stringify(sent));
    remember("");
    early = "";
    finished = true;
  });

  const refine = () => run(async () => {
    refined = (await api("POST", "/api/train/wake/refine", { id })).profile;
  });

  const enable = () => run(async () => {
    await selectWakeProfile(refined.id);
    onrefined();
    await reload();
  });

  function back() {
    if (file === "bot") remember("file");
    else if (file) remember("");
    else if (refined) refined = null;
    else if (early) early = "";
    else if (stage === "start" && noDisk) noDisk = false;
    else onback();
  }
</script>

{#snippet meter()}
  <div class="meter" aria-hidden="true"><i style:width={`${count.percent}%`}></i></div>
  <p class="hint">Разобрано {count.sorted} из {count.target}.</p>
{/snippet}

<Points title={`Чтобы «${phrase}» откликался лучше`} {points} {current} onback={back}>
  {#snippet children(point)}
    {#if error}<p class="oops" role="alert">{error}</p>{/if}
    {#if mic.off && (point === "start" || point === "wait")}<MicOff />{/if}
    {#if point === "disk"}
      {@const login = disk.result?.login}
      {#if login?.code}
        <p>Введите этот код на странице Яндекса и разрешите доступ.</p>
        <b class="code" aria-label="Код">{login.code}</b>
        <Go href={disk.page.href} target="_blank" rel="noopener noreferrer" onclick={copyCode}>Скопировать код и открыть Яндекс</Go>
        <p class="hint" role="status">Потом вернитесь сюда. Дальше всё переключится само.</p>
      {:else}
        <p>Колонка будет складывать туда записи. Она увидит только свою папку «YaJarvis», остальные файлы ей недоступны.</p>
        {#if login?.error || disk.error || disk.result?.error}<p class="oops" role="alert">{login?.error || disk.error || disk.result.error}</p>{/if}
        <Go disabled={disk.pending} onclick={() => (disk.result ? disk.connect() : disk.refresh())}>{disk.pending ? "Получаю код…" : "Подключить Яндекс Диск"}</Go>
        <p class="hint">Ни разу не открывали Диск? Сначала зайдите на <a class="lnk" href="https://disk.yandex.ru/" target="_blank" rel="noopener noreferrer">disk.yandex.ru</a>.</p>
        <button class="quiet" type="button" onclick={() => { noDisk = true; }}>Нет Яндекс Диска? Продолжить без него</button>
      {/if}
    {:else if point === "start"}
      <p>Когда колонка услышит «{phrase}» или похожее слово, она сохранит несколько секунд звука{onDisk ? " на ваш Диск" : ""}.</p>
      <p>Сами записи никуда не отправляются. Предупредите домашних: их голоса тоже могут попасть в запись.</p>
      <Go disabled={busy} onclick={() => collect(true)}>{busy ? "Включаю…" : "Начать собирать"}</Go>
      {#if count.todo}<button class="quiet" type="button" onclick={sortMore}>Разобрать то, что уже собрано</button>{/if}
    {:else if point === "wait"}
      <p>{#if praised && count.sorted}<b>{count.todo ? "Отлично, на сегодня хватит." : "Отлично, всё разобрано."}</b> Нужно ещё немного записей.{:else}<b>Сбор идёт, сейчас ничего делать не надо.</b>{/if}
        Зовите колонку как обычно: из разных мест, тихо, громко, под музыку.</p>
      <div class="later">Вернитесь сюда завтра или через день-два</div>
      {@render meter()}
      <p class="hint">Эту страницу можно закрыть.</p>
      {#if onDisk && data.offload?.error}<p class="oops" role="status">{data.offload.error}. Пока записи остаются на колонке.</p>{/if}
      {#if count.todo}
        <button class="quiet" type="button" onclick={sortMore}>{praised ? "Разобрать ещё" : "Разобрать сейчас"} {more}</button>
      {:else if own ? canRefine(data) : count.sorted >= 20}
        <button class="quiet" type="button" onclick={() => { early = "finish"; }}>{own ? "Дообучить на том, что есть" : "Отправить, что уже есть"}</button>
      {/if}
      <button class="quiet" type="button" disabled={busy} onclick={() => collect(false)}>Остановить сбор</button>
    {:else if point === "sort"}
      {#if pause === "count"}
        <p role="status"><b>Отлично!</b> Считаю, сколько уже разобрано…</p>
      {:else if pause}
        <p><b>Отлично!</b> Можно продолжить или вернуться в другой день: записи подождут.</p>
        {@render meter()}
        <Go onclick={sortMore}>Разобрать ещё {more}</Go>
        <button class="quiet" type="button" onclick={enough}>Хватит на сегодня</button>
      {:else}
        <TrainingRecords {phrase} {profileId} simple batch={BATCH} autostart={praised} onempty={sorted} />
      {/if}
    {:else if point === "file"}
      <p>В файле все записи «{phrase}» и кусочки фона. В них мог попасть домашний разговор, поэтому отправляйте, только если не против.</p>
      {#if count.todo}<p class="hint">{count.todo} {plural(count.todo, "новая запись ещё не разобрана", "новые записи ещё не разобраны", "новых записей ещё не разобраны")}, {plural(count.todo, "она", "они", "они")} тоже {plural(count.todo, "попадёт", "попадут", "попадут")} в файл. <button class="lnk inline" type="button" onclick={sortMore}>Разобрать</button></p>{/if}
      <Go href={recordsUrl + "/download" + scope} download="jarvis-train.zip" onclick={() => setTimeout(() => remember("file"), 600)}>Скачать файл</Go>
      <p class="hint">{onDisk ? "Колонка соберёт его с Диска, это может занять несколько минут." : "Он появится в папке «Загрузки»."}</p>
    {:else if point === "send"}
      <ol class="deeds">
        <li>Дождитесь, пока файл <b>jarvis-train</b> скачается.</li>
        <li>Откройте бота и нажмите «Запустить».</li>
        <li>Нажмите скрепку, выберите «Файл», найдите <b>jarvis-train</b> в «Загрузках» и отправьте.</li>
      </ol>
      <div class="chat" aria-hidden="true">
        <div class="bubble"><span class="doc">ZIP</span><span><b>jarvis-train.zip</b><small>ваши записи</small></span></div>
        <div class="input"><span class="clip"><svg viewBox="0 0 24 24"><path d="m21 11-9 9a5.5 5.5 0 0 1-8-8l9-9a3.7 3.7 0 0 1 5.300 5.300l-9 9a1.800 1.800 0 0 1-2.600-2.600l8-8" /></svg></span>Сообщение<svg class="to-clip" viewBox="0 0 52 28"><path d="M50 14H6M17 3 6 14l11 11" /></svg></div>
      </div>
      {#if file === "bot"}
        <Go disabled={busy} onclick={done}>Файл отправлен</Go>
        <a class="quiet" href={BOT} target="_blank" rel="noopener noreferrer">Открыть бота ещё раз</a>
      {:else}
        <Go href={BOT} target="_blank" rel="noopener noreferrer" onclick={() => setTimeout(() => remember("bot"), 600)}>Открыть бота</Go>
      {/if}
    {:else if point === "refine"}
      {#if canRefine(data)}
        <p>Колонка поучится на ваших ответах и сделает новую модель. Старая останется.</p>
        <Go disabled={busy} onclick={refine}>{busy ? "Учу, это займёт пару минут…" : "Дообучить"}</Go>
      {:else if data.can_refine}
        <p>Пока мало записей. Нужно хотя бы пять обращений к колонке и три ложных срабатывания.</p>
        <Go disabled={busy} onclick={() => { early = "wait"; }}>Собирать дальше</Go>
      {:else}
        <p>Эта модель сделана на компьютере, там её и дообучают.</p>
        <Go href="#all">Открыть инструкцию</Go>
      {/if}
    {:else if point === "enable"}
      {#if heard}
        <p>Колонка узнала «{phrase}». Осталось включить новую модель.</p>
        <Go disabled={busy} onclick={enable}>{busy ? "Включаю…" : "Включить"}</Go>
      {:else}
        <CheckWord profile={refined} onheard={() => { heard = true; }} onredo={onback} />
      {/if}
    {/if}
  {/snippet}
</Points>

{#if finished}
  <div class="finish" role="status">
    <h2>Спасибо!</h2>
    <p>Ваши записи помогут доработать модель «{phrase}». Она обновляется вместе с YaJarvis, отдельно ставить ничего не нужно.</p>
    <Go onclick={() => { finished = false; }}>Собирать дальше</Go>
    <button class="quiet" type="button" disabled={busy} onclick={async () => { await collect(false); onback(); }}>Выключить сбор и закончить</button>
  </div>
{/if}

<style>
  .code { justify-self: center; font: 700 clamp(30px, 9vw, 46px)/1.1 ui-monospace, monospace; letter-spacing: .1em; padding: 14px 20px; border-radius: 18px; background: var(--raise); user-select: all; overflow-wrap: anywhere; text-align: center; }
  .hint { color: var(--fg2); font-size: 14.5px; text-align: center; }
  .later { padding: 16px; border-radius: 16px; background: color-mix(in srgb, var(--acc) 14%, transparent); color: var(--fg); font-size: 19px; line-height: 1.35; font-weight: 700; text-align: center; letter-spacing: -.01em; }
  .meter { height: 12px; border-radius: 12px; background: var(--raise2); overflow: hidden; }
  .meter i { display: block; height: 100%; min-width: 0; border-radius: inherit; background: var(--acc); transition: width .4s; }
  .inline { border: 0; padding: 0; background: none; font: inherit; cursor: pointer; text-decoration: underline; text-underline-offset: .2em; }
  .deeds { margin: 0; padding-left: 1.3em; display: grid; gap: 8px; }
  .chat { justify-self: center; display: grid; gap: 12px; width: min(340px, 100%); padding: 14px; border-radius: 18px; background: var(--chat-bg, var(--raise)); border: 1px solid var(--line); font-size: 14px; }
  .bubble { justify-self: end; display: flex; align-items: center; gap: 10px; padding: 9px 14px 9px 9px; border-radius: 14px 14px 4px 14px; background: color-mix(in srgb, var(--acc) 22%, var(--card)); }
  .bubble span { display: grid; line-height: 1.3; }
  .bubble small { color: var(--fg2); }
  .doc { place-items: center; width: 40px; height: 40px; border-radius: 50%; background: var(--acc); color: var(--on-acc); font-size: 12px; font-weight: 800; }
  .input { display: flex; align-items: center; gap: 10px; min-height: 44px; padding: 0 12px 0 6px; border-radius: 14px; background: var(--card); color: var(--fg3); }
  .input svg { width: 20px; height: 20px; fill: none; stroke: currentColor; stroke-width: 2; stroke-linecap: round; stroke-linejoin: round; }
  .clip { display: grid; place-items: center; width: 34px; height: 34px; border-radius: 50%; color: var(--acc); box-shadow: 0 0 0 2px var(--acc); }
  .input .to-clip { order: 1; width: 44px; height: 24px; color: var(--acc); stroke-width: 4; }
  .input .clip + * { margin-left: auto; }
</style>
