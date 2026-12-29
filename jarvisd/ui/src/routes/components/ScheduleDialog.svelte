<script>
  import SettingSelect from "#components/SettingSelect.svelte";
  import { onMount, untrack } from "svelte";
  import { icon } from "#helpers/core.js";
  import { household } from "#state/house.js";

  let { item, today, nextHour, busy, change, onClose } = $props();
  const original = untrack(() => item);
  const { kind, id } = original;
  const path = id ? "/" + encodeURIComponent(id) : "";
  // Таймер и напоминание; будильник открывается полным окном AlarmDialog.
  const titles = { timer: "Таймер", reminder: "Напоминание" };
  const submitLabels = { timer: "Запустить", reminder: "Напомнить" };

  let dialog;
  let label = $state(original.label || "");
  let time = $state(original.time || "");
  let date = $state(original.date || "");
  let hours = $state(0), minutes = $state(5), seconds = $state(0);
  let total = $derived((hours || 0)*3600 + (minutes || 0)*60 + (seconds || 0));
  let relative = $state(!id);
  let delay = $state(15);
  const weekdays = ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"];
  const originalRepeat = original.repeat_seconds ? "interval" : original.repeat_days?.length ? "days" : "once";
  let repeat = $state(originalRepeat);
  let repeatDays = $state([...(original.repeat_days || [0, 1, 2, 3, 4, 5, 6])]);
  let repeatMinutes = $state(original.repeat_seconds ? original.repeat_seconds / 60 : 60);
  let repeatUntil = $state(original.repeat_until || "");
  let error = $state("");
  let deleting = $state(false);

  onMount(() => {
    dialog.showModal();
    if (kind === "reminder") dialog.querySelector("#note-subject").focus();
    return () => dialog.close();
  });

  function useDate() {
    relative = false;
    date ||= nextHour.slice(0,10) || today;
    time ||= nextHour.slice(11);
  }

  function payload() {
    const data = {kind, label:label.trim()};
    if (kind === "timer") return {...data, seconds:total};
    if (repeat === "interval") {
      const repeat_seconds = Math.round(repeatMinutes * 60);
      if (original.enabled && repeat_seconds === original.repeat_seconds &&
          repeatUntil === (original.repeat_until || "")) return data;
      return {...data, repeat_seconds, repeat_until:repeatUntil || null};
    }
    if (repeat === "days") {
      if (original.enabled && time === original.time &&
          repeatDays.join() === original.repeat_days?.join()) return data;
      return {...data, time, repeat_days:repeatDays};
    }
    if (originalRepeat === "once" && !relative && date === original.date && time === original.time && original.enabled) return data;
    return relative ? {...data, in_minutes:delay} : {...data, date, time};
  }

  async function save(remove = false) {
    if (busy) return;
    error = "";
    try {
      if (await change(remove ? "DELETE" : id ? "PUT" : "POST", path, remove ? undefined : payload())) dialog.close();
    } catch (e) { error = e.message; }
  }
</script>

