<script module>
  const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
</script>

<script>
  import { onMount } from "svelte";
  import { api, plural, upload } from "#helpers/core.js";
  import { trackDraft } from "#helpers/drafts.js";
  import { validateWakePhrase } from "#helpers/wake-phrase.js";
  import { PROFILES, loadWakeProfiles, recordWakeSample, selectWakeProfile } from "#helpers/wake-training.js";
  import { S, profileWakeWords, reload } from "#state/panelState.js";
  import CheckWord from "./CheckWord.svelte";
  import Go from "./Go.svelte";
  import MicOff from "./MicOff.svelte";
  import Points from "./Points.svelte";
  import Say from "./Say.svelte";
  import { micSwitch } from "./mic.svelte.js";
  import { PHRASES, ROUNDS, SAMPLES, WORDS, badSamples, roundAt } from "./guide.js";

  let { onback, onbetter } = $props();
  const controller = new AbortController();
  const { signal } = controller;
  const mic = micSwitch();

  let typed = $state("");
  let typeError = $state("");
  let word = $state("");
  let samples = $state.raw([]);
  // Записи, которые колонка не приняла: переписываем только их.
  let redo = $state.raw([]);
  let cue = $state("");
  let error = $state("");
  let training = $state(false);
  let profile = $state.raw(null);
  let heard = $state(false);
  let enabling = $state(false);
  let enabled = $state(false);
  let saved = $state.raw([]);

  let at = $derived(redo[0] ?? samples.length);
  let round = $derived(redo.length ? null : roundAt(samples.length));
  let line = $derived(at < WORDS ? word : PHRASES[at - WORDS]);
  let current = $derived.by(() => {
    if (enabled) return "";
    if (!word) return "word";
    if (!profile && at < WORDS) return "say";
    if (!profile && at < SAMPLES) return "talk";
    return heard ? "enable" : "check";
  });
  let points = $derived([
    { id: "word", title: "Напишите слово", done: `Слово «${word}»` },
    { id: "say", title: word ? `Скажите «${word}» 10\u00a0раз` : "Скажите его 10\u00a0раз", done: "Слово записано" },
    { id: "talk", title: "Скажите три обычные фразы", done: "Обычные фразы записаны" },
    { id: "check", title: "Проверьте", done: "Колонка узнаёт слово" },
    { id: "enable", title: "Включите", done: "Слово включено" },
  ]);
  let keepsJarvis = $derived((S?.profiles || []).some((p) => profileWakeWords(p).includes("jarvis")));

  onMount(() => {
    loadWakeProfiles(signal).then((data) => {
      saved = data.profiles.filter((p) => p.id && p.id !== data.selected).slice(0, 3);
    }).catch(() => {});
    // Записи живут только в этой вкладке, пока колонка не выучит слово.
    const untrack = trackDraft(() => samples.length > 0);
    return () => {
      untrack();
      controller.abort();
    };
  });

  function choose(event) {
    event.preventDefault();
    const check = validateWakePhrase(typed);
    typeError = check.error;
    if (check.ok) word = check.value;
  }

  function useSaved(known) {
    word = known.phrase;
    profile = known;
  }

  async function record() {
    if (cue || !(round || redo.length)) return;
    const turn = redo.length ? redo : Array.from({ length: round.to - at }, (_, i) => at + i);
    error = "";
    try {
      for (const i of turn) {
        cue = "ready";
        const pcm = await recordWakeSample(signal, 900, () => { cue = "say"; });
        signal.throwIfAborted();
        cue = "ok";
        await pause(450);
        const next = samples.slice();
        next[i] = pcm;
        samples = next;
        redo = redo.filter((n) => n !== i);
      }
    } catch (failure) {
      if (!signal.aborted) error = failure.message;
    } finally {
      cue = "";
    }
    if (!error && !signal.aborted && samples.length === SAMPLES) void train();
  }

  async function train() {
    training = true;
    error = "";
    try {
      const result = await upload("POST", "/api/train/wake/train?phrase=" + encodeURIComponent(word), new Blob(samples));
      if (signal.aborted) return;
      profile = result.profile;
      samples = [];
    } catch (failure) {
      if (signal.aborted) return;
      redo = badSamples(failure.message);
      error = failure.message.replace(/\s*Ещё не подошли:.*$/iu, "");
    } finally {
      training = false;
    }
  }

  async function startOver() {
    // Модель, которую колонка не узнаёт, сделана здесь же и никому не нужна.
    const old = profile;
    profile = null;
    heard = false;
    samples = [];
    redo = [];
    error = "";
    if (old && !saved.includes(old)) await api("DELETE", PROFILES + "/" + encodeURIComponent(old.id)).catch(() => {});
  }

  async function enable() {
    enabling = true;
    error = "";
    try {
      await selectWakeProfile(profile.id);
      await reload();
      enabled = true;
    } catch (failure) {
      if (!signal.aborted) error = failure.message;
    } finally {
      enabling = false;
    }
  }

  function back() {
    if (current === "say" && !samples.length && !cue) word = "";
    else onback();
  }
</script>

