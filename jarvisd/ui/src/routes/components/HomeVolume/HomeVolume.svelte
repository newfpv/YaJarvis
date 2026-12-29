<script>
  import { onMount } from "svelte";
  import { Motion, icon } from "#helpers/core.js";
  import { mountVolume, setVolume } from "#state/player.js";

  let { embedded = false } = $props();
  let slider = $state();
  let level = $state(null);
  onMount(() => mountVolume(slider, (value) => { level = value; }));

  function step(delta) {
    if (level === null) return;
    const next = Motion.clamp(level + delta * 5, 0, 100);
    if (next !== level) setVolume(next, true);
  }
</script>

<section aria-label="Громкость колонки" class={embedded ? "inline-volume" : "card vol-card"} class:hidden={level === null} id="np-vol">
  {#if !embedded}<h2>Громкость колонки</h2>{/if}
  <div class="meter">
    {#if embedded}<span aria-hidden="true">0%</span>{:else}{@html icon(level ? "speaker" : "mute")}{/if}
    <div id="vol" bind:this={slider}></div>
    <output id="vol-big">{level ?? "–"}%</output>
    {#if !embedded}
      <div class="adjust">
        <button type="button" disabled={level===0} aria-label="Тише" onclick={()=>step(-1)}>{@html icon("minus")}</button>
        <button type="button" disabled={level===100} aria-label="Громче" onclick={()=>step(1)}>{@html icon("plus")}</button>
      </div>
    {/if}
  </div>
</section>
<style>
  .inline-volume {min-width:0;width:100%}
  .inline-volume .meter {grid-template-columns:37px minmax(0,1fr) 37px;gap:9px;color:var(--fg2)}
  :global(.np:has(img.ok)) .inline-volume .meter {color:#ffffffd9}
  .inline-volume :is(.meter > span,output) {font-size:12px;font-weight:550;line-height:1;font-variant-numeric:tabular-nums}
  .meter {display:grid;grid-template-columns:18px minmax(0,1fr) 4ch auto;align-items:center;gap:12px;min-width:0;color:var(--fg)}
  .meter :global(.ic) {width:18px;height:18px}
  .meter > :global(.ic) {opacity:.78}
  output {text-align:right;font-size:14px;font-weight:600;line-height:1;font-variant-numeric:tabular-nums}
  .adjust {display:flex;align-items:center;border-left:1px solid var(--soft-line);padding-left:4px}
  .adjust button {background:none;border:0;cursor:pointer;width:36px;height:32px;border-radius:10px;display:grid;place-items:center;color:inherit}
  .adjust button:disabled {opacity:.4;cursor:default}
  .adjust button:enabled:hover {background:color-mix(in srgb,var(--fg) 8%,transparent)}
  .adjust button:active {transform:scale(.94)}
  @media(max-width:860px) {
    .meter {gap:8px}
    .adjust button {width:42px;height:44px}
  }
  @media(max-width:360px) {
    .vol-card .meter {grid-template-columns:minmax(0,1fr) 4ch auto;gap:6px}
    .vol-card .meter > :global(.ic) {display:none}
  }
</style>
