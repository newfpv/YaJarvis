<script>
  import { onMount, untrack } from 'svelte';
  import { beatDecay, createFrameRenderer, render, syntheticSignal } from './orion-editor.js';

  import OrionReaction from './OrionReaction.svelte';
  import { animation, parsePreset } from './orion-settings.js';

  let { settings, onchange, meter = null } = $props();
  const shapes = {
    gradient: 'Градиент', symmetry: 'Симметрия',
    alternating: 'Чередование', rainbow: 'Радуга', solid: 'Один цвет',
  };
  const motions = {
    static: 'Без движения', wave: 'Волна', breathe: 'Дыхание',
    flow: 'Течение', flash: 'Пульсация', spectrum: 'Спектр',
  };
  let sync = $derived(settings.music_sync ?? 'beat');
  let colors = $derived(settings.music_anim_colors);
  let alternating = $derived(settings.music_shape === 'alternating');
  let shifting = $derived(['flow', 'spectrum'].includes(settings.music_motion));

  function choose(key, value) {
    if (key === 'music_shape' && value === 'alternating' && settings.music_motion === 'spectrum') {
      edit({ music_shape: value, music_motion: 'static' });
    } else edit({ [key]: value });
  }

  const storageKey = 'orion-panel-editor-v1';
  let recovery = $state.raw(null);
  let storageError = $state(false);

  onMount(() => {
    try {
      const saved = localStorage.getItem(storageKey);
      if (saved) recovery = parsePreset(saved).settings;
    } catch { storageError = true; }
  });

  // Never write on mount, a preset switch, or a meter update.
  function edit(patch) {
    const next = animation({ ...settings, ...patch });
    onchange(patch);
    recovery = null;
    try {
      localStorage.setItem(storageKey, JSON.stringify(next));
      storageError = false;
    } catch { storageError = true; }
  }

  function discard() {
    recovery = null;
    try { localStorage.removeItem(storageKey); }
    catch { storageError = true; }
  }

  function resize(count) {
    const next = colors.slice(0, count);
    while (next.length < count) next.push(next.length === 2 ? '#00d5ff' : '#ffbf00');
    edit({ music_anim_colors: next });
  }

  let signal = $state('pulse');
  let paused = $state(false);
  let clock = $state(0);
  let elapsed = $state(0);
  let trial = $derived(meter !== null);
  let playing = $derived(Boolean(meter?.available && meter.playing));
  let running = $derived(trial ? playing : !paused);
  let beatCount = $derived(playing ? meter.beat_count : null);
  let beat = $state(false);
  let lastCount = null;
  let hit = $state(null);

  $effect(() => {
    const count = beatCount;
    const rising = Number.isFinite(count) && Number.isFinite(lastCount) && count > lastCount;
    beat = rising;
    if (!Number.isFinite(count) || count < lastCount) hit = null;
    else if (rising) hit = untrack(() => elapsed);
    lastCount = count;
    const timer = setTimeout(() => beat = false, 240);
    return () => clearTimeout(timer);
  });

  const dark = Array(12).fill([0, 0, 0]);
  const unit = n => Number.isFinite(n) ? Math.min(1, Math.max(0, n)) : 0;
  let audio = $derived.by(() => {
    if (!trial) return syntheticSignal(signal, clock, sync);
    // The station reports a mix, not individual frequency bands.
    const level = unit(meter.level);
    // A polled kick can be stale. Only a counter edge starts a live beat.
    const kick = hit === null ? 0 : beatDecay(elapsed - hit);
    return { level, kick, bands: Array(12).fill(level), peaks: Array(12).fill(0), bass: 0 };
  });

  let frame = createFrameRenderer();
  let pixels = $state.raw(dark);

  $effect(() => {
    const live = trial;
    frame = createFrameRenderer();
    elapsed = 0;
    if (!running) return;
    let last = performance.now();
    let id;
    function tick(now) {
      id = requestAnimationFrame(tick);
      if (now - last < 32) return;
      const dt = (now - last) / 1000;
      last = now;
      elapsed += dt;
      if (!live) clock = (clock + Math.min(dt, .25)) % 60;
    }
    id = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(id);
  });

  $effect(() => {
    const s = { ...settings, music_sync: sync };
    if (trial && !playing) pixels = dark;
    else if (!running) pixels = render(s, clock, audio);
    else pixels = frame(s, elapsed, audio, trial ? elapsed : clock);
  });
</script>

