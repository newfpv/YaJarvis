<script module>
  const defaultVoices = { openai: "cedar", gemini: "Charon", chatgpt: "cove", grok: "rex" };
  const groupKeys = { gemini: "gemini_voice_groups", chatgpt: "chatgpt_voice_groups", grok: "grok_voice_groups" };
  const manualPreview = Symbol();
  const fallbackPreview = Symbol();
  // Голоса каталога Gemini (с дефисом в ID) старые модели не знают.
  const isCatalogVoice = (id) => String(id || "").includes("-");
  const genders = { male: "мужской", female: "женский", neutral: "нейтральный" };
  const pitches = { low: "низкий", medium: "средний", high: "высокий" };
  let languageNames;
  try { languageNames = new Intl.DisplayNames(["ru"], { type: "language" }); } catch { /* старый браузер */ }
  function languageName(code) {
    if (code === "mul") return "Многоязычные";
    if (!code) return "Другие";
    try { return languageNames?.of(code) || code; } catch { return code; }
  }
  function catalogNote(item) {
    return [genders[item.gender] || item.gender, pitches[item.pitch] && pitches[item.pitch] + " голос"].filter(Boolean).join(", ");
  }

  function voiceGroups(state, engine) {
    return state[groupKeys[engine] || "voice_groups"] || [];
  }

  // Встроенные голоса остаются доступны и без ответа Gemini. Для старых
  // моделей сохраняем регистр ID из локального списка (например, Charon).
  function geminiCatalog(groups, remote) {
    const voices = new Map();
    for (const { items } of groups) {
      for (const { id, name, note } of items) {
        voices.set(id.toLowerCase(), { id, name, description: note, lang: isCatalogVoice(id) ? "ru-RU" : "mul" });
      }
    }
    for (const item of remote) {
      const key = item.id.toLowerCase();
      const local = voices.get(key);
      voices.set(key, {
        ...item, id: local?.id || item.id, name: item.name || local?.name || item.id,
        lang: item.lang || local?.lang || "mul", description: item.description || local?.description,
      });
    }
    return [...voices.values()];
  }
</script>

