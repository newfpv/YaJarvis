import { S, classicEnabled, voiceEnabled } from "#state/panelState.js";
import { pluginModels, usesOpenAiModel } from "../profileDraft.js";

const engines = [
  { id: "classic", name: "Свой пайплайн (STT → LLM → TTS)", description: "Соберите цепочку из разных провайдеров и плагинов: распознавание речи, текстовая модель (включая OpenRouter / плагины) и озвучка" },
  { id: "eleven_realtime", name: "ElevenLabs — живой разговор", description: "Eleven Realtime Mini или Max: распознавание, мозг, голос и перебивания вместе. Нужен только ключ ElevenLabs" },
  { id: "chatgpt", name: "GPT-Live по подписке", description: "Ваш ChatGPT Plus или Pro: минуты не оплачиваются, есть лимиты подписки. Нужен вход в «Подключениях»" },
  { id: "openai", name: "GPT-Live", description: "OpenAI по ключу API. Около 5 центов за минуту разговора" },
  { id: "gemini", name: "Gemini Live", description: "Google. Примерно вдвое дешевле, есть бесплатный уровень. Нужен ключ Gemini в «Подключениях»" },
  { id: "grok", name: "Grok Voice", description: "xAI. Около 5 центов за минуту, сам ищет в интернете. Нужен ключ xAI в «Подключениях»" },
];

const sttModels = {
  elevenlabs: [
    ["scribe_v3_live", "Scribe v3 Live — потоковое, мультиязычное"],
    ["scribe_v2_realtime", "Scribe v2 Realtime — потоковое распознавание"],
    ["scribe_v2", "Scribe v2 — пакетное, быстро и точно"],
    ["scribe_v3", "Scribe v3 — пакетное, точнее"],
    ["scribe_v1", "Scribe v1"],
  ],
  openai: [
    ["gpt-4o-mini-transcribe", "GPT-4o mini Transcribe"],
    ["gpt-4o-transcribe", "GPT-4o Transcribe"],
    ["whisper-1", "Whisper v1"],
    ["gpt-live-transcribe", "GPT-Live Transcribe — потоковый"],
  ],
  gemini: [
    ["gemini-transcribe-live-1", "Gemini Transcribe Live 1 — потоковое распознавание"],
    ["gemini-3.5-transcribe-live", "Gemini 3.5 Transcribe Live — потоковое"],
    ["gemini-3.5-transcribe", "Gemini 3.5 Transcribe — пакетная расшифровка"],
    ["gemini-transcribe-1", "Gemini Transcribe 1 — пакетная"],
  ],
};

const ttsModels = {
  elevenlabs: [
    "eleven_v4_turbo", "eleven_v4", "eleven_v3_conversational", "eleven_v3", "eleven_flash_v2_5", "eleven_multilingual_v2",
  ].map((id) => [id, id]),
  openai: [
    ["gpt-4o-mini-tts", "GPT-4o mini TTS"], ["tts-1", "TTS-1"], ["tts-1-hd", "TTS-1 HD"],
  ],
  gemini: [
    ["gemini-3.1-flash-tts-preview", "Gemini 3.1 Flash TTS"],
    ["gemini-3.8-flash-tts", "Gemini 3.8 Flash TTS"],
    ["gemini-3.8-flash-lite-tts", "Gemini 3.8 Flash Lite TTS"],
    ["gemini-2.5-flash-preview-tts", "Gemini 2.5 Flash TTS"],
    ["gemini-2.5-pro-preview-tts", "Gemini 2.5 Pro TTS"],
  ],
};

const realtimeModels = [
  ["eleven_realtime_v1_mini", "Realtime v1 Mini — быстрый разговор"],
  ["eleven_realtime_v1_max", "Realtime v1 Max — сложные задачи и инструменты"],
];
const liveModels = [
  ["gpt-live-1.2", "GPT-Live 1.2"],
  ["gpt-live-1", "GPT-Live 1"],
];
/** Переписка, поиск и поручения у Gemini Live: разговорная модель их не выполняет. */
export const geminiTextModels = [
  ["", "Автоматически"],
  ["gemini-3.8-flash", "Gemini 3.8 Flash"],
  ["gemini-3.6-flash", "Gemini 3.6 Flash"],
  ["gemini-3.5-flash", "Gemini 3.5 Flash"],
  ["gemini-3.5-flash-lite", "Gemini 3.5 Flash-Lite"],
  ["gemini-3.1-flash-lite", "Gemini 3.1 Flash-Lite"],
  ["gemini-2.5-flash", "Gemini 2.5 Flash"],
];
const defaultStt = { elevenlabs: "scribe_v2", openai: "gpt-4o-mini-transcribe", gemini: "gemini-3.5-transcribe" };
const defaultTts = { elevenlabs: "eleven_flash_v2_5", openai: "gpt-4o-mini-tts", gemini: "gemini-3.1-flash-tts-preview" };
const textProviders = [
  ["openai", "OpenAI"], ["chatgpt", "ChatGPT по подписке"], ["gemini", "Google Gemini"], ["grok", "xAI Grok"],
];
const defaultTextProviders = [
  ["", "Автовыбор (OpenAI / Gemini / Grok / ChatGPT)"],
  ["local", "Только команды (без LLM)"],
];
const noneTtsProvider = ["none", "Без озвучки (только сигналы)"];

export const modelKind = (provider) => ["elevenlabs", "openai", "gemini"].includes(provider) ? provider : "custom";

