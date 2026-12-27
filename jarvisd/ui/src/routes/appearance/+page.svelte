<script>
  import { appearance, saveAppearance } from "#state/appearance.js";
  import { defaultAppearance, moveWidget, palettes, widgets } from "#helpers/appearance.js";

  let device = $state("desktop");
  let saved = $state("");
  let layout = $derived($appearance[device]);

  function update(value) {
    saved = saveAppearance(value) ? "Сохранено в этом браузере." : "Браузер не сохранил настройки. Изменения действуют до перезагрузки.";
  }
  function move(id, delta) {
    update({ ...$appearance, [device]: { ...layout, order: moveWidget(layout.order, id, delta) } });
  }
  function width(id, value) {
    update({ ...$appearance, desktop: { ...$appearance.desktop, widths: { ...$appearance.desktop.widths, [id]: Number(value) } } });
  }
</script>

<header class="ph">
  <h1>Оформление</h1>
  <p class="sub">Настройки только этого браузера, без изменений на колонке.</p>
</header>
<section class="appearance-group">
  <h2>Вариант интерфейса</h2>
  <div class="theme-options" role="group" aria-label="Вариант интерфейса">
    <button type="button" aria-pressed={$appearance.theme === "original"} onclick={() => update({ ...$appearance, theme: "original" })}>
      <span class="sample original" aria-hidden="true"><i></i><i></i><i></i></span>
      <b>Оригинальный</b><small>Стандартная панель YaJarvis</small>
    </button>
    <button type="button" aria-pressed={$appearance.theme === "meow"} onclick={() => update({ ...$appearance, theme: "meow" })}>
      <span class="sample meow" aria-hidden="true"><i></i><i></i><i></i></span>
      <b>Meow</b><small>Настраиваемая главная</small>
    </button>
  </div>
</section>
{#if $appearance.theme === "meow"}
  <section class="appearance-group">
    <h2>Цвет акцента</h2>
    <div class="palette-options" role="group" aria-label="Цвет акцента">
      {#each palettes as [id, label] (id)}
        <button type="button" aria-pressed={$appearance.palette === id} onclick={() => update({ ...$appearance, palette: id })}>
          <span class="swatch" data-palette={id} aria-hidden="true"></span>{label}
        </button>
      {/each}
    </div>
  </section>
  <section class="appearance-group">
    <h2>Главная</h2>
    <div class="appearance-row">
      <span>Плотность карточек</span>
      <label>
        <select aria-label="Плотность карточек" value={$appearance.density} onchange={e => update({ ...$appearance, density: e.currentTarget.value })}>
          <option value="comfortable">Обычная</option>
          <option value="compact">Компактная</option>
        </select>
      </label>
    </div>
    <div class="seg" role="group" aria-label="Устройство">
      <button type="button" class:on={device === "desktop"} aria-pressed={device === "desktop"} onclick={() => device = "desktop"}>Компьютер</button>
      <button type="button" class:on={device === "phone"} aria-pressed={device === "phone"} onclick={() => device = "phone"}>Телефон</button>
    </div>
    <p class="sub">Порядок карточек сохраняется отдельно для каждого размера экрана.</p>
    {#each layout.order as id, index (id)}
      {@const name = widgets.find(([key]) => key === id)[1]}
      <div class="appearance-row widget-row">
        <span>{name}</span>
        {#if device === "desktop" && id !== "metrics"}
          <select aria-label={"Ширина: " + name} value={layout.widths[id]} onchange={e => width(id, e.currentTarget.value)}>
            <option value={4}>1/3</option><option value={6}>1/2</option><option value={12}>Вся</option>
          </select>
        {/if}
        <div class="move-buttons">
          <button type="button" disabled={index === 0} aria-label={"Выше: " + name} onclick={() => move(id, -1)}>↑</button>
          <button type="button" disabled={index === layout.order.length - 1} aria-label={"Ниже: " + name} onclick={() => move(id, 1)}>↓</button>
        </div>
      </div>
    {/each}
    <p class="sub">Графики состояния занимают всю ширину. На узких экранах карточки автоматически расширяются.</p>
  </section>
{/if}
<div class="appearance-actions">
  <button type="button" class="btn ghost" onclick={() => update(defaultAppearance())}>Сбросить оформление</button>
  <a href="/" class="btn primary">На главную</a>
</div>
<p class="sub" role="status">{saved}</p>

<style>
  .appearance-group {display:grid;gap:12px;margin:0 0 24px;min-width:0}
  .appearance-group h2 {font-size:16px;margin:0}
  .theme-options {display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:10px}
  .theme-options button,.palette-options button {background:var(--card);border:1px solid var(--line);border-radius:12px;color:var(--fg);cursor:pointer;text-align:left}
  .theme-options button {display:grid;gap:5px;padding:12px;min-width:0}
  .theme-options small {color:var(--fg2);line-height:1.4}
  button[aria-pressed=true] {border-color:var(--acc)}
  .sample {display:grid;height:70px;grid-template-columns:repeat(2,minmax(0,1fr));grid-template-rows:repeat(2,1fr);gap:5px;background:#111116;border-radius:9px;padding:7px}
  .sample i {background:#33333d;border-radius:5px}
  .sample.original i:first-child {grid-column:1/-1}
  .sample.meow {grid-template-columns:repeat(3,minmax(0,1fr));grid-template-rows:1fr}
  .sample.meow i {border-radius:10px;background:#30251f;border:1px solid #68452e}
  .palette-options {display:grid;grid-template-columns:repeat(auto-fit,minmax(120px,1fr));gap:8px}
  .palette-options button {display:flex;align-items:center;gap:8px;min-height:44px;padding:8px}
  .swatch {width:18px;height:18px;border-radius:50%;flex:none;background:#f47a2e}
  .swatch[data-palette=blue] {background:#438fff}
  .swatch[data-palette=purple] {background:#9c76ff}
  .swatch[data-palette=green] {background:#4cbf83}
  .swatch[data-palette=pink] {background:#eb7ba8}
  .swatch[data-palette=slate] {background:#93a4ba}
  .appearance-row {display:flex;align-items:center;gap:10px;min-width:0;padding:7px 0;border-bottom:1px solid var(--soft-line)}
  .appearance-row > span {flex:1;overflow-wrap:anywhere}
  .appearance-row select {min-height:40px;width:auto;max-width:100%}
  .move-buttons {display:flex;gap:4px;flex:none}
  .move-buttons button {min-width:40px;min-height:42px;border:1px solid var(--line);border-radius:9px;background:var(--raise);cursor:pointer}
  .move-buttons button:disabled {opacity:.4;cursor:default}
  .appearance-actions {display:flex;flex-wrap:wrap;gap:8px}
  .appearance-actions .btn {min-height:44px}
  @media(max-width:420px) {
    .theme-options {grid-template-columns:1fr}
    .appearance-row {flex-wrap:wrap}
    .widget-row > span {flex-basis:100%}
    .move-buttons {margin-left:auto}
  }
</style>
