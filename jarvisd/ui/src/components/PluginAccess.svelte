<script>
  // «Плагину нужен доступ»: список строит ядро (jarvis/core/src/plugins/access.rs), здесь только показ.
  import { plSize } from "#state/plugins.js";

  // inline — свёрнутая строка в карточке плагина: коротко, что он получил, остальное по нажатию.
  let { consent, inline = false } = $props();
  let plugin = $derived(consent.plugin);
  let access = $derived(consent.access || []);
  let found = $derived(consent.found || []);
  let integrity = $derived(consent.integrity || null);
  let about = $derived([consent.official ? "официальный" : "от сообщества", plugin?.version && "версия " + plugin.version,
    plugin?.author, consent.size && plSize(consent.size)].filter(Boolean).join(", "));
  const SHOWN = 3;
  let brief = $derived(access.length
    ? access.slice(0, SHOWN).map((item) => item.title).join(" · ") + (access.length > SHOWN ? ` и ещё ${access.length - SHOWN}` : "")
    : "Особого доступа не просит, но кое-что нашлось в коде");
  const names = { danger: "Важно", warn: "", info: "" };
  const integrityCls = (status) => status === "official" || status === "sha256sums" ? "ok" : status === "github_digest" ? "warn" : "bad";
</script>

{#snippet rows(items)}
  <ul>
    {#each items as item (item.id)}
      <li class={item.level}>
        <b>{item.title}{#if names[item.level]}<span>{names[item.level]}</span>{/if}</b>
        <small>{item.detail}</small>
        {#if item.values?.length}<small class="values">{item.values.join(", ")}</small>{/if}
      </li>
    {/each}
  </ul>
{/snippet}

{#snippet hidden()}
  {#if found.length}
    <h3>Нашлось в коде</h3>
    <p class="about">Автор об этом не написал. Это повод спросить его или посмотреть код</p>
    {@render rows(found)}
  {/if}
{/snippet}

{#if inline}
  <details class="access">
    <summary>
      <span class="head"><b>Доступ</b><small>{brief}</small></span>
      <svg viewBox="0 0 24 24" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg>
    </summary>
    <div class="body">
      {#if access.length}{@render rows(access)}{/if}
      {@render hidden()}
    </div>
  </details>
{:else}
  <h2 id="ask-text">{consent.update_from ? `Новой версии «${plugin.name}» нужно больше` : `«${plugin.name}» получит доступ`}</h2>
  <p class="about">{about}{#if !consent.official}. Автор YaJarvis этот плагин не проверял{/if}</p>
  {#if integrity}
    <p class={["integrity", integrityCls(integrity.status)]}>
      <b>{integrity.detail}</b>
      {#if integrity.sha256}<small class="values">SHA-256: {integrity.sha256.slice(0, 16)}…</small>{/if}
    </p>
  {/if}
  {#if access.length}{@render rows(access)}{:else if !found.length}<p class="about">Особого доступа не нужно</p>{/if}
  {@render hidden()}
{/if}

<style>
  h2 {font-size:19px;line-height:1.35;margin:0 0 6px;overflow-wrap:anywhere}
  h3 {font-size:15px;margin:20px 0 4px}
  .about {margin:0;font-size:13.5px;line-height:1.5;color:var(--fg2);overflow-wrap:anywhere}
  .integrity {margin:10px 0 0;padding:10px 12px;border-radius:10px;background:var(--raise);border:1px solid var(--soft-line);display:grid;gap:2px}
  .integrity.ok b {color:var(--ok)}
  .integrity.warn b {color:var(--warn)}
  .integrity.bad b {color:var(--bad)}
  ul {list-style:none;margin:12px 0 0;padding:0}
  li {display:grid;gap:2px;padding:10px 0;border-top:1px solid var(--soft-line)}
  li:first-child {border-top:0}
  b {display:flex;align-items:baseline;gap:8px;font-size:14.5px;font-weight:620;line-height:1.4}
  b span {font-size:12px;font-weight:600;color:var(--bad)}
  small {font-size:13px;line-height:1.5;color:var(--fg2)}
  .values {color:var(--fg);overflow-wrap:anywhere}

  .access {width:100%;min-width:0}
  .access summary {display:flex;align-items:center;gap:16px;width:100%;margin:0;color:var(--fg);list-style:none;user-select:none}
  .access summary::-webkit-details-marker {display:none}
  .head {display:grid;flex:1;gap:3px;min-width:0}
  .head small {overflow-wrap:anywhere}
  .access svg {flex:none;width:18px;height:18px;fill:none;stroke:var(--fg2);stroke-width:1.5;stroke-linecap:round;stroke-linejoin:round;transition:transform .18s}
  .access summary:hover svg {stroke:var(--fg)}
  .access[open] svg {transform:rotate(180deg)}
  .body {margin-top:14px;padding:4px 16px 8px;border-radius:12px;background:var(--raise)}
  .body ul {margin-top:0}
  .body h3 {margin:10px 0 2px;padding-top:16px;border-top:1px solid var(--soft-line);font-size:14.5px;font-weight:620}
  .body .about {margin-bottom:4px;font-size:13px}
  /* На широком экране название слева, пояснение справа: список короче и читается как таблица. */
  @media (min-width:861px) {
    .body li {grid-template-columns:minmax(150px,220px) minmax(0,1fr);gap:2px 20px}
    .body li > small {grid-column:2}
  }
  @media (prefers-reduced-motion:reduce) {.access svg {transition:none}}
</style>
