import { writable } from "svelte/store";
import { api, esc } from "#helpers/core.js";

export let S = null;
export let journal = [];
export let journalHasMore = false;

export const speaker = writable(null);
export const access = writable({ status: "loading" });
export const routeRequests = writable(0);

export function showGate(setup) {
  access.set({ status: "gate", setup: Boolean(setup) });
}

export function refreshRoute() {
  routeRequests.update((revision) => revision + 1);
}

// GET /state и /journal могут завершиться уже после события или команды.
let streamVolume = null;
let volumeRead = 0;
let appliedRead = 0;
export let volumeRevision = 0;

export function setLiveVolume(percent, explicit = false) {
  // У трека и позиции в снимке может повторяться старый уровень.
  // Такие события не отменяют ни свежий замер, ни ответ на движение ползунка.
  if (!explicit && percent === streamVolume) return;
  streamVolume = percent;
  if (percent != null) {
    S.speaker.volume_pct = percent;
    S.speaker.volume = Math.round(percent / 10);
  }
  volumeRevision++;
}

export function acceptVolumeReply(revision, result) {
  if (revision !== volumeRevision) return;
  S.speaker.volume = result.volume;
  S.speaker.volume_pct = result.percent ?? result.volume * 10;
  volumeRevision++;
}

// /state и /journal читаются параллельно. Более ранний запрос может
// завершиться последним даже без SSE. Не отменяем при этом оптимистичный POST.
function volumeReader() {
  const revision = volumeRevision;
  const order = ++volumeRead;
  return percent => {
    if (revision !== volumeRevision || order < appliedRead ||
        !Number.isFinite(percent) || percent < 0 || percent > 100) return false;
    appliedRead = order;
    return true;
  };
}

export async function reload(signal) {
  const accept = volumeReader();
  const state = await api("GET", "/api/state", undefined, { signal });
  state.live_voices ||= [];
  state.prompts ||= [];
  state.profiles ||= [];
  state.wake_profiles ||= [];
  state.security ||= [];
  state.gemini_models ||= [];
  state.gemini_voice_groups ||= [];
  state.chatgpt_voice_groups ||= [];
  state.grok_voice_groups ||= [];
  state.chatgpt ||= {};
  state.sys ||= {};
  if (accept(state.speaker.volume_pct)) {
    state.speaker.volume = Math.round(state.speaker.volume_pct / 10);
  } else if (S) {
    state.speaker.volume = S.speaker.volume;
    state.speaker.volume_pct = S.speaker.volume_pct;
  }
  S = state;
  speaker.set(state);
}

/** Ядро колонки обновилось, а вкладка открыта со старым. Перезагружает её App, когда нет несохранённых правок. */
export let coreUpdated = false;

let playerVolumeRevision = 0;

function updateVolumes({ music_volume, voice_volume_set, voice_volume_profile }) {
  if ((music_volume != null && music_volume !== S.settings.music_volume)
      || (voice_volume_set != null && voice_volume_set !== S.voice_volume_set)
      || (voice_volume_profile != null && voice_volume_profile !== S.voice_volume_profile)) {
    S.settings.music_volume = music_volume ?? S.settings.music_volume;
    S.voice_volume_set = voice_volume_set ?? S.voice_volume_set;
    S.voice_volume_profile = voice_volume_profile ?? S.voice_volume_profile;
    speaker.set({ ...S });
  }
}

export async function savePlayerVolume(target, percent) {
  const profile = target === "voice" ? S.voice_volume_profile : undefined;
  const saved = await api("POST", "/api/speaker/volume", { target, percent, profile });
  if (target === "voice" && profile !== S.voice_volume_profile) return;
  playerVolumeRevision++;
  updateVolumes(target === "music" ? { music_volume: saved.percent } : { voice_volume_set: saved.percent });
}

export async function readJournal(signal) {
  const accept = volumeReader();
  const revision = playerVolumeRevision;
  const data = await api("GET", "/api/journal", undefined, { signal });
  coreUpdated = !!(data.version && S.version && data.version !== S.version);
  journal = data.items || [];
  journalHasMore = !!data.has_more;
  S.speaker.mic = data.mic;
  if (typeof data.muted === "boolean") S.speaker.muted = data.muted;
  S.speaker.mic_why = data.mic_why || "";
  S.speaker.talking = data.talking;
  S.speaker.chat = !!data.chat;
  S.speaker.phase = data.phase || "";
  if (accept(data.volume_pct)) {
    S.speaker.volume_pct = data.volume_pct;
    S.speaker.volume = Math.round(data.volume_pct / 10);
  }
  if (revision === playerVolumeRevision) updateVolumes(data);
  if ((data.last_profile || null) !== (S.last_profile || null)) {
    S.last_profile = data.last_profile || null;
    speaker.set({ ...S });
  }
  S.sys = data.sys || {};
  // Пресет эквалайзера переключили голосом.
  if (S.settings?.sound && data.eq_bands && String(data.eq_bands) !== String(S.settings.sound.bands)) {
    S.settings = { ...S.settings, sound: { ...S.settings.sound, bands: data.eq_bands } };
    speaker.set({ ...S });
  }
  // Тему сменили голосом или в другой вкладке: показываем её сразу.
  if (S.panel?.theme && data.theme_revision >= 0 && data.theme_revision !== S.panel.theme.revision) void reload().catch(() => {});
  if (data.active && S.active !== data.active) {
    S.active = data.active;
    speaker.set({ ...S });
  }
}

