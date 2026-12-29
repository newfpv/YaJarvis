<script module>
  const TABS = [["alarm", "Будильники"], ["timer", "Таймеры"], ["reminder", "Напоминания"]];
  const EMPTY = {
    alarm: "Пока ничего нет. Можно голосом: «поставь будильник на 7:30».",
    timer: "Запущенных таймеров нет. Можно голосом: «поставь таймер на пять минут».",
    reminder: "Напоминаний нет. Можно голосом: «напомни завтра в девять позвонить маме».",
  };
  const ADD = { alarm: "Новый будильник", timer: "Новый таймер", reminder: "Новое напоминание" };
  const DAYS = ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"];
  // Столько строк видно сразу; остальные выключенные будильники — по кнопке.
  const VISIBLE = 4;

  // Разовый будильник после «ещё 10 минут» уже выключен, но прозвучит.
  const isOn = (alarm) => !!(alarm.enabled || alarm.snooze_at);

  function daysText(days) {
    const sorted = [...(days || [])].sort((a, b) => a - b);
    const key = sorted.join("");
    if (!key) return "Один раз";
    if (key === "0123456") return "Каждый день";
    if (key === "01234") return "Будни";
    if (key === "56") return "Выходные";
    return sorted.map((d) => DAYS[d]).join(", ");
  }

  function clock(n) {
    return [Math.floor(n / 3600), Math.floor(n / 60) % 60, n % 60].slice(n < 3600 ? 1 : 0)
      .map((v) => String(v).padStart(2, "0")).join(":");
  }

  function until(seconds) {
    const minutes = Math.ceil(seconds / 60);
    if (minutes >= 48 * 60) return `через ${Math.round(minutes / 1440)} дн.`;
    const h = Math.floor(minutes / 60), m = minutes % 60;
    return "через " + ([h && `${h} ч`, m && `${m} мин`].filter(Boolean).join(" ") || "минуту");
  }
</script>

