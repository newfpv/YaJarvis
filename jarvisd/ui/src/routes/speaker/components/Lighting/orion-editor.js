// Local approximation: each of the 12 zones combines two RGB pixels.
const clamp = x => Math.max(0, Math.min(1, x));
const mod = x => ((x % 1) + 1) % 1;
const rainbow = [[255,0,0], [255,255,0], [0,255,0], [0,255,255], [0,0,255], [255,0,255]];

function sample(colors, position, loop) {
  const u = loop ? mod(position) * colors.length : position * (colors.length - 1);
  const index = loop ? Math.floor(u) : Math.min(Math.floor(u), colors.length - 2);
  const next = colors[(index + 1) % colors.length];
  const k = u - index;
  return colors[index].map((v, j) => Math.round(v * (1 - k) + next[j] * k));
}

export function renderPixels(s, t, a) {
  const palette = typeof s.music_anim_colors === 'string' ? JSON.parse(s.music_anim_colors) : s.music_anim_colors;
  const colors = palette.map(c => [1,3,5].map(i => parseInt(c.slice(i, i + 2), 16)));
  const phase = t * s.music_speed, r = s.music_react, beat = clamp(a.kick || 0);
  const gain = Math.min(1, Math.max(0, s.music_sensitivity));
  const energySync = s.music_sync === 'energy';
  return Array.from({length: 24}, (_, i) => {
    const zone = Math.floor(i / 2), x = i / 23, xz = zone / 12;
    const pos = s.music_shape === 'symmetry' ? 1 - Math.abs(2*x - 1) : s.music_shape === 'solid' ? 0 : x;
    // Continuous band/level energy, same as the classic renderer.
    const energy = clamp((a.bands?.[zone] ?? 0)*.6 + (a.peaks?.[zone] ?? 0)*.12 + (a.bass ?? 0)*.1*(1-xz) + (a.level ?? 0)*.12);
    const motion = s.music_motion;
    // Gentle continuous motion; flash is a smooth pulse, never an on/off step.
    let motionGain = 1;
    if (motion === 'wave') motionGain = .82 + .18*Math.sin(phase*2 - xz*2*Math.PI);
    else if (motion === 'breathe') motionGain = .82 + .18*Math.sin(phase*2);
    else if (motion === 'flash') motionGain = .82 + .18*(.5 - .5*Math.cos(phase*4));
    const shifted = motion === 'flow' ? mod(pos + phase*.1)
      : motion === 'spectrum' ? mod(pos + phase*.05 + .35*r*energy) : pos;
    let color;
    if (s.music_shape === 'alternating') {
      const offset = motion === 'flow' ? Math.floor(phase*1.2) % colors.length : 0;
      color = colors[(zone + offset) % colors.length];
    } else {
      const loop = s.music_shape === 'rainbow';
      color = sample(loop ? rainbow : colors, shifted, loop);
    }
    const kAudio = energy*motionGain + (energySync ? .4*beat : .55*beat);
    const k = clamp((1-r)*motionGain + r*clamp(kAudio*gain));
    return color.map(v => Math.round(Math.pow(v / 255, s.gamma) * s.brightness * k * 255));
  });
}

function collapse(pix) {
  return Array.from({length: 12}, (_, i) => pix[2*i].map((v, j) => Math.floor((v + pix[2*i+1][j] + 1) / 2)));
}

export function render(s, t, a) {
  return collapse(renderPixels(s, t, a));
}

export function createFrameRenderer() {
  let last, rgb;
  return (s, elapsed, audio, phaseTime = elapsed) => {
    const target = renderPixels(s, phaseTime, audio);
    if (last === undefined || elapsed < last || s.music_smooth === 0) {
      rgb = target;
    } else {
      const alpha = 1 - Math.exp(-(elapsed - last) / Math.max(.06, s.music_smooth));
      rgb = rgb.map((pixel, i) => pixel.map((v, j) => v + alpha * (target[i][j] - v)));
    }
    last = elapsed;
    return collapse(rgb.map(pixel => pixel.map(Math.round)));
  };
}

export const beatDecay = age => Math.exp(-age / .18);

const passageLevel = t => .5+.45*Math.cos(Math.PI*t/2);
export function syntheticSignal(signal,t,sync="beat"){
 const pulse=beatDecay(t%.5);
 const energy = sync === 'energy';
 const passage = energy ? passageLevel(t) : .25+.6*pulse;
 const level=signal==='quiet'?0:signal==='steady'?.65:passage;
 return {bands:Array.from({length:12},(_,i)=>signal==='pulse'?Math.max(0,Math.min(1,level*(.65+.35*Math.sin(t*2+i*.55)))):level),peaks:Array(12).fill(level*.5),bass:level,kick:signal==='pulse'?pulse:0,level};
}
