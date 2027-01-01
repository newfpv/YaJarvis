<script>
  import { jelly, icon } from "#helpers/core.js";

  let {
    value = null,
    min = 0,
    max = 100,
    step = 5,
    unit = "%",
    format: fmt = undefined,
    label = "Громкость",
    title = undefined,
    leading = undefined,
    caption = undefined,
    variant = "inline",
    adjust = false,
    onInput = undefined,
    onChange = undefined,
  } = $props();

  let shown = $state(null);
  let dragging = false;
  let slider;

  const format = (v) => (fmt ? fmt(v) : `${v}${unit}`);
  const display = $derived(value == null && shown == null ? `–${unit}` : format(shown ?? value ?? min));

  function mountSlider(node) {
    let curMin = min;
    let curMax = max;
    let curStep = step;
    let curLabel = label;

    function create(initial) {
      slider = jelly(node, {
        label: curLabel,
        min: curMin,
        max: curMax,
        step: curStep,
        value: initial ?? Math.round((curMin + curMax) / 2),
        format: (v) => format(v),
        onInput(v) {
          dragging = true;
          shown = v;
          onInput?.(v);
        },
        onChange(v) {
          shown = v;
          Promise.resolve(onChange?.(v)).finally(() => {
            dragging = false;
            shown = null;
          });
        },
        onCancel() {
          dragging = false;
          shown = null;
        },
      });
    }

    create(value);
    return {
      update(next) {
        if (next.step !== curStep || next.label !== curLabel) {
          if (dragging || slider?.dragging) return;
          slider.destroy();
          curMin = next.min;
          curMax = next.max;
          curStep = next.step;
          curLabel = next.label;
          create(next.value);
          return;
        }
        if (next.min !== curMin || next.max !== curMax) {
          curMin = next.min;
          curMax = next.max;
          slider.range(next.min, next.max);
          if (next.value == null) slider.set(Math.round((next.min + next.max) / 2));
        }
        if (!dragging && !slider.dragging && next.value != null) slider.set(next.value, true);
      },
      destroy() {
        slider.destroy();
        slider = undefined;
      },
    };
  }

  function stepBy(delta) {
    if (value == null) return;
    const next = Math.max(min, Math.min(max, value + delta * step));
    if (next === value) return;
    shown = next;
    Promise.resolve(onChange?.(next, true)).finally(() => { shown = null; });
  }
</script>

