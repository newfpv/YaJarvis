import { reload } from "#state/panelState.js";
import { test, before } from "node:test";
import assert from "node:assert/strict";
import { createProfile, profilePayload } from "../profileDraft.js";
import { liveDelegateOptions } from "./options.js";

const plugin = { id: "hermes-agent", name: "Hermes Agent" };
const profile = { name: "Тест", engine: "chatgpt", llm_plugin: "other", llm_engine: "other" };
const models = { backend: "default", effort: "low", live: "", customLlm: "" };

const state = { settings: {}, prompts: [], backend_models: [], text_plugins: [] };

before(async () => {
  const original = globalThis.fetch;
  try {
    globalThis.fetch = async () => Response.json(state);
    await reload();
  } finally {
    globalThis.fetch = original;
  }
});

// Прежние маршруты действуют до сохранения. После него пользователь ожидает
// одного помощника в переписке и голосовых поручениях.
test("при объединении маршрутов сохраняется выбор чата", () => {
  const options = liveDelegateOptions(profile, [plugin]);
  assert.deepEqual(options, [["", "Штатная модель ChatGPT"], [plugin.id, plugin.name]]);
  assert.equal(liveDelegateOptions(profile).length, 1);
  const selected = { ...profile, live_delegate_plugin: plugin.id };
  const draft = createProfile(selected, state);
  assert.equal(selected.live_delegate_plugin, plugin.id);
  assert.equal(selected.shared_text, undefined);
  assert.equal(draft.llm_engine, "other");
  const saved = profilePayload(draft, { ...models, customLlm: "selected" });
  assert.equal(saved.shared_text, true);
  assert.equal(saved.priority, false);
  assert.equal(saved.live_delegate_plugin, "");
  assert.equal(saved.llm_plugin, "other");
  assert.equal(saved.llm_engine, "other");
  assert.equal(createProfile(saved, state).llm_model, "selected");
  const reset = profilePayload({ ...draft, llm_engine: "chatgpt" }, models);
  assert.equal(reset.llm_plugin, "");
  assert.equal(reset.llm_model, models.backend);
  assert.equal(reset.live_delegate_plugin, "");
});

test("отключённый плагин остаётся выбранным при сохранении профиля", () => {
  const current = { name: "Тест", engine: "chatgpt", live_delegate_plugin: plugin.id };
  const options = liveDelegateOptions(current, []);
  assert.equal(options[0][0], "");
  assert.deepEqual(options[1], [plugin.id, "hermes-agent (недоступен)"]);
  const saved = profilePayload(createProfile(current, state), models);
  assert.equal(saved.llm_plugin, plugin.id);
  assert.equal(saved.llm_engine, plugin.id);
  assert.equal(saved.live_delegate_plugin, "");
});

test("Dot, API и свой пайплайн сохраняют общую модель при смене режима", () => {
  for (const mode of [{ chatgpt_dot: true, chatgpt_dot_id: "example" }, { engine: "openai" },
    { engine: "classic", llm_engine: "chatgpt" }, { engine: "gemini" }, { engine: "grok" }]) {
    const current = { ...profile, live_delegate_plugin: plugin.id, ...mode };
    assert.deepEqual(liveDelegateOptions(current, [plugin]), []);
    const saved = profilePayload(current, models);
    assert.equal(saved.shared_text, true);
    assert.equal(saved.llm_plugin, mode.engine === "classic" ? "" : "other");
    assert.equal(saved.chatgpt_dot_id, mode.chatgpt_dot_id);
    assert.equal(saved.live_delegate_plugin, "");
  }
});

test("словарь STT сохраняется с обрезкой пробелов и не теряется при смене режима", () => {
  const classic = { ...profile, engine: "classic", mode: "classic", stt_engine: "elevenlabs", stt_vocabulary: "  WLED, Теппо\n  " };
  const saved = profilePayload(classic, { ...models, stt: "scribe_v2", tts: "" });
  assert.equal(saved.stt_vocabulary, "WLED, Теппо");
  const live = { ...saved, engine: "gemini", mode: "live" };
  assert.equal(profilePayload(live, models).stt_vocabulary, "WLED, Теппо");
});
