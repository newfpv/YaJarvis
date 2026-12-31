<script>
  // Мастер «Подобрать слух»: несколько попыток «Джарвис» из разных мест, совет колонки и «Применить».
  // Попытки живут только в этой вкладке; сохраняется лишь то, что человек применил сам.
  import { onMount } from "svelte";
  import { api } from "#helpers/core.js";
  import {
    PROBE, addAttempt, adviceChanges, appliedMessage, attemptLine, attemptsLeft, conditionsNote, gainChanged, keepAttempts,
    probeBody,
  } from "#helpers/hearing.js";

  let { settings, save, pending } = $props();

  const controller = new AbortController();
  onMount(() => () => controller.abort());

  let open = $state(false);
  let listening = $state(false);
  let attempts = $state.raw([]);
  let advice = $state.raw(null);
  let error = $state("");
  let note = $state("");
  // Общее усиление, при котором записаны попытки.
  let measuredGain = $state(null);
  let changes = $derived(adviceChanges(advice, settings));
  let left = $derived(attemptsLeft(attempts.length));
  let saving = $derived(pending.has("wake_sensitivity") || pending.has("mic_gain_db"));

  function reset() {
    attempts = [];
    advice = null;
    error = "";
    note = "";
    measuredGain = null;
  }

  // Усиление сдвинули после замеров: попытки и совет уже не про то.
  $effect(() => {
    if (gainChanged(measuredGain, settings)) {
      reset();
      note = "Усиление поменялось: повторите попытки, чтобы проверить слух заново.";
    }
  });

  function close() {
    reset();
    open = false;
  }

  async function listen() {
    if (listening) return;
    listening = true;
    error = "";
    note = "";
    const gain = settings.mic_gain_db ?? 0;
    try {
      const res = await api("POST", PROBE, probeBody(attempts), { signal: controller.signal });
      attempts = addAttempt(attempts, res.attempt, res.wakes_from);
      advice = res.advice ?? null;
      measuredGain = gain;
    } catch (e) {
      if (!controller.signal.aborted) error = e.message;
    } finally {
      listening = false;
    }
  }

  async function apply() {
    const next = changes;
    if (!next || saving) return;
    const before = { wake_sensitivity: settings.wake_sensitivity, mic_gain_db: settings.mic_gain_db ?? 0 };
    await save("wake_sensitivity", () => next, () => appliedMessage(next, before));
    // Колонка отказала: совет остаётся, можно нажать ещё раз.
    if (adviceChanges(advice, settings)) return;
    if (!keepAttempts(next)) {
      reset();
      note = "Усиление поменялось: повторите попытки, чтобы проверить слух заново.";
    }
  }
</script>

<div class="f">
  <label for="hearing-wizard">Подобрать слух</label>
  {#if !open}
    <button id="hearing-wizard" type="button" class="btn" onclick={() => open = true}>Подобрать слух</button>
    <small>Колонка послушает, как вы зовёте её из разных мест, и подскажет чувствительность и общее усиление.</small>
  {:else}
    <small>
      Встаньте там, откуда обычно зовёте, нажмите «Слушать» и в течение трёх секунд скажите «Джарвис» обычным голосом.
      Повторите 3–5 раз из разных мест. Музыку на это время выключите: совет подобран для тихой комнаты.
      {conditionsNote(settings)}
      Сейчас: чувствительность {settings.wake_sensitivity ?? 5}, общее усиление +{settings.mic_gain_db ?? 0} дБ.
    </small>
    <div class="row">
      <button id="hearing-wizard" type="button" class="btn primary" disabled={listening} onclick={listen}>
        {listening ? "Слушаю…" : "Слушать"}
      </button>
      {#if attempts.length}
        <button type="button" class="btn ghost" disabled={listening} onclick={reset}>Начать заново</button>
      {/if}
      <button type="button" class="btn ghost" disabled={listening} onclick={close}>Закрыть</button>
    </div>
    {#if error}<p class="err" role="alert">{error}</p>{/if}
    {#if note}<p class="note">{note}</p>{/if}
    {#if attempts.length}
      <ol class="note attempts">
        {#each attempts as attempt, i (i)}
          <li>{attemptLine(i, attempt, attempt.wakes_from)}</li>
        {/each}
      </ol>
    {/if}
    {#if left}
      <p class="note">{left}</p>
    {:else if advice}
      <p class="note" aria-live="polite"><b>{advice.text}</b></p>
      {#if changes}
        <div class="row">
          <button type="button" class="btn primary" disabled={saving || listening} onclick={apply}>Применить</button>
        </div>
      {:else if advice.kind === "ok"}
        <p class="note">Сейчас так и стоит, менять ничего не нужно.</p>
      {/if}
    {/if}
  {/if}
</div>

<style>
  .attempts {margin:0; padding-left:20px}
</style>
