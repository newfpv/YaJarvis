<script>
  import { onMount } from "svelte";
  import { api, icon, toast } from "#helpers/core.js";
  import ScheduleDialog from "./ScheduleDialog.svelte";
  import AlarmDialog from "./AlarmDialog.svelte";
  import ScheduleSheet from "./ScheduleSheet.svelte";
  import { page } from "$app/state";
  import { goto } from "$app/navigation";
  import { fitRows } from "#helpers/fitRows.js";

  const labels = { alarm: "Будильник", timer: "Таймер", reminder: "Напоминание" };
  const shortLabels = { alarm: "Будил.", timer: "Таймер", reminder: "Напомн." };
  const controller = new AbortController();
  const { signal } = controller;

  let items = $state.raw([]);
  let ringing = $state.raw(null);
  let today = $state("");
  let nextHour = $state("");
  let age = $state(0);
  let busy = $state(false);
  let error = $state(false);
  let editor = $state.raw(null);
  let providers = $state.raw([]);
  let defaultSound = $state.raw(null);
  // Полное расписание (списки, мелодия будильника) — окном поверх главной: /#alarms, /#timers, /#reminders.
  const tabs = { "#alarms": "alarm", "#timers": "timer", "#reminders": "reminder" };
  let sheet = $derived(tabs[page.url.hash] || null);
  let populated = $derived(!!ringing || items.length > 0);
  let loaded = $state(false);
  let synced = 0;
  let seq = 0;
  let fetching = false;

  onMount(() => {
    void load();
    const id = setInterval(() => { age = Math.max(0, Math.floor((Date.now() - synced)/1000)); }, 500);
    return () => { controller.abort(); clearInterval(id); };
  });

  export function refresh() {
    if (!busy && !fetching && !document.hidden && Date.now() - synced >= 3500) void load();
  }

  function priority(item) {
    if (item.paused) return Number.MAX_SAFE_INTEGER;
    if (!item.enabled && !item.snooze_at) return Infinity;
    return item.remaining_s;
  }

  async function load() {
    const current = ++seq;
    fetching = true;
    try {
      const data = await api("GET", "/api/timers", undefined, {signal});
      if (current !== seq || signal.aborted) return;
      ringing = data.ringing;
      items = [...(data.items || []), ...(data.delayed || [])]
        .filter(i => i.id !== ringing?.id && (i.kind === "alarm" || i.enabled || i.paused || i.snooze_at))
        .sort((a,b) => priority(a) - priority(b));
      today = data.today || "";
      nextHour = data.next_hour || "";
      providers = data.stream_providers || [];
      defaultSound = data.default_sound || null;
      synced = Date.now();
      age = 0;
      error = false;
      loaded = true;
    } catch { if (!signal.aborted && current === seq) error = true; }
    finally { if (current === seq) fetching = false; }
  }

  async function change(method, path, body) {
    if (busy) return false;
    busy = true;
    try {
      const res = await api(method, "/api/timers" + path, body, {signal});
      await load();
      return res || {};
    } catch (e) {
      if (editor) throw e;
      if (!signal.aborted) toast(e.message, true);
      return false;
    } finally { busy = false; }
  }

  function left(n) {
    return [Math.floor(n/3600), Math.floor(n/60)%60, n%60].slice(n<3600?1:0)
      .map(x => String(x).padStart(2, "0")).join(":");
  }

  function detail(item) {
    if (item.snooze_at) return "Отложен";
    if (item.paused) return "На паузе";
    if (!item.enabled) return "Выключен";
    if (item.kind === "timer") return item.label ? labels.timer : "";
    if (item.repeat_days?.length) {
      if (item.repeat_days.length === 7) return "Каждый день";
      const days = [...item.repeat_days].sort((a, b) => a - b).join(",");
      if (days === "0,1,2,3,4") return "Будни";
      if (days === "5,6") return "Выходные";
      return item.repeat_days.map(n => ["Пн","Вт","Ср","Чт","Пт","Сб","Вс"][n]).join(", ");
    }
    if (!item.date) return "";
    return item.date === today ? "Сегодня" : item.date.split("-").reverse().join(".");
  }

</script>

