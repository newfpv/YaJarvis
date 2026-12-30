<script>
  let { settings, onchange } = $props();
  let beat = $derived(settings.music_sync !== 'energy');
  let fields = $derived([
    ['music_speed', 'Скорость', .05, 4, .05, '×0,05 — медленно, ×1 — обычно, ×4 — вчетверо быстрее.'],
    ['music_react', 'Реакция', 0, 1, .05, '0 — анимация идёт сама, 1 — яркость полностью зависит от музыки.'],
    ['music_sensitivity', 'Чувствительность', 0, beat ? 1 : 4, .05, beat
      ? '0 — без вспышек, 1 — полная яркость на сильном ударе.'
      : '×0 — без сигнала, ×1 — обычный уровень, ×4 — усиление тихих звуков.'],
    ['music_smooth', 'Затухание, с', .06, 1, .01, '0,06 с — короткая вспышка, 1 с — свет гаснет медленно.'],
  ]);
</script>

  <label>Яркость
    <select aria-label="Яркость" value={settings.music_sync} onchange={e => onchange({ music_sync: e.currentTarget.value })}>
      <option value="beat">По ударам</option>
      <option value="energy">По энергии</option>
    </select>
  </label>
  <small>{beat ? 'Свет вспыхивает в ритм и гаснет между ударами.' : 'Вспышки в такт ударам. На дропах свет ярче, в брейках — тусклее.'}</small>
{#each fields as [key, title, min, max, step, hint]}
  {@const value = Math.min(max, Math.max(min, settings[key]))}
  <label for={`orion-${key}`}>{title} <output>{value}</output></label>
  <input id={`orion-${key}`} type="range" {min} {max} {step} {value} aria-describedby={`hint-${key}`}
    oninput={e => onchange({ [key]: e.currentTarget.valueAsNumber })} />
  <small id={`hint-${key}`}>{hint}</small>
{/each}

<style>
  label { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 6px; margin-top: 12px; }
  select { font: inherit; max-width: 100%; background: var(--raise2); color: inherit; border: 1px solid var(--line2);
    border-radius: 12px; min-height: 42px; padding: 6px 10px; }
  input { width: 100%; margin: 0; height: 32px; accent-color: var(--acc); }
  small { display: block; color: var(--fg2); }
  output { color: var(--acc-ink); font-variant-numeric: tabular-nums; }
</style>