<script>
  import SettingSelect from "#components/SettingSelect.svelte";
  import { onMount, untrack } from "svelte";
  import { SvelteMap } from "svelte/reactivity";
  import { ask } from "#helpers/ask.js";
  import { api, icon, tip, toast, toastProgress } from "#helpers/core.js";
  import { reload, S } from "#state/panelState.js";
  import styles from "./ProfileVoice.module.css";
  import { ageRanges, searchVoices, voiceAge } from "./voiceSearch.js";

  let { initial, profile, onedit, previewModels, dirty = false, profileId = "" } = $props();
  const controller = new AbortController();
  const { signal } = controller;
  const initialProfile = untrack(() => initial);
  let draft = $state({ ...initialProfile });
  const ttsSelections = new Map([[initialProfile.ttsProvider, initialProfile.ttsVoice || ""]]);
  const pluginVoices = new SvelteMap();
  const geminiTtsDefaultVoice = "Kore";
  const geminiTtsVoices = [
    ["Zephyr", "светлый"], ["Puck", "энергичный"], ["Charon", "низкий"], ["Kore", "спокойный"],
    ["Fenrir", "напористый"], ["Leda", "юный"], ["Orus", "уверенный"], ["Aoede", "лёгкий"],
    ["Callirrhoe", "ровный"], ["Autonoe", "светлый"], ["Enceladus", "хрипловатый"], ["Iapetus", "чистый"],
    ["Umbriel", "беззаботный"], ["Algieba", "мягкий"], ["Despina", "мягкий"], ["Erinome", "чистый"],
    ["Algenib", "хриплый"], ["Rasalgethi", "мужественный"], ["Laomedeia", "бодрый"], ["Achernar", "мягкий"],
    ["Alnilam", "уверенный"], ["Schedar", "ровный"], ["Gacrux", "зрелый"], ["Pulcherrima", "выразительный"],
    ["Achird", "дружелюбный"], ["Zubenelgenubi", "неформальный"], ["Vindemiatrix", "нежный"], ["Sadachbia", "живой"],
    ["Sadaltager", "знающий"], ["Sulafat", "тёплый"],
  ].map(([id, note]) => ({ id, name: id, note }));
  let engine = $state("");
  let ttsProvider = $state("");
  let ready = $state(false);
  let hasOptions = $state(false);
  let customVoices = $state.raw(S.live_voices);
  let elevenVoices = $state.raw(null);
  let elevenLoading = $state(false);
  let elevenError = $state("");
  let previewVoice = $state(null);
  let previewPhase = $state("");
  let previewRequest;
  let previewTimer;
  let previewProgressToast;
  const phaseLabels = {
    queued: "Ожидание предыдущей пробы…",
    checking_speaker: "Проверяю, свободна ли колонка…",
    checking_cache: "Проверяю сохранённый образец…",
    connecting: "Подключаю голосовой движок…",
    generating: "Генерирую образец — это может занять до 25 секунд…",
    playing: "Воспроизвожу на колонке…",
  };
  let catalogDialog = $state();
  let catalog = $state.raw(null);
  let catalogLoading = $state(false);
  let catalogError = $state("");
  let catalogQuery = $state("");
  let catalogLang = $state("");
  let catalogGender = $state("");
  let catalogPitch = $state("");
  let likes = $state.raw(S.settings?.gemini_voice_likes || []);
  let likeBusy = $state(false);
  let catalogAge = $state("");
  let catalogLimit = $state(60);
  let catalogRequest;
  let wake = $state.raw(null);
  let wakeBusy = $state(false);
  let wakeTimer;
  let replyRequest = 0;
  let name = $state("");
  let prompt = $state("");
  let savingVoice = $state(false);

  let classic = $derived(engine === "classic");
  let eleven = $derived(ttsProvider === "elevenlabs");
  let noneTts = $derived(classic && ["none", "alice"].includes(ttsProvider));
  let geminiTts = $derived(classic && ttsProvider === "gemini");
  let pluginTts = $derived(classic && !eleven && !noneTts && ttsProvider !== "openai" && !geminiTts);
  let pluginVoicesState = $derived(pluginVoices.get(ttsProvider));
  let configuredModel;
  let provider = $derived(S.realtime_plugins?.find(item => item.id === engine));
  let model = $derived(provider?.catalogue?.models.find(item => item.id === profile.live_model));
  let availableVoices = $derived(provider?.catalogue?.voices[model?.voices]?.items || []);
  let selected = $derived(provider ? profile.voice : classic || eleven ? draft.ttsVoice : draft.voice);
  let groups = $derived(voiceGroups(S, classic ? ttsProvider : engine).map((group) => ({
    name: group.name,
    items: group.voices.map((item) => ({ id: item.ID, name: item.name || item.ID, note: item.Note })),
  })));
  let subscriptionVoices = $derived(engine === "chatgpt" ? groups.flatMap(group => group.items).map(item => ({
    ...item, name: item.id === "rindo" ? "Rindō" : item.name.charAt(0).toUpperCase() + item.name.slice(1),
  })) : []);
  let gemini = $derived(engine === "gemini");
  let fallbackVoices = $derived(gemini
    ? voiceGroups(S, "gemini").flatMap((group) => group.voices).filter((item) => !isCatalogVoice(item.ID))
    : []);
  // Как ядро: свой запасной голос, иначе основной, а русский — похожим классическим.
  let fallbackVoice = $derived(draft.voiceFallback
    || (isCatalogVoice(draft.voice) ? (String(draft.voice).includes("podcaster") ? "Sulafat" : "Charon") : draft.voice || "Charon"));
  let catalogLangs = $derived.by(() => {
    const counts = new Map();
    for (const item of catalog || []) counts.set(item.lang, (counts.get(item.lang) || 0) + 1);
    return [...counts].map(([code, count]) => ({ code, count, name: languageName(code) }))
      .sort((a, b) => (b.code === "ru-RU") - (a.code === "ru-RU") || a.name.localeCompare(b.name, "ru"));
  });
  let catalogSearch = $derived(searchVoices(catalog || [], catalogQuery,
    { lang: catalogLang, gender: catalogGender, pitch: catalogPitch, age: catalogAge }));
  let catalogShown = $derived(catalogSearch.items);
  let activeFilters = $derived([catalogLang, catalogGender, catalogAge, catalogPitch].filter(Boolean).length);
  let likedIds = $derived(new Set(likes.map((item) => item.id)));
  let likedItems = $derived(likes.map((item) => ({ id: item.id, name: item.name || item.id, note: item.note, liked: true })));
  // Текущий голос показываем один раз — в избранном или рядом с каталогом.
  let catalogPick = $derived.by(() => {
    if (!gemini || !draft.voice || likedIds.has(draft.voice)) return null;
    const local = groups.flatMap(group => group.items).find(item => item.id === draft.voice);
    if (local) return local;
    const meta = catalog?.find((item) => item.id === draft.voice);
    return { id: draft.voice, name: meta?.name || draft.voice };
  });
  let customItems = $derived(customVoices.map((item) => ({ id: item.id, name: item.name, note: item.prompt, custom: true })));

  onMount(() => {
    if (profileId) void refreshReplies();
    return () => {
    clearTimeout(wakeTimer);
    catalogRequest?.abort();
    controller.abort();
    previewRequest?.abort();
    clearInterval(previewTimer);
    previewProgressToast?.clear();
    previewPhase = "";
    if (previewRequest) void api("POST", "/api/preview/cancel", {}).catch(() => {});
    };
  });

  export function configure(nextEngine, provider, available, optionsExist, modelId) {
    if (engine !== nextEngine || ttsProvider !== provider || !available || configuredModel !== modelId) {
      configuredModel = modelId;
      previewRequest?.abort();
      if (previewRequest) void api("POST", "/api/preview/cancel", {}).catch(() => {});
      clearInterval(previewTimer);
      previewProgressToast?.clear();
      previewProgressToast = undefined;
      previewVoice = null;
      previewPhase = "";
    }
    engine = nextEngine;
    ttsProvider = provider;
    ready = available;
    hasOptions = optionsExist;
    if (!available || S.realtime_plugins?.some(p => p.id === nextEngine)) return;
    if (nextEngine === "classic" || nextEngine === "eleven_realtime") {
      choose(ttsSelections.get(provider) || "", false);
    }
    if (provider === "elevenlabs") {
      if (elevenVoices === null && !elevenError) void refreshEleven();
      return;
    }
    if (nextEngine === "classic" && ["none", "alice"].includes(provider)) {
      return;
    }
    if (nextEngine === "classic" && provider === "gemini") {
      if (!draft.ttsVoice) choose(geminiTtsDefaultVoice, false);
      return;
    }
    if (nextEngine === "classic" && provider !== "openai") {
      void loadPluginVoices(provider);
      return;
    }
    draft.voice = profile.voice;
    selectDefaultVoice(false);
  }

  function selectDefaultVoice(dirty) {
    if (engine === "openai" && customVoices.some((item) => item.id === draft.voice)) return;
    if (engine === "gemini" && isCatalogVoice(draft.voice)) return;
    const current = String(selected || "").toLowerCase();
    const match = voiceGroups(S, classic ? ttsProvider : engine).flatMap((group) => group.voices)
      .find((item) => item.ID.toLowerCase() === current);
    choose(match?.ID || (classic ? "alloy" : defaultVoices[engine] || "cedar"), dirty);
  }

  export async function refreshEleven() {
    if (!ready || ttsProvider !== "elevenlabs" || elevenLoading) return;
    elevenLoading = true;
    elevenError = "";
    try {
      const data = await api("GET", "/api/elevenlabs/voices", undefined, { signal });
      elevenVoices = (data.voices || []).map((item) => ({
        id: item.voice_id,
        name: item.name,
        note: [item.category, item.labels?.language].filter(Boolean).join(" · "),
      }));
    } catch (error) {
      if (!signal.aborted) elevenError = error.message;
    } finally {
      elevenLoading = false;
    }
  }

  async function loadPluginVoices(provider) {
    if (pluginVoices.has(provider)) return;
    pluginVoices.set(provider, { loading: true, items: [] });
    try {
      const { voices } = await api("GET", "/api/tts/voices?provider=" + encodeURIComponent(provider), undefined, { signal });
      const items = new Map();
      for (const item of voices || []) {
        const id = item.id || item.voice_id || item.ID;
        if (id) items.set(id, { id, name: item.name || id, note: item.note || item.Note });
      }
      pluginVoices.set(provider, { items: [...items.values()] });
    } catch (error) {
      if (!signal.aborted) pluginVoices.set(provider, { error: error.message });
    }
  }

  function choose(id, dirty = true) {
    if (provider) {
      onedit({ voice: id }, dirty);
      return;
    }
    if (engine === "classic" || engine === "eleven_realtime") {
      ttsSelections.set(ttsProvider, id);
      if (draft.ttsVoice === id) return;
      draft.ttsVoice = id;
      onedit({ tts_voice: id }, dirty);
    } else {
      if (draft.voice === id) return;
      draft.voice = id;
      onedit({ voice: id }, dirty);
    }
  }

  async function preview(id, trigger = id, label = id, override = {}) {
    previewRequest?.abort();
    previewProgressToast?.clear();
    clearInterval(previewTimer);
    const request = new AbortController();
    const caption = String(label || "").trim();
    const formatStatus = (text) => (caption ? `${caption}: ${text}` : text);
    const notice = toastProgress(formatStatus(phaseLabels.queued));
    previewRequest = request;
    previewProgressToast = notice;
    previewVoice = trigger;
    previewPhase = "queued";
    let lastPhase = "queued";
    try {
      let polling = false;
      const poll = async () => {
        if (polling || request.signal.aborted || previewRequest !== request) return;
        polling = true;
        try {
          const status = await api("GET", "/api/preview/status", undefined, { signal: request.signal });
          const voiceMatches = !id || String(status.voice || "").toLowerCase() === String(id).toLowerCase();
          if (previewRequest === request && voiceMatches && phaseLabels[status.phase]
              && status.phase !== lastPhase) {
            lastPhase = status.phase;
            previewPhase = status.phase;
            notice.update(formatStatus(phaseLabels[status.phase]));
          }
        } catch { /* The main preview request shows any actionable error. */ }
        finally { polling = false; }
      };
      previewTimer = setInterval(poll, 450);
      const response = await api("POST", "/api/preview", { voice: id, engine, ...previewModels(engine), ...override }, { signal: request.signal });
      if (previewRequest === request && !response.interrupted) {
        notice.finish(response.unavailable ? "У голоса нет бесплатного демо и сохранённой пробы"
          : response.cached ? "Сохранённая проба прозвучала на колонке"
          : override.sample === "free" ? "Демо прозвучало на колонке"
          : "Голос записан в кеш и прозвучал на колонке");
      }
    } catch (error) {
      if (!request.signal.aborted && previewRequest === request) notice.finish(error.message, true);
    } finally {
      if (previewRequest === request) {
        clearInterval(previewTimer);
        previewTimer = undefined;
        previewRequest = undefined;
        previewProgressToast = undefined;
        previewVoice = null;
        previewPhase = "";
        notice.clear();
      }
    }
  }

  async function syncCustomVoices() {
    try {
      await reload();
      if (!signal.aborted) customVoices = S.live_voices;
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    }
  }

  async function createVoice(event) {
    event.preventDefault();
    if (savingVoice) return;
    savingVoice = true;
    const previous = draft.voice;
    const values = { name: name.trim(), prompt: prompt.trim() };
    try {
      const { id } = await api("POST", "/api/voices", values, { signal });
      customVoices = [...customVoices, { id, ...values }];
      if (engine === "openai" && draft.voice === previous) choose(id);
      toast("Голос создан — послушайте его кнопкой рядом");
      await syncCustomVoices();
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      savingVoice = false;
    }
  }

  async function deleteVoice(id) {
    if (savingVoice || !await ask("Удалить этот голос из списка?")) return;
    savingVoice = true;
    try {
      await api("DELETE", "/api/voices?id=" + encodeURIComponent(id), undefined, { signal });
      customVoices = customVoices.filter((item) => item.id !== id);
      if (engine === "openai" && draft.voice === id) selectDefaultVoice(true);
      await syncCustomVoices();
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      savingVoice = false;
    }
  }

  function openCatalog() {
    catalogDialog?.showModal();
    void loadCatalog();
  }

  // Каждый раз свежий список прямо из API Gemini, без кеша.
  async function loadCatalog() {
    catalogRequest?.abort();
    const request = new AbortController();
    catalogRequest = request;
    catalogLoading = true;
    catalogError = "";
    try {
      const { voices } = await api("GET", "/api/gemini/voices", undefined, { signal: request.signal });
      if (request.signal.aborted) return;
      catalog = geminiCatalog(groups, voices || []);
    } catch (error) {
      if (request.signal.aborted) return;
      catalogError = error.message;
      catalog = geminiCatalog(groups, []);
      catalogQuery = "";
      resetFilters();
    } finally {
      if (catalogRequest === request) {
        if (catalogLang && !catalog?.some((item) => item.lang === catalogLang)) catalogLang = "";
        catalogLimit = 60;
        catalogLoading = false;
      }
    }
  }

  function resetFilters() {
    catalogLang = "";
    catalogGender = "";
    catalogAge = "";
    catalogPitch = "";
    catalogLimit = 60;
  }

  // Понравившиеся голоса каталога хранятся в общих настройках и видны во всех профилях Gemini.
  async function toggleLike(id, meta) {
    if (likeBusy) return;
    const liked = likedIds.has(id);
    const next = liked ? likes.filter((item) => item.id !== id)
      : [...likes, { id, name: meta?.name || id, note: meta ? [catalogNote(meta), voiceAge(meta) && voiceAge(meta) + " лет", languageName(meta.lang)].filter(Boolean).join(", ") : "" }];
    likeBusy = true;
    try {
      await api("PUT", "/api/settings", { gemini_voice_likes: next }, { signal });
      likes = next;
      if (S.settings) S.settings.gemini_voice_likes = next;
      toast(liked ? "Голос убран из понравившихся" : "Голос добавлен в понравившиеся");
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      likeBusy = false;
    }
  }

  function pickCatalog(id) {
    choose(id);
    catalogDialog?.close();
  }

  function wakeQuery() {
    return "?profile=" + encodeURIComponent(profileId);
  }

  export async function refreshReplies() {
    if (!profileId || signal.aborted) return;
    const seq = ++replyRequest;
    clearTimeout(wakeTimer);
    const path = "/api/wake-replies" + wakeQuery();
    try {
      const a = await api("GET", path, undefined, { signal });
      if (seq !== replyRequest || signal.aborted) return;
      wake = a;
      if (wake.running || wake.busy) wakeTimer = setTimeout(refreshReplies, 1200);
    } catch {
      if (!signal.aborted && seq === replyRequest) wakeTimer = setTimeout(refreshReplies, 3000);
    }
  }

  async function wakeAction(method, path, message) {
    if (wakeBusy) return;
    wakeBusy = true;
    ++replyRequest;
    clearTimeout(wakeTimer);
    try {
      const status = await api(method, path + wakeQuery(), undefined, { signal });
      wake = status;
      if (message) toast(typeof message === "function" ? message(status) : message);
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      wakeBusy = false;
      void refreshReplies();
    }
  }

  async function generateWake() {
    const missing = Math.max(0, (wake?.total || 12) - (wake?.ready || 0));
    if (!await ask(`Сгенерировать ${missing} коротких фраз голосом «${wake?.voice}» через ${wake?.engine_name}? Это потратит запросы и может задеть лимит. На лимите генерация остановится, готовые фразы сохранятся.`)) return;
    void wakeAction("POST", "/api/wake-replies/generate", (next) => next?.running ? "Генерация откликов запущена" : "Все отклики уже готовы");
  }

  async function clearWake() {
    if (!await ask("Очистить быстрые отклики этого ассистента?")) return;
    void wakeAction("DELETE", "/api/wake-replies", "Отклики очищены");
  }

  function chooseFallback(id) {
    if ((draft.voiceFallback || "") === id) return;
    draft.voiceFallback = id;
    onedit({ voice_fallback: id });
  }

  function changeVolume(event) {
    const volume = event.currentTarget.valueAsNumber;
    if (volume === draft.volume) return;
    draft.volume = volume;
    onedit({ volume });
  }
