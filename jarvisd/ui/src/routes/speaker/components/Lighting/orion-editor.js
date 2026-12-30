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
  const phase = t * s.music_speed, r = s.music_react, beat = a.kick;
  return Array.from({length: 24}, (_, i) => {
    const zone = Math.floor(i / 2), x = i / 23;
    const pos = s.music_shape === 'symmetry' ? 1 - Math.abs(2*x - 1) : s.music_shape === 'solid' ? 0 : x;
    const signal = clamp(a.bands[zone]*.6 + a.peaks[zone]*.12 + a.bass*.1*(1-x) + beat*.4 + a.level*.12);
    const reaction = clamp(signal * s.music_sensitivity);
    const shifted = s.music_motion === 'flow' ? mod(pos + phase*.1 + .25*r*beat)
      : s.music_motion === 'spectrum' ? mod(pos + phase*.05 + .35*r*reaction) : pos;
    let color;
    if (s.music_shape === 'alternating') {
      const offset = s.music_motion === 'flow' ? Math.floor(phase*1.2) % colors.length : 0;
      color = colors[(zone + offset) % colors.length];
    } else {
      const loop = s.music_shape === 'rainbow';
      color = sample(loop ? rainbow : colors, shifted, loop);
    }

    // Both modes use the same beat edges. Energy also scales the floor and peak.
    const wave = s.music_motion === 'wave', breathe = s.music_motion === 'breathe';
    let base = 1;
    if (wave || breathe) base = .5 + .5*Math.sin(phase*2 - (wave ? x*6.28 : 0));
    else if (s.music_motion === 'flash') base = Math.sin(phase*4) >= 0 ? 1 : .1;
    const contrast = wave || breathe ? 1 - .35*(1-beat)*(1-base) : 1;
    const gain = Math.min(1, s.music_sensitivity);
    const loud = clamp(a.level * s.music_sensitivity);
    const hit = clamp((a.hit_level ?? a.level) * s.music_sensitivity);
    const k = (1-r)*base + (s.music_sync === 'energy'
      ? r*(.30*loud + beat*(.20 + .50*hit)*contrast)*gain
      : r*(clamp(beat*gain)*contrast));
    return color.map(v => Math.round(Math.pow(v / 255, s.gamma) * s.brightness * k * 255));
  });
}

export function render(s, t, a) {
  const pix = renderPixels(s, t, a);
  return Array.from({length: 12}, (_, i) => pix[2*i].map((v, j) => Math.floor((v + pix[2*i+1][j] + 1) / 2)));
}

const passageLevel = t => .5+.45*Math.cos(Math.PI*t/2);
export function syntheticSignal(signal,t,smooth=.12,sync="beat"){
 const pulse=Math.exp(-(t%.5)/Math.max(.06,smooth));
 // Independent of the decay slider: alternate loud and quiet passages.
 const energy = sync === 'energy';
 const passage = energy ? passageLevel(t) : .25+.6*pulse;
 const hit_level = energy && signal==='pulse' ? passageLevel(Math.floor(t*2)/2) : undefined;
 const level=signal==='quiet'?0:signal==='steady'?.65:passage;
 return {bands:Array.from({length:12},(_,i)=>signal==='pulse'?Math.max(0,Math.min(1,level*(.65+.35*Math.sin(t*2+i*.55)))):level),peaks:Array(12).fill(level*.5),bass:level,kick:signal==='pulse'?pulse:0,level,hit_level};
}