export function availableEngines() {
  const builtin = engines.filter(({ id }) => id === "classic" ? classicEnabled() : voiceEnabled(id));
  // Realtime-провайдеры из плагинов (#137): выключенный остаётся в списке, чтобы профиль его не потерял.
  const plugins = (S?.realtime_plugins || []).map(({ id, name, running, catalogue }) => ({
    id,
    name: running ? `${name} — Realtime-плагин` : `${name} — Realtime-плагин (выключен)`,
    description: catalogue ? "Ключ и регион задаются в подключении, параметры разговора сохраняются у ассистента." : "Разговор через сторонний плагин: модель, голос и ключи настраиваются в карточке плагина",
  }));
  return [...builtin, ...plugins];
}

function optionsWithCurrent(options, current, label = current) {
  const items = new Map(options);
  if (current && !items.has(current)) items.set(current, label);
  return [...items];
}

export function liveDelegateOptions(profile, plugins = []) {
  if (profile.engine !== "chatgpt" || profile.chatgpt_dot) return [];
  const current = profile.live_delegate_plugin;
  return optionsWithCurrent([["", "Штатная модель ChatGPT"], ...plugins.map(({ id, name }) => [id, name])],
    current, `${current} (недоступен)`);
}

function providerOptions(builtins, plugins = [], current, { prefix = [], suffix = [] } = {}) {
  const options = builtins.flatMap(([id, name]) => {
    if (voiceEnabled(id)) return [[id, name]];
    return current === id ? [[id, `${name} (отключён)`]] : [];
  });
  const base = [...prefix, ...options, ...plugins.map(({ id, name }) => [id, name]), ...suffix];
  return optionsWithCurrent(base, current, `${current} (отключён)`);
}

function modelOptions(models, defaults, provider, current) {
  const options = {};
  const values = { custom: modelKind(provider) === "custom" ? current || "" : "" };
  for (const [id, list] of Object.entries(models)) {
    const saved = provider === id ? current : "";
    options[id] = optionsWithCurrent(list, saved);
    values[id] = saved || defaults[id];
  }
  return { options, values };
}

function chosen(options, value) {
  return options.some(([id]) => id === value) ? value : options[0]?.[0] || "";
}

export function brainOptions(state, profile) {
  const geminiInfo = state.gemini_model_info?.length
    ? state.gemini_model_info.map(({ id, name, note }) => ({ id, name: name || id, note: note || "" }))
    : (state.gemini_models || []).map((id) => ({ id, name: id, note: "" }));
  const gemini = geminiInfo.map(({ id, name, note }) => [id, note ? `${name} — ${note}` : name]);
  const backend = state.backend_models.map((id) => [id, id]);
  const stt = modelOptions(sttModels, defaultStt, profile.stt_engine, profile.stt_model);
  const sttPlugin = pluginModels(state.stt_plugins, profile.stt_engine);
  if (sttPlugin && !sttPlugin.models.includes(stt.values.custom)) stt.values.custom = "";
  const llmPlugin = pluginModels(state.text_plugins, profile.llm_engine);
  const customLlm = llmPlugin
    ? (llmPlugin.models.includes(profile.llm_model) ? profile.llm_model : "")
    : (usesOpenAiModel(profile.llm_engine) ? "" : profile.llm_model);
  const tts = modelOptions(ttsModels, defaultTts, profile.tts_engine, profile.tts_model);
  const defaultGemini = chosen(gemini, profile.live_model);
  // От прежнего движка могла остаться модель OpenAI: для Gemini она не подходит.
  const geminiText = profile.engine === "gemini" && profile.llm_model?.startsWith("gemini-") ? profile.llm_model : "";
  const knownGemini = new Set(geminiInfo.map(({ id }) => id));
  const savedGemini = Array.isArray(profile.gemini_models)
    ? profile.gemini_models.filter((id) => typeof id === "string" && id.trim() && knownGemini.has(id.trim()))
    : [];
  const geminiModels = savedGemini.length ? [...new Set(savedGemini)] : (defaultGemini ? [defaultGemini] : []);
  return {
    providers: {
      stt: providerOptions([["elevenlabs", "ElevenLabs Scribe"], ["openai", "OpenAI"], ["gemini", "Google Gemini"]], state.stt_plugins, profile.stt_engine),
      llm: providerOptions(textProviders, state.text_plugins, profile.llm_engine, { prefix: defaultTextProviders }),
      tts: providerOptions([["elevenlabs", "ElevenLabs"], ["openai", "OpenAI"], ["gemini", "Google Gemini"]], state.tts_plugins, profile.tts_engine, { suffix: [["alice", "Алиса (голос колонки)"], noneTtsProvider] }),
      text: optionsWithCurrent((state.text_plugins || []).map(({ id, name }) => [id, name]),
        profile.llm_plugin, `${profile.llm_plugin} (отключён)`),
    },
    models: { backend, gemini, geminiInfo, geminiText: optionsWithCurrent(geminiTextModels, geminiText), realtime: realtimeModels, live: optionsWithCurrent(liveModels, profile.engine === "openai" ? profile.live_model : ""), stt: stt.options, tts: tts.options },
    initial: {
      backend: chosen(backend, profile.backend_model),
      gemini: defaultGemini,
      geminiModels,
      geminiText,
      realtime: chosen(realtimeModels, profile.live_model),
      live: (profile.engine === "openai" && profile.live_model) || liveModels[0][0],
      stt: stt.values,
      tts: tts.values,
      customLlm,
    },
  };
}
