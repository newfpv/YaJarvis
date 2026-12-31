<script module>
  const defaultPhrase = "Джарвис";
  const positives = 10;
  const negatives = 3;
  const totalSamples = positives + negatives;
  const savedMessage = "Модель сохранена. Выберите её в списке.";

  function sampleLabel(index) {
    return index < positives ? `Фраза ${index + 1}` : `Фон ${index - positives + 1}`;
  }

  function sampleInstructions(count) {
    if (count === totalSamples) return "Записи готовы. Нажмите «Обучить».";
    if (count >= positives) return `Фон ${count - positives + 1} из ${negatives}. Скажите обычную фразу без слова активации.`;
    return `Запись ${count + 1} из ${positives}. Когда появится «Говорите», произнесите фразу один раз.`;
  }
</script>

<script>
  import { onMount } from "svelte";
  import { SvelteMap } from "svelte/reactivity";
  import { ask } from "#helpers/ask.js";
  import { trackDraft } from "#helpers/drafts.js";
  import { api, toast, upload } from "#helpers/core.js";
  import { profileWakeWords, reload, S } from "#state/panelState.js";
  import { PROFILES, loadWakeProfiles, modelLabel, recordWakeSample, selectWakeProfile, wakeSampleUrl } from "#helpers/wake-training.js";
  import { validateWakePhrase } from "#helpers/wake-phrase.js";
  import styles from "./WakeTraining.module.css";

  const controller = new AbortController();
  const { signal } = controller;
  const results = new SvelteMap();

  let data = $state.raw(null);
  let loadError = $state("");
  let busy = $state("");
  let phrase = $state(defaultPhrase);
  let phraseError = $state("");
  let phraseInput = $state();
  let samples = $state.raw([]);
  let reviewed = $state(0);
  let prompt = $state("");
  let badSample = $state(null);
  let badReason = $state("");
  let previewUrl = $state("");
  let audio = $state();
  let modelPicker = $state();
  let complete = $derived(samples.length === totalSamples);
  let instructions = $derived(busy === "train" ? "Обучаю и проверяю модель…" : prompt || sampleInstructions(samples.length));

  onMount(() => {
    refresh().catch((error) => {
      if (!signal.aborted) loadError = error.message;
    });
    // Записи живут только в этой вкладке, пока не нажмут «Обучить»: без вопроса они пропадали (#295).
    const untrack = trackDraft(() => samples.length > 0);
    return () => {
      untrack();
      controller.abort();
      clearPreview();
    };
  });

  async function refresh() {
    data = await loadWakeProfiles(signal);
  }

  export async function showRefined(id) {
    await refresh();
    results.set(id, "Дообученная модель. Проверьте её перед включением.");
    await reload();
  }

  function label(profile) {
    const duplicate = data.profiles.some((other) => other.id !== profile.id && other.phrase === profile.phrase);
    return duplicate && profile.id ? profile.phrase + " · " + profile.id.slice(0, 6) : modelLabel(profile);
  }

  async function run(operation, action) {
    if (busy) return;
    busy = operation;
    try {
      await action();
    } catch (error) {
      if (signal.aborted) return;
      const match = operation === "train" && /(?:«Фраза |В записи )(\d+)/iu.exec(error.message);
      if (match && +match[1] >= 1 && +match[1] <= positives) {
        badSample = +match[1] - 1;
        badReason = error.message;
        listen(badSample);
      } else {
        toast(error.message, true);
      }
    } finally {
      busy = "";
    }
  }

  function changeProfile(event) {
    const select = event.currentTarget;
    const id = select.value;
    select.value = data.selected;
    void run("select", async () => {
      await selectWakeProfile(id);
      results.clear();
      if (signal.aborted) return;
      data = { ...data, selected: id };
      await reload();
    });
  }

  async function removeProfile(profile, owner) {
    const steps = [];
    if (profile.id === data.selected) steps.push("Выберите другую активную фразу.");
    if (owner) steps.push("Уберите её в разделе «Слова активации» у ассистента «" + owner.name + "» и сохраните профиль.");
    if (steps.length) {
      results.set(profile.id, "Пока нельзя удалить фразу. " + steps.join(" "));
      return;
    }
    if (!await ask(`Удалить фразу «${profile.phrase}»?`)) return;
    void run("remove", async () => {
      await api("DELETE", PROFILES + "/" + encodeURIComponent(profile.id));
      if (signal.aborted) return;
      results.delete(profile.id);
      await refresh();
    });
  }

  function testProfile(profile) {
    void run("test", async () => {
      audio?.pause();
      results.set(profile.id, "Приготовьтесь…");
      try {
        const pcm = await recordWakeSample(signal, 800, () => results.set(profile.id, `Говорите «${profile.phrase}»`));
        const result = await upload("POST", "/api/train/wake/test/" + encodeURIComponent(profile.id), pcm, { signal });
        results.set(profile.id, result.detected ? "Фраза распознана" : "Фраза не распознана");
      } catch (error) {
        if (!signal.aborted) results.set(profile.id, error.message);
      }
    });
  }

  function clearPreview() {
    audio?.pause();
    if (previewUrl) URL.revokeObjectURL(previewUrl);
    previewUrl = "";
  }

  function listen(index) {
    clearPreview();
    reviewed = index;
    if (samples[index]) previewUrl = wakeSampleUrl(samples[index]);
  }

  function requireValidPhrase() {
    const check = validateWakePhrase(phrase);
    if (!check.ok) {
      phraseError = check.error;
      toast(check.error, true);
      phraseInput?.focus();
      return null;
    }
    phraseError = "";
    return check.value;
  }

  function record(index) {
    const word = requireValidPhrase();
    if (!word) return;
    void run("record", async () => {
      clearPreview();
      prompt = "Приготовьтесь…";
      try {
        const pcm = await recordWakeSample(signal, 700, () => {
          prompt = index < positives ? `Говорите «${word}»` : "Говорите обычную фразу";
        });
        signal.throwIfAborted();
        const next = samples.slice();
        next[index] = pcm;
        samples = next;
        if (index === badSample) badSample = null;
      } finally {
        if (!signal.aborted) {
          prompt = "";
          listen(index < samples.length ? index : reviewed);
        }
      }
    });
  }

  function pickModelFile() {
    if (!requireValidPhrase()) return;
    modelPicker.click();
  }

  function uploadModel(event) {
    const input = event.currentTarget;
    const file = input.files[0];
    input.value = "";
    if (!file) return;
    const word = requireValidPhrase();
    if (!word) return;
    const modelUrl = PROFILES + "?phrase=" + encodeURIComponent(word);
    void run("upload", async () => {
      await upload("PUT", modelUrl, file);
      if (signal.aborted) return;
      phrase = defaultPhrase;
      phraseError = "";
      await refresh();
      toast(savedMessage);
    });
  }

  function train() {
    if (!complete) return;
    const word = requireValidPhrase();
    if (!word) return;
    const trainUrl = "/api/train/wake/train?phrase=" + encodeURIComponent(word);
    void run("train", async () => {
      audio?.pause();
      await upload("POST", trainUrl, new Blob(samples));
      if (signal.aborted) return;
      clearPreview();
      samples = [];
      badSample = null;
      reviewed = 0;
      phrase = defaultPhrase;
      phraseError = "";
      await refresh();
      toast(savedMessage);
    });
  }
