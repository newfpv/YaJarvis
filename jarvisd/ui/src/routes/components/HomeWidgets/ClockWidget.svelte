<script>
  import { onMount } from "svelte";
  import { icon } from "#helpers/core.js";
  import { dayShare, weekNumber, zonedDate, zoneOffset } from "#helpers/clock.js";
  import { speaker } from "#state/panelState.js";

  let now = $state(new Date());
  let tz = $derived($speaker?.settings?.timezone || "");
  let city = $derived($speaker?.settings?.city || "");
  let dnd = $derived(Boolean($speaker?.settings?.dnd_now));
  let night = $derived(Boolean($speaker?.settings?.night_now));

  onMount(() => {
    const id = setInterval(() => { now = new Date(); }, 1000);
    return () => clearInterval(id);
  });

  function formatWithTz(options) {
    try {
      return new Intl.DateTimeFormat("ru-RU", tz ? { ...options, timeZone: tz } : options).format(now);
    } catch {
      return new Intl.DateTimeFormat("ru-RU", options).format(now);
    }
  }

  // Число, неделя и доля дня — по часам колонки, а не браузера.
  let local = $derived(zonedDate(now, tz));
  let two = (value) => String(value).padStart(2, "0");
  let hm = $derived(`${two(local.getUTCHours())}:${two(local.getUTCMinutes())}`);
  let sec = $derived(two(local.getUTCSeconds()));
  let weekday = $derived(formatWithTz({ weekday: "long" }));
  let dayMonth = $derived(formatWithTz({ day: "numeric", month: "long" }));
  let year = $derived(local.getUTCFullYear());
  let dayProgress = $derived(dayShare(local));
  let uptimeLabel = $derived.by(() => {
    const s = Number($speaker?.sys?.uptime_s || 0);
    if (!s) return "—";
    const d = Math.floor(s / 86400);
    const h = Math.floor((s % 86400) / 3600);
    const m = Math.floor((s % 3600) / 60);
    if (d > 0) return `${d} д ${h} ч`;
    return h > 0 ? `${h} ч ${m} мин` : `${m} мин`;
  });
</script>

<section class="card hw-w hw-clock" aria-label="Часы">
  <div class="card-head">
    <h2>{@html icon("clock")}<span class="hw-tl">Часы</span></h2>
    <div class="hw-badges">
      {#if dnd}<span class="badge acc">Не беспокоить</span>
      {:else if night}<span class="badge">Ночной режим</span>
      {:else if city}<span class="badge">{city}</span>{/if}
    </div>
  </div>
  <div class="hw-clock-center">
    <div class="hw-time"><b>{hm}</b><span>{sec}</span></div>
    <div class="hw-date"><b>{weekday}</b><span>{dayMonth}<i>&nbsp;{year}</i></span></div>
  </div>
  <div class="hw-clock-stats">
    <div class="hw-cstat"><small>Неделя</small><b>{weekNumber(local)}</b></div>
    <div class="hw-cstat"><small>Пояс</small><b>{zoneOffset(now, tz)}</b></div>
    <div class="hw-cstat"><small>В работе</small><b>{uptimeLabel}</b></div>
  </div>
  <div class="hw-day-prog">
    <div class="hw-day-prog-top"><small>День прошёл</small><small>{dayProgress}%</small></div>
    <progress class="bar" value={dayProgress} max="100" aria-label="Какая часть дня прошла"></progress>
  </div>
</section>

<style>
  .hw-clock { container-type: size; }
  .hw-badges { display: flex; flex: 0 1 auto; min-width: 0; }
  .hw-badges .badge { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .hw-clock-center {
    flex: 1; min-height: 0; min-width: 0;
    display: flex; flex-direction: column; justify-content: center; gap: clamp(6px, 3cqh, 12px);
  }
  .hw-time { display: flex; align-items: baseline; gap: 6px; font-variant-numeric: tabular-nums; white-space: nowrap; }
  .hw-time b { font-size: clamp(26px, min(21cqi, 29cqh), 82px); line-height: 1; font-weight: 800; letter-spacing: -.035em; }
  .hw-time span { font-size: clamp(13px, min(8cqi, 12cqh), 30px); line-height: 1; color: var(--fg3); font-weight: 650; }
  .hw-date { display: flex; flex-wrap: wrap; gap: 1px 7px; font-size: clamp(12px, min(5cqi, 6.5cqh), 17px); color: var(--fg2); line-height: 1.3; }
  .hw-date b::first-letter { text-transform: uppercase; }
  .hw-date b { display: inline-block; color: var(--fg); font-weight: 650; white-space: nowrap; }
  .hw-date span { white-space: nowrap; }
  .hw-date i { font-style: normal; }

  .hw-clock-stats { display: none; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 8px; flex: none; }
  .hw-cstat { display: grid; gap: 2px; padding: 8px 10px; border-radius: 12px; background: var(--raise); border: 1px solid var(--soft-line); min-width: 0; }
  .hw-cstat small { font-size: 11px; color: var(--fg2); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .hw-cstat b { font-size: 13px; font-weight: 700; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }

  .hw-day-prog { display: none; gap: 6px; padding-top: 10px; border-top: 1px solid var(--soft-line); flex: none; }
  .hw-day-prog-top { display: flex; justify-content: space-between; gap: 8px; font-size: 12px; color: var(--fg2); font-variant-numeric: tabular-nums; }
  .hw-day-prog progress.bar { width: 100%; height: 6px; }

  @container (max-width: 240px) {
    .hw-badges, .hw-date i { display: none; }
  }
  @container (min-height: 185px) {
    .hw-clock-center { align-items: center; text-align: center; }
    .hw-date { justify-content: center; }
    .hw-day-prog { display: grid; }
  }
  @container (min-height: 290px) and (min-width: 230px) {
    .hw-clock-stats { display: grid; }
  }
</style>
