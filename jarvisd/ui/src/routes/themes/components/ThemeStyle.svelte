<script>
  import SettingSelect from "#components/SettingSelect.svelte";
  // «Форма и фон» в редакторе тем: готовые варианты вместо своего CSS.
  import { BACKGROUNDS, BUTTONS, DENSITY, HEADERS, SHADOWS, WALLPAPER_FIT, backgroundColors, hasAngle, withStyle } from "#helpers/themeStyle.js";

  let { style = $bindable({}), hasWallpaper = false, blur = 0, accent = "#ff8c43", page = "#121218" } = $props();

  const put = (key, value) => { style = withStyle(style, key, value); };
  let colors = $derived([style.background_colors?.[0] || accent, style.background_colors?.[1] || page]);
  let colorCount = $derived(hasWallpaper ? 0 : backgroundColors(style.background));

  function putColor(index, value) {
    const next = colors.slice(0, colorCount);
    next[index] = value;
    put("background_colors", next);
  }
</script>

{#snippet choice(id, label, key, options, hint = "")}
  <div class="f">
    <label for={id}>{label}</label>
    <select {id} value={style[key] || ""} onchange={(e) => put(key, e.currentTarget.value)}>
      {#each options as [value, name] (value)}<option {value}>{name}</option>{/each}
    </select>
    {#if hint}<small>{hint}</small>{/if}
  </div>
{/snippet}

{#snippet range(id, label, key, min, max, step, usual, unit, usualText = "как в панели")}
  <div class="f">
    <label for={id}>{label}</label>
    <div class="ctl rng">
      <input {id} type="range" {min} {max} {step} value={style[key] ?? usual} oninput={(e) => put(key, Number(e.currentTarget.value))}>
      <span class="val">{style[key] === undefined ? usualText : `${style[key]}${unit}`}</span>
    </div>
  </div>
{/snippet}

<section class="sec">
  <div class="sec-h">
    <h2>Форма</h2>
    <p>Рамки, тени и кнопки без единой строчки CSS.</p>
  </div>
  <div class="sec-b">
    {@render range("th-ctl-r", "Скругление кнопок и полей", "controls_radius", 0, 20, 1, 8, " px")}
    {@render range("th-border", "Рамка карточек", "border", 0, 4, 1, 1, " px")}
    {@render choice("th-shadow", "Тень карточек", "shadow", SHADOWS)}
    {@render choice("th-buttons", "Вид кнопок", "buttons", BUTTONS)}
    {@render choice("th-headers", "Заголовки разделов", "headers", HEADERS)}
    {@render choice("th-density", "Плотность", "density", DENSITY)}
    {@render range("th-opacity", "Непрозрачность карточек", "card_opacity", 30, 100, 5, blur ? 72 : 100, "%", blur ? "72%" : "100%")}
    <div class="f">
      <label for="th-still">Без анимаций</label>
      <SettingSelect id="th-still" label="Без анимаций" value={!!style.still} onchange={(value) => put("still", value)} />
    </div>
  </div>
</section>

<section class="sec">
  <div class="sec-h">
    <h2>Фон страницы</h2>
    {#if hasWallpaper}<p>У темы есть обои, они важнее фона. Здесь — как их показать.</p>{/if}
  </div>
  <div class="sec-b">
    {#if hasWallpaper}
      {@render choice("th-fit", "Размер обоев", "wallpaper_fit", WALLPAPER_FIT)}
      {@render range("th-wall-blur", "Размытие обоев", "wallpaper_blur", 0, 30, 1, 0, " px", "нет")}
    {:else}
      {@render choice("th-back", "Рисунок", "background", BACKGROUNDS)}
      {#if colorCount}
        <div class="f">
          <span class="lbl">{colorCount > 1 ? "Цвета" : "Цвет"}</span>
          <span class="ctl back-colors">
            {#each colors.slice(0, colorCount) as color, i (i)}
              <input type="color" value={color} aria-label={colorCount > 1 ? `Цвет ${i + 1}` : "Цвет рисунка"} oninput={(e) => putColor(i, e.currentTarget.value)}>
            {/each}
          </span>
        </div>
      {/if}
      {#if hasAngle(style.background)}
        {@render range("th-angle", "Наклон", "background_angle", 0, 360, 15, 135, "°", "135°")}
      {/if}
    {/if}
  </div>
</section>

<style>
  .back-colors { display: flex; gap: 8px; }
  .back-colors input { width: 44px; height: 34px; padding: 3px; border: 1px solid var(--line2); border-radius: 8px; background: var(--raise); cursor: pointer; }
</style>