<div class="editor">
  {#if recovery && JSON.stringify(recovery) !== JSON.stringify(animation(settings))}
    <small>На этом устройстве есть другая версия. Новая правка заменит черновик.</small>
    <button type="button" onclick={() => edit(recovery)}>Восстановить черновик</button>
    <button type="button" onclick={discard}>Удалить черновик</button>
  {/if}
  {#if storageError}<small role="status">Локальный черновик недоступен.</small>{/if}
  <label>Количество цветов
    <select value={colors.length} onchange={e => resize(Number(e.currentTarget.value))}>
      {#each [2, 3, 4] as count}<option value={count}>{count}</option>{/each}
    </select>
  </label>
  <div class="colors">
    {#each colors as color, i}
      <input type="color" aria-label={`Цвет ${i + 1}`} value={color}
        oninput={e => edit({ music_anim_colors: colors.with(i, e.currentTarget.value) })} />
    {/each}
  </div>
  {#if settings.music_shape === 'rainbow'}
    <small>Радуга использует свои цвета.</small>
  {:else if settings.music_shape === 'solid'}
    <small>{shifting ? 'Цвета меняются по всей палитре.' : 'Используется только первый цвет палитры.'}</small>
  {:else if alternating && settings.music_motion === 'spectrum'}
    <small>Для чередования спектр выглядит как режим без движения.</small>
  {/if}
  <div class="work">
    <div class="strip" aria-label="12 зон, сверху вниз">
      {#each pixels as color, i}
        <div class="zone">{i}<i style:background-color={`rgb(${color.join(',')})`}></i></div>
      {/each}
    </div>
    <div class="controls">
      {#each [['music_shape', 'Форма', shapes], ['music_motion', 'Движение', motions]] as [key, title, options]}
        <label>{title}
          <select aria-label={title} value={settings[key]} onchange={e => choose(key, e.currentTarget.value)}>
            {#each Object.entries(options) as [value, text]}
              <option {value} disabled={key === 'music_motion' && value === 'spectrum' && alternating}>{text}</option>
            {/each}
          </select>
        </label>
      {/each}
    </div>
  </div>
  <details>
    <summary>Настройки анимации</summary>
    <OrionReaction {settings} onchange={edit} />
  </details>
  <div class="monitor">
    {#if trial}
      <strong>Сигнал колонки</strong>
      {#if !meter.available}
        <span>Индикатор недоступен</span>
      {:else if !playing}
        <span>Нет воспроизведения</span>
      {:else}
        <div class="reading">
          <output>{Math.round(audio.level * 100)}%</output>
          {#if beat}<strong>Удар</strong>{/if}
        </div>
        <meter aria-label="Уровень колонки" min="0" max="1" value={audio.level}></meter>
        <small>Зоны показаны приблизительно по общему уровню и импульсу.</small>
      {/if}
    {:else}
      <strong>Симуляция</strong>
      <label>Сигнал
        <select bind:value={signal}>
          <option value="pulse">Пульс</option>
          <option value="quiet">Тишина</option>
          <option value="steady">Постоянный</option>
        </select>
      </label>
      <meter aria-label="Уровень" min="0" max="1" value={audio.level}></meter>
      <label for="orion-seek">Время, с <output>{clock.toFixed(1)}</output></label>
      <input id="orion-seek" type="range" min="0" max="60" step="0.1" value={clock}
        oninput={e => { frame = createFrameRenderer(); clock = e.currentTarget.valueAsNumber; }} />
      <small>Перемотка симуляции от 0 до 60 с. Для точного выбора нажмите «Пауза».</small>
      <button type="button" onclick={() => paused = !paused}>{paused ? 'Продолжить' : 'Пауза'}</button>
    {/if}
  </div>
</div>

<style>
  .editor { overflow-wrap: anywhere; min-width: 0; color: var(--fg); accent-color: var(--acc); }
  .work { display: grid; grid-template-columns: 62px minmax(0, 1fr); align-items: center; gap: 14px; }
  .strip { display: grid; grid-template-rows: repeat(12, 1fr); gap: 3px; height: 296px; }
  .zone { display: grid; grid-template-columns: 16px 1fr; gap: 4px; text-align: right;
    color: var(--fg2); font-size: 12px; line-height: 21px; font-variant-numeric: tabular-nums; }
  .zone i { border-radius: 5px; box-shadow: inset 0 0 0 1px var(--line3); }
  .colors { display: flex; gap: 8px; }
  input[type=color] { flex: 1; background: transparent; padding: 0; height: 44px; border: 0; }
  summary { line-height: 44px; cursor: pointer; color: var(--ink2); }
  .monitor { border-top: 1px solid var(--line2); padding-top: 14px; }
  .editor, .controls, .monitor { display: grid; grid-template-columns: minmax(0, 1fr); gap: 8px; }
  small { color: var(--fg2); }
  .reading { color: var(--acc-ink); }
  .reading, label { display: flex; align-items: center; justify-content: space-between; gap: 6px; flex-wrap: wrap; }
  select, button, input { font: inherit; max-width: 100%; min-width: 0; cursor: pointer; }
  select, button { background: var(--raise2); color: inherit; border: 1px solid var(--line2);
    border-radius: 12px; min-height: 44px; padding: 6px 10px; }
  input[type=range], meter { width: 100%; margin: 0; }
  input[type=range] { height: 32px; }
  output { color: var(--acc-ink); font-variant-numeric: tabular-nums; }
</style>
