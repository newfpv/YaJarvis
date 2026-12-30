import { test } from "node:test";
import assert from "node:assert/strict";
import * as contract from "./orion-settings.js";


test("animation fields and defaults match Orion contract", () => {
  assert.deepEqual(contract.ANIM_KEYS, ["music_shape", "music_motion", "music_anim_colors", "music_speed", "music_sensitivity", "music_react", "music_smooth"]);
  const values = contract.readValues({});
  assert.equal(values.music_shape, "legacy");
  assert.equal(values.music_motion, "static");
  assert.deepEqual(values.music_anim_colors, ["#ff0080", "#0000ff"]);
  assert.equal(values.music_react, 1);
  assert.equal(values.music_smooth, 0.12);
  assert.deepEqual(contract.SHAPES.map(([value]) => value), ["legacy", "gradient", "symmetry", "alternating", "rainbow", "solid"]);
});

test("animation values round-trip at range boundaries", () => {
  const values = contract.readValues({ music_shape: "gradient", music_motion: "flow", music_speed: 0.05, music_sensitivity: 4, music_react: 0, music_smooth: 0.12 });
  assert.equal(values.music_shape, "gradient");
  assert.equal(values.music_motion, "flow");
  assert.equal(values.music_speed, 0.05);
  assert.equal(values.music_sensitivity, 4);
  assert.equal(values.music_react, 0);
  assert.equal(values.music_smooth, 0.12);
});

test("activate only animation fields plus auto, never preset brightness or scene", () => {
  const settings = { ...contract.readValues({ music_shape: "gradient" }), brightness: .9 };
  assert.deepEqual(contract.activate(settings), {
    music_shape: "gradient", music_motion: "static", music_anim_colors: '["#ff0080","#0000ff"]',
    music_speed: 1, music_react: 1, music_sensitivity: 1, music_smooth: .12, music_sync: "beat", auto_music: true,
  });
});
test('sync defaults to beat and preserves energy', () => {
  assert.equal(contract.animation({music_sync:'bad'}).music_sync, 'beat');
  assert.equal(contract.activate({music_sync:'energy'}).music_sync, 'energy');
});
test('import accepts encoded palettes, strips unrelated settings and rejects malformed drafts', () => {
  const draft = contract.animation({music_shape:'gradient', music_sync:'energy'});
  const input = {name:'Море',settings:{...contract.encode(draft),brightness:1,enabled:false}};
  assert.deepEqual(contract.parsePreset(JSON.stringify(input)), {name:'Море',settings:draft});
  assert.throws(() => contract.parsePreset('{}'));
  assert.throws(() => contract.parsePreset(JSON.stringify({...draft,music_speed:999})));
  assert.throws(() => contract.parsePreset(JSON.stringify({...draft,music_anim_colors:['red','blue']})));
});
