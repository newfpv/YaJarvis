<script>
  import { onMount } from "svelte";
  import { api, icon } from "#helpers/core.js";
  import { fitRows } from "#helpers/fitRows.js";
  import { speaker } from "#state/panelState.js";

  const WMO = {
    0: "Ясно", 1: "Преимущественно ясно", 2: "Переменная облачность", 3: "Пасмурно",
    45: "Туман", 48: "Изморозь", 51: "Лёгкая морось", 53: "Морось", 55: "Сильная морось",
    61: "Небольшой дождь", 63: "Дождь", 65: "Сильный дождь",
    71: "Небольшой снег", 73: "Снег", 75: "Сильный снег", 77: "Снежная крупа",
    80: "Ливень", 81: "Сильный ливень", 82: "Очень сильный ливень",
    85: "Снегопад", 86: "Сильный снегопад", 95: "Гроза", 96: "Гроза с градом", 99: "Сильная гроза",
  };

  const REFRESH = 15 * 60_000;
  const RETRY = 60_000;

  let data = $state.raw(null);
  let loading = $state(false);
  let error = $state("");
  let nextLoad = 0;
  let loadedCity = "";

  async function load(fresh = false) {
    if (loading) return;
    loading = true;
    loadedCity = $speaker?.settings?.city || "";
    try {
      data = await api("GET", `/api/panel/weather${fresh ? "?fresh=true" : ""}`);
      error = "";
      nextLoad = Date.now() + REFRESH;
    } catch (e) {
      error = e.message;
      nextLoad = Date.now() + RETRY;
    } finally {
      loading = false;
    }
  }

  // Опрос главной идёт каждые две секунды, а прогноз меняется редко.
  export function refresh() {
    if (document.hidden || loading) return;
    if (Date.now() >= nextLoad || loadedCity !== ($speaker?.settings?.city || "")) void load(false);
  }

  onMount(() => { void load(false); });

  const degrees = (value) => (value == null ? "—" : `${Math.round(value)}°`.replace("-", "−"));

  const dayName = (iso, idx) => {
    if (idx === 0) return "Сегодня";
    if (idx === 1) return "Завтра";
    try {
      return new Intl.DateTimeFormat("ru-RU", { weekday: "short", day: "numeric" }).format(new Date(iso + "T12:00:00"));
    } catch { return iso; }
  };

  let temp = $derived(degrees(data?.current?.temperature_2m));
  let feelsVal = $derived(data?.current?.apparent_temperature != null ? degrees(data.current.apparent_temperature) : "");
  let feels = $derived(feelsVal ? `Ощущается как ${feelsVal}` : "");
  let desc = $derived(WMO[data?.current?.weather_code] || "Погода");
  let wind = $derived(data?.current?.wind_speed_10m != null ? `${Math.round(data.current.wind_speed_10m)} м/с` : "");
  let hum = $derived(data?.current?.relative_humidity_2m != null ? `${Math.round(data.current.relative_humidity_2m)}%` : "");

  let hourlySlots = $derived.by(() => {
    const times = data?.hourly?.time || [];
    const temps = data?.hourly?.temperature_2m || [];
    const probs = data?.hourly?.precipitation_probability || [];
    if (!times.length) return [];
    const nowIso = data?.current?.time || "";
    let start = nowIso ? times.findIndex((t) => t >= nowIso) : 0;
    if (start < 0) start = 0;
    const out = [];
    for (let i = start + 1; i < times.length && out.length < 6; i += 3) {
      const hh = String(times[i] || "").slice(11, 16);
      out.push({
        time: hh || `+${out.length * 3}ч`,
        temp: degrees(temps[i]),
        prob: probs[i] != null && probs[i] > 0 ? `${Math.round(probs[i])}%` : "",
      });
    }
    return out;
  });

  let days = $derived.by(() => {
    const t = data?.daily?.time || [];
    const mx = data?.daily?.temperature_2m_max || [];
    const mn = data?.daily?.temperature_2m_min || [];
    const wc = data?.daily?.weather_code || [];
    const pr = data?.daily?.precipitation_probability_max || [];
    return t.slice(0, 7).map((d, i) => ({
      name: dayName(d, i),
      max: degrees(mx[i]),
      min: degrees(mn[i]),
      desc: WMO[wc[i]] || "",
      prob: pr[i] != null && pr[i] >= 15 ? `${Math.round(pr[i])}%` : "",
    }));
  });
</script>

