<script>
  import { onDestroy } from "svelte";
  import { api } from "#helpers/core.js";
  import RichHint from "#components/RichHint.svelte";

  // onDone — действие закончилось без вопроса: страница плагина может обновить подсказки.
  let { id, actions, dynamic = false, settings, onDone } = $props();
  let panel = $state(null);
  let visible = $derived(dynamic ? actions.filter(a => panel?.visible?.includes(a.id)) : actions);
  let revision = 0;
  let loading = false;
  async function refresh() {
    if (!dynamic || busy || loading || document.hidden) return;
    const current = revision;
    loading = true;
    try {
      const next = await api("POST", `/api/plugins/${encodeURIComponent(id)}/actions/panel-state`, {}, { signal: lifetime.signal });
      if (current !== revision) return;
      panel = next;
      if (!next.visible?.includes(active)) { prompt = null; value = ""; }
    } catch (e) {
      if (current === revision) panel = { message: e.message };
    } finally { loading = false; }
  }
  let active = $state("");
  let prompt = $state(null);
  let value = $state("");
  let message = $state("");
  let busy = $state(false);
  const lifetime = new AbortController();
  onDestroy(() => lifetime.abort());
  $effect(() => {
    if (!dynamic) return;
    void settings;
    queueMicrotask(refresh);
    const timer = setInterval(refresh, 5000);
    return () => clearInterval(timer);
  });

  async function send(action, step = "", input = "") {
    if (busy) return;
    if (!step) {
      active = action;
      prompt = null;
    }
    busy = true;
    revision++;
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
    } finally {
      busy = false;
      if (!prompt) {
        await refresh();
        if (!lifetime.signal.aborted) onDone?.();
      }
    }
  }
</script>

<div class="cn-body plg-form" aria-busy={busy}>
  {#if dynamic}<p class="note rich" role="status"><RichHint text={panel?.message || "Проверяю состояние…"} /></p>{/if}
  <div class="row">
    {#each visible as action (action.id)}
      <button class="btn sm" type="button" disabled={busy} onclick={() => send(action.id)}>{action.label}</button>
    {/each}
  </div>
  {#if message || busy}
    <p class="note rich" role="status"><RichHint text={busy ? "Подождите…" : message} /></p>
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
