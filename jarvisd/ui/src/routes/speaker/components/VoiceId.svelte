<script>
  // Кто говорит: образцы голоса, проверка и порог узнавания у каждого ассистента.
  import { onMount } from "svelte";
  import SettingRange from "#components/SettingRange.svelte";
  import { api, toast } from "#helpers/core.js";

  let { settings, assistants = [], active, pending, save } = $props();
  let people = $state([]);
  let max = $state(5);
  let name = $state("");
  let assistant = $state("");
  let busy = $state("");
  let result = $state(null);
  let problem = $state("");

  let checkId = $derived(assistants.some((a) => a.id === assistant) ? assistant : active);
  let threshold = $derived(settings.bio_thresholds?.[checkId] ?? 81.5);
  const percent = (value) => (value * 100).toLocaleString("ru-RU", { maximumFractionDigits: 1 }) + "%";

  async function load() {
    const data = await api("GET", "/api/bio");
    people = data.voiceprints || [];
    max = data.max_samples || max;
    problem = data.error || "";
  }
  onMount(() => { load().catch((error) => toast(error.message, true)); });

  async function run(key, action) {
    if (busy) return;
    busy = key;
    result = null;
    try { await action(); }
    catch (error) {
      toast(error.message, true);
      load().catch(() => {}); // почему голос не узнать, показываем и после того, как подсказка исчезнет
    }
    finally { busy = ""; }
  }

  function record(person, replace) {
    return run(replace || "record:" + person, async () => {
      const { voiceprint } = await api("POST", "/api/bio", replace ? { name: person, replace } : { name: person });
      await load();
      name = "";
      toast(replace ? "Образец перезаписан" : `${voiceprint.name}: образцов ${voiceprint.samples}`);
    });
  }

  function removeSample(person, id) {
    if (!confirm(person.samples > 1 ? "Удалить этот образец?" : `Удалить голос «${person.name}»?`)) return;
    return run(id, async () => {
      await api("DELETE", `/api/bio/${encodeURIComponent(person.id)}/samples/${encodeURIComponent(id)}`);
      await load();
    });
  }

  function setProfile(person, profileId) {
    return run("profile:" + person.id, async () => {
      await api("POST", `/api/bio/${encodeURIComponent(person.id)}/profile`, { profile_id: profileId });
      await load();
      const name = assistants.find((a) => a.id === profileId)?.name;
      toast(profileId ? `«${person.name}» → ${name || "выбранный ассистент"}` : "Голос больше не привязан к ассистенту");
    });
  }

  function check() {
    return run("check", async () => {
      result = (await api("POST", "/api/bio/check", { profile_id: checkId })).result;
    });
  }
</script>

{#if problem}
  <div class="f"><span>Голос не узнать</span><small class="err">{problem}</small></div>
{/if}
{#each people as person (person.id)}
  {@const linked = assistants.some((a) => a.id === person.profile_id)}
  <div class="f">
    <label for={"voice-" + person.id}>{person.name}</label>
    <button id={"voice-" + person.id} type="button" class="btn" disabled={!!busy || (person.samples >= max && !person.other_model)} onclick={() => record(person.name)}>
      {busy === "record:" + person.name ? "Говорите…" : "Добавить образец"}
    </button>
    <small>{#if person.other_model}Записан другой моделью голоса, колонка его не узнаёт. Запишите заново.{:else}Образцов: {person.samples} из {max}{/if}</small>
  </div>
  <div class="f">
    <label for={"voice-profile-" + person.id}>Ассистент для «{person.name}»</label>
    <select id={"voice-profile-" + person.id} value={person.profile_id || ""} disabled={!!busy}
      onchange={(event) => setProfile(person, event.currentTarget.value)}>
      <option value="">Не выбран — только имя</option>
      {#each assistants as a (a.id)}<option value={a.id}>{a.name}</option>{/each}
      {#if person.profile_id && !linked}<option value={person.profile_id}>Профиль удалён ({person.profile_id})</option>{/if}
    </select>
    <small>Если включён выбор ассистента по голосу, разговор с этим голосом начнёт выбранный профиль.</small>
  </div>
  <details class="samples">
    <summary>Образцы «{person.name}»</summary>
    {#each person.sample_ids as id, i (id)}
      <div class="row">
        <span>Образец {i + 1}</span>
        <button type="button" class="btn sm" disabled={!!busy} onclick={() => record(person.name, id)}>{busy === id ? "Говорите…" : "Перезаписать"}</button>
        <button type="button" class="btn sm" disabled={!!busy} onclick={() => removeSample(person, id)}>Удалить</button>
      </div>
    {/each}
  </details>
{/each}

<form class="f" onsubmit={(event) => { event.preventDefault(); if (name.trim()) void record(name.trim()); }}>
  <label for="voice-name">Новый голос</label>
  <span class="ctl">
    <input id="voice-name" type="text" bind:value={name} maxlength="40" autocomplete="off" placeholder="Имя" disabled={!!busy}>
    <button type="submit" class="btn" disabled={!!busy || !name.trim()}>
      {name.trim() && busy === "record:" + name.trim() ? "Говорите…" : "Записать"}
    </button>
  </span>
  <small>Нажмите и 2–3 секунды говорите рядом с колонкой, кольцо станет синим. Лучше 3–5 образцов с разного расстояния. Звук не хранится, только числовой слепок.</small>
</form>

{#if assistants.length > 1}
  <div class="f">
    <label for="voice-assistant">Ассистент</label>
    <select id="voice-assistant" value={checkId} disabled={!!busy} onchange={(event) => { assistant = event.currentTarget.value; result = null; }}>
      {#each assistants as a (a.id)}<option value={a.id}>{a.name}</option>{/each}
    </select>
  </div>
{/if}
{#key checkId}
  <div class="f">
    <label for="voice-threshold">Порог узнавания</label>
    <SettingRange id="voice-threshold" label="Порог узнавания" min={66} max={100} step={0.5} value={threshold}
      format={(value) => `${Number(value).toLocaleString("ru-RU")}%`} disabled={pending.has("bio_thresholds")}
      onchange={(value) => save("bio_thresholds", () => ({ bio_thresholds: { [checkId]: value } }), "Порог сохранён")} />
    <small>Свой у каждого ассистента. Ниже — узнаёт чаще, но может перепутать похожие голоса.</small>
  </div>
{/key}
<div class="f">
  <label for="voice-check">Проверка</label>
  <button id="voice-check" type="button" class="btn" disabled={!!busy || !people.length} onclick={check}>{busy === "check" ? "Говорите…" : "Проверить"}</button>
  <small aria-live="polite">
    {#if result}
      <b>{result.winner ? `Узнан: ${result.winner}` : result.reason}</b>.
      {#each result.scores as score, i (score.name)}{i ? " · " : " "}{score.name} {percent(score.score)}{/each}
    {:else}
      Скажите что-нибудь 2–3 секунды. Запись не сохраняется.
    {/if}
  </small>
</div>

<style>
  .samples { padding-block: 0 11px; }
  .samples summary { cursor: pointer; color: var(--fg2); font-size: 13px; }
  .samples .row { padding-top: 8px; }
  .samples .row > span { flex: 1; font-size: 13px; }
</style>