<section class="card hw-w hw-weather" aria-label="Погода">
  <div class="card-head">
    <h2 title={data?.city}>{@html icon("cloud")}<span class="hw-tl">{data?.city || "Погода"}</span></h2>
    <button type="button" class="ib hw-refresh" disabled={loading} onclick={() => load(true)} aria-label="Обновить погоду">
      {@html icon("refresh")}
    </button>
  </div>
  {#if loading && !data}
    <p class="muted">Загружаю погоду…</p>
  {:else if error && !data}
    <p class="err">{error}</p>
  {:else if data && !data.configured}
    <p class="muted">Укажите город в <a class="lnk" href="/speaker#system">настройках колонки</a>, чтобы видеть погоду.</p>
  {:else if data}
    <div class="hw-w-now">
      <b>{temp}</b>
      <div class="hw-w-meta">
        <span>{desc}</span>
        <small class="hw-w-inline-sub">{[feels, wind && `ветер ${wind}`, hum && `влажность ${hum}`].filter(Boolean).join(" · ")}</small>
        {#if feelsVal}<small class="hw-w-short-sub">ощущается {feelsVal}</small>{/if}
      </div>
    </div>

    <div class="hw-w-stats">
      {#if feelsVal}<div class="hw-w-stat"><small>Ощущается</small><b>{feelsVal}</b></div>{/if}
      {#if wind}<div class="hw-w-stat"><small>Ветер</small><b>{wind}</b></div>{/if}
      {#if hum}<div class="hw-w-stat"><small>Влажность</small><b>{hum}</b></div>{/if}
    </div>

    {#if hourlySlots.length}
      <div class="hw-w-hourly">
        {#each hourlySlots as h (h.time)}
          <div class="hw-w-hr">
            <small>{h.time}</small>
            <b>{h.temp}</b>
            {#if h.prob}<span class="hw-w-prob">{h.prob}</span>{/if}
          </div>
        {/each}
      </div>
    {/if}

    {#if days.length}
      <div class="hw-w-days" use:fitRows>
        {#each days as d, i (d.name + i)}
          <div class="hw-w-day">
            <span>{d.name}</span>
            <small title={d.desc}>{d.desc}{#if d.prob}{' · '}{d.prob}{/if}</small>
            <b>{d.min} / {d.max}</b>
          </div>
        {/each}
      </div>
    {/if}
  {/if}
</section>

<style>
  .hw-weather { container-type: size; }
  .hw-w-now { display: flex; align-items: center; gap: clamp(8px, 4cqi, 18px); flex: none; min-width: 0; }
  .hw-w-now b {
    font-size: clamp(28px, min(15cqi, 17cqh), 54px); line-height: 1; font-weight: 800;
    letter-spacing: -.03em; font-variant-numeric: tabular-nums; flex: none;
  }
  .hw-w-meta { display: grid; gap: 2px; min-width: 0; }
  .hw-w-meta span { font-size: clamp(13px, 4.6cqi, 17px); line-height: 1.25; font-weight: 650; }
  .hw-w-meta small { font-size: clamp(11.5px, 3.4cqi, 13px); color: var(--fg2); line-height: 1.35; }
  .hw-w-short-sub { display: none; }

  .hw-w-stats { display: none; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 6px; flex: none; }
  .hw-w-stat { display: grid; gap: 1px; padding: 5px 9px; border-radius: 10px; background: var(--raise); border: 1px solid var(--soft-line); min-width: 0; }
  .hw-w-stat small { font-size: 11px; color: var(--fg2); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .hw-w-stat b { font-size: 13.5px; font-weight: 700; font-variant-numeric: tabular-nums; white-space: nowrap; }

  .hw-w-hourly {
    display: none; grid-template-columns: repeat(6, minmax(0, 1fr)); gap: 5px;
    padding-top: 8px; border-top: 1px solid var(--soft-line); flex: none;
  }
  .hw-w-hr { display: grid; justify-items: center; align-content: start; gap: 2px; padding: 5px 3px; border-radius: 9px; background: var(--raise); }
  .hw-w-hr small { font-size: 10.5px; color: var(--fg2); font-variant-numeric: tabular-nums; }
  .hw-w-hr b { font-size: 13px; font-weight: 700; font-variant-numeric: tabular-nums; }
  .hw-w-prob { font-size: 10px; color: var(--acc-ink); font-weight: 600; }

  /* Дни: сколько строк помещается целиком, столько и видно */
  .hw-w-days {
    --row-min: 24px;
    display: grid; grid-template-columns: minmax(0, 1fr); grid-auto-rows: var(--row, 24px); align-content: start;
    padding-top: 6px; scroll-padding-top: 6px; border-top: 1px solid var(--soft-line);
    flex: 1; min-height: 0; overflow-y: auto; scrollbar-width: none; scroll-snap-type: y mandatory;
  }
  .hw-w-days::-webkit-scrollbar { display: none; }
  .hw-w-day {
    scroll-snap-align: start;
    display: grid; grid-template-columns: minmax(62px, auto) minmax(0, 1fr) auto; gap: 8px; align-items: center;
    font-size: clamp(12px, 3.5cqi, 13.5px); line-height: 1.3; min-width: 0;
  }
  .hw-w-day span { font-weight: 550; white-space: nowrap; }
  .hw-w-day span::first-letter { text-transform: uppercase; }
  .hw-w-day span { display: inline-block; }
  .hw-w-day small { font-size: 12px; color: var(--fg2); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .hw-w-day b { font-weight: 650; font-variant-numeric: tabular-nums; white-space: nowrap; }

  @container (max-width: 250px) {
    .hw-w-inline-sub { display: none; }
    .hw-w-short-sub { display: block; }
    .hw-w-day { grid-template-columns: minmax(0, 1fr) auto; }
    .hw-w-day small { display: none; }
    .hw-w-hourly { grid-template-columns: repeat(4, minmax(0, 1fr)); }
    .hw-w-hr:nth-child(n+5) { display: none; }
  }
  /* Низкий виджет: погода сейчас и три показателя, а в узком — ближайшие дни */
  @container (max-height: 160px) and (min-width: 251px) {
    .hw-w-days { display: none; }
    .hw-w-stats { display: grid; }
    .hw-w-inline-sub { display: none; }
  }
  @container (max-height: 132px) {
    .hw-w-days, .hw-w-stats { display: none; }
    .hw-w-now { flex: 1; }
    .hw-w-inline-sub { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  }
  @container (max-height: 132px) and (min-width: 251px) {
    .hw-w-inline-sub { display: block; }
  }
  @container (min-height: 330px) {
    .hw-w-hourly { display: grid; }
  }
  @container (min-height: 420px) and (min-width: 251px) {
    .hw-w-stats { display: grid; }
    .hw-w-inline-sub { display: none; }
  }
</style>
