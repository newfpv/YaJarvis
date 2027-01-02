<script>
  // Проверка готовой модели голосом. Нужна и новому слову, и дообученному.
  import { onMount } from "svelte";
  import { upload } from "#helpers/core.js";
  import { recordWakeSample } from "#helpers/wake-training.js";
  import Go from "./Go.svelte";
  import MicOff from "./MicOff.svelte";
  import Say from "./Say.svelte";
  import { micSwitch } from "./mic.svelte.js";

  let { profile, onheard, onredo } = $props();
  const controller = new AbortController();
  const { signal } = controller;
  const mic = micSwitch();
  let cue = $state("");
  let missed = $state(false);
  let error = $state("");

  onMount(() => () => controller.abort());

  async function check() {
    if (cue) return;
    error = "";
    cue = "ready";
    try {
      const pcm = await recordWakeSample(signal, 800, () => { cue = "say"; });
      cue = "wait";
      const { detected } = await upload("POST", "/api/train/wake/test/" + encodeURIComponent(profile.id), pcm, { signal });
      missed = !detected;
      if (detected) onheard();
    } catch (failure) {
      if (!signal.aborted) error = failure.message;
    } finally {
      cue = "";
    }
  }
</script>

{#if cue}
  <Say {cue} text={profile.phrase} />
{:else if mic.off}
  <MicOff />
{:else}
  {#if error}
    <p class="oops" role="alert">{error}</p>
  {:else if missed}
    <p class="oops" role="alert">Колонка не узнала слово. Скажите ещё раз, чуть громче и чётче.</p>
  {:else}
    <p>Нажмите кнопку и скажите колонке «{profile.phrase}».</p>
  {/if}
  <Go onclick={check}>{missed || error ? "Проверить ещё раз" : "Проверить"}</Go>
  {#if missed}<button class="quiet" type="button" onclick={onredo}>Записать слово заново</button>{/if}
{/if}
