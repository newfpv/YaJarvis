<script>
  import { jelly, icon } from "#helpers/core.js";
  import { setPluginVolume, subscribePluginVolume } from "#state/pluginVolume.js";

  let { compact = false } = $props();
  let controls = $state.raw([]);
  let shown = $state({});

  $effect(() => subscribePluginVolume((list) => { controls = list; }));

  function fmt(control, value) {
    return `${value}${control.unit ?? ""}`;
  }

  function keyOf(control) {
    return `${control.plugin}\0${control.id}`;
  }

  function mountSlider(node, control) {
    let cur = control;
    let dragging = false;
    const slider = jelly(node, {
      label: cur.label,
      min: cur.min,
      max: cur.max,
      step: cur.step,
      value: cur.value,
      format: (v) => `${v}${cur.unit ?? ""}`,
      onInput(v) {
        dragging = true;
        shown[keyOf(cur)] = v;
        void setPluginVolume(cur.plugin, cur.id, v);
      },
      onChange(v) {
        shown[keyOf(cur)] = v;
        void Promise.resolve(setPluginVolume(cur.plugin, cur.id, v)).finally(() => {
          dragging = false;
          shown[keyOf(cur)] = null;
        });
      },
      onCancel() {
        dragging = false;
        shown[keyOf(cur)] = null;
      },
    });
    return {
      update(next) {
        cur = next;
        if (!dragging && !slider.dragging) slider.set(next.value);
      },
      destroy() {
        slider.destroy();
      },
    };
  }
</script>

{#if controls.length > 0}
  <div class={["plugin-volume", { compact }]} aria-label="Громкость плагинов">
    {#each controls as control (keyOf(control))}
      <div class="pv-item" title={control.hint || undefined}>
        <div class="pv-meter">
          <span class="pv-ic" aria-hidden="true">{@html icon("speaker")}</span>
          <div class="pv-slider" use:mountSlider={control}></div>
          <b class="pv-val">{fmt(control, shown[keyOf(control)] ?? control.value)}</b>
        </div>
        <div class="pv-name">{control.label}</div>
      </div>
    {/each}
  </div>
{/if}

<style>
  .plugin-volume {
    display: grid;
    gap: 10px;
    min-width: 0;
    width: 100%;
    grid-column: 1 / -1;
  }
  .plugin-volume.compact {
    gap: 8px;
  }
  .plugin-volume:not(.compact) {
    justify-items: end;
  }
  .pv-item {
    display: grid;
    gap: 3px;
    min-width: 0;
  }
  .plugin-volume:not(.compact) .pv-item {
    width: min(100%, 210px);
    color: var(--fg2);
  }
  .plugin-volume.compact .pv-item {
    width: 100%;
    color: #ffffffc9;
  }
  .pv-meter {
    display: grid;
    align-items: center;
    min-width: 0;
  }
  .plugin-volume:not(.compact) .pv-meter {
    grid-template-columns: 18px minmax(0, 140px) 34px;
    gap: 8px;
    color: var(--fg2);
  }
  .plugin-volume.compact .pv-meter {
    grid-template-columns: 37px minmax(0, 1fr) 37px;
    gap: 9px;
    color: #ffffffc9;
  }
  .pv-ic {
    display: grid;
    place-items: center;
    opacity: .78;
    color: inherit;
  }
  .pv-ic :global(.ic) {
    width: 17px;
    height: 17px;
  }
  .plugin-volume.compact .pv-ic {
    justify-self: center;
  }
  .plugin-volume.compact .pv-ic :global(.ic) {
    width: 18px;
    height: 18px;
  }
  .pv-slider {
    min-width: 0;
  }
  .pv-val {
    text-align: right;
    font-size: 12px;
    line-height: 1;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    color: inherit;
  }
  .plugin-volume:not(.compact) .pv-val {
    font-weight: 700;
  }
  .plugin-volume.compact .pv-val {
    font-weight: 550;
  }
  .pv-name {
    width: 100%;
    min-width: 0;
    padding-inline: 2px;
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
</style>
