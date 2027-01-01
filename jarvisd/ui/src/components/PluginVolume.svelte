<script>
  import VolumeControl from "#components/VolumeControl.svelte";
  import { setPluginVolume, subscribePluginVolume } from "#state/pluginVolume.js";

  let { compact = false } = $props();
  let controls = $state.raw([]);

  $effect(() => subscribePluginVolume((list) => { controls = list; }));
</script>

{#if controls.length > 0}
  <div class={["plugin-volume", "np-vol", { compact }]} aria-label="Громкость плагинов">
    {#each controls as control (`${control.plugin}\0${control.id}`)}
      <VolumeControl
        variant={compact ? "inline" : "player"}
        value={control.value}
        min={control.min}
        max={control.max}
        step={control.step ?? 5}
        unit={control.unit}
        label={control.label}
        title={control.hint || undefined}
        caption={control.label}
        onInput={(v) => setPluginVolume(control.plugin, control.id, v)}
        onChange={(v) => setPluginVolume(control.plugin, control.id, v)}
      />
    {/each}
  </div>
{/if}

<style>
  .plugin-volume {
    display: grid;
    gap: 10px;
    min-width: 0;
    width: 100%;
  }
  .plugin-volume.compact {
    gap: 8px;
  }
</style>
