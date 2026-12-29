<script>
  import WakeTraining from "./WakeTraining/WakeTraining.svelte";
  import WakeDiagnostics from "./WakeDiagnostics.svelte";
  import TrainingRecords from "./TrainingRecords/TrainingRecords.svelte";

  let { showRecords, profileId, profiles } = $props();
  let training = $state();
  let phrase = $derived(profiles?.find((p) => p.id === profileId)?.phrase || "Джарвис");
</script>

<div id="wake-training"><WakeTraining bind:this={training} /></div>
<WakeDiagnostics />
{#if showRecords}
  {#key profileId}
    <div id="training-records">
      <TrainingRecords {phrase} {profileId} onrefined={(id) => training.showRefined(id)} />
    </div>
  {/key}
{/if}