{#snippet symbol(kind)}
  <svg class="symbol" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
    {#if kind === "action"}
      <path d="M13 2 4 14h7l-1 8 9-12h-7Z"/>
    {:else if kind === "alarm"}
      <circle cx="12" cy="13" r="8"/><path d="M12 9v4l2.5 1.5M2 6l4-4M18 2l4 4M6.5 19l-2 2.5m13-2.5 2 2.5"/>
    {:else if kind === "timer"}
      <circle cx="12" cy="14" r="8"/><path d="M10 2h4M12 6V2m6 6 2-2m-8 8 3-3"/>
    {:else}
      <path d="M18 9a6 6 0 0 0-12 0c0 5-2.5 5.5-2.5 7a1 1 0 0 0 1 1h15a1 1 0 0 0 1-1C20.5 14.5 18 14 18 9ZM10 20a2.3 2.3 0 0 0 4 0M12 3V2"/>
    {/if}
  </svg>
{/snippet}

<section class="card agenda" aria-label="Расписание">
  <div class="agenda-top">
    <h2 class="agenda-h">Расписание</h2>
    <a class="meta agenda-all" href="/#alarms">
      <span class="agenda-all-full">Будильники и настройки</span>
      <span class="agenda-all-short">Все</span>
      {@html icon("right")}
    </a>
  </div>
  {#if error}
    <p class="err" role="alert">Расписание не обновилось <button type="button" disabled={busy} onclick={load}>Повторить</button></p>
  {/if}
  {#if !populated}
    <p class="none">{loaded || error ? "Сейчас ничего нет" : ""}</p>
  {:else}
    <div class="events" use:fitRows>
      {#if ringing}
        <div class="ringing" role="alert">
          <strong>{ringing.label || (ringing.kind === "timer" ? "Время вышло" : labels[ringing.kind])} {ringing.kind === "alarm" ? ringing.time : ""}</strong>
          {#if ringing.kind === "alarm"}
            <button type="button" disabled={busy} onclick={() => change("POST","/snooze",{})}>Ещё 10 мин</button>
          {/if}
          <button type="button" disabled={busy} onclick={() => change("POST","/dismiss")}>Остановить</button>
        </div>
      {/if}
      {#each items as item (item.id)}
        {@const path = "/" + encodeURIComponent(item.id)}
        {@const timer = item.kind === "timer"}
        {@const active = !!(item.enabled || item.snooze_at)}
        {@const title = item.label || labels[item.kind]}
        {@const sub = detail(item)}
        <div class="event" class:inactive={!active} data-kind={item.kind}>
          {#snippet summary()}
            {@render symbol(item.kind)}
            <b>{timer || item.snooze_at ? left(Math.max(0,item.remaining_s - (item.paused ? 0 : age))) : item.time}</b>
            <span>{title}{#if sub}<small>{sub}</small>{/if}</span>
          {/snippet}
          {#if timer}
            <div class="summary">{@render summary()}</div>
            <button type="button" disabled={busy} aria-label={item.paused ? "Продолжить таймер" : "Пауза таймера"}
              onclick={() => change("PUT",path,{action:item.paused ? "resume" : "pause"})}>{@html icon(item.paused ? "play" : "pause")}</button>
            <button type="button" disabled={busy} aria-label="Отменить таймер" onclick={() => change("DELETE",path)}>{@html icon("x")}</button>
          {:else if item.kind === "action"}
            <div class="summary">{@render summary()}</div>
            <button type="button" disabled={busy} aria-label={"Отменить · " + title} onclick={() => change("DELETE",path)}>{@html icon("x")}</button>
          {:else}
            <button type="button" class="summary" aria-label={"Изменить · " + title + " " + item.time} disabled={busy}
              onclick={() => editor = item}>{@render summary()}</button>
            {#if item.kind === "alarm"}
              <label class="sw">
                <input type="checkbox" role="switch" aria-label={"Будильник "+item.time} checked={active} disabled={busy}
                  onchange={e=>{ e.currentTarget.checked=active; void change("PUT",path,{enabled:!active}); }}>
                <span class="tr"></span>
              </label>
            {:else}
              <button type="button" disabled={busy} aria-label="Удалить напоминание" onclick={() => change("DELETE",path)}>{@html icon("x")}</button>
            {/if}
          {/if}
        </div>
      {/each}
    </div>
  {/if}
  <div class="create">
    {#each Object.entries(labels) as [kind, label]}
      <button type="button" class={"add-" + kind} disabled={busy} aria-haspopup="dialog" aria-label={"Добавить: " + label.toLowerCase()}
        onclick={() => editor = {kind}}>
        {@html icon("plus")}<span class="add-full">{label}</span><span class="add-short">{shortLabels[kind]}</span><span class="add-icon">{@render symbol(kind)}</span>
      </button>
    {/each}
  </div>
</section>
{#if sheet}
  {#key sheet}<ScheduleSheet tab={sheet} onClose={() => { void goto("/", { replace: true, reset: false }); void load(); }} />{/key}
{/if}
{#if editor?.kind === "alarm"}
  <AlarmDialog item={editor} {change} {busy} {providers} {defaultSound} onClose={() => { editor = null; void load(); }} />
{:else if editor}
  <ScheduleDialog item={editor} {change} {busy} {today} {nextHour} onClose={() => editor = null} />
{/if}

<style>
  .agenda {
    grid-area:agenda;display:flex;flex-direction:column;justify-content:center;min-height:0;
    container-type:inline-size;padding:0 clamp(10px,1.3vw,20px);overflow:hidden;
  }
  .agenda button {
    display:inline-flex;align-items:center;justify-content:center;cursor:pointer;min-height:42px;padding:0 10px;
    color:var(--ink2);background:none;border:0;border-radius:12px;font:650 13px/1.35 var(--sans);
    transition:background .15s,color .15s;
  }
  .agenda button:disabled {opacity:.55;cursor:default}
  .agenda button:focus-visible {outline-offset:-2px}
  .agenda button:enabled:hover {color:var(--acc-ink);background:color-mix(in srgb,var(--fg) 6%,transparent)}
  .err {text-align:center;line-height:1.35}
  .err button {color:var(--acc-ink)}
  .create {
    display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:2px;flex:none;align-items:center;
    padding:6px 0;width:100%;border-top:1px solid var(--soft-line);
  }
  .create button {flex-direction:row;font-size:clamp(11px,3.3cqi,13.5px);gap:4px;padding:0 4px;white-space:nowrap;min-width:0;overflow:hidden}
  .add-short,.add-icon {display:none}
  .create .symbol {width:18px;height:18px;flex:none}
  .create :global(.ic) {width:15px;height:15px;flex:none;color:var(--acc-ink);stroke-width:2}
  .none {flex:1;display:grid;place-items:center;min-height:96px;margin:0;color:var(--fg2);font:500 14px/1.4 var(--sans);text-align:center}
  .agenda-top {display:flex;align-items:center;justify-content:space-between;gap:10px;padding:12px 0 4px;min-width:0}
  .agenda-h {margin:0;color:var(--fg2);font:650 13px/1.3 var(--sans);white-space:nowrap}
  .agenda-all {display:inline-flex;align-items:center;gap:3px;line-height:1;color:var(--fg3);text-decoration:none;white-space:nowrap;flex:none}
  .agenda-all-short {display:none}
  .agenda-all:hover {color:var(--acc-ink)}
  .agenda-all :global(.ic) {width:14px;height:14px;display:block;flex:none}
  .events {
    min-height:0;overflow:auto;scrollbar-width:none;padding-block:5px 10px;flex:1;
    -webkit-mask-image:linear-gradient(to bottom,#000 calc(100% - 12px),transparent 100%);
    mask-image:linear-gradient(to bottom,#000 calc(100% - 12px),transparent 100%);
  }
  .event,.ringing,.summary {display:flex;align-items:center}
  .event,.ringing {padding:6px 0;min-height:54px;gap:4px}
  .events > div + div {border-top:1px solid var(--soft-line)}
  .event .summary {flex:1;min-width:0;gap:clamp(8px,2.8cqi,15px);justify-content:flex-start;padding:6px;text-align:left;color:var(--fg);font-size:14px}
  .summary span {min-width:0;flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;line-height:1.35;font-weight:600}
  .ringing strong {min-width:0;overflow-wrap:break-word;line-height:1.4}
  .summary small {display:block;color:var(--fg2);font-weight:500;line-height:1.35;margin-top:2px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
  .summary b {flex:none;font-weight:700;font-size:clamp(16px,4.75cqi,21px);line-height:1.2;font-variant-numeric:tabular-nums;white-space:nowrap}
  .summary .symbol {width:20px;height:20px;color:var(--acc-ink);flex:none}
  .event .sw {padding:0 4px;min-height:40px;flex:none}
  .event button:not(.summary) {min-width:36px;padding:0 5px;flex:none}
  .event.inactive .summary,.event.inactive .symbol {color:var(--fg2)}
  .ringing {gap:5px;flex-wrap:wrap}
  .ringing strong {margin-right:auto}
  .ringing button {color:var(--acc-ink);background:var(--acc-soft)}
  @media(max-width:860px) {
    .agenda {padding-inline:12px}
    .none {min-height:120px}
    .events {flex:0 1 auto;max-height:min(350px,48dvh)}
    .agenda button {min-height:44px}
    .create {padding:6px 0}
  }
  @media(min-width:861px) and (max-height:790px) {
    .event {min-height:44px;padding-block:2px}
    .event .summary {padding-block:3px}
    .events,.create {padding-block:2px}
  }
  @container(max-width:325px) {
    .agenda-all-full {display:none}
    .agenda-all-short {display:inline}
    .add-full {display:none}
    .add-short {display:inline}
    .event {min-height:46px;padding:4px 0}
    .event .summary {
      display:grid;grid-template-columns:18px minmax(0,1fr);column-gap:8px;row-gap:1px;
      align-items:center;padding:3px 2px;font-size:12.5px;
    }
    .summary .symbol {grid-row:1/span 2;width:18px;height:18px}
    .summary b {grid-column:2;font-size:15.5px;line-height:1.15}
    .summary span {grid-column:2;font-size:12px;line-height:1.25}
    .summary small {display:inline;margin:0 0 0 5px;font-size:11px}
    .summary small::before {content:"· ";opacity:.65}
    .create button {gap:2px;font-size:11.5px;padding:0 2px}
    .create :global(.ic) {width:13px;height:13px}
  }
  @container(max-width:235px) {
    .create .add-short {display:none}
    .create .add-icon {display:inline-flex}
  }
</style>
