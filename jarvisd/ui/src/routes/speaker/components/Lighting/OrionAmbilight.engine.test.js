import { test } from "node:test";
import assert from "node:assert/strict";
// Captured from the independent 0.6.2 reference renderer (--preview).
import vectors from './orion-vectors.json' with { type: 'json' };
import { renderPixels, syntheticSignal } from './orion-editor.js';
import { readValues } from './orion-settings.js';


for (const shape of ["alternating", "symmetry"]) {
  test(`static ${shape} preview matches all 24 RGB pixels from the reference`, () => {
    const colors = ["#00d9ff", "#ff25a8", "#35006d"];
    const settings = { enabled: true, scene: "music", auto_music: false, brightness: 1, gamma: 1, music_shape: shape, music_motion: "static", music_anim_colors: colors, music_react: 0 };
    const frame = vectors[shape];
    const actual = renderPixels(readValues(settings), 0, syntheticSignal('quiet', 0));
    assert.deepEqual(actual, frame);
  });
}