</script>

{#snippet options(items, more = false)}
  <div class={["voices", (gemini || engine === "chatgpt") && styles.controls]}>
    {#if items.length && !more}
    <select aria-label="Голос" value={items.some(item => item.id === selected) ? selected : ""}
      onchange={ev => choose(ev.currentTarget.value)}>
      {#if !items.some(item => item.id === selected)}<option value="" disabled>Выберите голос</option>{/if}
      {#each items as item (item.id)}
        <option value={item.id}>{item.name}{item.note ? " · " + item.note : ""}</option>
      {/each}
    </select>
    {/if}
    {#each items.filter(item => item.id === selected) as item (item.id)}
      <div class="row">
        {#if more}<span class={styles.currentVoice}>{item.name}</span>{/if}
        {#if !provider || model?.sample}
        <button class="ib {styles.action}" type="button" data-play={item.id}
          title={previewVoice === item.id ? (previewPhase === "playing" ? "Говорит на колонке" : "Готовлю образец на колонке…") : "Послушать на колонке"}
          aria-label={previewVoice === item.id ? (previewPhase === "playing" ? "Воспроизводится голос " : "Готовится голос ") + item.name : "Послушать голос " + item.name} aria-busy={previewVoice === item.id}
          disabled={provider ? previewVoice !== null : previewVoice === item.id} onclick={() => preview(item.id, item.id, item.name, provider ? { sample: "free" } : {})}>
          {#if previewVoice === item.id && previewPhase === "playing"}
            <span class={styles.equalizer} aria-hidden="true"><i></i><i></i><i></i></span>
          {:else if previewVoice === item.id}
            <span class={styles.spinner} aria-hidden="true"></span>
          {:else}
            {@html icon("play", "solid")}
          {/if}
        </button>
        {/if}
        {#if item.liked}
          <button class="ib liked {styles.action}" type="button" title="Убрать из понравившихся"
            aria-label={"Убрать из понравившихся " + item.name} disabled={likeBusy} onclick={() => toggleLike(item.id)}>
            {@html icon("heart")}
          </button>
        {/if}
        {#if item.custom}
          <button class="ib {styles.action}" type="button" data-delv={item.id} title="Удалить голос"
            aria-label={"Удалить голос " + item.name} disabled={savingVoice} onclick={() => deleteVoice(item.id)}>
            {@html icon("x")}
          </button>
        {/if}
      </div>
    {/each}
    {#if more}
      <button class="voice {styles.more}" type="button" onclick={openCatalog}>
        <span class="vn"><b>Другие голоса</b><small>Найти и послушать</small></span>
        {@html icon("right")}
      </button>
    {/if}
  </div>
{/snippet}

<section class="sec" id="profile-voice">
  <div class="sec-h">
    <h2>Голос</h2>
    {#if provider}
      {#if provider.running && model?.sample}
        <p>▶ Бесплатно воспроизводит сохранённую пробу или доступное демо. Создание новой пробы оплачивается отдельно.</p>
      {/if}
    {:else if engine === "chatgpt"}
      <p>Первую пробу колонка запрашивает у GPT-Live в рамках лимитов подписки. Повторно она воспроизводит сохранённый образец.</p>
    {:else if gemini}
      <p>Послушайте голос на колонке. Пробу выбранного голоса колонка сохраняет для повторного воспроизведения.</p>
    {:else}
      <p>Кнопка рядом с голосом — колонка скажет им пробную фразу. Первый раз это около цента, дальше фраза играет с самой колонки бесплатно</p>
    {/if}
  </div>
  <div class="sec-b">
    <div id="voices" class="vgroups">
      {#if !ready}
        <p class="note">{hasOptions ? "Выберите движок в разделе «Мозг»." : "Голос появится после настройки плагина."}</p>
      {:else if provider}
        {#if !provider.running}
          <p class="note">Провайдер выключен.</p>
        {:else if !provider.catalogue}
          <p class="note">Голос настраивается в подключении плагина.</p>
        {:else if !model}
          <p class="note">Выберите доступную модель.</p>
        {:else if !availableVoices.length}
          <p class="note">У этой модели нет выбора голоса.</p>
        {:else}
          <div class="vgroup">
            {#if !availableVoices.some(item => item.id === selected)}
              <p class="note">Прежний голос недоступен. Выберите совместимый голос.</p>
            {/if}
            {@render options(availableVoices)}
            {#if provider.catalogue.voices[model.voices].hint}
              <small class="meta">{provider.catalogue.voices[model.voices].hint}</small>
            {/if}
            {#if model.sample && availableVoices.some(item => item.id === selected)}
              <button class="btn" type="button" disabled={previewVoice !== null || provider.catalogue.missing.includes(model.id)}
                onclick={() => preview(selected, selected, selected, { sample: "generate" })}>
                Создать пробу платно · повтор из кеша бесплатно
              </button>
            {/if}
          </div>
        {/if}
      {:else if eleven}
        {#if elevenLoading}
          <p class="note" role="status">Загружаю голоса вашего аккаунта ElevenLabs…</p>
        {:else if elevenError}
          <p class="err" role="status">{elevenError}</p>
        {:else if elevenVoices?.length}
          {@render options(elevenVoices)}
        {:else}
          <p class="note">В аккаунте нет доступных голосов.</p>
        {/if}
      {:else if engine === "chatgpt"}
        {@render options(subscriptionVoices)}
      {:else if classic && ttsProvider === "alice"}
        <p class="note">Ответы озвучивает Алиса на этой колонке. Голос выбирается в настройках Алисы.</p>
      {:else if noneTts}
        <p class="note">Озвучка отключена: команды подтверждаются короткими звуковыми сигналами.</p>
      {:else if geminiTts}
        {@render options(geminiTtsVoices)}
      {:else if pluginTts}
        {#if !pluginVoicesState || pluginVoicesState.loading}
          <p class="note" role="status">Загружаю голоса плагина…</p>
        {:else if pluginVoicesState.error}
          <p class="err" role="status">{pluginVoicesState.error}</p>
        {:else if pluginVoicesState.items.length}
          {@render options(pluginVoicesState.items)}
        {:else}
          <p class="note">Плагин не передал список голосов. Введите ID голоса ниже или оставьте пустым.</p>
        {/if}
      {:else}
        {#if engine === "openai" && customItems.length}
          <div class="vgroup"><div class="gh">Мои голоса</div>{@render options(customItems)}</div>
        {/if}
        {#if gemini && likedItems.length}
          <div class="vgroup"><div class="gh">Понравившиеся · Gemini</div>{@render options(likedItems)}</div>
        {/if}
        {#if gemini}
          <div class="vgroup"><div class="gh">Каталог Gemini Live 1 и Gemini 4 Live</div>
            {@render options(catalogPick ? [catalogPick] : [], true)}
          </div>
        {:else}
          {#each groups as group}
            {#if group.items.length}
              <div class="vgroup"><div class="gh">{group.name}</div>{@render options(group.items)}</div>
            {/if}
          {/each}
        {/if}
      {/if}
    </div>
    {#if ready && gemini}
      <div class="f">
        <label for="p-voice-fallback">Голос на Gemini 3.x и 2.5 {@html tip("При переходе на Gemini 3.x или 2.5 Джарвис будет говорить этим голосом. Эти модели не поддерживают русские голоса из каталога.")}</label>
        <span class="ctl">
          <select id="p-voice-fallback" value={draft.voiceFallback || ""} onchange={(event) => chooseFallback(event.currentTarget.value)}>
            <option value="">{isCatalogVoice(draft.voice) ? `Похожий на основной (${fallbackVoice})` : "Тот же, что основной"}</option>
            {#each fallbackVoices as item (item.ID)}
              <option value={item.ID}>{item.name || item.ID}{item.Note ? " — " + item.Note : ""}</option>
            {/each}
          </select>
          <button class="btn" type="button" aria-busy={previewVoice === fallbackPreview}
            disabled={previewVoice === fallbackPreview}
            onclick={() => preview(fallbackVoice, fallbackPreview, fallbackVoice, { live_model: "gemini-3.8-live" })}>
            {#if previewVoice === fallbackPreview && previewPhase === "playing"}
              <span class={styles.equalizer} aria-hidden="true"><i></i><i></i><i></i></span>
            {:else if previewVoice === fallbackPreview}
              <span class={styles.spinner} aria-hidden="true"></span>
            {/if}
            Послушать
          </button>
        </span>
      </div>
    {/if}
    {#if profileId && ready && !noneTts && wake}
      {@const missingWake = Math.max(0, (wake.total || 12) - (wake.ready || 0))}
      <div class="f">
        <span class="lbl">Быстрый отклик {@html tip("Сразу после «Джарвис» колонка говорит «слушаю», «угу» или другую короткую фразу этим голосом, пока подключается движок. Фразы генерируются один раз и лежат на колонке.")}</span>
        <div class="{styles.wake}">
          <span>
            {#if wake.running}
              Генерирую: <b>{wake.done} из {wake.total}</b>
            {:else}
              Готово <b>{wake.ready} из {wake.total}</b> фраз
            {/if}
            <small>{wake.engine_name} · {wake.voice}</small>
          </span>
          {#if wake.running}
            <button class="btn sm ghost" type="button" disabled={wakeBusy}
              onclick={() => void wakeAction("POST", "/api/wake-replies/cancel", "Останавливаю генерацию")}>Остановить</button>
          {:else if wake.can_generate}
            {#if missingWake > 0}
              <button class="btn sm" type="button" disabled={wakeBusy || dirty || wake.busy} onclick={generateWake}>
                {wake.ready > 0 ? `Догенерировать (${missingWake})` : `Сгенерировать (${missingWake})`}
              </button>
            {/if}
            {#if wake.ready > 0}
              <button class="btn sm ghost" type="button" disabled={wakeBusy || wake.busy || dirty} onclick={clearWake}>Очистить</button>
            {/if}
          {/if}
        </div>
        {#if wake.error}<p class="err" role="alert">{wake.error}</p>{/if}
        {#if !wake.can_generate && wake.missing}<p class="note">{wake.missing}</p>{/if}
        {#if S.settings?.wake_reply_enabled === false}
          <p class="note">Быстрый отклик выключен на странице «Колонка».</p>
        {/if}
      </div>
    {/if}
    {#if ready && pluginTts}
      <div id="p-tts-voice-box" class="f">
        <label for="p-tts-voice-custom">ID голоса (или оставьте пустым по умолчанию)</label>
        <span class="ctl">
          <input id="p-tts-voice-custom" type="text" maxlength="128" value={draft.ttsVoice}
            placeholder="Например, голос из плагина" autocomplete="off"
            oninput={(event) => choose(event.currentTarget.value.trim())}>
          <button class="btn" id="p-tts-voice-test" type="button" aria-busy={previewVoice === manualPreview}
            disabled={previewVoice === manualPreview}
            onclick={() => preview(draft.ttsVoice, manualPreview, draft.ttsVoice)}>
            {#if previewVoice === manualPreview && previewPhase === "playing"}
              <span class={styles.equalizer} aria-hidden="true"><i></i><i></i><i></i></span>
            {:else if previewVoice === manualPreview}
              <span class={styles.spinner} aria-hidden="true"></span>
            {/if}
            Послушать
          </button>
        </span>
      </div>
    {/if}
    <section id="v-custom" class:hidden={!ready || engine !== "openai"}>
      <h3 class="pref-title">Создать свой голос по описанию</h3>
      <form class="inner" onsubmit={createVoice}>
        <div class="f">
          <label for="v-name">Название</label>
          <input type="text" id="v-name" placeholder="Например, Бархатный" bind:value={name}>
        </div>
        <div class="f">
          <label for="v-prompt">Описание {@html tip("Тембр, возраст, манера, темп, эмоции. Подражать конкретным людям и персонажам OpenAI не даёт, но описать манеру можно. Создание бесплатное.")}</label>
          <textarea id="v-prompt" placeholder="Низкий спокойный мужской голос, лет сорока, говорит неторопливо, с лёгкой иронией…" bind:value={prompt}></textarea>
        </div>
        <div><button class="btn" id="v-create" type="submit" disabled={savingVoice}>Создать голос</button></div>
      </form>
    </section>
    <div class="f">
      <label for="p-vol">Громкость голоса {@html tip("Насколько голос Джарвиса громче или тише остального звука колонки. Общая громкость колонки — на главной: голос меняется вместе с ней мягче. Голосом: «Джарвис, громче/тише».")}</label>
      <span class="ctl">
        <input type="range" id="p-vol" min="10" max="100" step="5" value={draft.volume} oninput={changeVolume}>
        <b id="p-vol-v" class="val">{draft.volume}%</b>
      </span>
    </div>
    {#if initial.elevenOutput}
      <div class="f">
        <label for="p-eleven-boost">Усиление ElevenLabs ×2</label>
        <SettingSelect id="p-eleven-boost" label="Усиление ElevenLabs ×2" value={Boolean(draft.elevenVolumeBoost ?? initial.elevenVolumeBoost)}
          onchange={(next) => {
            draft.elevenVolumeBoost = next;
            onedit({ eleven_volume_boost: draft.elevenVolumeBoost });
          }} />
        {#if draft.elevenVolumeBoost ?? initial.elevenVolumeBoost}
          <small>Громкость с усилением: {draft.volume * 2}% до ночного ограничения.</small>
        {/if}
      </div>
    {/if}
  </div>
</section>

{#snippet filterChips(title, items, value, set)}
  <div class={styles.filterGroup} role="group" aria-label={title}>
    <span class="lbl">{title}</span>
    <SettingSelect label={title} {value} options={items} onchange={(id) => { set(id); catalogLimit = 60; }} />
  </div>
{/snippet}

<dialog class={styles.dialog} bind:this={catalogDialog} aria-labelledby="gemini-catalog-title"
  onclose={() => catalogRequest?.abort()}>
  <div class={styles.catalog}>
    <div class={styles.head}>
      <h2 id="gemini-catalog-title">Голоса Gemini Live 1 и Gemini 4 Live</h2>
      <button class="ib" type="button" onclick={() => catalogDialog.close()} aria-label="Закрыть" title="Закрыть">{@html icon("x")}</button>
    </div>
    <p class="note">Каждое прослушивание отправляет новый запрос. Для Gemini Live 1 проба звучит на этой же модели, для остальных — на Gemini 4 Live.</p>
    {#if catalog}
    <div class={styles.search}>
      <input type="text" placeholder="Опишите голос: жизнерадостный мужской…" bind:value={catalogQuery}
        aria-label="Поиск голоса по описанию"
        oninput={() => { catalogLimit = 60; }} autocomplete="off">
    </div>
      <div class={styles.filterPanel} id="gemini-catalog-filters">
        <div class={styles.filterGroup}>
          <label class="lbl" for="gemini-catalog-lang">Язык</label>
          <select id="gemini-catalog-lang" bind:value={catalogLang} onchange={() => { catalogLimit = 60; }}>
            <option value="">Все языки ({catalog.length})</option>
            {#each catalogLangs as lang (lang.code)}
              <option value={lang.code}>{lang.name} ({lang.count})</option>
            {/each}
          </select>
        </div>
        {@render filterChips("Пол", [["", "Любой"], ["male", "Мужской"], ["female", "Женский"]], catalogGender, (value) => { catalogGender = value; })}
        {@render filterChips("Возраст", [["", "Любой"], ...ageRanges.map((range) => [range.id, range.label])], catalogAge, (value) => { catalogAge = value; })}
        {@render filterChips("Тон", [["", "Любой"], ["low", "Низкий"], ["medium", "Средний"], ["high", "Высокий"]], catalogPitch, (value) => { catalogPitch = value; })}
        {#if activeFilters}
          <div><button class="btn sm ghost" type="button" onclick={resetFilters}>Сбросить фильтры</button></div>
        {/if}
      </div>
    {/if}
    {#if catalogLoading}
      <p class="note" role="status">Спрашиваю у Gemini список голосов…</p>
    {:else if catalogError}
      <p class="err" role="alert">{catalogError} Доступны встроенные голоса.</p>
      <div><button class="btn sm" type="button" onclick={loadCatalog}>Повторить</button></div>
    {/if}
    {#if catalog && !catalogLoading}
      <p class="meta">{`Найдено: ${catalogShown.length}`}{catalogSearch.understood.length
        ? ` · понял: ${catalogSearch.understood.join(", ")} · сверху самые похожие` : ""}</p>
      <div class={styles.list}>
        {#each catalogShown.slice(0, catalogLimit) as item (item.id)}
          {@const age = voiceAge(item)}
          <div class={[styles.row, draft.voice === item.id && styles.on]}>
            <button class="ib {styles.action}" type="button"
              title={previewVoice === item.id ? "Готовлю образец на колонке…" : "Послушать на колонке"}
              aria-label={"Послушать голос " + item.name} aria-busy={previewVoice === item.id}
              disabled={previewVoice === item.id}
              onclick={() => preview(item.id, item.id, item.name, { live_model: previewModels(engine).live_model === "gemini-live-1" ? "gemini-live-1" : "gemini-4-live", no_cache: true })}>
              {#if previewVoice === item.id && previewPhase === "playing"}
                <span class={styles.equalizer} aria-hidden="true"><i></i><i></i><i></i></span>
              {:else if previewVoice === item.id}
                <span class={styles.spinner} aria-hidden="true"></span>
              {:else}
                {@html icon("play", "solid")}
              {/if}
            </button>
            <div class={styles.info}>
              <b>{item.name || item.id}</b>
              <small>{[languageName(item.lang), catalogNote(item), age && age + " лет", item.persona].filter(Boolean).join(" · ")}</small>
              {#if item.description}<small class={styles.desc}>{item.description}</small>{/if}
            </div>
            <button class={["ib", styles.action, likedIds.has(item.id) && "liked"]} type="button"
              title={likedIds.has(item.id) ? "Убрать из понравившихся" : "В понравившиеся: голос появится в выборе голоса"}
              aria-label={(likedIds.has(item.id) ? "Убрать из понравившихся " : "В понравившиеся ") + item.name}
              aria-pressed={likedIds.has(item.id)} disabled={likeBusy} onclick={() => toggleLike(item.id, item)}>
              {@html icon("heart")}
            </button>
            <button class="btn sm" class:primary={draft.voice === item.id} type="button"
              onclick={() => pickCatalog(item.id)}>{draft.voice === item.id ? "Выбран" : "Выбрать"}</button>
          </div>
        {:else}
          <p class="note">Ничего не нашлось.</p>
        {/each}
      </div>
      {#if catalogShown.length > catalogLimit}
        <div><button class="btn sm ghost" type="button" onclick={() => { catalogLimit += 60; }}>Показать ещё</button></div>
      {/if}
    {/if}
  </div>
</dialog>