<Points title="Своё слово" {points} {current} onback={back}>
  {#snippet children(id)}
    {#if id === "word"}
      <p>Как будете звать колонку? Лучше слово из двух-трёх слогов: его труднее спутать с разговором.</p>
      <form id="guide-word" onsubmit={choose} novalidate>
        <input class="field" type="text" maxlength="48" autocomplete="off" placeholder="Например, Пятница" aria-label="Слово" aria-invalid={Boolean(typeError)}
          bind:value={typed} oninput={() => { typeError = ""; }}>
      </form>
      {#if typeError}<p class="oops" role="alert">{typeError}</p>{/if}
      <Go type="submit" form="guide-word">Дальше</Go>
      {#each saved as known (known.id)}
        <button class="quiet" type="button" onclick={() => useSaved(known)}>Уже записано: «{known.phrase}». Проверить и включить</button>
      {/each}
    {:else if id === "say" || id === "talk"}
      {#if cue}
        <Say {cue} text={line} />
      {:else if mic.off}
        <MicOff />
      {:else if redo.length > 3}
        <p class="oops" role="alert">Колонка вас почти не слышит.</p>
        <p><b>Подойдите к ней ближе и говорите громче.</b> Запишем слово заново, {redo.length} {plural(redo.length, "раз", "раза", "раз")}. Если не поможет, прибавьте «Общее усиление микрофона» в разделе «Микрофоны».</p>
        <Go onclick={record}>Записать заново</Go>
      {:else if redo.length}
        <p class="oops" role="alert">{error}</p>
        <p>Остальные записи подошли. Скажите «{line}» ещё {redo.length} {plural(redo.length, "раз", "раза", "раз")}.</p>
        <Go onclick={record}>Записать ещё раз</Go>
      {:else}
        {#if id === "say"}
          <p><b>{round.title}.</b> Нажмите кнопку и каждый раз, когда загорится «Говорите», скажите «{word}». Слушает колонка, а не телефон.</p>
        {:else}
          <p>Они нужны, чтобы колонка не путала разговор со своим именем. Нажмите кнопку и читайте вслух то, что появится.</p>
        {/if}
        {#if error}<p class="oops" role="alert">{error}</p>{/if}
        <Go onclick={record}>{samples.length ? "Продолжить" : "Начать запись"}</Go>
      {/if}
      <div class="dots" aria-label={`Записано ${Math.min(samples.length, id === "say" ? WORDS : SAMPLES) - (id === "say" ? 0 : WORDS)} из ${id === "say" ? WORDS : SAMPLES - WORDS}`} role="img">
        {#each ROUNDS.filter((r) => (r.to <= WORDS) === (id === "say")) as r (r.from)}
          <span>{#each { length: r.to - r.from } as _, i (i)}<i class:on={r.from + i < samples.length && !redo.includes(r.from + i)} class:now={cue && r.from + i === at}></i>{/each}</span>
        {/each}
      </div>
    {:else if id === "check"}
      {#if profile}
        <CheckWord {profile} onheard={() => { heard = true; }} onredo={startOver} />
      {:else if training}
        <p role="status">Учу слово «{word}». Это займёт меньше минуты.</p>
        <div class="busy" aria-hidden="true"></div>
      {:else}
        <p class="oops" role="alert">{error}</p>
        <Go onclick={startOver}>Записать заново</Go>
        <button class="quiet" type="button" onclick={train}>Попробовать с этими же записями</button>
      {/if}
    {:else if id === "enable"}
      <p>Колонка узнала «{profile.phrase}». Осталось включить.</p>
      {#if error}<p class="oops" role="alert">{error}</p>{/if}
      <Go disabled={enabling} onclick={enable}>{enabling ? "Включаю…" : `Включить «${profile.phrase}»`}</Go>
    {/if}
  {/snippet}
</Points>

{#if enabled}
  <div class="finish" role="status">
    <h2>Готово. Скажите «{profile.phrase}»</h2>
    <p>Колонка откликается на новое слово.{keepsJarvis ? " «Джарвис» тоже работает." : ""} Если иногда не слышит, дайте ей поучиться на обычной жизни.</p>
    <Go onclick={onbetter}>Научить слышать лучше</Go>
    <button class="quiet" type="button" onclick={onback}>Закончить</button>
  </div>
{/if}

<style>
  :global(#view) input.field.field.field { width: 100%; min-height: 58px; padding: 0 18px; border-radius: 16px; font-size: 20px; }
  .dots { display: flex; flex-wrap: wrap; justify-content: center; gap: 14px; }
  .dots span { display: flex; gap: 6px; }
  i { width: 14px; height: 14px; border-radius: 50%; background: var(--raise2); transition: background-color .2s; }
  i.on { background: var(--ok); }
  i.now { background: var(--acc); }
  .busy { height: 6px; border-radius: 6px; background: linear-gradient(90deg, var(--raise2) 30%, var(--acc) 50%, var(--raise2) 70%) 0 / 300% 100%; animation: busy 1.4s linear infinite; }
  @keyframes busy { from { background-position: 100% 0; } to { background-position: 0 0; } }
  @media (prefers-reduced-motion: reduce) { .busy { animation: none; } }
</style>
