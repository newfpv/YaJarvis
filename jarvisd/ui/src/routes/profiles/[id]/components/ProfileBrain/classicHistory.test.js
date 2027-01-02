import { test } from "node:test";
import assert from "node:assert/strict";
import { createProfile, profilePayload } from "../profileDraft.js";

const profile = { name: "Тест" };
const models = { backend: "default", effort: "low", live: "", customLlm: "deepseek-flash" };

test("Classic сохраняет глубину истории при смене модели и режима", () => {
  for (const limit of [6, 12, 24, 48]) {
    const classic = { ...profile, engine: "classic", llm_engine: "openai", classic_history_messages: limit };
    const first = profilePayload(classic, models);
    const live = profilePayload({ ...first, engine: "chatgpt" }, models);
    const back = profilePayload({ ...live, engine: "classic", llm_engine: "lua-deepseek-direct" }, models);
    assert.equal(first.classic_history_messages, limit);
    assert.equal(back.classic_history_messages, limit);
    const state = { settings: { led: {} }, prompts: [], backend_models: [] };
    const restored = createProfile(JSON.parse(JSON.stringify(back)), state);
    assert.equal(restored.classic_history_messages, limit);
  }
});
