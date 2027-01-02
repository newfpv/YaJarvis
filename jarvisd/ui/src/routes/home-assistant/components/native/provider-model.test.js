import { test } from "node:test";
import assert from "node:assert/strict";
import { asRgb, stateLabel, kelvin, replaceDevice, deviceKey } from "./provider-model.js";

test("color swatches only accept bounded hex colors", () => {
  assert.equal(asRgb("#FF8000"), "#ff8000");
  for (const invalid of [null, "red", "#ab", "#abcdef; color: red", "#abcdef\nhello"]) assert.equal(asRgb(invalid), null);
});
test("confirmed, locked, stale and unknown device states are distinct", () => {
  assert.equal(stateLabel({ status: "ready", state: { on: true } }), "Включено");
  assert.equal(stateLabel({ status: "ready", state: { on: false } }), "Выключено");
  assert.equal(stateLabel({ status: "ready", state: { on: null } }), "Состояние неизвестно");
  assert.equal(stateLabel({ status: "stale", state: { on: true } }), "Нужно обновить состояние");
  assert.equal(stateLabel({ status: "ready", state: { on: true } }, true), "Хранилище закрыто");
  assert.equal(stateLabel({ status: "ready", state: { on: true } }, false, true), "Нет связи");
  assert.equal(kelvin(250), "4000 К"); assert.equal(kelvin(null), "—");
});
test("replace only the provider-addressed card, not other nodes with the same ID", () => {
  const a = { id: "2", state: { on: false } };
  const b = { id: "2", state: { on: true } };
  const all = [{ id: "p1", devices: [a] }, { id: "p2", devices: [b] }];
  const next = replaceDevice(all, "p1", "2", { id: "2", state: { on: true } });
  assert.equal(next[0].devices[0].state.on, true); assert.equal(all[0].devices[0].state.on, false);
  assert.equal(next[1], all[1]);
  assert.throws(() => replaceDevice(all, "p1", "2", { id: "3" }), /Устройство не подтверждено/);
  assert.notEqual(deviceKey("p:a", "2"), deviceKey("p", "a:2"));
});

test('last observed ready values never age on identical cached snapshot or adopt unknown field', async () => {
  const {observeState}=await import('./provider-model.js');
  const a=observeState({}, {on:true,brightness:45,rgb:'#AB12CD'}, 1000);
  const b=observeState(a,{on:true,brightness:45,rgb:null},2000);
  assert.deepEqual(b,a);
  const c=observeState(b,{on:false,brightness:null},3000);
  assert.deepEqual(c.on,{value:false,at:3000});assert.deepEqual(c.brightness,{value:45,at:1000});
  const d=observeState(c,{on:false},4000,true);assert.equal(d.on.at,4000);assert.equal(d.brightness.at,1000);
  assert.deepEqual(observeState({},{on:null,brightness:null,rgb:'invalid'},5000),{});
});

test('upstream age at receipt is exact card only, stable cached timestamp and real newer observation advances', async()=>{const {observeState,observationTime}=await import('./provider-model.js');assert.equal(observationTime([{id:'a',age_seconds:3}],'a',10000),7000);assert.equal(observationTime([{id:'a',age_seconds:3}],'b',10000),null);assert.equal(observationTime([{id:'a',age_seconds:null}],'a',10000),null);const a=observeState({},{on:false},7000,false,true);const b=observeState(a,{on:false},7500,false,true);assert.equal(b.on.at,7000);assert.equal(observeState(b,{on:false},10000,false,true).on.at,10000)});

test('missing or failed observation metadata never invents receipt time', async()=>{const {observeState}=await import('./provider-model.js');const unknown=observeState({},{on:false},null,true);assert.deepEqual(unknown.on,{value:false,at:null});const known=observeState(unknown,{on:false},1234,false,true);assert.deepEqual(known.on,{value:false,at:1234});assert.deepEqual(observeState(known,{on:false},null,true),known);const changed=observeState(known,{on:true},null,true);assert.deepEqual(changed.on,{value:true,at:null});assert.deepEqual(observeState(changed,{on:true},4567,true).on,{value:true,at:4567})});
