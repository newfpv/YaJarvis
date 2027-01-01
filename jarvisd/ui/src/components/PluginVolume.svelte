<script>
  import { jelly } from "#helpers/core.js";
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
    if (cur.hint) node.title = cur.hint;
    return {
      update(next) {
        cur = next;
        if (cur.hint) node.title = cur.hint;
        else node.removeAttribute("title");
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
      <div class="pv-row">
        <span class="pv-label" title={control.hint || undefined}>{control.label}</span>
        <div class="pv-slider" use:mountSlider={control}></div>
        <b class="pv-val">{fmt(control, shown[keyOf(control)] ?? control.value)}</b>
      </div>
    {/each}
  </div>
{/if}

<style>
  .plugin-volume {
    display: grid;
    gap: 8px;
    min-width: 0;
    width: 100%;
    grid-column: 1 / -1;
  }
  .plugin-volume.compact {
    gap: 6px;
  }
  .pv-row {
    display: grid;
    grid-template-columns: minmax(72px, max-content) minmax(0, 1fr) 42px;
    align-items: center;
    gap: 10px;
    min-width: 0;
    color: var(--fg2);
  }
  .compact .pv-row {
    grid-template-columns: minmax(56px, max-content) minmax(0, 1fr) 37px;
    gap: 8px;
  }
  .pv-label {
    font-size: 12px;
    font-weight: 550;
    line-height: 1.2;
    color: var(--fg2);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }
  .compact .pv-label {
    font-size: 11px;
  }
  .pv-slider {
    min-width: 0;
  }
  .pv-val {
    text-align: right;
    font-size: 12px;
    font-weight: 700;
    line-height: 1;
    font-variant-numeric: tabular-nums;
    color: var(--fg2);
    white-space: nowrap;
  }
  .compact .pv-val {
    font-size: 12px;
    font-weight: 550;
  }
</style>
