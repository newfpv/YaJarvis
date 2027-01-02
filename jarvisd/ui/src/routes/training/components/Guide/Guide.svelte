<script>
  // Вход в плагин: две большие кнопки, дальше человека ведут по пунктам.
  import { goto } from "$app/navigation";
  import { onMount, untrack } from "svelte";
  import { api, icon } from "#helpers/core.js";
  import { selectWakeProfile } from "#helpers/wake-training.js";
  import { reload } from "#state/panelState.js";
  import { recordsUrl } from "../TrainingRecords/records.js";
  import Better from "./Better.svelte";
  import Go from "./Go.svelte";
  import OwnWord from "./OwnWord.svelte";

  let { path, phrase, profileId } = $props();
  let data = $state.raw(null);
  let error = $state("");
  let loading = $state(false);
  let restoring = $state(false);
  let refined = $state(false);
  let asked = false;
  let active = true;

  // Адрес без уточнения: сбор уже идёт — человек вернулся продолжить, иначе пришёл впервые.
  // Решаем один раз: остановка сбора посреди пути не должна выкидывать к двум кнопкам.
  let first = $state("");
  let view = $derived(path || first);

  onMount(() => () => { active = false; });
  $effect(() => {
    void profileId;
    untrack(() => { data = null; void refresh(); });
  });

  async function refresh(force = false) {
    if (loading) { asked = true; return; }
    loading = true;
    const id = profileId;
    try {
      const next = await api("GET", recordsUrl + "?profile_id=" + encodeURIComponent(id) + (force ? "&refresh=1" : ""));
      if (active && id === profileId) { data = next; error = ""; first ||= next.mode ? "better" : "choose"; }
    } catch (failure) {
      if (active && id === profileId) { error = failure.message; first ||= "choose"; }
    } finally {
      loading = false;
      if (asked && active) { asked = false; await refresh(force); }
    }
  }

  const open = (name) => goto("#" + name);

  async function restoreJarvis() {
    restoring = true;
    try { await selectWakeProfile(""); await reload(); }
    catch (failure) { error = failure.message; }
    finally { restoring = false; }
  }
</script>

<div class="guide" data-guide={view}>
  {#if view === "choose"}
    <h1>Что хотите сделать?</h1>
    <div class="picks">
      <button class="pick" type="button" onclick={() => open("better")}>
        <span class="pic">{@html icon("mic")}</span>
        <b>Чтобы «{phrase}» откликался лучше</b>
        <span>Колонка несколько дней собирает записи, вы их разбираете{profileId ? ", и она доучивается" : " и отправляете нам"}.</span>
      </button>
      <button class="pick" type="button" onclick={() => open("word")}>
        <span class="pic">{@html icon("plus")}</span>
        <b>Добавить своё слово</b>
        <span>Например, «Пятница». Займёт около трёх минут.</span>
      </button>
    </div>
    {#if profileId}
      <p class="now">Сейчас слово колонки: «{phrase}».
        <button class="text" type="button" disabled={restoring} onclick={restoreJarvis}>Вернуть «Джарвис»</button></p>
    {/if}
    {#if error}<p class="err" role="alert">{error}</p>{/if}
    <a class="all" href="#all">Все настройки плагина</a>
  {:else if view === "word"}
    <OwnWord onback={() => open("choose")} onbetter={() => open("better")} />
  {:else if view === "better" && refined}
    <div class="finish" role="status">
      <h2>Готово, новая модель включена</h2>
      <p>Если «{phrase}» станет откликаться хуже, прежнюю модель можно выбрать во всех настройках плагина.</p>
      <Go onclick={() => { refined = false; open("choose"); }}>Закончить</Go>
    </div>
  {:else if view === "better" && data}
    {#key profileId}
      <Better {phrase} {profileId} {data} {refresh} onback={() => open("choose")} onrefined={() => { refined = true; }} />
    {/key}
  {:else if error}
    <p class="err" role="alert">{error}</p>
    <button class="btn" type="button" disabled={loading} onclick={() => refresh()}>Повторить</button>
  {:else}
    <p class="note" role="status">Загружаю…</p>
  {/if}
</div>

<style>
  .guide { max-width: 680px; margin: 0 auto; }
  :global(#view) .guide :global(h1) { font-size: clamp(26px, 5vw, 34px); font-weight: 720; line-height: 1.2; letter-spacing: -.035em; overflow-wrap: anywhere; }
  .picks { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 16px; margin-top: 24px; }
  .pick { display: grid; align-content: start; justify-items: start; gap: 12px; min-height: 250px; padding: 26px 24px; border: 1px solid var(--line); border-radius: 24px; background: var(--card); color: var(--fg); font: inherit; text-align: left; cursor: pointer; transition: border-color .16s, transform .16s, background-color .16s; }
  .pick:hover { border-color: var(--acc); background: color-mix(in srgb, var(--acc) 6%, var(--card)); }
  .pick:active { transform: scale(.985); }
  .pic { display: grid; place-items: center; width: 62px; height: 62px; margin-bottom: 8px; border-radius: 20px; background: var(--acc); color: var(--on-acc); }
  .pic :global(svg) { width: 30px; height: 30px; stroke-width: 2; }
  .pick b { font-size: 22px; line-height: 1.25; font-weight: 700; letter-spacing: -.02em; overflow-wrap: anywhere; }
  .pick span:last-child { color: var(--fg2); font-size: 15px; line-height: 1.5; }
  .now { margin: 22px 0 0; color: var(--fg2); font-size: 15px; }
  .text { padding: 0; border: 0; background: none; color: var(--fg); font: inherit; text-decoration: underline; text-underline-offset: .2em; cursor: pointer; }
  .all { display: inline-block; margin-top: 30px; padding: 6px 0; color: var(--fg3); font-size: 14px; text-decoration: none; }
  .all:hover { color: var(--fg); text-decoration: underline; }
  .guide :global(.finish) { display: grid; gap: 14px; margin-top: 18px; padding: 26px 22px; border-radius: 24px; border: 1px solid color-mix(in srgb, var(--ok) 45%, var(--line)); background: color-mix(in srgb, var(--ok) 9%, var(--card)); font-size: 16px; line-height: 1.55; text-align: center; }
  .guide :global(.finish h2) { justify-content: center; font-size: 24px; line-height: 1.25; font-weight: 720; letter-spacing: -.02em; }
  .guide :global(.finish p) { margin: 0; }
  .guide :global(.finish .quiet) { justify-self: center; border: 0; background: none; color: var(--fg2); font: inherit; font-size: 14.5px; text-decoration: underline; text-underline-offset: .2em; cursor: pointer; }
  @media (max-width: 560px) {
    .picks { grid-template-columns: minmax(0, 1fr); gap: 12px; }
    .pick { min-height: 0; grid-template-columns: auto minmax(0, 1fr); column-gap: 16px; padding: 22px 18px; }
    .pick b { align-self: center; font-size: 20px; }
    .pick .pic { margin: 0; width: 54px; height: 54px; border-radius: 17px; }
    .pick span:last-child { grid-column: 1 / -1; }
  }
</style>
