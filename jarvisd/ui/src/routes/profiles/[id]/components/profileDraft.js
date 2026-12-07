import { isClassicProfile, voiceEnabled } from "#state/panelState.js";

export const builtInLlm = ["", "openai", "chatgpt", "gemini", "grok", "local"];
export const usesOpenAiModel = (engine) => ["", "openai", "chatgpt"].includes(engine);

export function createProfile(base, state) {
  const profile = structuredClone(base || {
    id: "", name: "", color: state.profiles.length % 6 + 1, mode: "live", engine: "", voice: "",
    effort: "low", priority: true, web_search: true, idle_s: 8, stt_silence_s: 0.7, prompt: state.prompts[0]?.id || "",
  });
  profile.stt_silence_s ||= 0.7;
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
  profile.llm_model ||= profile.backend_model || "";
  profile.gemini_models = Array.isArray(profile.gemini_models) ? [...profile.gemini_models] : [];
  if (profile.engine === "classic" && usesOpenAiModel(profile.llm_engine)) {
    profile.backend_model = profile.llm_model || state.backend_models[0] || "";
  }
  if (!state.prompts.some(({ id }) => id === profile.prompt)) profile.prompt = state.prompts[0]?.id || "";
  return profile;
}

export function profilePayload(profile, models) {
  const payload = {
    ...profile,
    name: profile.name.trim(),
    idle_s: models.idle || 8,
    stt_silence_s: models.sttSilence || 0.7,
    effort: models.effort,
  };
  if (profile.engine === "classic") {
    payload.mode = "classic";
    payload.stt_model = models.stt;
    payload.tts_model = profile.tts_engine === "none" ? "" : models.tts;
    payload.live_model = "";
    payload.gemini_models = [];
    payload.llm_plugin = builtInLlm.includes(profile.llm_engine) ? "" : profile.llm_engine;
    if (usesOpenAiModel(profile.llm_engine)) {
      payload.llm_model = payload.backend_model = models.backend;
    } else {
      payload.llm_model = profile.llm_engine === "local" ? "" : models.customLlm;
    }
    if (profile.tts_engine === "none") payload.voice = payload.tts_voice = "";
    else if (profile.tts_engine === "openai") payload.voice = payload.tts_voice = profile.tts_voice || "alloy";
    else if (profile.tts_engine !== "elevenlabs") payload.voice = profile.tts_voice;
  } else {
    payload.mode = "live";
    // Модель OpenAI нужна только движкам, которые ходят в OpenAI. Gemini и Grok берут свою (#81).
    payload.llm_model = payload.backend_model = ["gemini", "grok"].includes(profile.engine) ? "" : models.backend;
    payload.llm_engine = payload.llm_plugin = profile.llm_plugin || "";
    payload.live_model = models.live;
    payload.gemini_models = profile.engine === "gemini" ? (models.geminiModels || []) : [];
  }
  const needsElevenVoice = profile.engine === "eleven_realtime" || (profile.engine === "classic" && profile.tts_engine === "elevenlabs");
  if (needsElevenVoice && !payload.tts_voice) throw new Error("Выберите голос ElevenLabs");
  return payload;
}