<dialog class="schedule-dialog" bind:this={dialog} aria-labelledby="schedule-title"
  closedby={busy ? "none" : "any"} oncancel={e => { if (busy) e.preventDefault(); }} onclose={onClose}>
  <form onsubmit={e => { e.preventDefault(); void save(deleting); }}>
    <header>
      <div>
        <h2 id="schedule-title">{deleting ? "Удалить " + titles[kind].toLowerCase() + "?" : titles[kind]}</h2>
        {#if $household?.name}<span>{$household.name}</span>{/if}
      </div>
      <button type="button" class="btn ghost close" disabled={busy} aria-label="Закрыть" onclick={() => dialog.close()}>{@html icon("x")}</button>
    </header>

    {#if deleting}
      <p>{original.time} · {original.label || titles[kind]}</p>
    {:else if kind === "timer"}
      <div class="duration">
        <label>Часы<input type="number" inputmode="numeric" min="0" max="24" bind:value={hours}></label>
        <label>Минуты<input id="quick-timer" type="number" inputmode="numeric" min="0" max="59" bind:value={minutes}></label>
        <label>Секунды<input type="number" inputmode="numeric" min="0" max="59" bind:value={seconds}></label>
      </div>
      <div class="presets">
        {#each [5,10,15,30] as mins}
          <button type="button" aria-pressed={total === mins*60}
            onclick={() => { hours = seconds = 0; minutes = mins; }}>{mins} мин</button>
        {/each}
      </div>
      {#if total < 1 || total > 86400}<p class="err">От 1 секунды до 24 часов</p>{/if}
    {:else}
      <label>О чём напомнить?
        <input id="note-subject" type="text" maxlength="80" placeholder="Например, забрать заказ" required bind:value={label}>
      </label>
      <label>Повтор
        <SettingSelect label="Повтор" value={repeat} options={[["once", "Один раз"], ["days", "По дням недели"], ["interval", "Через равные интервалы"]]}
          onchange={(next) => {
            repeat = next;
            if (next === "days") {
              if (!repeatDays.length) repeatDays = weekdays.map((_, day) => day);
              time ||= nextHour.slice(11);
            }
          }} />
      </label>
      {#if repeat === "days"}
        <label>Время<input type="time" required bind:value={time}></label>
        <div class="presets weekdays" role="group" aria-label="Дни повтора">
          {#each weekdays as name, day}
            <button type="button" aria-pressed={repeatDays.includes(day)}
              onclick={() => repeatDays = repeatDays.includes(day)
                ? repeatDays.filter((d) => d !== day) : [...repeatDays, day].sort()}>{name}</button>
          {/each}
        </div>
      {:else if repeat === "interval"}
        <div class="appointment">
          <label>Интервал, мин<input type="number" inputmode="decimal" min="1" max="525600" step="any" required bind:value={repeatMinutes}></label>
          <label>До (сегодня, необязательно)<input type="time" bind:value={repeatUntil}></label>
        </div>
      {:else}
        <label>Время напоминания
          <SettingSelect label="Время напоминания" value={relative} options={[[true, "Через"], [false, "Дата и время"]]}
            onchange={(next) => { if (next) relative = true; else useDate(); }} />
        </label>
        {#if relative}
          <label>Минуты<input type="number" inputmode="numeric" id="note-delay" min="1" max="525600" required bind:value={delay}></label>
        {:else}
          <div class="appointment">
            <label>Дата<input type="date" min={today} required bind:value={date}></label>
            <label>Время<input type="time" required bind:value={time}></label>
          </div>
        {/if}
      {/if}
    {/if}

    {#if kind !== "reminder" && !deleting}
      <label>Название<input type="text" maxlength="80" placeholder="Необязательно" bind:value={label}></label>
    {/if}
    {#if error}<p class="err" role="alert">{error}</p>{/if}
    <footer>
      {#if id && !deleting}
        <button type="button" disabled={busy} class="btn ghost danger" aria-label="Удалить"
          onclick={() => { deleting = true; error = ""; }}>{@html icon("trash")}</button>
      {/if}
      <button type="button" class="btn ghost" disabled={busy}
        onclick={() => { if (deleting) { deleting = false; error = ""; } else dialog.close(); }}>Отмена</button>
      <button type="submit" class="btn primary save" disabled={busy || (!deleting && (
        (kind === "timer" && (total < 1 || total > 86400)) || (kind === "reminder" && (!label.trim() || (repeat === "days" && !repeatDays.length)))
      ))}>{deleting ? "Удалить" : id ? "Сохранить" : submitLabels[kind]}</button>
    </footer>
  </form>
</dialog>

<style>
  :global(body:has(dialog.schedule-dialog[open])) {overflow:hidden}
  dialog.schedule-dialog {
    position:fixed;inset:0;margin:auto;padding:0;width:min(410px,calc(100vw - 24px));
    max-width:none;max-height:calc(100dvh - 24px);overflow:auto;overscroll-behavior:contain;
    color:var(--fg);background:var(--card);border:1px solid color-mix(in srgb,var(--fg) 11%,transparent);border-radius:22px;
    box-shadow:0 20px 85px #0008;scrollbar-width:none;
  }
  dialog::backdrop {background:#08080d99;backdrop-filter:blur(8px)}
  form {display:grid;grid-template-columns:minmax(0,1fr);gap:18px;padding:clamp(16px,5.5vw,24px);margin:0}
  header,footer {display:flex;align-items:center;gap:8px;justify-content:space-between}
  header h2 {font-size:21px;line-height:1.35;overflow-wrap:anywhere}
  header span {color:var(--fg2);font-size:13px;font-weight:500;overflow-wrap:anywhere}
  header .close {align-self:flex-start;color:var(--fg2)}
  .btn.ghost {border:0;padding:0 12px}
  .btn {min-height:44px}
  p {margin:0;overflow-wrap:anywhere}
  label {display:grid;gap:7px;min-width:0;font:600 13px/1.5 var(--sans);color:var(--ink2)}
  form input:not([type=range]) {
    background:var(--bg);color:var(--fg);width:100%;min-width:0;min-height:46px;
    font:600 16px/1.3 var(--sans);font-variant-numeric:tabular-nums;padding-inline:12px;
  }
  .duration,.appointment,.presets {display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:10px}
  .duration label {text-align:center}
  .duration input[type=number] {
    min-height:60px;font-size:26px;font-weight:700;text-align:center;padding-inline:4px;
  }
  .duration input {appearance:textfield}
  .duration input::-webkit-inner-spin-button {display:none}
  .presets {grid-template-columns:repeat(4,minmax(0,1fr));gap:6px;margin-top:-8px}
  .weekdays {grid-template-columns:repeat(7,minmax(0,1fr))}
  .presets button {
    background:var(--raise);color:var(--ink2);border:0;border-radius:10px;min-height:40px;padding:0;
    font:600 13px var(--sans);cursor:pointer;
  }
  .presets button:hover {background:var(--raise2)}
  .presets button[aria-pressed=true] {background:var(--acc-soft);color:var(--acc-ink);box-shadow:inset 0 0 0 1px #ff8c4380}
  .appointment {grid-template-columns:minmax(0,1.3fr) minmax(0,1fr)}
  footer {justify-content:flex-end;border-top:1px solid var(--soft-line);padding-top:16px}
  footer .danger {margin-right:auto}
  @media(max-width:390px) {
    .appointment {grid-template-columns:minmax(0,1fr)}
    .presets button {font-size:12px}
    footer {gap:4px}
    footer .btn {padding:0 10px;font-size:13px}
  }
</style>