<div class={["np-vol", "volume-control", variant]}>
  <div class={["meter", variant, { adjustable: adjust }]}>
    {#if leading !== undefined}
      <span class="lead" aria-hidden="true">{leading}</span>
    {:else}
      <span class="vol-ic" aria-hidden="true">{@html icon(value > 0 ? "speaker" : "mute")}</span>
    {/if}
    <div class="jelly-host" {title} use:mountSlider={{ value, min, max, step, label }}></div>
    <output class="vol-val">{display}</output>
    {#if adjust}
      <div class="adjust">
        <button type="button" disabled={value == null || value <= min} aria-label="Тише" onclick={() => stepBy(-1)}>{@html icon("minus")}</button>
        <button type="button" disabled={value == null || value >= max} aria-label="Громче" onclick={() => stepBy(1)}>{@html icon("plus")}</button>
      </div>
    {/if}
  </div>
  {#if caption}
    <div class="caption">{caption}</div>
  {/if}
</div>

<style>
  .volume-control {
    min-width: 0;
    width: 100%;
  }
  .meter {
    display: grid;
    align-items: center;
    min-width: 0;
  }
  .meter.player {
    grid-template-columns: 18px minmax(0, 140px) 34px;
    gap: 8px;
    color: var(--fg2);
  }
  .meter.inline {
    grid-template-columns: 37px minmax(0, 1fr) 37px;
    gap: 9px;
    color: var(--fg2);
  }
  :global(.np:has(img.ok)) .meter.inline {
    color: #ffffffd9;
  }
  .meter.card {
    grid-template-columns: 18px minmax(0, 1fr) 4ch auto;
    gap: 12px;
    color: var(--fg);
  }
  .meter.card:not(.adjustable) {
    grid-template-columns: 18px minmax(0, 1fr) 4ch;
  }
  .vol-ic {
    display: grid;
    place-items: center;
    color: inherit;
  }
  .vol-ic :global(.ic) {
    width: 18px;
    height: 18px;
  }
  .meter.player .vol-ic :global(.ic) {
    width: 17px;
    height: 17px;
  }
  .meter.card .vol-ic {
    opacity: .78;
  }
  .meter.inline .vol-ic {
    justify-self: center;
  }
  .lead {
    font-size: 12px;
    font-weight: 550;
    line-height: 1;
    font-variant-numeric: tabular-nums;
    color: inherit;
  }
  .jelly-host {
    min-width: 0;
  }
  .vol-val {
    text-align: right;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    color: inherit;
    line-height: 1;
  }
  .meter.player .vol-val {
    font-size: 12px;
    font-weight: 700;
    color: var(--fg2);
  }
  .meter.inline .vol-val {
    font-size: 12px;
    font-weight: 550;
  }
  .meter.card .vol-val {
    font-size: 14px;
    font-weight: 600;
  }
  .adjust {
    display: flex;
    align-items: center;
    border-left: 1px solid var(--soft-line);
    padding-left: 4px;
  }
  .adjust button {
    background: none;
    border: 0;
    cursor: pointer;
    width: 36px;
    height: 32px;
    border-radius: 10px;
    display: grid;
    place-items: center;
    color: inherit;
  }
  .adjust button:disabled {
    opacity: .4;
    cursor: default;
  }
  .adjust button:enabled:hover {
    background: color-mix(in srgb, var(--fg) 8%, transparent);
  }
  .adjust button:active {
    transform: scale(.94);
  }
  .caption {
    width: 100%;
    min-width: 0;
    padding-inline: 2px;
    margin-top: 2px;
    font-size: 10px;
    font-weight: 500;
    line-height: 1.1;
    text-align: center;
    color: inherit;
    opacity: .72;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  /* Jelly look: matches the built-in station volume (#np-vol) exactly. */
  .meter :global(.jelly) {
    min-width: 0;
    touch-action: pan-y;
    height: 32px;
    overflow: clip;
  }
  .meter :global(.j-track) {
    top: calc(50% - 1.5px);
    height: 3px;
    background: color-mix(in srgb, var(--fg) 22%, transparent);
  }
  .meter :global(.j-goo) {
    top: calc(50% - 80px);
    filter: none;
    clip-path: inset(0 26px);
  }
  .meter :global(.j-thumb) {
    width: 10px;
    height: 10px;
    margin: 6px;
    box-shadow: 0 1px 3px #0004;
  }
  .meter :global(.j-fill),
  .meter :global(.j-thumb) {
    background: var(--fg);
  }
  .meter :global(.j-drop),
  .meter :global(.j-label) {
    display: none;
  }
  :global(.music-panel .np-vol) .meter :global(.j-fill) {
    opacity: .72;
  }
  @media (max-width: 860px) {
    .meter :global(.jelly) {
      height: 44px;
    }
    .meter :global(.j-thumb) {
      width: 12px;
      height: 12px;
      margin: 5px;
    }
    :global(.music-panel .np-vol) .meter :global(.j-track) {
      height: 3px;
      background: color-mix(in srgb, var(--fg) 22%, transparent);
      border-radius: 3px;
    }
    :global(.music-panel .np-vol) .meter :global(.j-thumb) {
      width: 10px;
      height: 10px;
      margin: 6px;
    }
    :global(.music-panel .np-vol) .meter {
      grid-template-columns: 25px minmax(0, 1fr) 33px;
      gap: 7px;
    }
  }
</style>
