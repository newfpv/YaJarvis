<script>
  import { untrack, getContext } from "svelte";
  const choose = getContext("openAssistantPicker");
  import { api, tip } from "#helpers/core.js";
  import { avatar, profileWakeWords } from "#state/panelState.js";
  import styles from "./ProfileBasics.module.css";

  // Цвет ассистента: значок в списке и кольцо колонки, когда он слушает и отвечает.
  const colors = [[1, "#4fd1c5"], [2, "#3ddc84"], [3, "#ffb020"], [4, "#ff4d8d"], [5, "#00b4ff"], [6, "#b04dff"]];
  let {
    tabs,
    visible,
    initial,
    prompts,
    dot = false,
    wakeProfiles = [],
    allProfiles = [],
    profileId = "",
    standalone = {},
    wakeTraining = false,
    isNew,
    active,
    onedit,
    ring = "",
    previewAvailable = false,
    ledEnabled = true,
    onlight = () => {},
  } = $props();
  let ringColor = $state(untrack(() => ring || ""));

  function chooseRing(next, show) {
    if (next !== ringColor) {
      ringColor = next;
      onlight({ listening: next, thinking: next, speaking: next });
    }
    if (show && previewAvailable && ledEnabled) {
      void api("POST", "/api/leds/preview", { mode: "listening", color: next }).catch(() => {});
    }
  }

  function chooseColor(index, hex) {
    edit("color", index);
    chooseRing(hex, true);
  }
  let draft = $state({
    ...untrack(() => initial),
    wake_words: [...untrack(() => initial.wake_words || [])],
  });
  let savedName = $state(untrack(() => initial.name));

  function edit(field, value) {
    if (draft[field] === value) return;
    draft[field] = value;
    onedit({ [field]: value });
  }

  function wakeOwner(value) {
    if (!value) return null;
    return (allProfiles || []).find((p) => p.id !== profileId && profileWakeWords(p).includes(value)) || null;
  }

  function toggleWakeWord(value, checked) {
    const current = Array.isArray(draft.wake_words) ? draft.wake_words : [];
    const next = checked
      ? (current.includes(value) ? current : [...current, value])
      : current.filter((item) => item !== value);
    draft.wake_words = next;
    onedit({ wake_words: next });
  }

  let wakeOptions = $derived.by(() => {
    const selected = new Set(draft.wake_words || []);
    const customList = (wakeProfiles || []).filter((w) => w.id);
    const knownCustom = new Set(customList.map((w) => "profile:" + w.id));
    const options = [
      { value: "jarvis", label: "Джарвис", tag: "", available: true, needStandalone: false },
      {
        value: "alice",
        label: "Алиса",
        tag: "",
        available: Boolean(standalone?.alice_wake_available),
        needStandalone: !standalone?.alice_word_free,
      },
      {
        value: "yandex",
        label: "Яндекс",
        tag: "",
        available: Boolean(standalone?.yandex_wake_available),
        needStandalone: false,
        besideAlice: !standalone?.alice_word_free,
      },
      ...customList.map((wp) => ({
        value: "profile:" + wp.id,
        label: wp.phrase,
        tag: "своё слово",
        available: true,
        needStandalone: false,
      })),
    ];
    for (const val of draft.wake_words || []) {
      if (val.startsWith("profile:") && !knownCustom.has(val)) {
        options.push({
          value: val,
          label: val,
          tag: "модель не найдена",
          available: false,
          needStandalone: false,
        });
      }
    }
    return options.map((opt) => {
      const checked = selected.has(opt.value);
      const owner = wakeOwner(opt.value);
      const disabled = Boolean(owner) || (!checked && !opt.available);
      return { ...opt, checked, owner, disabled };
    });
  });

  export function updateSavedName(name, updateDraft) {
    savedName = name;
    if (updateDraft) draft.name = name;
  }

  export function updateSavedWakeWords(wakeWords) {
    draft.wake_words = Array.isArray(wakeWords) ? [...wakeWords] : [];
  }
</script>