<script>
  // Всё расписание окном поверх главной: будильники, таймеры, напоминания и настройки будильника.
  import { onMount } from "svelte";
  import { SvelteSet } from "svelte/reactivity";
  import { ask } from "#helpers/ask.js";
  import { api, icon, toast } from "#helpers/core.js";
  import { S, reload } from "#state/panelState.js";
  import SettingSelect from "#components/SettingSelect.svelte";
  import AlarmDialog from "./AlarmDialog.svelte";
  import AlarmSettings from "./AlarmSettings.svelte";
  import ScheduleDialog from "./ScheduleDialog.svelte";

  let { tab = "alarm", onClose } = $props();

  const controller = new AbortController();
  const { signal } = controller;
  const pending = new SvelteSet();
  let dialog;
  let writes = Promise.resolve();
  let seq = 0;
  let poll;
  let settings = $state.raw(S.settings);
  // svelte-ignore state_referenced_locally
  let view = $state(tab);
  let data = $state.raw({});
  let loaded = $state(false);
  let busy = $state(false);
  let editor = $state.raw(null);
  let showAll = $state(false);
  let synced = $state(Date.now()), now = $state(Date.now());

  // Включённые при открытии стоят сверху. Переключённый будильник остаётся на своём месте, а не прыгает по списку.
  const known = new Set();
  const top = new SvelteSet();

  let elapsed = $derived(Math.max(0, Math.floor((now - synced) / 1000)));
  let watch = $derived(data.stopwatch);
  let watchSeconds = $derived(Math.floor(((watch?.elapsed_ms ?? 0) + (watch?.running ? now - synced : 0)) / 1000));
  let watchAction = $derived(watch?.running ? "pause" : watch?.paused ? "resume" : "start");
  let watchLabel = $derived(watch?.running ? "Пауза" : watch?.paused ? "Продолжить" : "Запустить");
  let items = $derived(data.items || []);
  let ringing = $derived(data.ringing);
  let lists = $derived({
    alarm: items.filter((i) => i.kind === "alarm")
      .sort((a, b) => Number(top.has(b.id)) - Number(top.has(a.id)) || (a.time || "").localeCompare(b.time || "")),
    timer: items.filter((i) => i.kind === "timer"),
    reminder: items.filter((i) => i.kind === "reminder")
      .sort((a, b) => Number(!!b.enabled) - Number(!!a.enabled) || (a.fire_at || 0) - (b.fire_at || 0)),
  });
  let shown = $derived(lists.alarm.filter((a, i) => i < VISIBLE || top.has(a.id) || isOn(a)));
  let rows = $derived(view === "alarm" && !showAll ? shown : lists[view]);
  let hidden = $derived(lists[view].length - rows.length);

  onMount(() => {
    dialog.showModal();
    dialog.focus();
    const ticker = setInterval(() => now = Date.now(), 500);
    void load(true).finally(again);
    // Без close() при размонтировании: иначе onclose вернул бы на главную при уходе со страницы.
    return () => { clearInterval(ticker); clearTimeout(poll); controller.abort(); };
  });

  function again() {
    clearTimeout(poll);
    if (!signal.aborted) poll = setTimeout(() => void load().finally(again), view === "timer" ? 2000 : 5000);
  }

  async function load(loud = false) {
    const current = ++seq;
    try {
      const next = await api("GET", "/api/timers", undefined, { signal });
      if (current !== seq) return;
      synced = now = Date.now();
      for (const item of next.items || []) {
        if (!known.has(item.id) && isOn(item)) top.add(item.id);
        known.add(item.id);
      }
      data = next;
      loaded = true;
    } catch (error) {
      if (loud && !signal.aborted) toast(error.message, true);
    }
  }

  // Редактор показывает ошибку у себя, поэтому ему она пробрасывается.
  async function change(method, path, body) {
    if (busy) return false;
    busy = true;
    try {
      const res = await api(method, "/api/timers" + path, body, { signal });
      await load();
      return res || {};
    } catch (error) {
      if (editor) throw error;
      if (!signal.aborted) toast(error.message, true);
      return false;
    } finally { busy = false; }
  }

  function saveToggle(key, value) {
    if (pending.has(key)) return;
    pending.add(key);
    writes = writes.then(async () => {
      await api("PUT", "/api/settings", { [key]: value });
      settings = { ...settings, [key]: value };
      await reload();
      settings = S.settings;
      if (!signal.aborted) toast("Сохранено");
    }).catch((error) => {
      if (!signal.aborted) toast(error.message, true);
    }).finally(() => pending.delete(key));
  }

  async function flip(alarm, event) {
    const enabled = event.currentTarget.checked;
    event.currentTarget.checked = !!alarm.enabled;
    await change("PUT", pathOf(alarm), { enabled });
  }

  async function remove(item) {
    const name = item.label ? `«${item.label}»` : `на ${item.time}`;
    if (await ask(`Удалить ${item.kind === "alarm" ? "будильник" : "напоминание"} ${name}?`)) await change("DELETE", pathOf(item));
  }

  const pathOf = (item) => "/" + encodeURIComponent(item.id);
  const left = (item) => Math.max(0, item.remaining_s - (item.paused ? 0 : elapsed));

  function alarmNote(a) {
    return [
      a.label && daysText(a.repeat_days),
      a.enabled && until(left(a)),
      a.dismiss_mode === "button" && "только кнопкой",
      a.dismiss_mode === "voice" && "только голосом",
      a.stream_url ? (a.stream_available ? "своя музыка" : "плагин музыки выключен") : a.sound?.custom && "своя мелодия",
    ].filter(Boolean).join(" · ");
  }

  function reminderNote(item) {
    const day = !item.enabled ? "Прошло" : item.date === data.today
      ? "Сегодня" : (item.date || "").split("-").reverse().join(".");
    const repeat = item.repeat_seconds
      ? `Раз в ${Number((item.repeat_seconds / 60).toFixed(2))} мин${item.repeat_until ? " до " + item.repeat_until : ""}`
      : item.repeat_days?.length ? daysText(item.repeat_days) : "";
    return [day, repeat].filter(Boolean).join(" · ");
  }
</script>

