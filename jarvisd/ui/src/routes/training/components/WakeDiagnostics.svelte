<script>
  import { onMount } from "svelte";
  import { api, toast } from "#helpers/core.js";
  import {
    applyDiagnosticsRefresh,
    applyDiagnosticsSaved,
    isDiagnosticsDirty,
    rollbackDiagnostics,
  } from "#helpers/wake-diagnostics.js";

  const url = "/api/train/wake/diagnostics";
  const conditions = { quiet: "Без воспроизведения", music: "Музыка", reply: "Ответ колонки" };
  const time = new Intl.DateTimeFormat("ru", { timeStyle: "medium" });
  const levels = Array.from({ length: 10 }, (_, index) => index + 1);
  const controller = new AbortController();
  const { signal } = controller;
  let data = $state.raw(null);
  let music = $state(0);
  let reply = $state(0);
  let error = $state("");
  let saving = $state(false);
  let dirty = $derived(isDiagnosticsDirty(data, music, reply));
  let loading = false;
  let saveVersion = 0;

  onMount(() => {
    void refresh();
    const timer = setInterval(refresh, 4000);
    return () => {
      clearInterval(timer);
      controller.abort();
    };
  });

  async function refresh() {
    if (loading || saving) return;
    loading = true;
    const version = saveVersion;
    try {
      const current = await api("GET", url, undefined, { signal });
      const next = applyDiagnosticsRefresh({ data, music, reply, error, saveVersion }, current, version);
      data = next.data;
      music = next.music;
      reply = next.reply;
      error = next.error;
    } catch (failure) {
      if (!signal.aborted && version === saveVersion) error = failure.message;
    } finally {
      loading = false;
    }
  }

  // Чувствительность сохраняется сразу при выборе, без отдельной кнопки.
  async function save() {
    if (!dirty || saving) return;
    saving = true;
    saveVersion++;
    let failed = false;
    try {
      const saved = await api("PUT", url, { music, reply }, { signal });
      const next = applyDiagnosticsSaved({ data, music, reply, error, saveVersion }, saved);
      data = next.data;
      music = next.music;
      reply = next.reply;
      error = next.error;
    } catch (failure) {
      if (!signal.aborted) {
        failed = true;
        const rolled = rollbackDiagnostics({ data, music, reply, error, saveVersion });
        music = rolled.music;
        reply = rolled.reply;
        toast(failure.message, true);
      }
    } finally {
      saving = false;
    }
    if (failed && !signal.aborted) void refresh();
  }
</script>

<section class="sec">
  <div class="sec-h">
    <h2>Чувствительность «Джарвис»</h2>
    <p>Чем выше число, тем легче активировать колонку. Общая — в разделе <a href="/speaker#wake">Микрофоны</a>.</p>
  </div>
  <div class="sec-b">
    {#if error}<p class="err">{error}</p>{/if}
    {#if data}
      <div class="f">
        <label for="wake-music">Во время музыки</label>
        <select id="wake-music" bind:value={music} disabled={saving} onchange={save}>
          <option value={0}>Общая ({data.base})</option>
          {#each levels as level (level)}<option value={level}>{level}</option>{/each}
        </select>
      </div>
      <div class="f">
        <label for="wake-reply">Во время ответа</label>
        <select id="wake-reply" bind:value={reply} disabled={saving} onchange={save}>
          <option value={0}>Общая ({data.base})</option>
          {#each levels as level (level)}<option value={level}>{level}</option>{/each}
        </select>
        <small>Во время диалога действует минимальный порог 0,88 для защиты от эха.</small>
      </div>
    {:else if !error}
      <p class="muted">Загружаю…</p>
    {/if}
  </div>
</section>

{#if data}
  <section class="sec">
    <div class="sec-h">
      <h2>Пики ниже порога</h2>
      <p>Оценки от 80% порога, после которых детектор не сработал. Хранятся до перезапуска.</p>
    </div>
    <div class="sec-b">
      {#each data.peaks as peak (peak.at_ms)}
        <div class="f">
          <label for={"peak-" + peak.at_ms}>{time.format(peak.at_ms)} · {conditions[peak.condition]}</label>
          <span id={"peak-" + peak.at_ms} class="ctl peak">{peak.prob.toFixed(3)} / {peak.threshold.toFixed(3)}</span>
          <small>{peak.bnr ? "Канал BNR" : "Основной канал"} · оценка / порог</small>
        </div>
      {:else}
        <p class="muted">Пока нет пиков. Произнесите «Джарвис» с обычного расстояния с музыкой и без неё.</p>
      {/each}
    </div>
  </section>
{/if}

<style>
  .peak { font: 13px/1 var(--mono); color: var(--fg2); }
</style>
