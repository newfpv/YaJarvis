<script>
  import { onDestroy } from "svelte";
  import { api } from "#helpers/core.js";

  let { id, actions } = $props();
  let active = $state("");
  let prompt = $state(null);
  let value = $state("");
  let message = $state("");
  let busy = $state(false);
  const lifetime = new AbortController();
  onDestroy(() => lifetime.abort());

  async function send(action, step = "", input = "") {
    if (busy) return;
    if (!step) {
      active = action;
      prompt = null;
    }
    busy = true;
    value = "";
    message = "";
    try {
      const result = await api("POST",
        `/api/plugins/${encodeURIComponent(id)}/actions/${encodeURIComponent(action)}`,
        { step, value: input }, { signal: lifetime.signal });
      prompt = result.prompt ?? null;
      message = result.message;
      value = prompt?.options?.[0]?.value ?? "";
    } catch (e) {
      if (!lifetime.signal.aborted) {
        message = e.message;
        if (prompt?.type === "select") value = input;
      }
    } finally { busy = false; }
  }
</script>

<div class="cn-body plg-form" aria-busy={busy}>
  <div class="row">
    {#each actions as action (action.id)}
      <button class="btn sm" type="button" disabled={busy} onclick={() => send(action.id)}>{action.label}</button>
    {/each}
  </div>
  {#if message || busy}
    <p class="note" role="status">{busy ? "Подождите…" : message}</p>
  {/if}
  {#if prompt}
    <form class="f" onsubmit={(e) => { e.preventDefault(); send(active, prompt.step, value); }}>
      <label for={"pl-action-" + id}>{prompt.label}</label>
      {#if prompt.type === "select"}
        <select id={"pl-action-" + id} bind:value disabled={busy}>
          {#each prompt.options as option (option.value)}
            <option value={option.value}>{option.label}</option>
          {/each}
        </select>
      {:else}
        <input id={"pl-action-" + id} type={prompt.type} bind:value disabled={busy} autocomplete="off" maxlength="1024" required>
      {/if}
      <button class="btn sm primary" type="submit" disabled={busy || !value}>Продолжить</button>
    </form>
  {/if}
</div>
