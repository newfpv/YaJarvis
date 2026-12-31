import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createOrionActions } from '../src/routes/speaker/components/Lighting/orion-actions.js';

test('sends same-origin action protocol and paginates saved names', async () => {
  const calls = [];
  const api = async (method, url, body) => {
    calls.push({method,url,body});
    const data = JSON.parse(body.value);
    return {message: JSON.stringify(data.offset ? ['five'] : ['one','two','three','four'])};
  };
  const actions = createOrionActions(api);
  assert.deepEqual(await actions.list(), ['one','two','three','four','five']);
  assert.deepEqual(calls.map(c => JSON.parse(c.body.value)), [{}, {offset:4}]);
  assert.ok(calls.every(c => c.method === 'POST' && c.body.step === 'data' && c.url === '/api/ambilight/actions/preset-list'));
});

test('uses explicit variable-sized pagination offsets without altering names', async () => {
  const offsets = [];
  const client = createOrionActions(async (_m, _u, body) => {
    const offset = JSON.parse(body.value).offset ?? 0; offsets.push(offset);
    return {message: JSON.stringify(offset === 0 ? {names:['я',' a '], next_offset:2, status:'more'} : {names:['猫'], next_offset:null, status:'complete'})};
  });
  assert.deepEqual(await client.list(), ['я',' a ','猫']);
  assert.deepEqual(offsets, [0,2]);
});

test('sends preview and preset data unchanged and rejects oversized UTF-8 payloads', async () => {
  const calls = [];
  const client = createOrionActions(async (...args) => { calls.push(args); return {message:'OK'}; });
  const payload = {id:'session', mode:'silent', settings:{music_shape:'gradient', music_anim_colors:'["#ff0080","#0000ff"]'}};
  await client.send('preview-start', payload);
  assert.deepEqual(JSON.parse(calls[0][2].value), payload);
  await assert.rejects(client.send('preset-save', {name:'я'.repeat(600)}), /1024/);
  assert.equal(calls.length, 1);
});

test('propagates errors and rejects malformed list responses', async () => {
  const client = createOrionActions(async () => ({message:'not json'}));
  await assert.rejects(client.list(), /Некорректный/);
  const failed = createOrionActions(async () => { throw Error('Нет связи'); });
  await assert.rejects(failed.send('preview-stop', {id:'one'}), /Нет связи/);
});
test('accepts a complete native name list without paging metadata', async () => {
  const names = ['Один','Два','Три','Четыре','Пять'];
  const client = createOrionActions(async () => ({message: JSON.stringify({names})}));
  assert.deepEqual(await client.list(), names);
});
