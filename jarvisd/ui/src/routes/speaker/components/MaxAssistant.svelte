<script>
  import { onMount } from "svelte";
  import { api, toast } from "#helpers/core.js";

  const endpoint = "/api/standalone/max-assistant";
  const modes = [["alice", "Алиса"], ["jarvis", "Джарвис"]];
  let mode = $state(null);
  let busy = $state(false);
  let error = $state("");

  async function refresh(signal) {
    try {
      mode = (await api("GET", endpoint, undefined, { signal })).mode;
    } catch (failure) {
      if (!signal?.aborted) error = failure.message;
    }
  }

  async function select(next) {
    if (busy || mode === next) return;
    busy = true;
    error = "";
    try {
      mode = (await api("POST", endpoint, { mode: next })).mode;
      toast(mode === "alice" ? "Теперь микрофон слушает Алиса" : "Теперь микрофон слушает Джарвис");
    } catch (failure) {
      const message = failure.message;
      await refresh();
      error = message;
    } finally {
      busy = false;
    }
  }

  onMount(() => {
    const controller = new AbortController();
    void refresh(controller.signal);
    return () => controller.abort();
  });
</script>

<div class="seg" role="group" aria-label="Кто слушает микрофон">
  {#each modes as [id, label] (id)}
    <button class="btn" type="button" class:on={mode === id} aria-pressed={mode === id}
      disabled={busy} onclick={() => select(id)}>{label}</button>
  {/each}
</div>
{#if busy}
  <p class="note" role="status">Переключаю микрофон…</p>
{:else if mode === "unavailable"}
  <p class="note" role="status">Ни один ассистент сейчас не получает звук с микрофона.</p>
{/if}
{#if error}<p role="alert">{error}</p>{/if}
