<script>
  import VoiceFlow from "./VoiceFlow.svelte";
  import SettingSelect from "#components/SettingSelect.svelte";
  import { untrack } from "svelte";
  import { api, tip, toast } from "#helpers/core.js";
  import { shownFor, neededFor } from "#helpers/conditions.js";
  import { realtimeDraft } from "../realtimeDraft.js";
  import { S } from "#state/panelState.js";
  import { pluginModels, spareAssistants, usesOpenAiModel } from "../profileDraft.js";
  import { brainOptions, geminiTextModels, liveDelegateOptions, modelKind } from "./options.js";

  let languages;
  try { languages = new Intl.DisplayNames(["ru"], { type: "language" }); } catch { /* старый браузер */ }

  function optionLabel(field, value, index) {
    if (field.key !== model?.language) return value;
    const code = field.option_ids?.[index] ?? value;
    if (code === "inherit") return "Как на колонке";
    if (code === "auto") return "Автоматически";
    const name = languages?.of(code) || value;
    return name.charAt(0).toUpperCase() + name.slice(1);
  }

  const effortLabels = { none: "не думать", low: "немного", medium: "средне", high: "долго", xhigh: "очень долго", max: "максимум" };
  const geminiThinkingOptions = [
    ["minimal", "Минимум (по умолчанию, быстрее)"],
    ["low", "Немного"],
    ["medium", "Средне"],
    ["high", "Долго"],
    ["xhigh", "Очень долго (Gemini 4 Neon/Hydrogen)"],
    ["auto", "По умолчанию модели"],
  ];
  const llmPlaceholders = { gemini: "gemini-3.8-flash", grok: "grok-4-1-fast-non-reasoning" };
  const defaultAgentPresets = [
    { id: "gemini-3.8-flash", name: "Gemini 3.8 Flash (Interactions)", description: "Агент с серверной памятью (работает на бесплатных ключах; при лимите поиска отвечает без поиска)" },
    { id: "deep-research-preview-04-2026", name: "Deep Research (нужен Billing)", description: "Глубокое исследование (недоступно на бесплатном API — нужен биллинг Google Cloud)" },
  ];
  let { visible, initial, profile, engines, ttsProvider, engineReady, onedit, onchange, onrefreshvoices } = $props();
  const original = untrack(() => initial);
  const { providers, models, initial: defaults } = brainOptions(S, original);
  let draft = $state(defaults);
  let idle = $state(original.idle_s);
  let sttSilence = $state(original.stt_silence_s || 0.7);
  let requestedEffort = $state(original.effort);
  let geminiAgents = $state.raw(defaultAgentPresets);
  let geminiAgentsLoaded = false;
  const selections = new Map();
  let provider = $derived(S.realtime_plugins?.find(item => item.id === profile.engine));
  let catalogue = $derived(provider?.catalogue);
  let model = $derived(catalogue?.models.find(m => m.id === profile.live_model));
  let values = $derived({ ...profile.realtime_options, [catalogue?.model_setting]: catalogue?.selector[model?.id] });
  let fields = $derived((model?.fields || []).map(key => catalogue.fields[key]).filter(f => shownFor(f, values)));

  function selectProvider(engine, modelId) {
    const { live_model, voice, web_search, realtime_options } = profile;
    const saved = selections.get(profile.engine) || {};
    selections.set(profile.engine, { live_model, voice, web_search: model && !model.web_search
      ? saved.web_search : web_search, realtime_options: { ...saved.realtime_options, ...realtime_options },
      voices: { ...saved.voices, [model?.voices]: voice } });
    const prior = selections.get(engine);
    const next = S.realtime_plugins?.find(item => item.id === engine);
    if (next?.catalogue && next.running) {
      const id = modelId ?? prior?.live_model ?? next.catalogue.model;
      const group = next.catalogue.models.find(m => m.id === id)?.voices;
      const choices = { ...prior, voice: prior?.voices[group] ?? prior?.voice };
      onedit({ engine, ...realtimeDraft(next.catalogue, id, choices) });
    } else {
      onedit({ engine, live_model: prior?.live_model || "", voice: prior?.voice || "",
        web_search: prior?.web_search ?? original.web_search, realtime_options: next ? prior?.realtime_options : undefined });
    }
  }

  function option(key, value) {
    onedit({ realtime_options: { ...profile.realtime_options, [key]: value } });
  }

  let classic = $derived(profile.engine === "classic");
  const spares = spareAssistants(S.profiles, original.id);
  let subscription = $derived(profile.engine === "chatgpt" || (classic && profile.llm_engine === "chatgpt"));
  let dotEnabled = $derived(profile.engine === "chatgpt" && profile.chatgpt_dot);
  let usesGemini = $derived(profile.engine === "gemini" || (classic && profile.llm_engine === "gemini"));
  let agentEnabled = $derived(usesGemini && Boolean(profile.gemini_agent));
  let openAiModel = $derived(profile.engine === "openai" || profile.engine === "chatgpt" || (classic && usesOpenAiModel(profile.llm_engine)));
  let sttKind = $derived(modelKind(profile.stt_engine));
  let ttsKind = $derived(modelKind(profile.tts_engine));
  const afterReplyOptions = [["listen", "Слушать дальше"], ["asked", "Слушать, если спросил сам"], ["name", "Ждать имени"]];
  const afterReplyHints = {
    listen: "Можно продолжать без имени, пока вы оба не замолчите.",
    asked: "Без имени можно ответить только на вопрос ассистента. Чтобы спросить ещё или перебить, позовите его снова.",
    name: "После ответа разговор закроется. Для следующего вопроса снова позовите ассистента.",
  };
  let afterReply = $derived(!profile.single_reply ? "listen" : profile.listen_if_asked ? "asked" : "name");
  let modelEfforts = $derived(S.model_efforts?.[draft.backend] || S.efforts || []);
  let efforts = $derived(subscription ? modelEfforts.filter(key => key !== "none") : modelEfforts);
  let effort = $derived(efforts.includes(requestedEffort) ? requestedEffort : efforts.includes("low") ? "low" : efforts[0] || "low");
  let geminiPoolById = $derived(
    Object.fromEntries((S.gemini_pool?.models || []).map((m) => [m.id, m]))
  );
  // Плагины-провайдеры, которые отдают панели свой список моделей (select-настройка model/stt_model).
  let textPlugins = $derived(S.text_plugins || []);
  let delegates = $derived(liveDelegateOptions(profile, textPlugins));
  let sttPlugins = $derived(S.stt_plugins || []);
  let llmPlugin = $derived(pluginModels(textPlugins, profile.llm_engine));
  let sttPlugin = $derived(pluginModels(sttPlugins, profile.stt_engine));
  let reasoningPlugin = $derived(textPlugins.find(p=>p.id===profile.llm_engine && p.reasoning?.options?.length));
  let effortUpdates = $state({});
  let savingEffort = $state(false);
  async function changePluginEffort(event) {
    const field = event.currentTarget, plugin = reasoningPlugin, value = field.value;
    if (!plugin || savingEffort) return;
    const {id, reasoning} = plugin;
    field.value = effortUpdates[id] ?? reasoning.value;
    if (!reasoning.options.includes(value)) return;
    savingEffort = true;
    try {
      await api("POST", "/api/plugins/"+encodeURIComponent(id)+"/settings", {effort:value});
      effortUpdates[id] = value;
      reasoning.value = value;
      toast("Размышления сохранены для всех профилей плагина "+plugin.name);
    } catch (err) { toast(err.message, true); }
    finally { savingEffort = false; }
  }
  let llmModelValue = $derived(llmPlugin && llmPlugin.models.includes(draft.customLlm) ? draft.customLlm : "");
  let sttModelValue = $derived(sttPlugin && sttPlugin.models.includes(draft.stt.custom) ? draft.stt.custom : "");

  $effect(() => {
    if (!usesGemini || geminiAgentsLoaded) return;
    geminiAgentsLoaded = true;
    void api("GET", "/api/gemini/agents")
      .then((res) => {
        if (Array.isArray(res?.agents) && res.agents.length) {
          geminiAgents = res.agents;
        }
      })
      .catch(() => {});
  });

  function changeBackend(value) {
    draft.backend = value;
    requestedEffort = effort;
    onchange();
  }

  function toggleGeminiModel(id, checked) {
    const order = models.geminiInfo.map((m) => m.id);
    const current = new Set(draft.geminiModels || []);
    if (checked) {
      current.add(id);
    } else if (current.size > 1) {
      current.delete(id);
    } else {
      return;
    }
    const next = order.filter((m) => current.has(m));
    for (const m of current) {
      if (!next.includes(m)) next.push(m);
    }
    draft.geminiModels = next;
    draft.gemini = next[0] || draft.gemini;
    onchange();
  }

  export function getValues() {
    const geminiModels = draft.geminiModels?.length ? [...draft.geminiModels] : (draft.gemini ? [draft.gemini] : []);
    // Выбор из списка плагина: значение не из списка (старое от другого провайдера) заменяем на
    // пустое — плагин возьмёт модель из своих настроек.
    const customLlm = llmPlugin && !llmPlugin.models.includes(draft.customLlm) ? "" : draft.customLlm.trim();
    let stt = draft.stt[sttKind].trim();
    if (sttKind === "custom" && sttPlugin && !sttPlugin.models.includes(stt)) stt = "";
    return {
      backend: draft.backend, stt, tts: draft.tts[ttsKind].trim(), customLlm,
      live: provider || !engineReady ? profile.live_model || "" : profile.engine === "gemini" ? (geminiModels[0] || "") : profile.engine === "eleven_realtime" ? draft.realtime : profile.engine === "openai" ? draft.live : "",
      geminiModels, geminiText: draft.geminiText,
      idle: Number(idle), sttSilence: Number(sttSilence), effort,
    };
  }

  export function updateIdle(value) {
    idle = value;
  }

  export function updateSttSilence(value) {
    sttSilence = value || 0.7;
  }
