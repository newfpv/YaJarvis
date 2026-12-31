import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createPreview } from '../src/routes/speaker/components/Lighting/orion-preview.js';
const wait = ms => new Promise(r => setTimeout(r, ms));
test('coalesces edits and serializes stop behind pending start', async () => {
  const calls = []; let release;
  const send = async (op, data) => { calls.push([op, data]); if (calls.length === 2) await new Promise(r => release = r); };
  const p = createPreview(send, () => {}, {delay: 5, heartbeat: 10000});
  await p.start('owner', 'silent', {music_speed: 1});
  p.update({music_speed: 2}); await wait(15);
  p.update({music_speed: 3}); p.update({music_speed: 4});
  const stopped = p.stop(); release(); await stopped; await wait(15);
  assert.deepEqual(calls.map(x => x[0]), ['preview-start','preview-start','preview-stop']);
  assert.equal(calls[1][1].id, 'owner');
});
test('heartbeat failure ends session and reports error', async () => {
  const calls = [], notices = [];
  const p = createPreview(async (op) => { calls.push(op); if (op === 'preview-heartbeat') throw Error('offline'); }, (state, value) => notices.push([state, value]), {delay:5, heartbeat:10});
  await p.start('owner', 'music', {}); await wait(35);
  assert.ok(calls.includes('preview-heartbeat')); assert.ok(calls.includes('preview-stop'));
  assert.equal(notices.at(-1)[0], 'error'); assert.match(notices.at(-1)[1].message, /offline/);
});

test('sends latest settings after pending request', async () => {
  const calls = []; let release;
  const p = createPreview(async (op, data) => { calls.push([op,data]); if (calls.length === 2) await new Promise(r => release = r); }, () => {}, {delay:5, heartbeat:10000});
  await p.start('owner', 'music', {music_speed:1});
  p.update({music_speed:2}); await wait(15); p.update({music_speed:3}); p.update({music_speed:4}); release(); await wait(25);
  assert.equal(calls[2][1].settings.music_speed, 4); assert.equal(calls[2][1].mode, 'music'); await p.stop();
});