<dialog class="schedule-sheet" tabindex="-1" aria-labelledby="schedule-sheet-title" bind:this={dialog} onclose={onClose}
  onclick={(e) => { if (e.target === dialog) dialog.close(); }}>
  <header>
    <h2 id="schedule-sheet-title">Расписание</h2>
    <button type="button" class="close" aria-label="Закрыть" onclick={() => dialog.close()}>{@html icon("x")}</button>
    <div class="tabs" role="group" aria-label="Что показать">
      {#each TABS as [id, title] (id)}
        <button type="button" class:on={view === id} aria-pressed={view === id} onclick={() => { view = id; again(); }}>
          {title}{#if lists[id].length}<small>{lists[id].length}</small>{/if}
        </button>
      {/each}
    </div>
  </header>

  <div class="body">
    {#if ringing}
      <div class="ringing" role="alert">
        <b>{ringing.label || { alarm: "Будильник", reminder: "Напоминание" }[ringing.kind] || "Время вышло"} {ringing.kind === "alarm" ? ringing.time : ""}</b>
        {#if ringing.kind === "alarm"}
          <button type="button" disabled={busy} onclick={() => change("POST", "/snooze", {})}>Ещё 10 мин</button>
        {/if}
        <button type="button" disabled={busy} onclick={() => change("POST", "/dismiss")}>Остановить</button>
      </div>
    {/if}

    {#if view === "timer" && watch}
      <div class="box" role="group" aria-label="Секундомер">
        <div class="item stopwatch">
          <div class="main">
            <time role="timer">{clock(watchSeconds)}</time>
            <span class="what">Секундомер{#if watch.paused}<small>На паузе</small>{/if}</span>
          </div>
          <button type="button" class="act primary" disabled={busy} aria-label={watchLabel + " секундомер"}
            title={watchLabel} onclick={() => change("POST", "/stopwatch", watchAction)}>{@html icon(watch.running ? "pause" : "play")}</button>
          <button type="button" class="act" disabled={busy || !(watch.running || watch.paused)} aria-label="Сбросить секундомер"
            title="Сбросить" onclick={() => change("POST", "/stopwatch", "reset")}>{@html icon("refresh")}</button>
        </div>
      </div>
    {/if}

    <div class="box" data-list={view}>
      {#each rows as item (item.id)}
        {#if view === "timer"}
          <div class="item timer">
            <div class="main">
              <time>{clock(left(item))}</time>
              <span class="what">{item.label || "Таймер"}{#if item.paused}<small>На паузе</small>{/if}</span>
            </div>
            <button type="button" class="act" disabled={busy || !left(item)} aria-label={item.paused ? "Продолжить" : "Пауза"}
              title={item.paused ? "Продолжить" : "Пауза"} onclick={() => change("PUT", pathOf(item), { action: item.paused ? "resume" : "pause" })}>{@html icon(item.paused ? "play" : "pause")}</button>
            <button type="button" class="act" disabled={busy} aria-label="Заново" title="Заново"
              onclick={() => change("PUT", pathOf(item), { action: "restart" })}>{@html icon("refresh")}</button>
            <button type="button" class="act" disabled={busy} aria-label="Отменить таймер" title="Отменить"
              onclick={() => change("DELETE", pathOf(item))}>{@html icon("x")}</button>
            <progress aria-label="Осталось времени" max={item.duration_s} value={left(item)}></progress>
          </div>
        {:else}
          {@const alarm = view === "alarm"}
          {@const note = alarm ? alarmNote(item) : reminderNote(item)}
          <div class="item" class:off={!isOn(item)}>
            <button type="button" class="main" title="Изменить" onclick={() => editor = item}>
              <time>{item.time || "--:--"}</time>
              <span class="what">{item.label || (alarm ? daysText(item.repeat_days) : "Напоминание")}{#if note}<small>{note}</small>{/if}</span>
            </button>
            <button type="button" class="act" disabled={busy} aria-label="Удалить" title="Удалить" onclick={() => remove(item)}>{@html icon("trash")}</button>
            {#if alarm}
              <label class="sw">
                <input type="checkbox" role="switch" checked={!!item.enabled} disabled={busy}
                  aria-label={`Включить будильник ${item.time || ""}`} onchange={(e) => flip(item, e)}>
                <span class="tr"></span>
              </label>
            {/if}
            {#if item.snooze_at}
              <p class="snooze">Повторит через {clock(left(item))}
                <button type="button" disabled={busy} onclick={() => change("PUT", pathOf(item), { enabled: item.enabled })}>Не повторять</button>
              </p>
            {/if}
          </div>
        {/if}
      {:else}
        <p class="empty">{loaded ? EMPTY[view] : "Загружаю…"}</p>
      {/each}
      {#if hidden > 0 || (showAll && view === "alarm" && lists.alarm.length > shown.length)}
        <button type="button" class="more" onclick={() => showAll = !showAll}>{showAll ? "Свернуть" : `Ещё выключенных: ${hidden}`}</button>
      {/if}
      <button type="button" class="add" disabled={busy || !loaded} onclick={() => editor = { kind: view }}>{@html icon("plus")}{ADD[view]}</button>
    </div>

    {#if view === "alarm"}
      <AlarmSettings {settings} {pending} {saveToggle} sound={data.default_sound || {}} providers={data.stream_providers || []} onChange={load} />
    {:else if view === "reminder"}
      <div class="option">
        <span class="what">Говорить дважды<small>Второй раз через 5 секунд, если напоминание не остановили</small></span>
        <SettingSelect id="reminder-repeat" label="Говорить напоминание дважды" value={settings.reminder_repeat !== false}
          disabled={pending.has("reminder_repeat")} onchange={(next) => saveToggle("reminder_repeat", next)} />
      </div>
      <p class="hint">Время на колонке{settings.timezone ? " · " + settings.timezone : ""}. «Не беспокоить» отключает звук напоминаний.</p>
    {/if}
  </div>
</dialog>

{#if editor?.kind === "alarm"}
  <AlarmDialog item={editor} {change} {busy} providers={data.stream_providers || []} defaultSound={data.default_sound || null}
    onClose={() => { editor = null; void load(); }} />
{:else if editor}
  <ScheduleDialog item={editor} {change} {busy} today={data.today || ""} nextHour={data.next_hour || ""} onClose={() => editor = null} />
{/if}

<style>
  :global(body:has(dialog.schedule-sheet[open])) {overflow:hidden}
  dialog.schedule-sheet {
    position:fixed;inset:0;margin:max(12px,6dvh) auto auto;padding:0;width:min(480px,calc(100vw - 24px));max-width:none;outline:none;
    max-height:calc(100dvh - max(12px,6dvh) - 12px);overflow:auto;overscroll-behavior:contain;scrollbar-width:none;
    color:var(--fg);background:var(--card);border:1px solid color-mix(in srgb,var(--fg) 11%,transparent);border-radius:24px;box-shadow:0 20px 85px #0008;
  }
  dialog.schedule-sheet::backdrop {background:#08080d99;backdrop-filter:blur(8px)}
  header {
    position:sticky;top:0;z-index:2;display:grid;grid-template-columns:minmax(0,1fr) auto;align-items:center;gap:8px;
    padding:14px clamp(12px,4vw,18px) 12px;background:var(--card);
  }
  header h2 {margin:0;padding-left:4px;font:650 19px/1.3 var(--sans)}
  .close {
    display:inline-flex;align-items:center;justify-content:center;width:40px;height:40px;border:0;border-radius:12px;
    color:var(--fg2);background:none;cursor:pointer;
  }
  .close:hover {color:var(--fg);background:color-mix(in srgb,var(--fg) 6%,transparent)}
  .close :global(.ic) {width:18px;height:18px}
  .tabs {grid-column:1/-1;display:grid;grid-template-columns:1fr .9fr 1.15fr;gap:2px;padding:3px;border-radius:12px;background:var(--bg)}
  .tabs button {
    min-width:0;height:36px;padding:0 4px;border:0;border-radius:9px;background:none;color:var(--fg2);
    font:600 clamp(12px,3.4vw,13.5px)/1 var(--sans);white-space:nowrap;cursor:pointer;
  }
  .tabs button:hover {color:var(--fg)}
  .tabs button.on {background:var(--raise2);color:var(--fg)}
  .tabs small {margin-left:5px;color:var(--fg3);font-size:12px;font-weight:600}
  .body {display:grid;grid-template-columns:minmax(0,1fr);gap:18px;padding:2px clamp(12px,4vw,18px) 18px}

  .box {display:grid;grid-template-columns:minmax(0,1fr);border-radius:18px;background:var(--bg);box-shadow:inset 0 0 0 1px var(--line);overflow:hidden}
  .box > * + * {border-top:1px solid var(--soft-line)}
  .item {display:flex;align-items:center;flex-wrap:wrap;min-height:58px;padding-right:12px}
  .main {
    flex:1;display:flex;align-items:center;gap:14px;min-width:0;min-height:58px;padding:6px 4px 6px 16px;border:0;
    background:none;color:var(--fg);text-align:left;
  }
  button.main {cursor:pointer}
  .item:has(button.main:hover) {background:color-mix(in srgb,var(--fg) 3%,transparent)}
  time {flex:none;min-width:58px;font:700 21px/1.2 var(--sans);letter-spacing:-.02em;font-variant-numeric:tabular-nums}
  .what {display:grid;min-width:0;font:600 14px/1.35 var(--sans);overflow-wrap:anywhere}
  .what small {color:var(--fg2);font:500 12px/1.4 var(--sans)}
  .off :is(time,.what) {color:var(--fg2)}
  .off .what small {color:var(--fg3)}
  .act {
    display:grid;place-items:center;flex:none;width:36px;height:40px;padding:0;border:0;border-radius:10px;
    background:none;color:var(--fg3);cursor:pointer;
  }
  .act:hover {color:var(--fg);background:color-mix(in srgb,var(--fg) 6%,transparent)}
  .act :global(.ic) {width:16px;height:16px}
  .item .sw {flex:none;min-height:40px;margin-left:6px}
  .stopwatch .main {flex-wrap:wrap;gap:2px 14px}
  .stopwatch .primary {background:var(--acc-soft);color:var(--acc-ink);width:40px;margin-right:4px}
  .timer {padding-bottom:12px}
  progress {appearance:none;display:block;flex:0 0 calc(100% - 20px);height:4px;margin-left:16px;border:0;border-radius:2px;background:var(--raise);overflow:hidden}
  progress::-webkit-progress-bar {background:none}
  progress::-webkit-progress-value {background:var(--acc);border-radius:2px}
  progress::-moz-progress-bar {background:var(--acc);border-radius:2px}
  .snooze {flex:0 0 100%;display:flex;align-items:center;gap:10px;margin:0;padding:0 0 8px 16px;color:var(--acc-ink);font-size:13px;font-variant-numeric:tabular-nums}
  .snooze button,.ringing button {border:0;border-radius:9px;min-height:34px;padding:0 12px;background:var(--acc-soft);color:var(--acc-ink);font:650 13px var(--sans);cursor:pointer}
  .option {display:flex;align-items:center;gap:12px;min-height:56px;padding:8px 14px 8px 16px;border-radius:18px;background:var(--bg);box-shadow:inset 0 0 0 1px var(--line)}
  .option .what {flex:1}
  .option :global(.sw) {flex:none}
  .empty,.hint {margin:0;color:var(--fg2);font-size:13px;line-height:1.5}
  .empty {padding:18px 16px}
  .hint {padding-inline:4px}
  .more,.add {
    display:flex;align-items:center;justify-content:center;gap:7px;min-height:46px;border:0;border-top:1px solid var(--soft-line);background:none;
    color:var(--fg2);font:600 13px var(--sans);cursor:pointer;
  }
  .add {color:var(--acc-ink);font-size:14px;font-weight:650}
  .more:hover,.add:hover {background:color-mix(in srgb,var(--fg) 3%,transparent)}
  .add :global(.ic) {width:16px;height:16px}
  .ringing {display:flex;align-items:center;flex-wrap:wrap;gap:8px;padding:12px 14px;border-radius:16px;background:var(--bad-soft)}
  .ringing b {flex:1;min-width:120px;overflow-wrap:anywhere}
  button:disabled {opacity:.55;cursor:default}
  button:focus-visible {outline-offset:-2px}
  @media(max-width:390px) {
    .main {gap:10px;padding-left:12px}
    .item {padding-right:8px}
    time {min-width:52px;font-size:19px}
  }
</style>
