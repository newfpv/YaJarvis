<script>
  // Единственное окно вопросов панели (helpers/ask.js).
  import { answer, askLabels, question } from "#helpers/ask.js";
  import PluginAccess from "./PluginAccess.svelte";

  let dialog = $state();
  let request = $derived($question);
  let labels = $derived(request && askLabels(request));

  $effect(() => {
    if (!request || !dialog) return;
    if (!dialog.open) dialog.showModal();
    // Опасное не подтверждается случайным Enter.
    dialog.querySelector(labels.danger ? "[data-no]" : "[data-yes]")?.focus();
  });

  function reply(yes) {
    // Следующий вопрос откроется в этом же окне, поэтому сначала закрываем.
    dialog.close();
    answer(yes);
  }
</script>

{#if request}
  <dialog class="ask" class:wide={!!request.access} bind:this={dialog} aria-labelledby="ask-text" closedby="any"
    onkeydown={(event) => { if (event.key === "Escape") event.stopPropagation(); }}
    oncancel={(event) => { event.preventDefault(); reply(false); }}
    onclose={() => { if (!dialog?.open) answer(false); }}>
    {#if request.access}
      <PluginAccess consent={request.access} />
    {:else}
      {#if request.title}<h2>{request.title}</h2>{/if}
      <p id="ask-text">{request.text}</p>
    {/if}
    <footer>
      <button type="button" class="btn ghost" data-no onclick={() => reply(false)}>{labels.no}</button>
      <button type="button" class="btn {labels.danger ? 'danger' : 'primary'}" data-yes onclick={() => reply(true)}>{labels.ok}</button>
    </footer>
  </dialog>
{/if}

<style>
  :global(body:has(dialog.ask[open])) {overflow:hidden}
  dialog.ask {
    position:fixed;inset:0;margin:auto;padding:24px;width:min(420px,calc(100vw - 24px));max-width:none;
    max-height:calc(100dvh - 24px);overflow:auto;overscroll-behavior:contain;color:var(--fg);background:var(--card);
    border:1px solid color-mix(in srgb,var(--fg) 11%,transparent);border-radius:20px;box-shadow:0 20px 85px #0008;
  }
  dialog.wide {width:min(520px,calc(100vw - 24px))}
  dialog::backdrop {background:#08080d99;backdrop-filter:blur(8px)}
  h2 {font-size:19px;line-height:1.35;margin:0 0 8px;overflow-wrap:anywhere}
  p {margin:0;font-size:15px;line-height:1.55;white-space:pre-line;overflow-wrap:anywhere}
  footer {position:sticky;bottom:-24px;display:flex;justify-content:flex-end;gap:8px;margin:20px -24px -24px;padding:16px 24px;background:var(--card);border-top:1px solid var(--soft-line)}
  .btn {min-height:44px}
  @media (max-width:480px) { footer .btn {flex:1;justify-content:center} }
</style>
