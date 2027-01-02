<script>
  import { onMount } from "svelte";
  import { goto } from "$app/navigation";
  import { page as route } from "$app/state";
  import SettingSelect from "#components/SettingSelect.svelte";
  import { ask } from "#helpers/ask.js";
  import { api, icon, tip, toast } from "#helpers/core.js";

  let { personId } = $props();
  let data = $state(null);
  let busy = $state("");
  let tab = $state("main");
  let memory = $state(null);
  let summaryDraft = $state("");
  let editingSummary = $state(false);
  let newFact = $state("");
  let newName = $state("");
  let memLoaded = $state("");
  let checkResult = $state(null);

  let isNew = $derived(personId === "new");
  const personHref = (id) => "/people/" + encodeURIComponent(id) + (route.url.searchParams.has("pin") ? "?pin" : "");
  let people = $derived(data?.voiceprints || []);
  let person = $derived(people.find((p) => p.id === personId));
  let assistants = $derived(data?.assistants || []);
  let characters = $derived(data?.characters || []);
  let knownCharacter = $derived(!person?.character || characters.some((c) => c.id === person.character));
  let facts = $derived((memory?.profile || "").split("\n").map((line) => line.trim()).filter(Boolean).map((line) => line.replace(/^[-•*]\s*/, "")));
  let linked = $derived(person ? assistants.some((a) => a.id === person.profile_id) : false);
  let assistantName = $derived(person?.profile_id ? (assistants.find((a) => a.id === person.profile_id)?.name || "профиль удалён") : "общий ассистент");
  const percent = (value) => (value * 100).toLocaleString("ru-RU", { maximumFractionDigits: 1 }) + "%";

  async function load() {
    data = await api("GET", "/api/people");
  }
  function changed() {
    window.dispatchEvent(new Event("jarvis-people-changed"));
  }
  onMount(() => { load().catch((error) => toast(error.message, true)); });

  async function run(key, action) {
    if (busy) return;
    busy = key;
    try { await action(); }
    catch (error) { toast(error.message, true); }
    finally { busy = ""; }
  }

  async function loadMemory(force = false) {
    if (!person || (memLoaded === person.id && !force)) return;
    await run("mm", async () => {
      const res = await api("GET", `/api/people/${encodeURIComponent(person.id)}/memory`);
      memory = res.memory;
      summaryDraft = res.memory.summary || "";
      editingSummary = false;
      memLoaded = person.id;
    });
  }

  function rename(name) {
    const next = name.trim();
    if (!person || !next || next === person.name) return Promise.resolve();
    return run("name", async () => {
      await api("POST", `/api/bio/${encodeURIComponent(person.id)}/name`, { name: next });
      await load();
      changed();
      toast("Имя сохранено");
    });
  }

  function setProfile(profileId) {
    if (!person) return Promise.resolve();
    return setAutoAssistantAfterProfile(profileId);
  }

  function toggleMemory(enabled) {
    if (!person) return Promise.resolve();
    const next = enabled === undefined ? !person.memory : !!enabled;
    return run("mem", async () => {
      await api("POST", `/api/people/${encodeURIComponent(person.id)}/settings`, { memory: next });
      await load();
      changed();
      toast(next ? "Память человека включена" : "Память человека выключена");
    });
  }

  function setRecognize(enabled) {
    if (!person) return Promise.resolve();
    return run("recognize", async () => {
      await api("POST", `/api/people/${encodeURIComponent(person.id)}/settings`, { recognize: !!enabled });
      await load();
      changed();
      toast(enabled ? "Узнавание по голосу включено" : "Узнавание по голосу выключено");
    });
  }

  function setAutoAssistant(enabled) {
    if (!person) return Promise.resolve();
    return run("auto", async () => {
      await api("POST", `/api/people/${encodeURIComponent(person.id)}/settings`, { auto_assistant: !!enabled });
      await load();
      changed();
      toast(enabled ? "Ассистент будет выбираться по голосу" : "Ассистент по голосу выбираться не будет");
    });
  }

  function setChild(enabled) {
    if (!person) return Promise.resolve();
    return run("child", async () => {
      await api("POST", `/api/people/${encodeURIComponent(person.id)}/settings`, { child: !!enabled });
      await load();
      changed();
      toast(enabled ? "Детский режим включится со следующего разговора" : "Детский режим выключен");
    });
  }

  function pickChildVolume(event) {
    const select = event.currentTarget;
    void setChildVolume(select.value).finally(() => { select.value = String(person?.child_volume || 5); });
  }

  function setChildVolume(value) {
    if (!person) return Promise.resolve();
    return run("child-volume", async () => {
      await api("POST", `/api/people/${encodeURIComponent(person.id)}/settings`, { child_volume: Number(value) });
      await load();
      changed();
      toast(`Громкость ребёнка не выше ${value} из 10`);
    });
  }

  function pickCharacter(event) {
    const select = event.currentTarget;
    // Колонка могла отказать (характер удалили в другой вкладке): список показывает то, что действует.
    void setCharacter(select.value).finally(() => { select.value = person?.character || ""; });
  }

  function setCharacter(value) {
    if (!person) return Promise.resolve();
    return run("character", async () => {
      await api("POST", `/api/people/${encodeURIComponent(person.id)}/settings`, { character: value });
      await load();
      changed();
      toast(value ? "Этому человеку будет отвечать выбранный характер" : "Будет отвечать характер ассистента");
    });
  }

  function setSayName(enabled) {
    if (!person) return Promise.resolve();
    return run("say-name", async () => {
      await api("POST", `/api/people/${encodeURIComponent(person.id)}/settings`, { say_name: !!enabled });
      await load();
      changed();
      toast(enabled ? "Ассистент будет начинать ответ с имени" : "Ассистент не будет начинать ответ с имени");
    });
  }

  function setAutoAssistantAfterProfile(profileId) {
    if (!person) return Promise.resolve();
    return run("profile", async () => {
      await api("POST", `/api/bio/${encodeURIComponent(person.id)}/profile`, { profile_id: profileId });
      if (!profileId && person.auto_assistant) {
        await api("POST", `/api/people/${encodeURIComponent(person.id)}/settings`, { auto_assistant: false });
      }
      await load();
      changed();
      const name = assistants.find((a) => a.id === profileId)?.name;
      toast(profileId ? `Ассистент: ${name || "выбранный"}` : "Общий ассистент");
    });
  }

  function check() {
    if (!person) return Promise.resolve();
    return run("check", async () => {
      checkResult = (await api("POST", "/api/bio/check", { profile_id: person.profile_id || data?.active || "" })).result;
    });
  }

  function record(name, replace) {
    const who = (name || "").trim();
    if (!who) return;
    return run(replace ? "sample" : "record", async () => {
      const { voiceprint } = await api("POST", "/api/bio", replace ? { name: who, replace } : { name: who });
      await load();
      changed();
      if (!replace && isNew) {
        newName = "";
        await goto(personHref(voiceprint.id), { replaceState: true });
        return;
      }
      toast(replace ? "Образец перезаписан" : `${voiceprint.name}: образцов ${voiceprint.samples}`);
    });
  }

  async function removeSample(sampleId) {
    if (!person) return;
    const last = person.samples <= 1 && !person.keep_without_samples;
    if (!await ask(last ? `Удалить человека «${person.name}»?` : "Удалить этот образец?")) return;
    return run("sample", async () => {
      await api("DELETE", `/api/bio/${encodeURIComponent(person.id)}/samples/${encodeURIComponent(sampleId)}`);
      await load();
      changed();
      if (last) await goto(personHref("new"), { replaceState: true });
    });
  }

  async function removePerson() {
    if (!person || !await ask(`Удалить человека «${person.name}» и его личную память? Голосовые образцы тоже будут удалены.`)) return;
    return run("delete", async () => {
      await api("POST", `/api/people/${encodeURIComponent(person.id)}/memory/clear`, {});
      await api("DELETE", `/api/bio/${encodeURIComponent(person.id)}`);
      changed();
      toast("Человек удалён");
      await goto(personHref("new"), { replaceState: true });
    });
  }

  function saveFacts(list) {
    if (!person) return Promise.resolve();
    const profile = list.map((fact) => fact.trim()).filter(Boolean).map((fact) => "- " + fact).join("\n");
    return run("facts", async () => {
      const res = await api("PUT", `/api/people/${encodeURIComponent(person.id)}/memory`, { profile, base_profile: memory?.profile || "" });
      memory = res.memory;
      changed();
      toast("Личные факты сохранены");
    });
  }

  function addFact() {
    const text = newFact.trim();
    if (!text) return;
    newFact = "";
    return saveFacts([...facts, text]);
  }

  function removeFact(index) {
    return saveFacts(facts.filter((_, i) => i !== index));
  }

  function saveSummary() {
    if (!person) return Promise.resolve();
    return run("summary", async () => {
      const res = await api("PUT", `/api/people/${encodeURIComponent(person.id)}/memory`, { summary: summaryDraft });
      memory = res.memory;
      editingSummary = false;
      changed();
      toast("Конспект сохранён");
    });
  }

  async function clearMemory() {
    if (!person || !await ask(`Очистить личную память «${person.name}»? Досье, конспект, летопись и архив будут удалены.`)) return;
    return run("clear", async () => {
      await api("POST", `/api/people/${encodeURIComponent(person.id)}/memory/clear`, {});
      await loadMemory(true);
      changed();
      toast("Личная память очищена");
    });
  }

  async function importShared() {
    if (!person || !await ask(`Перенести общую память (досье, конспект, летопись) в личную память «${person.name}»? Текущая личная память будет заменена.`)) return;
    return run("import", async () => {
      await api("POST", "/api/people/import-shared", { person_id: person.id });
      await loadMemory(true);
      changed();
      toast("Общая память перенесена");
    });
  }

  function openTab(next) {
    tab = next;
    if (next === "memory") void loadMemory();
  }
