import { test } from 'node:test';
import assert from 'node:assert/strict';
// Captured from the native Rust renderer (cargo test emit_ui_vectors -- --ignored).
import vectors from './orion-vectors.json' with { type: 'json' };
import * as editor from './orion-editor.js';
const { renderPixels, render, syntheticSignal } = editor;

const base = {music_anim_colors:['#ff0080','#0000ff'], music_shape:'gradient', music_motion:'wave', music_speed:1, music_react:0.5, music_sensitivity:1, music_sync:'energy', gamma:2.2, brightness:0.5};
const audio = (kick = 0) => ({bands:Array(12).fill(0), peaks:Array(12).fill(0), bass:0, kick, level:0});

test('approved editor renders twelve animated zones and synthetic audio modes', () => {
  const first = render(base, 0, syntheticSignal('pulse', 0));
  const second = render(base, 1, syntheticSignal('pulse', 1));
  assert.equal(first.length, 12);
  assert.notDeepEqual(first, second);
  assert.equal(syntheticSignal('quiet', 1).level, 0);
  assert.equal(syntheticSignal('steady', 1).level, 0.65);
});

test('synthetic beats attack immediately every half second and decay', () => {
  for (const t of [0,.5,1,1.5]) {
    assert.equal(syntheticSignal('pulse', t).kick, 1);
    assert.equal(syntheticSignal('pulse', t+.125).kick, Math.exp(-.125/.18));
    assert.equal(syntheticSignal('steady', t).kick, 0);
  }
});

test('preview interpolates RGB like Engine::frame24, including with music reaction off', () => {
  const s = { ...base, music_shape: 'solid', music_motion: 'static', music_react: 0,
    music_anim_colors: ['#ff0000', '#0000ff'], music_smooth: .5, brightness: 1, gamma: 1 };
  const frame = editor.createFrameRenderer();
  assert.deepEqual(frame(s, 0, audio()), render(s, 0, audio()));
  const blue = { ...s, music_anim_colors: ['#0000ff', '#ff0000'] };
  assert.deepEqual(frame(blue, .04, audio())[0], [235, 0, 20]);
  assert.deepEqual(frame({ ...blue, music_smooth: 0 }, .05, audio())[0], [0, 0, 255]);
});

test('beat reactivity changes all motions when react=1 but is off when react=0', () => {
  for (const motion of ['static', 'wave', 'breathe', 'flow', 'flash', 'spectrum']) {
    const s = {...base, music_motion:motion, music_react:1, music_sensitivity:1, brightness:1, gamma:1};
    assert.notDeepEqual(render(s, 0.3, audio(0)), render(s, 0.3, audio(1)), `${motion} reacts to kick`);
  }
  for (const motion of ['static', 'wave', 'breathe', 'flow', 'flash', 'spectrum']) {
    const s = {...base, music_motion:motion, music_react:0, music_sensitivity:1, brightness:1, gamma:1};
    assert.deepEqual(render(s, 0.3, audio(0)), render(s, 0.3, audio(1)), `${motion} ignores kick at react=0`);
  }
});

test('every animation glows smoothly between beats instead of strobing', () => {
  const steady = {...syntheticSignal('steady', 0), kick: 0};
  for (const music_sync of ['beat', 'energy']) {
    for (const music_motion of ['static','wave','breathe','flow','flash','spectrum']) {
      const s = {...base, music_sync, music_motion, music_shape:'solid', music_anim_colors:['#ffffff','#ffffff'],
        brightness:1, gamma:1, music_react:1, music_sensitivity:1};
      const frames = Array.from({length: 30}, (_, i) => renderPixels(s, i/30, steady)[0][0]);
      const max = Math.max(...frames), min = Math.min(...frames);
      assert.ok(min > 0, `${music_sync} ${music_motion}: dark frame in steady music`);
      assert.ok(min * 2 >= max, `${music_sync} ${music_motion}: strobe-like drop ${min}/${max}`);
      const step = Math.max(...frames.slice(1).map((v, i) => Math.abs(v - frames[i])));
      assert.ok(step <= 12, `${music_sync} ${music_motion}: abrupt step ${step}`);
    }
  }
});

test('flash is a smooth pulse and never a 0.1/1 square', () => {
  const s = {...base, music_motion:'flash', music_react:0, music_sensitivity:1, brightness:1, gamma:1, music_shape:'solid', music_anim_colors:['#ffffff','#ffffff']};
  const frames = Array.from({length: 60}, (_, i) => renderPixels(s, i/30, audio(0))[0][0]);
  assert.ok(Math.min(...frames) >= 209, `flash floor ${Math.min(...frames)}`);
  assert.ok(Math.max(...frames) > Math.min(...frames));
});

test('energy glow follows bands and level; hit adds a soft accent', () => {
  const s = {...base, music_sync:'energy', music_motion:'static', music_shape:'solid',
    music_anim_colors:['#ffffff','#ffffff'], music_react:1, music_sensitivity:1, brightness:1, gamma:1};
  const red = patch => renderPixels(s, 0, {...audio(0), ...patch})[0][0];
  const bands = {bands: Array(12).fill(1)};
  assert.ok(red({...bands, kick:0, level:0}) > 100, 'band energy glows without a hit');
  assert.ok(red({...bands, level:1}) > red({...bands, level:0}), 'louder passage is brighter');
  assert.ok(red({...bands, kick:1}) > red({...bands, kick:0}), 'hit accents the glow');
  const beat = {...s, music_sync:'beat'};
  assert.equal(renderPixels(beat, 0, {...bands, kick:0})[0][0], renderPixels(s, 0, {...bands, kick:0})[0][0]);
  assert.ok(renderPixels(beat, 0, {...bands, kick:1})[0][0] >= renderPixels(s, 0, {...bands, kick:1})[0][0]);
  assert.equal(renderPixels({...s, music_sensitivity:0}, 0, {...bands, kick:1})[0][0], 0);
});

for (const music_sync of ['beat','energy']) for (const [motion, react, kick] of [['wave',.5,.4],['breathe',.5,.4],['wave',1,0],['wave',1,1],['breathe',1,1],['flash',1,0],['flash',1,1],['flow',1,1],['spectrum',1,1],['spectrum',0,1],['spectrum',0.5,0],['spectrum',0.5,1],['wave',0,1]]) {
  test(`preview ${music_sync} ${motion} react=${react} kick=${kick} matches native renderer`, () => {
    const settings = {music_sync, enabled:true, scene:'music', auto_music:false, brightness:0.7, gamma:2.2, music_shape:'gradient', music_motion:motion, music_anim_colors:['#ff0080','#0022ff','#10ff10'], music_speed:1.3, music_react:react, music_sensitivity:1, music_smooth:0};
    const input = audio(kick);
    input.bands = Array.from({length:12}, (_, i) => 0.1 + i * 0.05);
    input.peaks = Array.from({length:12}, (_, i) => 0.05 + i * 0.03);
    input.bass = 0.4; input.level = 0.5;
    const expected = vectors[[music_sync,motion,react,kick].join(':')];
    assert.deepEqual(render(settings, 1.3, input), expected);
  });
}
