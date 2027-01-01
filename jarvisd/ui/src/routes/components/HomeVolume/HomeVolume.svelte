<script>
  import { onMount } from "svelte";
  import VolumeControl from "#components/VolumeControl.svelte";
  import { subscribeVolume, setVolume, refreshVolume } from "#state/player.js";

  let { embedded = false } = $props();
  let level = $state(null);
  onMount(() => subscribeVolume((value) => { level = value; }));

  function onInput(v) {
    level = v;
    setVolume(v);
  }

  function onCommit(v, button = false) {
    level = v;
    setVolume(v, button);
    refreshVolume();
  }
</script>

<section aria-label="Громкость колонки" class={embedded ? "inline-volume np-vol" : "card vol-card np-vol"} class:hidden={level === null} id="np-vol">
  {#if !embedded}<h2>Громкость колонки</h2>{/if}
  <VolumeControl
    variant={embedded ? "inline" : "card"}
    leading={embedded ? "0%" : undefined}
    adjust={!embedded}
    value={level}
    label="Громкость колонки"
    title="Громкость колонки"
    {onInput}
    onChange={onCommit}
  />
</section>

<style>
  .inline-volume {min-width:0;width:100%}
</style>