<header class="ph who" class:selectable={!isNew}>
  {#if !isNew}<button class="profile-picker" type="button" aria-label="Выбрать ассистента" aria-haspopup="dialog" onclick={choose}></button>{/if}
  <span id="pav" class="ringbox">{@html avatar(draft, true)}</span>
  <div>
    <h1>{isNew ? "Новый ассистент" : savedName}</h1>
    <p class="sub">{isNew ? "Свой голос, модель и характер" : "Отзывается на свои слова активации"}</p>
  </div>
</header>

{@render tabs()}
<section class="sec" id="profile-basics" class:hidden={!visible}>
  <div class="sec-h">
    <h2>Основное</h2>
    <p>Имя, характер и слова активации</p>
  </div>
  <div class="sec-b">
    <div class="f">
      <label for="p-name">Имя {@html tip("Как ассистент называется в списке слева. На слово активации не влияет.")}</label>
      <input id="p-name" type="text" maxlength="40" value={draft.name} placeholder="Например, Джарвис"
        oninput={(event) => edit("name", event.currentTarget.value)}>
    </div>
    <div class="f">
      <label for="p-color">Цвет {@html tip("Цвет значка в списке и кольца колонки, когда этот ассистент слушает и отвечает. Нажмите цвет — колонка покажет его на 3 секунды.")}</label>
      <div class="ctl colors" id="p-color" role="group" aria-label="Цвет ассистента">
        {#each colors as [color, hex] (color)}
          <button class={"av c" + color} class:on={draft.color === color && (!ringColor || ringColor === hex)} data-c={color} type="button"
            aria-label={"Цвет " + color} aria-pressed={draft.color === color} onclick={() => chooseColor(color, hex)}></button>
        {/each}
        <label class="swatch custom" class:on={!!ringColor && !colors.some(([, hex]) => hex === ringColor)} style:--c={ringColor || "#ffffff"}
          title="Свой цвет кольца">
          <input type="color" aria-label="Свой цвет кольца" value={ringColor || "#ffffff"}
            oninput={(event) => chooseRing(event.currentTarget.value, false)}
            onchange={(event) => chooseRing(event.currentTarget.value, true)}>
        </label>
      </div>
      {#if previewAvailable && !ledEnabled}
        <small>Подсветка во время разговора выключена, поэтому кольцо не загорится (цвет значка в списке сохранится). Включите её в <a class="lnk" href="/speaker#light">настройках колонки → Подсветка</a>.</small>
      {/if}
    </div>
    <div class="f">
      <label for="p-prompt">Характер {@html tip("Системный промпт: кто такой Джарвис и как он общается. Характеры редактируются в разделе «Характеры».")}</label>
      <select id="p-prompt" disabled={dot} aria-describedby={dot ? "dot-prompt-note" : undefined} value={draft.prompt} onchange={(event) => edit("prompt", event.currentTarget.value)}>
        {#each prompts as prompt (prompt.id)}
          <option value={prompt.id}>{prompt.name}</option>
        {/each}
      </select>
      {#if dot}
        <p id="dot-prompt-note" class="muted">У Dot свой характер в ChatGPT. Чтобы использовать выбранный здесь характер, откройте вкладку «Модель» и выберите GPT-Live.</p>
      {/if}
    </div>
    <div class="f">
      <span class="lbl">Слова активации {@html tip("Отметьте одно или несколько слов для этого ассистента. Одно слово нельзя назначить сразу двум ассистентам.")}</span>
      <div class={styles.wakeList} id="p-wake-words" role="group" aria-label="Слова активации">
        {#each wakeOptions as opt (opt.value)}
          <label class={[styles.wakeItem, opt.checked && styles.checked, opt.disabled && styles.disabled]}>
            <span class={styles.wakeMeta}>
              <span class={styles.wakeTitleRow}>
                <span class={styles.wakeTitle}>{opt.label}</span>
                {#if opt.tag}<span class={styles.wakeTag}>{opt.tag}</span>{/if}
              </span>
              {#if opt.owner}
                <span class={styles.wakeNote}>Занято: {opt.owner.name}</span>
              {:else if !opt.available}
                <span class={styles.wakeNote}>Модель не найдена на этой прошивке</span>
              {:else if opt.needStandalone}
                <span class={styles.wakeNote}>Сейчас на это слово отвечает сама Алиса. Чтобы его получил Джарвис, сначала выберите «Отвечает только „Джарвис“» в разделе «Алиса и Джарвис»</span>
              {:else if opt.besideAlice}
                <span class={styles.wakeNote}>Сама Алиса должна откликаться на «Алиса»: приложение «Дом с Алисой», «Ассистент», «Откликаться на имя»</span>
              {:else if opt.value.startsWith("profile:") && !wakeTraining}
                <span class={styles.wakeNote}>Включите плагин «Обучение слова», чтобы фраза работала</span>
              {/if}
            </span>
            <span class="sw">
              <input type="checkbox" checked={opt.checked} disabled={opt.disabled}
                onchange={(event) => toggleWakeWord(opt.value, event.currentTarget.checked)}>
              <span class="tr"></span>
            </span>
          </label>
        {/each}
      </div>
      {#if wakeOptions.some((opt) => opt.checked && opt.needStandalone)}
        <small class="muted">Чтобы слово запускало выбранного ассистента, выберите «Отвечает только „Джарвис“» в разделе «Алиса и Джарвис» или включите там «Режим без Алисы» и перезагрузите станцию, если она попросит.</small>
      {:else if wakeTraining}
        <small class="muted">Свои слова можно записать и обучить в разделе <a href="/plugins/training">Обучение слова</a>.</small>
      {:else}
        <small class="muted">Чтобы добавить своё слово активации, включите плагин «Обучение слова» в разделе «Подключения».</small>
      {/if}
    </div>
  </div>
</section>