export function profileWakeWords(profile) {
  if (!profile) return [];
  const raw = Array.isArray(profile.wake_words)
    ? profile.wake_words
    : (profile.wake_word ? [profile.wake_word] : []);
  const clean = [];
  for (const item of raw) {
    const trimmed = typeof item === "string" ? item.trim() : "";
    if (trimmed && !clean.includes(trimmed)) clean.push(trimmed);
  }
  return clean;
}

export function wakeWordPhrase(wakeWord, state = S) {
  if (!wakeWord) return "";
  if (wakeWord === "jarvis") return "Джарвис";
  if (wakeWord === "alice") return "Алиса";
  if (wakeWord === "yandex") return "Яндекс";
  if (wakeWord.startsWith("profile:")) {
    const id = wakeWord.slice("profile:".length);
    return (state?.wake_profiles || []).find((w) => w.id === id)?.phrase || "своё слово";
  }
  return wakeWord;
}

// Что сейчас делает колонка: вид кольца, заголовок и пояснение.
export function speakerState() {
  const sp = S.speaker, word = S.settings.wake_word || "Джарвис";
  if (sp.muted) return { ring: "mute", title: "Микрофон выключен", text: "Чтобы снова говорить, включите микрофон на колонке" };
  if (sp.talking && sp.chat) return { ring: "talk", title: "Режим общения", text: "Говорите сколько угодно, имя не нужно. Закончить — «стоп» или «пока»" };
  if (sp.talking) return { ring: "talk", title: "Идёт разговор", text: "Говорите — пока разговор открыт, звать по имени не нужно" };
  if (!sp.mic) return { ring: "off", title: "Микрофон не подключён", text: sp.mic_why ? `Колонка не присылает звук: ${sp.mic_why}. Подробности — в «Журнале».` : "Колонка не присылает звук. Проверьте, что она включена и установка завершилась." };
  const phrases = [];
  const addPhrase = (p) => {
    const trimmed = (p || "").trim();
    if (!trimmed) return;
    if (!phrases.some((x) => x.toLowerCase() === trimmed.toLowerCase())) phrases.push(trimmed);
  };
  let hasSlot = false;
  const hasJarvisProfile = (S.profiles || []).some((p) => profileWakeWords(p).includes("jarvis"));
  const wantsJarvis = hasJarvisProfile || (S.settings.wake_training && S.settings.wake_profile);
  if (sp.wake_model && wantsJarvis) {
    hasSlot = true;
    addPhrase(hasJarvisProfile ? "Джарвис" : word);
  }
  for (const p of S.profiles || []) {
    for (const ww of profileWakeWords(p)) {
      if (ww === "jarvis") {
        if (sp.wake_model) {
          hasSlot = true;
          addPhrase("Джарвис");
        }
        continue;
      }
      if ((ww === "alice" || ww === "yandex") && !S.standalone?.vqe_socket) continue;
      if (ww === "alice" && !S.standalone?.alice_wake_available) continue;
      if (ww === "yandex" && !S.standalone?.yandex_wake_available) continue;
      if (ww.startsWith("profile:") && (!sp.wake_model || !S.settings.wake_training)) continue;
      hasSlot = true;
      addPhrase(wakeWordPhrase(ww, S));
    }
  }
  if (!phrases.length && hasJarvisProfile) addPhrase("Джарвис");
  const labels = phrases.map((x) => `«${x}»`).join(", ");
  if (hasSlot && S.settings.wake_enabled) {
    return {
      ring: "idle",
      title: phrases.length > 1 ? `Жду: ${labels}` : `Жду фразу ${labels}`,
      text: phrases.length > 1 ? `Скажите любое слово активации (${labels}) или нажмите «Поговорить»` : `Скажите «${phrases[0]}, …» или нажмите «Поговорить»`,
    };
  }
  return {
    ring: "mute",
    title: "Жду кнопку «Поговорить»",
    text: !S.settings.wake_enabled
      ? (labels ? `Отклик на ${labels} выключен` : "Голосовая активация выключена")
      : (hasJarvisProfile ? `Модель для «${word}» ещё не установлена` : "Слова активации не выбраны в настройках ассистентов"),
  };
}

