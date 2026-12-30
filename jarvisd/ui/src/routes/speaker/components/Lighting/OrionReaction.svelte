<script>
  let { settings, onchange } = $props();
  let beat = $derived(settings.music_sync !== 'energy');
  let fields = $derived([
    ['music_speed', 'Скорость', .05, 4, .05, 'Скорость движения цветов и волн.'],
    ['music_react', 'Реакция', 0, 1, .05, '0 — анимация идёт сама, 1 — яркость следует за музыкой.'],
    ['music_sensitivity', 'Чувствительность', 0, 4, .05, '0 — без отклика, 1 — обычный отклик. Значения выше 1 дают тот же отклик, что и 1.'],
    ['music_smooth', 'Сглаживание, с', 0, 1, .01, '0 — без сглаживания. Значения от 0 до 0,06 с (не включая 0) работают как 0,06 с.'],
  ]);
</script>

  <label>Характер реакции
    <select aria-label="Характер реакции" value={settings.music_sync} onchange={e => onchange({ music_sync: e.currentTarget.value })}>
      <option value="beat">По ударам</option>
      <option value="energy">По энергии</option>
    </select>
  </label>
  <small>{beat ? 'Свет плавно горит и ярче вспыхивает на ударах.' : 'Свет плавно горит: ярче на громких частях, тише в паузах.'}</small>
{#each fields as [key, title, min, max, step, hint]}
  {@const value = Math.min(max, Math.max(min, settings[key]))}
  {@const ticks = (value - min) / step}
  <label for={`orion-${key}`}>{title} <output>{value}</output></label>
  <input id={`orion-${key}`} type="range" {min} {max} step={Math.abs(ticks - Math.round(ticks)) < 1e-8 ? step : 'any'} {value} aria-describedby={`hint-${key}`}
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
