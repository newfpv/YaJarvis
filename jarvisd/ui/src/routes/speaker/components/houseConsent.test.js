import test from "node:test";
import assert from "node:assert/strict";
import { newPeopleDraft, savePeopleDraft } from "./houseConsent.js";

test("Обмен людьми требует нового выбора для каждой колонки", async () => {
  const peer = { id: "one", voices: true, personal: true };
  const draft = newPeopleDraft(peer);
  assert.deepEqual(draft, { id: "one", voices: false, personal: false });
  assert.equal(await savePeopleDraft(assert.fail, { id: "two" }, draft), false);
  for (const voices of [true, false]) for (const personal of [true, false]) {
    const chosen = { ...draft, voices, personal };
    for (const result of [false, true]) {
      const run = async (...args) => {
        assert.deepEqual(args, ["sync_people", "on", peer, { voices, personal }]);
        return result;
      };
      assert.equal(await savePeopleDraft(run, peer, chosen), result);
      assert.deepEqual(chosen, { id: peer.id, voices, personal });
    }
  }
});
