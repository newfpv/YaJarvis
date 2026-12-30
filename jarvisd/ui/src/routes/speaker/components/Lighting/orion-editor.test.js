import { test } from 'node:test';
import assert from 'node:assert/strict';
// Captured from the independent 0.6.2 reference renderer (--preview).
import vectors from './orion-vectors.json' with { type: 'json' };
import { renderPixels, render, syntheticSignal } from './orion-editor.js';

const base = {music_anim_colors:['#ff0080','#0000ff'], music_shape:'gradient', music_motion:'wave', music_speed:1, music_react:0.5, music_sensitivity:1, gamma:2.2, brightness:0.5};
const audio = (kick = 0) => ({bands:Array(12).fill(0), peaks:Array(12).fill(0), bass:0, kick, level:0});

test('approved editor renders twelve animated zones and synthetic audio modes', () => {
  const first = render(base, 0, syntheticSignal('pulse', 0));
  const second = render(base, 1, syntheticSignal('pulse', 1));
  assert.equal(first.length, 12);
  assert.notDeepEqual(first, second);
  assert.equal(syntheticSignal('quiet', 1).level, 0);
  assert.equal(syntheticSignal('steady', 1).level, 0.65);
});

test('synthetic beats attack immediately every half second and decay without a second filter', () => {
  for (const t of [0,.5,1,1.5]) {
    assert.equal(syntheticSignal('pulse', t).kick, 1);
    for (const smooth of [0,.06,.25]) {
      assert.equal(syntheticSignal('pulse', t+.125, smooth).kick, Math.exp(-.125/Math.max(.06,smooth)));
    }
    assert.equal(syntheticSignal('steady', t).kick, 0);
  }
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

test('flash with react=1 follows the beat instead of the free-running flash', () => {
  const s = {...base, music_motion:'flash', music_react:1, music_sensitivity:1, brightness:1, gamma:1};
  const off = render(s, 0.3, audio(0));
  const on = render(s, 0.3, audio(1));
  const sum = c => c.reduce((a, v) => a + v, 0);
  assert.ok(sum(on[0]) > sum(off[0]), 'kick brightens flash pixels');
  const s0 = {...s, music_react:0};
  assert.deepEqual(render(s0, 0.3, audio(0)), render(s0, 0.3, audio(1)));
});

test('beat brightness ignores sustained energy and blends with the free oscillation', () => {
  const steady = syntheticSignal('steady', 0);
  for (const music_motion of ['static','flow','flash','spectrum','wave','breathe']) {
    const s = {...base, music_motion, music_shape:'solid', music_anim_colors:['#ff0000','#ff0000'], brightness:1, music_react:1, music_sensitivity:4};
    const red = (kick, patch={}) => renderPixels({...s,...patch},0,{...steady,kick})[0][0];
    assert.equal(red(0),0,music_motion);
    assert.equal(red(1),255);
    const shaped = ['wave','breathe'].includes(music_motion);
    const pulse = shaped ? .5*(1-.35*.5*.5) : .5;
    assert.equal(red(.5), Math.round(255*pulse));
    assert.equal(red(.5,{music_react:.5}), Math.round(255*((shaped ? .5 : 1)+pulse)/2));
    assert.equal(red(1,{music_sensitivity:0}),0);
    assert.ok(red(0,{music_sync:'energy'}) > 0);
  }
});

test('energy uses level for the floor and beat strength, never bands for brightness', () => {
  const s = {...base, music_sync:'energy', music_motion:'static', music_react:1, brightness:1};
  const red = (level, kick, music_sensitivity=1) => renderPixels({...s,music_sensitivity}, 0,
    {...syntheticSignal('steady',0), level, kick})[0][0];
  assert.equal(red(0,0),0);
  assert.equal(red(0,1),51);
  assert.equal(red(1,0),77);
  assert.equal(red(1,1),255);
  assert.equal(red(1,1,.5),Math.round(255*.6*.5));
  assert.equal(red(.5,1,4),255);
  assert.equal(syntheticSignal('pulse',.5,.12,'energy').kick,1);
});

test('energy pulse samples the passage at the beat boundary, even after seeking', () => {
  const pulse = t => syntheticSignal('pulse', t, 1, 'energy');
  assert.ok(pulse(2.49).level > pulse(2).level);
  assert.equal(pulse(2.49).hit_level, pulse(2).level);
  assert.equal(pulse(2.5).hit_level, pulse(2.5).level);
});

test('counted energy decay matches the reference across a volume jump', () => {
  const s = {...base, enabled:true, scene:'music', auto_music:false, music_sync:'energy',
    music_motion:'static', music_react:1, music_sensitivity:1.5, music_smooth:1, fps:25};
  const samples = [.1,.1,1].map((level,i) => ({...audio(), available:true, playing:true,
    beat_count:i===0 ? 7 : 8, level}));
  samples.forEach((a,i) => {
    const kick = i===0 ? 0 : Math.exp(-(i-1)/s.fps/s.music_smooth);
    assert.deepEqual(render(s,i/s.fps,{...a,kick,hit_level:samples[1].level}), vectors['jump'+i]);
  });
});
for (const music_sync of ['beat','energy']) for (const [motion, react, kick] of [['wave',.5,.4],['breathe',.5,.4],['wave',1,0],['wave',1,1],['breathe',1,1],['flash',1,0],['flash',1,1],['flow',1,1],['spectrum',1,1],['spectrum',0,1],['spectrum',0.5,0],['spectrum',0.5,1],['wave',0,1]]) {
  test(`preview ${music_sync} ${motion} react=${react} kick=${kick} matches reference`, () => {
    const settings = {music_sync, enabled:true, scene:'music', auto_music:false, brightness:0.7, gamma:2.2, music_shape:'gradient', music_motion:motion, music_anim_colors:['#ff0080','#0022ff','#10ff10'], music_speed:1.3, music_react:react, music_sensitivity:1, music_smooth:0};
    const input = audio(kick);
    input.bands = Array.from({length:12}, (_, i) => 0.1 + i * 0.05);
    input.peaks = Array.from({length:12}, (_, i) => 0.05 + i * 0.03);
    input.bass = 0.4; input.level = 0.5;
    const expected = vectors[[music_sync,motion,react,kick].join(':')];
    assert.deepEqual(render(settings, 1.3, input), expected);
  });
}
