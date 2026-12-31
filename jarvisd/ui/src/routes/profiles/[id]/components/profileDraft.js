import { realtimeDraft } from "./realtimeDraft.js";
import { isClassicProfile, profileWakeWords, voiceEnabled } from "#state/panelState.js";

export const builtInLlm = ["", "openai", "chatgpt", "gemini", "grok", "local"];
export const usesOpenAiModel = (engine) => ["", "openai", "chatgpt"].includes(engine);

/** Плагин-провайдер, который отдал списку моделей (select-настройка `model` / `stt_model`). */
export const pluginModels = (plugins, engine) =>
  (plugins || []).find((p) => p.id === engine && Array.isArray(p.models) && p.models.length > 0) || null;

/** Кого можно назначить запасным: любого другого ассистента. */
export const spareAssistants = (profiles, id) =>
  (profiles || []).filter((p) => p.id !== id).map((p) => [p.id, p.name]);

export function createProfile(base, state) {
  const profile = structuredClone(base || {
    id: "", name: "", color: state.profiles.length % 6 + 1, mode: "live", engine: "", voice: "",
    effort: "low", priority: true, web_search: true, idle_s: 8, stt_silence_s: 0.7, prompt: state.prompts[0]?.id || "",
  });
  profile.chatgpt_dot = Boolean(profile.chatgpt_dot_id);
  profile.gemini_agent = Boolean(profile.gemini_agent_id);
  profile.gemini_thinking_level = profile.gemini_thinking_level || "minimal";
  profile.gemini_tts_stream = Boolean(profile.gemini_tts_stream);
  profile.wake_words = profileWakeWords(profile);
  delete profile.wake_word;
  profile.stt_silence_s ||= 0.7;
  profile.stt_vocabulary ??= "";
  profile.led = profile.led ? { ...profile.led, style: profile.led.style || "" } : { ...state.settings.led, style: "" };
  profile.led.brightness ||= 45;
  profile.volume ||= state.settings.volume || 40;
  profile.city ??= state.settings.city || "";
  profile.timezone ||= state.settings.timezone || "UTC";
  if (profile.engine === "live") profile.engine = "openai";

  if (isClassicProfile(profile)) {
    profile.tts_engine ||= profile.engine === "openai" ? "openai" : "elevenlabs";
    if (profile.tts_engine === "openai") profile.tts_voice ||= profile.voice || "alloy";
    profile.engine = "classic";
    profile.stt_engine ||= "elevenlabs";
  } else {
    const builtin = ["elevenlabs", "openai"].find(voiceEnabled);
    profile.stt_engine ||= builtin || state.stt_plugins?.[0]?.id || "elevenlabs";
    profile.tts_engine ||= builtin || state.tts_plugins?.[0]?.id || "elevenlabs";
  }
  profile.llm_engine ||= profile.llm_plugin || "";
  if (!profile.shared_text) {
    // Раньше флаг по умолчанию был true, но в запрос не попадал.
    profile.priority = false;
    if (profile.engine !== "classic") {
      const plugin = profile.llm_engine || profile.live_delegate_plugin;
      profile.llm_engine = plugin || (["openai","chatgpt","gemini","grok"].includes(profile.engine) ? profile.engine : "");
      if (plugin && !builtInLlm.includes(plugin)) profile.llm_model = "";
    }
  }
  const llmPlugin = pluginModels(state.text_plugins, profile.llm_engine);
  if (llmPlugin) {
    // Старое значение от другого провайдера (например gpt-6-luna) не должно включаться как выбор:
    // пустая модель означает «модель из настроек плагина».
    profile.llm_model = llmPlugin.models.includes(profile.llm_model) ? profile.llm_model : "";
  } else if (usesOpenAiModel(profile.llm_engine) || ["gemini", "grok"].includes(profile.llm_engine)) {
    profile.llm_model ||= profile.backend_model || "";
  }
  const sttPlugin = pluginModels(state.stt_plugins, profile.stt_engine);
  if (sttPlugin) {
    profile.stt_model = sttPlugin.models.includes(profile.stt_model) ? profile.stt_model : "";
  }
  profile.gemini_models = Array.isArray(profile.gemini_models) ? [...profile.gemini_models] : [];
  if (profile.engine === "classic" && usesOpenAiModel(profile.llm_engine)) {
    profile.backend_model = profile.llm_model || state.backend_models[0] || "";
  }
  if (!state.prompts.some(({ id }) => id === profile.prompt)) profile.prompt = state.prompts[0]?.id || "";
  const plugin = state.realtime_plugins?.find(item => item.id === profile.engine);
  // Legacy profiles inherit the provider selection, not another engine’s model or voice.
  if (plugin?.running && plugin.catalogue && !profile.realtime_options) {
    Object.assign(profile, realtimeDraft(plugin.catalogue));
  }
  return profile;
}

export function profilePayload(profile, models) {
  const payload = {
    ...profile,
    name: profile.name.trim(),
    wake_words: profileWakeWords(profile),
    idle_s: models.idle || 8,
    stt_silence_s: models.sttSilence || 0.7,
    stt_vocabulary: (profile.stt_vocabulary || "").trim(),
    effort: models.effort,
  };
  delete payload.wake_word;
  payload.fallback = profile.fallback || "";
  if (profile.engine !== "chatgpt") delete payload.chatgpt_dot_id;
  else if (!profile.chatgpt_dot) delete payload.chatgpt_dot_id;
  else payload.chatgpt_dot_id = (profile.chatgpt_dot_id || "").trim();
  delete payload.chatgpt_dot;
  const usesGemini = profile.engine === "gemini" || profile.llm_engine === "gemini";
  if (!usesGemini || !profile.gemini_agent) delete payload.gemini_agent_id;
  else payload.gemini_agent_id = (profile.gemini_agent_id || "").trim();
  payload.gemini_thinking_level = usesGemini ? (profile.gemini_thinking_level || "minimal") : "";
  delete payload.gemini_agent;
  if (profile.engine === "classic") {
    payload.mode = "classic";
    payload.stt_model = models.stt;
    payload.tts_model = ["none", "alice"].includes(profile.tts_engine) ? "" : models.tts;
    payload.gemini_tts_stream = profile.tts_engine === "gemini" && Boolean(profile.gemini_tts_stream);
    payload.live_model = "";
    payload.gemini_models = [];
    payload.llm_plugin = builtInLlm.includes(profile.llm_engine) ? "" : profile.llm_engine;
    if (usesOpenAiModel(profile.llm_engine)) {
      payload.llm_model = payload.backend_model = models.backend;
    } else {
      payload.llm_model = profile.llm_engine === "local" ? "" : models.customLlm;
    }
    if (["none", "alice"].includes(profile.tts_engine)) payload.voice = payload.tts_voice = "";
    else if (profile.tts_engine === "openai") payload.voice = payload.tts_voice = profile.tts_voice || "alloy";
    else if (profile.tts_engine !== "elevenlabs") payload.voice = profile.tts_voice;
  } else {
    payload.mode = "live";
    payload.llm_plugin = builtInLlm.includes(profile.llm_engine) ? "" : profile.llm_engine;
    payload.backend_model = usesOpenAiModel(profile.llm_engine) ? models.backend : "";
    payload.llm_model = usesOpenAiModel(profile.llm_engine) ? models.backend : models.customLlm;
    payload.live_model = models.live;
    payload.gemini_models = profile.engine === "gemini" ? (models.geminiModels || []) : [];
  }
  payload.shared_text = true;
  payload.live_delegate_plugin = "";
  payload.priority = profile.llm_engine === "openai" && Boolean(profile.priority);
  return payload;
}
