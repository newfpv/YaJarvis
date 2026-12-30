import { test } from "node:test";
import assert from "node:assert/strict";
import { createAutosave } from "./orion-save.js";

test("serialize writes and keep newer edits across a stale response", async () => {
  const calls = [];
  const gate = Promise.withResolvers();
  const queue = createAutosave(async patch => { calls.push(patch); await gate.promise; }, () => {});
  const done = queue.edit({ brightness: .2 });
  queue.edit({ brightness: .3 });
  queue.edit({ brightness: .4 });
  queue.edit({ scene: "night" });
  assert.deepEqual(calls, [{ brightness: .2 }]);
  assert.deepEqual(queue.merge({ brightness: .1, gamma: 2 }), { brightness: .4, scene: "night", gamma: 2 });
  gate.resolve();
  await done;
  assert.deepEqual(calls, [{ brightness: .2 }, { brightness: .4, scene: "night" }]);
  assert.equal(queue.merge({ brightness: .2 }).brightness, .4);
  queue.merge({ brightness: .4 });
  assert.equal(queue.merge({ brightness: .5 }).brightness, .5);
});
test("retry preserves failed keys without replaying superseded values", async () => {
  const calls = [];
  let error;
  const queue = createAutosave(async patch => {
    calls.push(patch);
    if (calls.length === 1) throw new Error("offline");
  }, (_, message) => error = message);
  const done = queue.edit({ brightness: .1, scene: "night" });
  queue.edit({ brightness: .5 });
  await done;
  assert.equal(error, "offline");
  await queue.retry();
  assert.equal(error, "");
  assert.deepEqual(calls[1], { brightness: .5, scene: "night" });
});

test("coalesce drag bursts even when the network is faster than input events", async () => {
  const calls = [];
  const queue = createAutosave(async patch => calls.push(patch), () => {}, 40);
  const done = queue.edit({ brightness: .2 });
  await new Promise(resolve => setImmediate(resolve));
  queue.edit({ brightness: .3 });
  await new Promise(resolve => setImmediate(resolve));
  queue.edit({ brightness: .4 });
  await done;
  assert.deepEqual(calls, [{ brightness: .2 }, { brightness: .4 }]);
});
