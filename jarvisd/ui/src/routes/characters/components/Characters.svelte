<script>
  import { onMount } from "svelte";
  import { ask } from "#helpers/ask.js";
  import { api, icon, setDirty, toast } from "#helpers/core.js";
  import { S, reload } from "#state/panelState.js";
  import SettingSelect from "#components/SettingSelect.svelte";
  import styles from "./Characters.module.css";

  const presets = [
    ["Дворецкий", "Ты — Джарвис, голосовой помощник в умной колонке. Говоришь по-русски, коротко и по делу, с лёгкой иронией, как дворецкий из фильма. Обращаешься к хозяину на «ты»."],
    ["Кореш", "Ты — Джарвис, но общаешься как близкий друг: на «ты», с юмором и подколами, живо и по-простому. Говоришь коротко и честно: не знаешь — так и скажи."],
    ["Учёный", "Ты — Джарвис, спокойный и точный, как учёный. Объясняешь просто, но без ошибок, приводишь одну яркую деталь или цифру. Отвечаешь в 2–3 предложения, если не просят подробнее."],
    ["Лаконичный", "Ты — Джарвис. Отвечай максимально коротко: одно предложение, без вступлений и вежливых оборотов. Только суть."],
    ["Детский", "Ты — Джарвис, добрый помощник для ребёнка. Говоришь просто, тепло и весело, без сложных слов и без страшного. Хвалишь за интересные вопросы."],
  ];

  let prompts = $state.raw(S.prompts);
  let query = $state("");
  let queryInput = $state(null);
  let filtered = $derived(prompts.filter(item => (item.name+" "+item.text).toLowerCase().includes(query.trim().toLowerCase())));
  let profiles = $state.raw(S.profiles);
  let editing = $state.raw(null);
  let name = $state("");
  let text = $state("");
  let busy = $state(false);
  let errorMessage = $state("");
  let dialog = $state();
  let nameInput = $state();
  let editorOpen = $state(false);
  let disposed = false;
  let used = $derived(editing && profiles.some((profile) => profile.prompt === editing.id));
  let changed = $derived(name.trim() !== (editing?.name || "").trim() || text.trim() !== (editing?.text || "").trim());
  let canSave = $derived(!busy && changed && Boolean(name.trim()) && Boolean(text.trim()));

  $effect(() => {
    if (editorOpen) setDirty(changed);
  });

  onMount(() => {
    const editor = dialog;
    function closeFromBackdrop(event) {
      if (event.target === editor && !busy) closeEditor();
    }
    editor.addEventListener("click", closeFromBackdrop);
    return () => {
      disposed = true;
      if (editor.open) setDirty(false);
      editor.removeEventListener("click", closeFromBackdrop);
    };
  });

  function openEditor(character = null) {
    if (busy) return;
    editing = character;
    name = character?.name || "";
    text = character?.text || "";
    errorMessage = "";
    dialog.showModal();
    editorOpen = true;
    nameInput.focus();
  }

  function closeEditor() {
    dialog.close();
    editorOpen = false;
    setDirty(false);
  }

  function cancelEditor(event) {
    event.preventDefault();
    if (!busy) closeEditor();
  }

  async function applyPreset(presetName, presetText) {
    if (text.trim() && !await ask("Заменить текст образцом?")) return;
    text = presetText;
    if (!name.trim()) name = presetName;
  }

  async function changeCharacter(write, message) {
    if (busy) return;
    busy = true;
    errorMessage = "";
    try {
      await write();
      if (!disposed) closeEditor();
      await reload();
      if (disposed) return;
      prompts = S.prompts;
      profiles = S.profiles;
      toast(message);
    } catch (error) {
      if (disposed) return;
      if (dialog.open) errorMessage = error.message;
      else toast(error.message, true);
    } finally {
      busy = false;
    }
  }

  function save(event) {
    event.preventDefault();
    if (!canSave) return;
    const character = { id: editing?.id || "", name: name.trim(), text: text.trim() };
    void changeCharacter(() => api("PUT", "/api/prompt", character), "Характер сохранён");
  }

  async function deleteCharacter() {
    if (!editing || used || busy || !await ask(`Удалить характер «${editing.name}»?`)) return;
    const url = "/api/prompt?id=" + encodeURIComponent(editing.id);
    void changeCharacter(() => api("DELETE", url), "Удалено");
  }

  // Ночная смена: тумблер и время в /api/settings, панель после сохранения перечитывает /api/state.
  let rotationOn = $state.raw(Boolean(S.character_rotation));
  let rotationTime = $state.raw(S.character_rotation_time || "04:00");
  let rotationBusy = $state(false);

  async function saveRotation(key, value) {
    if (rotationBusy) return;
    rotationBusy = true;
    try {
      await api("PUT", "/api/settings", { [key]: value });
      await reload();
      if (disposed) return;
      rotationOn = S.character_rotation;
      rotationTime = S.character_rotation_time;
    } catch (error) {
      if (!disposed) toast(error.message, true);
    } finally {
      rotationBusy = false;
    }
  }

  function changeRotationTime(event) {
    const input = event.currentTarget;
    const value = input.value;
    input.value = rotationTime;
    if (value) void saveRotation("character_rotation_time", value);
  }
