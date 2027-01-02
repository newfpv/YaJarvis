import assert from "node:assert/strict";
import test from "node:test";
import { namesOptions, whoAnswers } from "./names.js";

const ready = { names: "together", alice_deaf: "ready", yandex_wake_available: true };

test("недоступный выбор нельзя включить, но текущий остаётся", () => {
  const off = (s) => namesOptions(s).filter((o) => o.off).map((o) => o.id);
  assert.deepEqual(namesOptions(ready).map((o) => o.id), ["separate", "jarvis", "together"]);
  assert.deepEqual(off(ready), []);
  assert.deepEqual(off({ ...ready, alice_deaf: "no" }), ["jarvis"]);
  assert.deepEqual(off({ names: "separate" }), ["jarvis", "together"]);
  assert.deepEqual(off({ ...ready, yandex_wake_available: false }), []);
});

test("кто ответит на каждое имя", () => {
  const state = {
    settings: { alice_deaf: false },
    profiles: [{ name: "Братишка", wake_words: ["jarvis", "yandex", "alice"] }, { name: "Второй", wake_words: ["profile:a"] }],
    wake_profiles: [{ id: "a", phrase: "Компьютер" }, { id: "b", phrase: "Лишнее" }],
  };
  assert.deepEqual(whoAnswers(state), [["Алиса", "Алиса"], ["Яндекс", "Братишка"], ["Джарвис", "Братишка"], ["Компьютер", "Второй"]]);
  state.settings.alice_deaf = true;
  assert.equal(whoAnswers(state)[0][1], "Братишка");
  state.profiles[0].wake_words = [];
  assert.equal(whoAnswers(state)[1][1], "никто");
});