</script>

{#snippet options(items)}
  {#each items as [id, label] (id)}
    <option value={id}>{label}</option>
  {/each}
{/snippet}

{#snippet stageModel(stage, label, kind, items)}
  {@const id = `p-${stage}-model-${kind === "elevenlabs" ? "el" : kind === "openai" ? "oa" : kind === "gemini" ? "gm" : "custom"}`}
  <div class="f">
    <label for={id}>{label}</label>
    {#if kind === "custom"}
      <input {id} type="text" maxlength="160" bind:value={draft[stage].custom} oninput={onchange}
        placeholder="По умолчанию плагина" autocomplete="off">
    {:else}
      <select {id} bind:value={draft[stage][kind]} onchange={onchange}>
        {@render options(items)}
      </select>
    {/if}
  </div>
{/snippet}

{#snippet sttFields()}
      <div class="f">
        <label for="p-stt-engine">1. Распознавание речи (STT)</label>
        <select id="p-stt-engine" value={profile.stt_engine} onchange={(e) => onedit({ stt_engine: e.currentTarget.value })}>
          {@render options(providers.stt)}
        </select>
      </div>
      {#if sttPlugin}
        <div class="f" id="p-stt-model-plugin-box">
          <label for="p-stt-model-plugin">Модель STT</label>
          <select id="p-stt-model-plugin" value={sttModelValue} onchange={(e) => { draft.stt.custom = e.currentTarget.value; onchange(); }}>
            <option value="">По умолчанию плагина{sttPlugin.default ? ` (${sttPlugin.default})` : ""}</option>
            {#each sttPlugin.models as model (model)}<option value={model}>{model}</option>{/each}
          </select>
          <small class="meta">Список моделей — из настроек плагина «{sttPlugin.name}» в «Подключениях».</small>
        </div>
      {:else}
        {@render stageModel("stt", "Модель STT", sttKind, models.stt[sttKind])}
      {/if}
      <div class="f wide">
        <label for="p-stt-vocab">Словарь STT (необязательно) {@html tip("Редкие слова, имена, ники артистов и термины, которые распознаватель часто путает. Через запятую, точку с запятой или с новой строки; строки с # — комментарии. Работает с ElevenLabs Scribe (v2+, включая потоковый), Google Gemini (обычный и потоковый) и OpenAI.")}</label>
        <textarea id="p-stt-vocab" rows="3" maxlength="8192"
          value={profile.stt_vocabulary || ""}
          placeholder="Например: Теппо, My Mix, WLED"
          oninput={(e) => onedit({ stt_vocabulary: e.currentTarget.value })}></textarea>
        <small class="meta">Через запятую, «;» или с новой строки (строки с # игнорируются). До 100 терминов.</small>
      </div>
      {/snippet}

{#snippet llmFields()}
      <div class="f">
        <label for="p-llm-engine">2. Текстовая модель (LLM)</label>
        <select id="p-llm-engine" value={profile.llm_engine} onchange={(e) => onedit({ llm_engine: e.currentTarget.value })}>
          {@render options(providers.llm)}
        </select>
      </div>
      {#if !usesOpenAiModel(profile.llm_engine) && profile.llm_engine !== "local"}
        {#if llmPlugin}
          <div class="f" id="p-llm-custom-box">
            <label for="p-llm-model-select">Модель</label>
            <select id="p-llm-model-select" value={llmModelValue} onchange={(e) => { draft.customLlm = e.currentTarget.value; onchange(); }}>
              <option value="">По умолчанию плагина{llmPlugin.default ? ` (${llmPlugin.default})` : ""}</option>
              {#each llmPlugin.models as model (model)}<option value={model}>{model}</option>{/each}
            </select>
            <small class="meta">Список моделей — из настроек плагина «{llmPlugin.name}» в «Подключениях».</small>
          </div>
        {:else}
          <div class="f" id="p-llm-custom-box">
            <label for="p-llm-model-custom">Модель (необязательно)</label>
            <input id="p-llm-model-custom" type="text" maxlength="160" list={profile.llm_engine === "gemini" ? "gemini-text-models" : undefined} bind:value={draft.customLlm} oninput={onchange}
              placeholder={llmPlaceholders[profile.llm_engine] || "deepseek/deepseek-chat-v3-0324"} autocomplete="off">
            {#if profile.llm_engine === "gemini"}
              <datalist id="gemini-text-models">
                {#each geminiTextModels.slice(1) as [id, label] (id)}<option value={id}>{label}</option>{/each}
              </datalist>
            {/if}
          </div>
        {/if}
      {/if}
      {#if profile.llm_engine === "local"}
        <p class="note">Локальный режим без LLM: срабатывают умный дом, локальные таймеры, громкость, Bluetooth и локальные плагины. Нераспознанные фразы в облачную модель не отправляются.</p>
      {/if}
  {#if reasoningPlugin && (profile.llm_engine !== "lua-alibaba-direct" || ["qwen-plus","qwen-flash"].includes(llmModelValue || reasoningPlugin.default))}
    {@const r=reasoningPlugin.reasoning}
    <div class="f flow-reasoning">
      <label for="plugin-effort">Размышления *</label>
      <select id="plugin-effort" aria-label="Размышления для всех профилей плагина" disabled={savingEffort}
        value={effortUpdates[reasoningPlugin.id] ?? r.value} onchange={changePluginEffort}>
        {#each r.options as key}
          <option value={key}>{r.labels?.[key] || key}</option>
        {/each}
      </select>
      <small class="meta">Меняется сразу для всех профилей плагина {reasoningPlugin.name}.</small>
    </div>
  {/if}
{/snippet}

{#snippet liveFields()}
    {#if engineReady && profile.engine === "eleven_realtime"}
      <div class="f">
        <label for="p-eleven-rtmodel">Разговорная модель</label>
        <select id="p-eleven-rtmodel" bind:value={draft.realtime} onchange={onchange}>
          {@render options(models.realtime)}
        </select>
      </div>
    {:else if engineReady && profile.engine === "openai"}
      <div class="f">
        <label for="p-live-model">Разговорная модель</label>
        <select id="p-live-model" bind:value={draft.live} onchange={onchange}>
          {@render options(models.live)}
        </select>
        <small class="meta">Ведёт разговор голосом. Поиск, музыку и поручения выполняет текстовая модель ниже.</small>
      </div>
    {:else if engineReady && profile.engine === "gemini"}
      <div class="f wide">
        <label for="p-gmodels">Модели Gemini {@html tip("Отметьте одну или несколько моделей. Джарвис начнёт с первой отмеченной; если на ней кончится лимит на всех ключах, сам перейдёт на следующую отмеченную. Неотмеченные модели не используются.")}</label>
        <div class="gm-list" id="p-gmodels" role="group" aria-label="Модели Gemini">
          {#each models.geminiInfo as item (item.id)}
            {@const idx = (draft.geminiModels || []).indexOf(item.id)}
            {@const checked = idx >= 0}
            {@const sole = checked && (draft.geminiModels || []).length <= 1}
            {@const poolInfo = geminiPoolById[item.id]}
            {@const stCls = !poolInfo || !poolInfo.total_keys ? "" : poolInfo.free_keys === poolInfo.total_keys ? "ok" : poolInfo.free_keys > 0 ? "warn" : "bad"}
            <label class={["sw hu gm-item", { on: checked }]}>
              <input type="checkbox" {checked} disabled={sole}
                onchange={(event) => {
                  const input = event.currentTarget;
                  const next = input.checked;
                  input.checked = checked;
                  toggleGeminiModel(item.id, next);
                }}>
              <span class="tr"></span>
              <span class="hu-t">
                <b>
                  {item.name}
                  {#if idx === 0}<span class="gm-tag primary">основная</span>
                  {:else if idx > 0}<span class="gm-tag">резерв #{idx}</span>{/if}
                  {#if poolInfo && poolInfo.total_keys > 0}
                    <span class={["gm-st", stCls]}>{poolInfo.label}</span>
                  {/if}
                </b>
                {#if item.note}<small>{item.note}</small>{/if}
              </span>
            </label>
          {/each}
        </div>
      </div>
      {#if !profile.llm_plugin}
        <div class="f">
          <label for="p-gemini-text">Текстовая модель</label>
          <select id="p-gemini-text" bind:value={draft.geminiText} onchange={onchange}>
            {@render options(models.geminiText)}
          </select>
          <small class="meta">Переписка, поиск и поручения. Если модель перегружена или отвечает долго, ответит запасная.</small>
        </div>
      {/if}
    {/if}
{/snippet}

{#snippet backendFields()}
    {#if engineReady && openAiModel && !dotEnabled}
      <div class="f">
        <label for="p-model">Текстовая модель {@html tip("Чем умнее модель, тем дольше она думает. Для голосового помощника обычно хватает самой быстрой.")}</label>
        <select id="p-model" value={draft.backend} onchange={(e) => changeBackend(e.currentTarget.value)}>
          {@render options(models.backend)}
        </select>
      </div>
      <div class="f flow-reasoning">
        <label for="p-effort">Сколько думать {@html tip("Доступные уровни зависят от выбранной текстовой модели: не все модели поддерживают «не думать». Немного — быстрее, средне и долго — для сложных вопросов.")}</label>
        <SettingSelect id="p-effort" label="Сколько думать" value={effort} disabled={!efforts.length} options={efforts.length ? efforts.map(key => [key, effortLabels[key] || key]) : [[effort, "Авто"]]}
          onchange={(next) => { requestedEffort = next; onchange(); }} />
      </div>
      {#if !subscription}
        <div class="f flow-priority">
          <label for="p-priority">Приоритет {@html tip("Запросы обрабатываются в быстрой очереди OpenAI: ответ быстрее, но стоит дороже.")}</label>
          <SettingSelect label="Приоритет" id="p-priority" value={profile.priority} onchange={(next) => onedit({ priority: next })} />
        </div>
      {/if}
    {/if}
{/snippet}

{#snippet delegateFields()}
    {#if engineReady && !classic && providers.text.length}
      <div class="f">
        <label for="p-llm-plugin">Плагин для текста</label>
        <select id="p-llm-plugin" value={profile.llm_plugin || ""} onchange={(e) => onedit({ llm_plugin: e.currentTarget.value })}>
          <option value="">По настройкам ассистента</option>
          {@render options(providers.text)}
        </select>
      </div>
      <small>{delegates.length ? "Для переписки. Голосовые вопросы передаются выбранному обработчику GPT-Live." : "Для переписки и ответов голосовому плагину."}</small>
    {/if}
{/snippet}

{#snippet ttsFields()}
      <div class="f">
        <label for="p-tts-engine">3. Озвучка (TTS)</label>
        <select id="p-tts-engine" value={profile.tts_engine} onchange={(e) => onedit({ tts_engine: e.currentTarget.value })}>
          {@render options(providers.tts)}
        </select>
      </div>
      {#if profile.tts_engine !== "none"}
        {@render stageModel("tts", "Модель озвучки", ttsKind, models.tts[ttsKind])}
      {/if}
      {#if profile.tts_engine === "gemini" && S.settings?.gemini_tts_stream_allowed}
        <div class="f">
          <label for="p-gemini-tts-stream">Использовать потоковый TTS</label>
          <SettingSelect id="p-gemini-tts-stream" label="Использовать потоковый TTS"
            value={Boolean(profile.gemini_tts_stream)}
            onchange={(next) => onedit({ gemini_tts_stream: next })} />
          <small>Озвучивает ответ по предложениям по мере генерации. Увеличивает число обращений к Gemini TTS.</small>
        </div>
      {/if}
{/snippet}

{#snippet pauseFields()}
      <div class="f">
        <label for="p-stt-silence">Пауза конца вопроса (STT), с {@html tip("Сколько тишины ждать после вашей фразы перед распознаванием. Больше — можно делать паузы, меньше — быстрее отвечает.")}</label>
        <input type="number" id="p-stt-silence" min="0.4" max="5" step="0.1" bind:value={sttSilence} oninput={onchange}>
      </div>
{/snippet}

{#snippet catalogFields()}
      <div class="f">
        <label for="p-live-model">Разговорная модель</label>
        <SettingSelect id="p-live-model" label="Разговорная модель" value={profile.live_model}
          options={[...(model ? [] : [[profile.live_model, "Выберите доступную модель", true]]),
            ...catalogue.models.map(m => [m.id, m.name])]} onchange={id => selectProvider(profile.engine, id)} />
        {#if model?.description}<small class="meta">{model.description}</small>{/if}
        {#if model && catalogue.missing.includes(model.id)}
          <small class="note">Заполните обязательные поля в подключении провайдера.</small>
        {/if}
      </div>
{/snippet}

{#snippet components(stage)}
  {#if stage==="stt"}{@render sttFields()}
  {:else if stage==="llm"}{@render llmFields()}{@render backendFields()}
  {:else if stage==="tts"}{@render ttsFields()}
  {:else if stage==="pause"}{@render pauseFields()}
  {:else if stage==="live"}
    {#if catalogue}{@render catalogFields()}{:else}{@render liveFields()}{/if}
    {#if engineReady && profile.engine === "chatgpt"}
      <div class="f">
        <label for="p-chatgpt-call">Голосовой звонок</label>
        <SettingSelect id="p-chatgpt-call" label="Голосовой звонок" value={dotEnabled ? "dot" : "live"}
          options={[["live", "GPT-Live"], ["dot", "ChatGPT Dot"]]}
          onchange={(choice) => onedit({ chatgpt_dot: choice === "dot" })} />
      </div>
      {#if dotEnabled}
        <div class="f">
          <label for="p-dot-id">ID Dot</label>
          <input id="p-dot-id" autocomplete="off" spellcheck="false" maxlength="257" required
            value={profile.chatgpt_dot_id?.trim() || ""} placeholder="Идентификатор вашего Dot"
            oninput={event => onedit({ chatgpt_dot_id: event.currentTarget.value.trim() })} />
          <small class="meta">Голос и инструкции звонка задаются в Dot. Если он недоступен, звонок завершится. Для местных команд и откликов используется голос из профиля.</small>
        </div>
      {:else if delegates.length}
        <div class="f">
          <label for="p-live-delegate">Обработчик вопросов</label>
          <SettingSelect id="p-live-delegate" label="Кому GPT-Live передаёт вопросы" description="p-live-delegate-hint"
            value={profile.live_delegate_plugin || ""} options={delegates}
            onchange={(id) => onedit({ live_delegate_plugin: id })} />
          <small class="meta" id="p-live-delegate-hint">
            {#if profile.live_delegate_plugin}
              GPT-Live получает инструкцию передавать вопросы плагину. Плагин получает текст задачи без журнала колонки и сам ведёт контекст. При сбое переключения на штатную модель нет.
              {#if !textPlugins.some(({ id }) => id === profile.live_delegate_plugin)}
                Включите плагин в <a href="/connections/plugins">«Подключениях»</a> или выберите штатную модель.
              {/if}
            {:else}
              GPT-Live ведёт разговор и распознаёт речь. Текстовая модель и настройка «Сколько думать» относятся к переписке и поручениям, например к поиску музыки.
              {#if !textPlugins.length}
                Для выбора другого обработчика включите текстовый плагин в <a href="/connections/plugins">«Подключениях»</a>.
              {/if}
            {/if}
          </small>
        </div>
      {/if}
    {/if}


  {:else if stage==="extra"}{@render backendFields()}{@render delegateFields()}{/if}
{/snippet}

<section class="sec">
  <div class="sec-h"><h2>Модель</h2></div>
  <div class="sec-b model-body">
    <div class="model-grid model-head">
    {#if engines.length}
      <div class="f">
        <label for="p-engine">Голосовой режим</label>
        <SettingSelect id="p-engine" label="Голосовой режим" value={profile.engine}
          options={engines.map(item => [item.id, item.name])} onchange={(engine) => selectProvider(engine)} />
      </div>
    {:else}
      <p class="note" id="p-no-engine">Установите и включите голосовой плагин в <a href="/connections/plugins">«Подключениях»</a>.</p>
    {/if}
    {#if spares.length}
      <div class="f">
        <label for="p-fallback">Запасной ассистент {@html tip("Ответит, если основной сервис недоступен или исчерпан его лимит.")}</label>
        <SettingSelect id="p-fallback" label="Запасной ассистент" value={spares.some(([id]) => id === profile.fallback) ? profile.fallback : ""}
          options={[["", "Нет"], ...spares]} onchange={(fallback) => onedit({ fallback })} />
      </div>
    {/if}

    </div>
    {#if engineReady}
      <VoiceFlow {profile} {visible} {components} />
    {/if}
    <div class="model-grid model-options">
    {#if (provider && !provider.running) || (!engineReady && profile.engine)}
      <p class="note">Провайдер недоступен. Сохранённый выбор остаётся в профиле.</p>
    {:else if catalogue}
      {#each fields as field, i (field.key)}
        {#if field.section && field.section !== fields[i - 1]?.section}<h3>{field.section}</h3>{/if}
        {@const key = field.key}
        {@const hint = field.model_hints?.[model.id] ?? field.hint}
        {@const required = neededFor(field, values)}
        <div class="f">
          <label for={"p-live-" + key}>{field.label}{required ? " *" : ""}</label>
          {#if field.type === "select" || field.type === "bool"}
            <SettingSelect id={"p-live-" + key} label={field.label} value={values[key] ?? field.default}
              options={field.type === "select" ? field.options.map((o, i) => [o, optionLabel(field, o, i)]) : undefined}
              onchange={v => option(key, v)} />
          {:else if field.type === "number"}
            <input id={"p-live-" + key} type="number" {required} min={field.min} max={field.max}
              value={Object.hasOwn(values, key) ? values[key] : field.default}
              oninput={e => option(key, e.currentTarget.value === "" ? null : e.currentTarget.valueAsNumber)} />
          {:else}
            <input id={"p-live-" + key} {required} value={values[key] ?? field.default}
              oninput={e => option(key, e.currentTarget.value)} />
          {/if}
          {#if hint}<small class="meta">{hint}</small>{/if}
        </div>
      {/each}
    {/if}

    {#if engineReady && usesGemini && !agentEnabled && !(profile.engine === "gemini" && profile.llm_plugin)}
      <div class="f">
        <label for="p-gemini-thinking">Сколько думать (Gemini) {@html tip("Управляет глубиной размышлений текстовой модели Gemini. «Минимум» даёт самый быстрый отклик на Gemini 3.6 / 3.5 Flash и Flash-Lite; на моделях без minimal (например Gemini 3.8 Flash) автоматически используется «Немного».")}</label>
        <SettingSelect id="p-gemini-thinking" label="Сколько думать (Gemini)"
          value={profile.gemini_thinking_level || "minimal"}
          options={geminiThinkingOptions}
          onchange={(next) => onedit({ gemini_thinking_level: next })} />
      </div>
    {/if}

    {#if engineReady && usesGemini}
      <div class="f">
        <label for="p-gemini-agent">Gemini Agent {@html tip("Подключить готового или своего агента Gemini (Interactions API, включая Deep Research). В живом разговоре становится инструментом ask_gemini_agent, а в переписке и классическом режиме отвечает напрямую.")}</label>
        <SettingSelect label="Gemini Agent" id="p-gemini-agent" value={!!profile.gemini_agent}
          onchange={(next) => onedit({ gemini_agent: next, gemini_agent_id: next ? (profile.gemini_agent_id || geminiAgents[0]?.id || "gemini-3.8-flash") : "" })} />
      </div>
      {#if agentEnabled}
        <div class="f">
          <label for="p-gemini-agent-id">ID агента Gemini</label>
          <input id="p-gemini-agent-id" type="text" maxlength="128" list="gemini-agent-list" autocomplete="off" spellcheck="false"
            value={profile.gemini_agent_id || ""} placeholder="gemini-3.8-flash"
            oninput={(e) => onedit({ gemini_agent_id: e.currentTarget.value.trim() })} />
          <datalist id="gemini-agent-list">
            {#each geminiAgents as item (item.id)}
              <option value={item.id}>{item.name}{item.description ? ` — ${item.description}` : ""}</option>
            {/each}
          </datalist>
          <small class="meta">Выберите пресет или вставьте ID своего агента Gemini без пробелов и ссылок.</small>
        </div>
      {/if}
    {/if}

    {#if engineReady && ttsProvider === "elevenlabs"}
      <div class="f" id="p-el-voices-bar">
        <label for="p-el-refresh">Голоса ElevenLabs</label>
        <button class="btn" id="p-el-refresh" type="button" onclick={onrefreshvoices}>Обновить голоса</button>
        <small>Голос выбирается на вкладке «Голос» из вашего аккаунта ElevenLabs.</small>
      </div>
    {/if}
    {#if !(classic && profile.llm_engine === "local") && (!catalogue || (provider.running && model?.web_search))}
      {@const searchHint = catalogue ? catalogue.fields[model.web_search]?.hint : "Для погоды, новостей, курсов и всего свежего. Без него Джарвис знает только то, чему его научили. На бесплатном тарифе Gemini у поиска отдельный жёсткий лимит — если сразу упирается в квоту, попробуйте выключить."}
      <div class="f">
        <label for="p-web">Поиск в интернете {#if searchHint}{@html tip(searchHint)}{/if}</label>
        <SettingSelect label="Поиск в интернете" id="p-web" value={profile.web_search} onchange={(next) => onedit({ web_search: next })} />
      </div>
    {/if}
    <div class="f">
      <label for="p-single-reply">После ответа</label>
      <SettingSelect label="После ответа" id="p-single-reply" value={afterReply} options={afterReplyOptions}
        onchange={(next) => onedit({ single_reply: next !== "listen", listen_if_asked: next === "asked" })} />
      <small>{afterReplyHints[afterReply]}</small>
    </div>
      <div class="f">
        <label for="p-idle">Ожидание продолжения, с {@html tip("Если вы оба молчите столько секунд, разговор закрывается и колонка снова ждёт «Джарвис». Пока разговор открыт, звать по имени не нужно.")}</label>
        <input type="number" id="p-idle" min="2" max="60" step="0.5" bind:value={idle} oninput={onchange} disabled={afterReply === "name"}>
      </div>

    </div>
  </div>
</section>

<style>
  .model-body{gap:12px;min-width:0}
  .model-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,220px),1fr));gap:12px;align-items:start}
  .model-grid:empty{display:none}
  .model-grid>.f{min-width:0;gap:5px}
  .model-grid>.f>label{min-width:0;line-height:1.25;align-self:end}
  .model-grid :global(input:not([type=checkbox])),.model-grid :global(select){box-sizing:border-box;width:100%;min-width:0;max-width:100%;height:34px;font-size:13px;text-overflow:ellipsis}
  .model-grid small{font-size:11px;line-height:1.35;color:var(--fg2);overflow-wrap:anywhere}
  .model-grid h3,.model-grid .note{grid-column:1/-1;margin:0}
  .model-options{border-top:1px solid #8883;padding-top:12px}
  @supports (grid-template-rows:subgrid) {
    .model-grid>.f{grid-row:span 3;grid-template-rows:subgrid}
    .model-grid>.f>small{align-self:start}
  }
  @media(max-width:540px){.model-grid{grid-template-columns:1fr}.model-grid>.f{grid-row:auto;grid-template-rows:auto}}
</style>
