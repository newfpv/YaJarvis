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
  // The write response acknowledges the patch; later snapshots are authoritative.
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
  assert.deepEqual(calls, [{ brightness: .1, scene: "night" }, { brightness: .5 }]);
  assert.deepEqual(queue.merge({ brightness: .2, scene: "off", enabled: false }),
    { brightness: .2, scene: "night", enabled: false });
  await queue.retry();
  assert.equal(error, "");
  assert.deepEqual(calls[2], { scene: "night" });
});

test("an unrelated edit leaves failed brightness for explicit retry only", async () => {
  let server = { brightness: .25, scene: "candle" }, status;
  const calls = [];
  const gate = Promise.withResolvers();
  const queue = createAutosave(async patch => {
    calls.push(patch);
    if (calls.length === 1) throw new Error("offline");
    if (calls.length === 2) await gate.promise;
    server = { ...server, ...patch };
  }, (busy, error) => status = { busy, error }, 0);

  await queue.edit({ brightness: .26 });
  server.brightness = .71; // A voice command succeeded after the panel write failed.
  const done = queue.edit({ scene: "night" });
  assert.deepEqual(status, { busy: true, error: "offline" });
  gate.resolve();
  await done;
  assert.deepEqual(server, { brightness: .71, scene: "night" });
  assert.deepEqual(status, { busy: false, error: "offline" });
  assert.deepEqual(queue.merge(server), { brightness: .26, scene: "night" });

  await queue.retry();
  assert.deepEqual(calls, [{ brightness: .26 }, { scene: "night" }, { brightness: .26 }]);
  assert.deepEqual(status, { busy: false, error: "" });
});

test("new edits replace only their failed keys and clear the error once saved", async () => {
  const calls = [];
  let error;
  const queue = createAutosave(async patch => {
    calls.push(patch);
    if (calls.length === 1) throw new Error("offline");
  }, (_, message) => error = message, 0);

  await queue.edit({ brightness: .26, scene: "night" });
  await queue.edit({ brightness: .5 });
  assert.equal(error, "offline");
  await queue.edit({ scene: "candle" });
  assert.equal(error, "");
  await queue.retry();
  assert.deepEqual(calls, [{ brightness: .26, scene: "night" }, { brightness: .5 }, { scene: "candle" }]);
});

test("if a later patch fails, only its keys remain dirty", async () => {
  const gate = Promise.withResolvers();
  const queue = createAutosave(async patch => {
    if (patch.scene) await gate.promise;
    else throw new Error("offline");
  }, () => {});
  const done = queue.edit({ scene: "night" });
  queue.edit({ enabled: false });
  gate.resolve();
  await done;
  assert.deepEqual(queue.merge({ scene: "candle", enabled: true }), { scene: "candle", enabled: false });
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
