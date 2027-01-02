<script>
  import { namesOptions, whoAnswers } from "#helpers/names.js";

  let { state, busy, choose } = $props();
  let mode = $derived(state.standalone.names);

  function pick(event, id) {
    // Отметку двигает только ответ колонки: при отказе или ошибке остаётся прежняя.
    event.preventDefault();
    if (id !== mode) choose(id);
  }
</script>

<section class="sec" id="speaker-names">
  <div class="sec-h">
    <h2 id="names-title">Режим вместе с Алисой</h2>
    <p>Сервисы Яндекса работают как обычно. Выберите, кто откликается на имена.</p>
  </div>
  <div class="sec-b names" role="radiogroup" aria-labelledby="names-title">
    {#each namesOptions(state.standalone) as option (option.id)}
      <label class:off={option.off}>
        <input type="radio" name="names" value={option.id} checked={mode === option.id} disabled={busy || option.off}
          onclick={(event) => pick(event, option.id)}>
        <span><b>{option.title}</b><small>{option.off ? "На этой колонке пока недоступно." : option.hint}</small></span>
      </label>
    {/each}
    {#if mode === "custom"}
      <p class="muted">Сейчас имена заданы вручную в настройках ассистентов: {#each whoAnswers(state) as [name, who], i (name)}{i ? ", " : ""}«{name}» - {who}{/each}.</p>
    {/if}
    {#if !state.settings.wake_enabled}
      <p class="muted">Джарвис сейчас не откликается на имя: включите «Откликаться на слово активации» в <a href="/speaker#wake">«Микрофонах»</a>.</p>
    {/if}
  </div>
</section>

<style>
  .names label {display:flex;align-items:flex-start;gap:12px;padding:13px 0;cursor:pointer}
  .names label + label {border-top:1px solid var(--line)}
  .names label.off {opacity:.55;cursor:not-allowed}
  .names input {flex:none;width:18px;height:18px;margin:1px 0 0;accent-color:var(--acc);cursor:inherit}
  .names span {display:grid;gap:3px;min-width:0}
  .names b {font-weight:600;font-size:14px;line-height:20px;color:var(--fg)}
  .names small {font-size:12.5px;line-height:18px;color:var(--fg2)}
  .names p {margin:0;padding:12px 0;border-top:1px solid var(--line)}
</style>