</script>

{#if !data}
  <p class="muted" role="status"><span class="spin"></span> Загружаю…</p>
{:else}
  {#if people.length || data.available !== false}
    <nav class="people-strip" aria-label="Люди">
      {#each people as p (p.id)}
        {@const c = (p.name.length % 6) + 1}
        <a class="person-chip" class:on={!isNew && p.id === personId} href={personHref(p.id)}>
          <span class={"av c" + c}>{p.name.slice(0, 1).toUpperCase()}</span>
          <span>{p.name}</span>
        </a>
      {/each}
      <a class="person-chip add" class:on={isNew} href={personHref("new")}>{@html icon("plus")}<span>Новый человек</span></a>
    </nav>
  {/if}
{#if isNew}
  <header class="ph who">
    <span class="ringbox"><span class="av big c5">+</span></span>
    <div>
      <h1>Новый человек</h1>
      <p class="sub">Имя и голос. Дальше можно добавить образцы и настроить память</p>
    </div>
  </header>
  {#if data.available === false && !people.length}
    <p class="muted">На этой модели колонки нет встроенного узнавания по голосу.</p>
  {:else}
  <section class="sec">
    <div class="sec-h"><h2>Основное</h2><p>Запись голоса — с явного согласия человека</p></div>
    <div class="sec-b">
      <form class="f" onsubmit={(event) => { event.preventDefault(); if (newName.trim()) void record(newName.trim()); }}>
        <label for="new-person-name">Имя {@html tip("Как человек называется в списке людей и в разговоре.")}</label>
        <span class="ctl">
          <input id="new-person-name" type="text" bind:value={newName} maxlength="40" autocomplete="off" placeholder="Например, Женя" disabled={!!busy} />
          <button type="submit" class="btn primary" disabled={!!busy || !newName.trim()}>
            {busy === "record" ? "Говорите…" : "Записать голос"}
          </button>
        </span>
        <small>Нажмите и 2–3 секунды говорите рядом с колонкой.</small>
      </form>
    </div>
  </section>
  {/if}
{:else if !person}
  <p class="muted">Человек не найден. <a href={personHref("new")}>Создать нового</a></p>
{:else}
  {@const color = (person.name.length % 6) + 1}
  <header class="ph who selectable">
    <select class="profile-picker" aria-label="Выбрать человека" value={person.id} onchange={(event) => { const v = event.currentTarget.value; if (v === "__new") void goto(personHref("new")); else if (v !== person.id) void goto(personHref(v)); }}>
      {#each people as p (p.id)}<option value={p.id}>{p.name}</option>{/each}
      <option value="__new">Новый человек</option>
    </select>
    <span class="ringbox"><span class="av big c{color}">{person.name.slice(0, 1).toUpperCase()}</span></span>
    <div>
      <h1>{person.name}</h1>
      <p class="sub">{person.samples} {person.samples === 1 ? "образец" : person.samples < 5 ? "образца" : "образцов"} голоса · {assistantName}</p>
    </div>
  </header>

  <nav class="section-pills profile-tabs" aria-label="Настройки человека">
    {#each [["main", "Профиль"], ["voice", "Голос"], ["memory", "Память"]] as [key, title]}
      <button type="button" class:on={tab === key} aria-pressed={tab === key} onclick={() => openTab(key)}>{title}</button>
    {/each}
  </nav>

  <div hidden={tab !== "main"}>
    <section class="sec">
      <div class="sec-h"><h2>Основное</h2><p>Имя, ассистент, характер и запоминание</p></div>
      <div class="sec-b">
        <div class="f">
          <label for="person-name">Имя {@html tip("Как человек называется в списке слева и в разговоре.")}</label>
          <input id="person-name" type="text" value={person.name} maxlength="40" disabled={!!busy}
            onchange={(event) => rename(event.currentTarget.value)} />
        </div>
        <div class="f">
          <label for="person-profile">Ассистент {@html tip("Кто отвечает этому человеку. «Общий» — активный ассистент колонки.")}</label>
          <select id="person-profile" value={person.profile_id || ""} disabled={!!busy} onchange={(event) => setProfile(event.currentTarget.value)}>
            <option value="">Общий</option>
            {#each assistants as a (a.id)}<option value={a.id}>{a.name}</option>{/each}
            {#if person.profile_id && !linked}<option value={person.profile_id}>Профиль удалён ({person.profile_id})</option>{/if}
          </select>
        </div>
        <div class="f">
          <label for="person-auto-assistant">Выбирать ассистента по голосу {@html tip("При уверенном узнавании голоса в начале разговора включится выбранный ассистент. При неуверенном совпадении останется текущий.")}</label>
          <SettingSelect id="person-auto-assistant" label="Выбирать ассистента по голосу" value={!!person.auto_assistant} disabled={!!busy || !person.profile_id} onchange={setAutoAssistant} />
        </div>
        <div class="f">
          <label for="person-character">Характер {@html tip("Каким характером отвечать этому человеку, когда колонка уверенно узнала его голос. Работает с любым словом активации, и с «Алиса» тоже. Ассистент, его голос и ключи остаются те же. Если голос узнан неточно или говорит гость, отвечает характер ассистента.")}</label>
          <select id="person-character" value={person.character || ""} disabled={!!busy || person.recognize === false} onchange={pickCharacter}>
            <option value="">Как у ассистента</option>
            {#each characters as c (c.id)}<option value={c.id}>{c.name}</option>{/each}
            {#if !knownCharacter}<option value={person.character}>Характер удалён, отвечает характер ассистента</option>{/if}
          </select>
          <small>Характеры пишутся в разделе <a href="/characters">Характеры</a>. Выбор начнёт действовать со следующего разговора.</small>
        </div>
        <div class="f">
          <label for="person-child">Это ребёнок {@html tip("Когда разговор начинает этот человек и колонка уверенно узнала его голос: громкость не выше выбранной, ИИ может только менять громкость, включать музыку, ставить таймеры и зажигать лампу колонки. Умного дома, Алисы, Bluetooth, отложенных действий и плагинов у него нет. Ночью ИИ музыку не включает и предлагает спать. Сказки и детский тон — через поле «Характер».")}</label>
          <SettingSelect id="person-child" label="Это ребёнок" value={!!person.child} disabled={!!busy || person.recognize === false} onchange={setChild} />
          <small>Это не родительский замок. Работает, только когда колонка уверенно узнала голос в начале разговора. Без ограничений: неузнанный или взрослый голос, кнопки, Алиса, быстрые команды без ИИ (свет, умный дом, объявления на все колонки), продолжение разговора, который начал взрослый, ChatGPT Dot и помощник-плагин в GPT-Live.</small>
        </div>
        {#if person.child}
          <div class="f">
            <label for="person-child-volume">Громкость не выше {@html tip("Предел для голосовых команд и ИИ в разговоре ребёнка. Громкость из панели, кнопками и из плагинов не ограничивается.")}</label>
            <select id="person-child-volume" value={String(person.child_volume || 5)} disabled={!!busy} onchange={pickChildVolume}>
              {#each [1, 2, 3, 4, 5, 6, 7, 8, 9, 10] as n (n)}<option value={String(n)}>{n} из 10</option>{/each}
            </select>
          </div>
        {/if}
        <div class="f">
          <label for="person-recognize">Узнавать по голосу {@html tip("Если выключить, голос этого человека не узнаётся, пока не включите снова. Образцы сохраняются.")}</label>
          <SettingSelect id="person-recognize" label="Узнавать по голосу" value={person.recognize !== false} disabled={!!busy} onchange={setRecognize} />
        </div>
        <div class="f">
          <label for="person-say-name">Называть по имени в начале ответа {@html tip("Так видно, что колонка узнала вас. Только при уверенном узнавании и только в первом ответе разговора. Работает в ответах ИИ. Быстрые команды и команды плагинов отвечают без имени.")}</label>
          <SettingSelect id="person-say-name" label="Называть по имени в начале ответа" value={!!person.say_name} disabled={!!busy || person.recognize === false} onchange={setSayName} />
        </div>
        <div class="f">
          <label for="person-memory-toggle">Помнить разговоры {@html tip("Если выключить, разговоры этого человека не записываются — как у гостя. Семейная память общая.")}</label>
          <SettingSelect id="person-memory-toggle" label="Помнить разговоры" value={!!data.people_mode && !!person.memory} disabled={!!busy || !data.people_mode} onchange={toggleMemory} />
          {#if !data.people_mode}<small>Сейчас память общая. Своя у каждого человека включается в разделе <a href="/memory">Память</a>.</small>{/if}
        </div>
      </div>
    </section>
  </div>

  <div hidden={tab !== "voice"}>
    <section class="sec">
      <div class="sec-h"><h2>Голос</h2><p>Образцы для узнавания. Лучше 3–5 с разного расстояния</p></div>
      <div class="sec-b">
        <div class="f voice-field">
          <label>Образцы голоса {@html tip("Числовые слепки для узнавания. Звук не хранится; лучше 3–5 образцов с разного расстояния.")}</label>
          <div class="voice-list">
            {#each person.sample_ids as id, i (id)}
              <div class="voice-row">
                <span class="voice-num">Образец {i + 1}</span>
                <div class="voice-actions">
                  <button type="button" class="btn sm" disabled={!!busy} onclick={() => record(person.name, id)}>{busy === "sample" ? "Говорите…" : "Перезаписать"}</button>
                  <button type="button" class="btn ghost sm danger" disabled={!!busy} onclick={() => removeSample(id)}>Удалить</button>
                </div>
              </div>
            {/each}
          </div>
          {#if person.other_model}
            <p class="muted">Записан другой моделью голоса, колонка его не узнаёт. Запишите заново.</p>
          {/if}
          {#if person.samples < data.max_samples || person.other_model}
            <div class="voice-add">
              <button type="button" class="btn primary" disabled={!!busy} onclick={() => record(person.name)}>{busy === "record" ? "Говорите…" : "Добавить образец"}</button>
              <small>Нажмите и 2–3 секунды говорите рядом с колонкой.</small>
            </div>
          {:else}
            <p class="muted">Набрано максимум образцов.</p>
          {/if}
        </div>
        <div class="f voice-field">
          <label for="person-check">Проверка {@html tip("Скажите 2–3 секунды: колонка покажет, кого узнала, и сходство. Запись не сохраняется.")}</label>
          <div class="check-row">
            <button id="person-check" type="button" class="btn" disabled={!!busy || person.samples === 0} onclick={check}>{busy === "check" ? "Говорите…" : "Проверить"}</button>
            <span class="muted" aria-live="polite">
              {#if checkResult}
                <b>{checkResult.winner ? `Узнан: ${checkResult.winner}` : checkResult.reason}</b>.
                {#each checkResult.scores as score, i (score.name)}{i ? " · " : " "}{score.name} {percent(score.score)}{/each}
              {:else}
                Скажите что-нибудь 2–3 секунды.
              {/if}
            </span>
          </div>
        </div>
      </div>
    </section>
  </div>

  <div hidden={tab !== "memory"}>
    {#if !memory}
      <p class="muted" role="status"><span class="spin"></span> Загружаю память…</p>
    {:else}
      <section class="sec">
        <div class="sec-h"><h2>Личная память</h2></div>
        <div class="sec-b">
          {#if !data.people_mode}
            <p class="muted">Сейчас память общая, сюда ничего не записывается. Своя у каждого человека включается в разделе <a href="/memory">Память</a>.</p>
          {:else if !person.memory}
            <p class="muted">Память выключена, новые разговоры не записываются.</p>
          {/if}
          <div class="f memory-field">
            <label>Личные факты {@html tip("Что Джарвис знает об этом человеке. Факты пополняются при сжатии разговоров; можно править вручную.")}</label>
            <div class="fact-list">
              {#each facts as fact, index}
                <div class="fact-row">
                  <span class="fact-text">{fact}</span>
                  <button type="button" class="btn ghost sm danger" disabled={!!busy} onclick={() => removeFact(index)}>Удалить</button>
                </div>
              {:else}
                <p class="muted">Пока пусто. Факты появятся после сжатия разговоров — или добавьте сами.</p>
              {/each}
            </div>
            <form class="fact-add" onsubmit={(event) => { event.preventDefault(); void addFact(); }}>
              <input type="text" aria-label="Новый факт" placeholder="Например, «любит футбол»" maxlength="300" bind:value={newFact} disabled={!!busy} />
              <button type="submit" class="btn primary" disabled={!!busy || !newFact.trim()}>Добавить</button>
            </form>
          </div>
          <div class="f memory-field">
            <label for="person-summary">Конспект недавних разговоров {@html tip("Краткое содержание недавних разговоров этого человека. Обновляется автоматически при сжатии.")}</label>
            {#if editingSummary}
              <form class="summary-edit" onsubmit={(event) => { event.preventDefault(); void saveSummary(); }}>
                <textarea id="person-summary" rows="10" aria-label="Конспект" bind:value={summaryDraft} disabled={!!busy}></textarea>
                <div class="summary-actions">
                  <button type="button" class="btn ghost" disabled={!!busy} onclick={() => { editingSummary = false; summaryDraft = memory.summary || ""; }}>Отмена</button>
                  <button type="submit" class="btn primary" disabled={!!busy}>Сохранить</button>
                </div>
              </form>
            {:else if memory.summary}
              <div class="fact-row summary-row">
                <span class="fact-text pre">{memory.summary}</span>
                <button type="button" class="btn ghost sm" disabled={!!busy} onclick={() => { summaryDraft = memory.summary || ""; editingSummary = true; }}>Изменить</button>
              </div>
            {:else}
              <p class="muted">Пока пусто: появится после первого длинного разговора.</p>
            {/if}
          </div>
          <div class="f memory-field">
            <div class="memory-clear">
              <button type="button" class="btn ghost" disabled={!!busy} onclick={importShared}>Перенести общую память</button>
              <button type="button" class="btn ghost danger" disabled={!!busy} onclick={clearMemory}>Очистить личную память</button>
            </div>
          </div>
        </div>
      </section>
    {/if}
  </div>

  <div class="savebar">
    <button class="btn ghost danger" type="button" disabled={!!busy} onclick={removePerson}>Удалить</button>
  </div>
{/if}
{/if}

<style>
  :global(#view.pinned-page) .ph.who h1 { display: block; }
  .people-strip { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; margin: 0 0 18px; }
  .person-chip {
    display: inline-flex; align-items: center; gap: 8px; min-height: 36px; padding: 4px 12px 4px 6px;
    border-radius: 999px; border: 1px solid var(--soft-line); background: var(--card); color: var(--fg2);
    font-size: 13.5px; font-weight: 560; text-decoration: none;
    transition: background-color .14s, color .14s, border-color .14s;
  }
  .person-chip:hover { background: var(--raise); color: var(--fg); }
  .person-chip.on { background: var(--acc-soft); border-color: color-mix(in srgb, var(--acc) 45%, transparent); color: var(--acc-ink); }
  .person-chip .av { width: 24px; height: 24px; font-size: 12px; display: grid; place-items: center; border-radius: 50%; flex: none; }
  .person-chip.add { padding: 4px 12px; }
  .person-chip.add :global(.ic) { width: 15px; height: 15px; }
  textarea { width: 100%; }
  .pre { white-space: pre-wrap; }
  .voice-field { display: grid; gap: 10px; }
  .voice-list { display: grid; gap: 8px; }
  .voice-row {
    display: flex; align-items: center; justify-content: space-between; gap: 12px;
    padding: 10px 14px; border: 1px solid var(--soft-line, var(--line)); border-radius: 12px;
    background: color-mix(in srgb, var(--fg) 2.4%, transparent);
  }
  .voice-num { font-size: 14px; font-weight: 600; min-width: 0; }
  .voice-actions { display: flex; align-items: center; gap: 8px; flex: none; }
  .voice-add { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; }
  .voice-add small, .check-row .muted { font-size: 12.5px; line-height: 1.45; color: var(--fg2); }
  .check-row { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; }
  .memory-field { display: grid; gap: 10px; }
  .fact-list { display: grid; gap: 8px; }
  .fact-row {
    display: flex; align-items: center; justify-content: space-between; gap: 12px;
    padding: 10px 14px; border: 1px solid var(--soft-line, var(--line)); border-radius: 12px;
    background: color-mix(in srgb, var(--fg) 2.4%, transparent);
  }
  .summary-row { align-items: flex-start; }
  .fact-text { min-width: 0; font-size: 14px; line-height: 1.5; overflow-wrap: anywhere; }
  .fact-add { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .fact-add input { flex: 1 1 220px; min-width: 0; max-width: 420px; }
  .fact-add .btn { flex: none; }
  .summary-edit { display: grid; gap: 10px; }
  .summary-actions { display: flex; justify-content: flex-end; gap: 8px; }
  .memory-clear { display: flex; justify-content: flex-end; gap: 8px; flex-wrap: wrap; }
  @media (max-width: 600px) {
    .voice-row { flex-direction: column; align-items: stretch; }
    .voice-actions { justify-content: flex-end; }
  }
</style>