export const ORB_TEXT = { idle: "Колонка ждёт фразу активации", listening: "Слушает", thinking: "Думает", speaking: "Говорит", off: "Нет звука с колонки", mute: "На связи, голосовая активация недоступна" };
export function readOrb() {
  const st = speakerState(), ph = S.speaker.phase;
  const o = st.ring === "off" ? "off" : S.speaker.talking ? (ph || "listening") : st.ring === "mute" ? "mute" : "idle";
  return { state: o, text: ORB_TEXT[o] };
}

// ---------------------------------------------------------------- сайдбар
export const avatar = (p, big = false) => `<span class="av c${p.color || 1}${big ? " big" : ""}">${esc((p.name || "?").trim()[0] || "?")}</span>`;
export const voiceName = (id) => (S.live_voices.find((v) => v.id === id)?.name) || id || "cedar";
const BUILTIN_VOICE = ["chatgpt", "openai", "gemini", "grok", "elevenlabs"];
export const voicePlugin = (engine) => ({ live: "openai", eleven_realtime: "elevenlabs" })[engine] || engine;
export const voiceEnabled = (engine) => {
  if (!engine) return false;
  const id = voicePlugin(engine);
  const builtin = S.plugins?.builtin || BUILTIN_VOICE;
  return builtin.includes(id) || !!S.plugins?.enabled?.includes(id);
};
export const isClassicProfile = (p) => !!p && p.engine !== "eleven_realtime" && (p.mode === "classic" || p.engine === "elevenlabs" || p.engine === "classic");
export const sttReady = (id) => ["openai", "elevenlabs", "gemini"].includes(id) ? voiceEnabled(id) : (S.stt_plugins || []).some((x) => x.id === id);
export const ttsReady = (id) => id === "none" ? true : ["openai", "elevenlabs", "gemini"].includes(id) ? voiceEnabled(id) : (S.tts_plugins || []).some((x) => x.id === id);
export const classicEnabled = () =>
  voiceEnabled("openai") || voiceEnabled("elevenlabs") || voiceEnabled("gemini") || (S.stt_plugins || []).length > 0;
export const engineName = (p) => {
  if (isClassicProfile(p)) {
    const stt = p.stt_engine || "elevenlabs";
    const tts = p.tts_engine || (p.engine === "openai" ? "openai" : "elevenlabs");
    if (!sttReady(stt) || !ttsReady(tts)) return "Плагин пайплайна выключен";
    if (p.llm_engine === "local") return tts === "none" ? "Локальный · без озвучки" : "Локальный (без LLM)";
    if (tts === "none") return "Пайплайн · без озвучки";
    return stt === "elevenlabs" && tts === "elevenlabs" ? "ElevenLabs" : "Пайплайн";
  }
  if (!p.engine) return "Голос не настроен";
  if (!voiceEnabled(p.engine)) return "Голосовой плагин выключен";
  const realtime = (S.realtime_plugins || []).find(({ id }) => id === p.engine);
  if (realtime) return realtime.name;
  return ({ openai: "GPT-Live", live: "GPT-Live", gemini: "Gemini Live", chatgpt: "GPT-Live по подписке", grok: "Grok Voice", elevenlabs: "ElevenLabs", eleven_realtime: "ElevenLabs Live" })[p.engine] || "Голосовой плагин";
};

export function readSidebar(state) {
  const profiles = state.profiles.map((p) => {
    const classic = isClassicProfile(p);
    const tts = p.tts_engine || (p.engine === "openai" ? "openai" : "elevenlabs");
    const showVoice = classic ? ["openai", "gemini"].includes(tts) && ttsReady(tts) : voiceEnabled(p.engine);
    const sideVoice = showVoice && p.voice ? voiceName(p.voice) : "";
    const wakes = profileWakeWords(p).map((w) => wakeWordPhrase(w, state)).filter(Boolean);
    const parts = [];
    if (wakes.length) parts.push(wakes.map((w) => `«${w}»`).join(", "));
    parts.push(engineName(p));
    if (sideVoice) parts.push(sideVoice);
    return {
      id: p.id, name: p.name, initial: (p.name || "?").trim()[0] || "?", color: p.color || 1,
      detail: parts.join(" · "), active: p.id === state.active,
    };
  });
  return { profiles, version: state.version, training: Boolean(state.settings.wake_training), updateAvailable: Boolean(state.update_available), menu: state.panel?.menu,
    onboarded: Boolean(state.settings.onboarded),
    // Что есть на этой колонке: по этому поиск и точки «новое» пропускают настройки, которых на ней нет.
    has: {
      dns: Boolean(state.dns?.backend) && state.dns.backend !== "none",
      dnsCrypt: Boolean(state.dns?.dot || state.dns?.doh),
      lamps: Boolean(state.speaker?.lamps),
      display: Boolean(state.speaker?.display_animation),
      clock: Boolean(state.speaker?.clock_display),
    } };
}
