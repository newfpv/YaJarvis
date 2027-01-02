import { test } from "node:test";
import assert from "node:assert/strict";
import { profilePayload } from "../profileDraft.js";
import { readFileSync } from "node:fs";
import { reload, S } from "#state/panelState.js";
import { brainOptions, liveDelegateOptions } from "./options.js";

const plugin = { id: "hermes-agent", name: "Hermes Agent" };
const profile = { name: "Тест", engine: "chatgpt", llm_plugin: "other", llm_engine: "other" };
const models = { backend: "default", effort: "low", live: "", customLlm: "" };

test("GPT-Live по подписке предлагает штатную модель и отдельный выбор текстовых плагинов", () => {
  const options = liveDelegateOptions(profile, [plugin]);
  assert.deepEqual(options, [["", "Штатная модель ChatGPT"], [plugin.id, plugin.name]]);
  assert.equal(liveDelegateOptions(profile).length, 1);
  const selected = { ...profile, live_delegate_plugin: plugin.id };
  const saved = profilePayload(selected, models);
  assert.equal(saved.live_delegate_plugin, plugin.id);
  assert.equal(saved.llm_plugin, "other");
  assert.equal(saved.llm_engine, "other");
  assert.deepEqual(liveDelegateOptions(saved, [plugin]), options);
  const reset = profilePayload({ ...selected, live_delegate_plugin: "" }, models);
  assert.equal(reset.live_delegate_plugin, "");
  assert.equal(reset.llm_plugin, "other");
});

test("отключённый плагин остаётся выбранным при сохранении профиля", () => {
  const current = { ...profile, live_delegate_plugin: plugin.id };
  const options = liveDelegateOptions(current, []);
  assert.equal(options[0][0], "");
  assert.deepEqual(options[1], [plugin.id, "hermes-agent (недоступен)"]);
  assert.equal(profilePayload(current, models).live_delegate_plugin, plugin.id);
});

test("Dot, API и свой пайплайн скрывают выбор GPT-Live, сохраняя его при смене режима", () => {
  for (const mode of [{ chatgpt_dot: true, chatgpt_dot_id: "example" }, { engine: "openai" },
    { engine: "classic", llm_engine: "chatgpt" }, { engine: "gemini" }, { engine: "grok" }]) {
    const current = { ...profile, live_delegate_plugin: plugin.id, ...mode };
    assert.deepEqual(liveDelegateOptions(current, [plugin]), []);
    assert.equal(profilePayload(current, models).live_delegate_plugin, plugin.id);
  }
});

test("словарь STT сохраняется с обрезкой пробелов и не теряется при смене режима", () => {
  const classic = { ...profile, engine: "classic", mode: "classic", stt_engine: "elevenlabs", stt_vocabulary: "  WLED, Теппо\n  " };
  const saved = profilePayload(classic, { ...models, stt: "scribe_v2", tts: "" });
  assert.equal(saved.stt_vocabulary, "WLED, Теппо");
  const live = { ...saved, engine: "gemini", mode: "live" };
  assert.equal(profilePayload(live, models).stt_vocabulary, "WLED, Теппо");
});

test("непрерывный разговор сохраняется только у Dot без ограничения одним ответом", () => {
  const dot = { ...profile, chatgpt_dot: true, chatgpt_dot_id: "example", dot_continuous_dialog: true };
  assert.equal(profilePayload(dot, models).dot_continuous_dialog, true);
  for (const mode of [{ chatgpt_dot: false }, { chatgpt_dot_id: "" }, { engine: "classic" },
    { engine: "gemini" }, { single_reply: true }]) {
    assert.ok(!profilePayload({ ...dot, ...mode }, models).dot_continuous_dialog);
  }
});

test("Gemini Live 1 можно выбрать основной или запасной без изменения старых профилей", async (t) => {
  const catalog = JSON.parse(readFileSync(new URL("../../../../../../../../jarvis/core/src/catalog.json", import.meta.url), "utf8"));
  t.mock.method(globalThis, "fetch", async () => Response.json({ ...catalog, speaker: { volume_pct: 50 } }));
  await reload();
  const selected = (live_model, gemini_models = []) =>
    brainOptions(S, { engine: "gemini", live_model, gemini_models }).initial.geminiModels;
  assert.deepEqual(selected("gemini-live-1"), ["gemini-live-1"]);
  const both = ["gemini-4-live", "gemini-live-1"];
  assert.deepEqual(selected("gemini-4-live", both), both);
  assert.deepEqual(selected(""), ["gemini-4-live"]);
  assert.deepEqual(selected("gemini-3.8-live"), ["gemini-3.8-live"]);
});