</script>

<header class="ph"><h1>Характеры</h1><p class="sub">Стиль общения. Выбирается в профиле ассистента или у человека в разделе «Люди».</p></header>

<section class="sec">
  <div class="sec-h"><h2>Смена по ночам</h2></div>
  <div class="sec-b">
    <div class="f">
      <label for="character-rotation">Менять характер каждую ночь</label>
      <SettingSelect id="character-rotation" label="Менять характер каждую ночь" value={rotationOn}
        disabled={rotationBusy} onchange={(next) => saveRotation("character_rotation", next)} />
      <small>Раз в сутки активный ассистент меняет свой характер на другой из списка.
        Время учитывает часовой пояс профиля. Если включить после указанного времени, характер может смениться сразу.</small>
    </div>
    {#if rotationOn}
      <div class="f">
        <label for="character-rotation-time">Время смены</label>
        <input type="time" id="character-rotation-time" value={rotationTime} disabled={rotationBusy}
          onchange={changeRotationTime}>
        {#if prompts.length < 2}
          <small>Для смены нужны хотя бы два характера.</small>
        {:else if !profiles.find((profile) => profile.id === S.active)?.prompt}
          <small>Сначала выберите характер в профиле активного ассистента.</small>
        {/if}
      </div>
    {/if}
  </div>
</section>

{#if prompts.length > 4 || query}
  <div class="service-search">{@html icon("search")}<input type="search" aria-label="Поиск по характерам" placeholder="Найти характер" bind:value={query} bind:this={queryInput}/>{#if query}<button type="button" class="pref-clear" aria-label="Очистить поиск" title="Очистить поиск" onclick={()=>{query="";queryInput?.focus()}}>{@html icon("x")}</button>{/if}</div>
{/if}

<section class="sec">
  <div class="sec-h"><h2>Список</h2></div>
  <div class="sec-b">
    {#each filtered as character (character.id)}
      {@const assigned = profiles.filter((profile) => profile.prompt === character.id)}
      <div class="f">
        <label for={"character-" + character.id}>{character.name}</label>
        <button id={"character-" + character.id} class="btn" type="button" aria-label={`Изменить «${character.name}»`}
          onclick={() => openEditor(character)}>Изменить</button>
        <small class={styles.preview}>{assigned.length ? "У " + assigned.map((profile) => profile.name).join(", ") + " · " : ""}{character.text}</small>
      </div>
    {:else}
      {#if query}<p class="muted">Характер не найден.</p>{/if}
    {/each}
    <div class="f">
      <label for="character-new">Новый характер</label>
      <button id="character-new" class="btn" type="button" onclick={() => openEditor()}>Создать</button>
      {#if !prompts.length}<small>Можно начать с образца: дворецкий, кореш, учёный, лаконичный.</small>{/if}
    </div>
  </div>
</section>

<dialog class={styles.dialog} bind:this={dialog} oncancel={cancelEditor} aria-labelledby="character-editor-title">
  <form class={styles.editor} onsubmit={save}>
    <div class="card-head">
      <h2 id="character-editor-title">{editing ? `Изменить «${editing.name}»` : "Новый характер"}</h2>
      <button class="ib" type="button" onclick={closeEditor} disabled={busy} aria-label="Закрыть">{@html icon("x")}</button>
    </div>
    <div class="f">
      <label for="character-name">Название</label>
      <input id="character-name" bind:this={nameInput} bind:value={name} disabled={busy}
        type="text" maxlength="40" placeholder="Например, Дворецкий" autocomplete="off">
    </div>
    <div class="f" role="group" aria-labelledby="character-presets">
      <span class="lbl" id="character-presets">Начать с образца</span>
      <div class={styles.presets}>
        {#each presets as [presetName, presetText] (presetName)}
          <button class={["chip", styles.preset]} type="button" disabled={busy}
            onclick={() => applyPreset(presetName, presetText)}>{presetName}</button>
        {/each}
      </div>
    </div>
    <div class="f">
      <div class={styles.textLabel}>
        <label class="lbl" for="character-text">Как он говорит</label>
        <span class="meta" id="character-count">{text.length} симв.{#if text.length > 3500} ChatGPT может забыть такой длинный характер, надёжнее до 3500{/if}</span>
      </div>
      <textarea class="big" id="character-text" bind:value={text} disabled={busy}
        aria-describedby="character-count"
        placeholder="Ты — Джарвис… Опишите манеру: тон, обращение, длину ответов, любимые словечки"></textarea>
    </div>
    <p class="note">Пишите от второго лица: «Ты — …». Не вставляйте ключи и пароли — текст уходит модели с каждым разговором.</p>
    {#if errorMessage}
      <p class="err" role="alert">{errorMessage}</p>
    {/if}
    <div class="row">
      <button class="btn primary save" type="submit" disabled={!canSave}>Сохранить</button>
      <button class="btn ghost" type="button" onclick={closeEditor} disabled={busy}>Отмена</button>
      {#if editing && !used}
        <span class="spacer"></span>
        <button class="btn ghost danger" type="button" onclick={deleteCharacter} disabled={busy}>Удалить</button>
      {/if}
    </div>
  </form>
</dialog>