</script>

{#if loadError}
  <p class="err" role="alert">{loadError}</p>
{:else if !data}
  <p class="note" role="status">Загружаю фразы…</p>
{:else}
  <section class="sec">
    <div class="sec-h"><h2>Фразы активации</h2></div>
    <div class="sec-b">
      <div class="f">
        <label for="wake-pick">Активная фраза</label>
        <select id="wake-pick" value={data.selected} disabled={!!busy} onchange={changeProfile}>
          {#each data.profiles as profile (profile.id)}
            <option value={profile.id}>{label(profile)}</option>
          {/each}
        </select>
      </div>
      {#each data.profiles.filter((profile) => profile.id) as profile (profile.id)}
        {@const owner = (S?.profiles || []).find((p) => profileWakeWords(p).includes("profile:" + profile.id))}
        <div class="f">
          <label for={"wake-test-" + profile.id}>«{label(profile)}»</label>
          <span class="ctl">
            {#if data.training}
              <button id={"wake-test-" + profile.id} class="btn" type="button" disabled={!!busy} onclick={() => testProfile(profile)}>Проверить</button>
            {/if}
            <button class="btn ghost danger" type="button" disabled={!!busy} onclick={() => removeProfile(profile, owner)}>Удалить</button>
          </span>
          {#if results.get(profile.id) || owner}
            <small role="status">{[owner && "У ассистента " + owner.name, results.get(profile.id)].filter(Boolean).join(" · ")}</small>
          {/if}
        </div>
      {/each}
    </div>
  </section>

  <section class="sec">
    <div class="sec-h">
      <h2>Новая фраза</h2>
      <p>{data.training
        ? "Оставьте «Джарвис», чтобы дообучить его на своём голосе, или введите свою фразу. Проверьте модель перед включением."
        : "Загрузите модель для «Джарвис» или другой фразы."}</p>
    </div>
    <div class="sec-b">
      <div class="f">
        <label for="wake-phrase">Слово или фраза</label>
        <input id="wake-phrase" type="text" maxlength="48" autocomplete="off" bind:this={phraseInput} bind:value={phrase}
          readonly={!!busy} oninput={() => { if (phraseError) phraseError = ""; }}>
        {#if phraseError}
          <small class="err" role="alert">{phraseError}</small>
        {:else if samples.length > 0}
          <small>Название можно поправить без потери записей — оно должно соответствовать произнесённой фразе.</small>
        {/if}
      </div>
      {#if data.training}
        <div class="f">
          <label for="wake-record">Записи · {samples.length} из {totalSamples}</label>
          <span class="ctl">
            {#if samples.length}
              <select value={reviewed} disabled={!!busy} aria-label="Запись для прослушивания"
                onchange={(event) => listen(Number(event.currentTarget.value))}>
                {#each samples as _, index (index)}<option value={index}>{sampleLabel(index)}</option>{/each}
              </select>
              <button class="btn" type="button" disabled={!!busy} onclick={() => record(reviewed)}>Перезаписать</button>
            {/if}
            <button id="wake-record" class="btn" type="button" disabled={!!busy || complete} onclick={() => record(samples.length)}>Записать</button>
          </span>
          {#if badSample !== null && !busy}
            <small class="err" role="alert">{badReason} Остальные записи сохранены.</small>
          {:else}
            <small role="status">{instructions}{samples.length && !busy ? " Пока вы не нажали «Обучить», записи хранятся только в этой вкладке." : ""}</small>
          {/if}
        </div>
        {#if previewUrl}
          <div class={styles.player}><audio bind:this={audio} src={previewUrl} controls preload="metadata"></audio></div>
        {/if}
        <div class="f">
          <label for="wake-train">Обучить модель</label>
          <button id="wake-train" class="btn primary" type="button" disabled={!!busy || !complete} onclick={train}>Обучить</button>
        </div>
      {/if}
      <div class="f">
        <label for="wake-model">Готовая модель</label>
        <button class="btn" type="button" disabled={!!busy || samples.length > 0} onclick={pickModelFile}>Загрузить .bin</button>
        <input id="wake-model" bind:this={modelPicker} type="file" accept=".bin,application/octet-stream" hidden
          disabled={!!busy || samples.length > 0} onchange={uploadModel}>
      </div>
    </div>
  </section>
{/if}
