<script>
  // Весь путь списком: сделанное с галочкой, текущий пункт раскрыт, остальные ждут.
  import { icon } from "#helpers/core.js";

  let { title, points, current, onback, children } = $props();
  let index = $derived.by(() => {
    const at = points.findIndex((point) => point.id === current);
    return at < 0 ? points.length : at;
  });
  let list = $state();

  // Пункт сменился: он должен оказаться перед глазами, в том числе на телефоне.
  $effect(() => {
    void current;
    if (!index) return;
    const calm = matchMedia("(prefers-reduced-motion: reduce)").matches;
    requestAnimationFrame(() => list?.querySelector('[data-state="now"]')?.scrollIntoView({ block: "nearest", behavior: calm ? "auto" : "smooth" }));
  });
</script>

<div class="bar">
  <button class="btn ghost back" type="button" onclick={onback}>{@html icon("left")}Назад</button>
</div>
<h1>{title}</h1>
<ol class="points" bind:this={list}>
  {#each points as point, i (point.id)}
    {@const state = i < index ? "done" : i === index ? "now" : "next"}
    <li data-point={point.id} data-state={state} aria-current={state === "now" ? "step" : undefined}>
      <span class="num" aria-hidden="true">{#if state === "done"}{@html icon("sent")}{:else}{i + 1}{/if}</span>
      <div class="body">
        <h2>{(state === "done" && point.done) || point.title}</h2>
        {#if state === "now"}<div class="open">{@render children(point.id)}</div>{/if}
      </div>
    </li>
  {/each}
</ol>

<style>
  .bar { margin: 0 0 10px -8px; }
  .back { padding: 0 14px 0 10px; font-size: 15px; }
  .points { list-style: none; margin: 22px 0 0; padding: 0; display: grid; gap: 6px; }
  li { position: relative; display: grid; grid-template-columns: 40px minmax(0, 1fr); gap: 14px; padding: 14px 18px; border: 1px solid transparent; border-radius: 20px; }
  .num { display: grid; place-items: center; width: 40px; height: 40px; border-radius: 50%; font-size: 17px; font-weight: 700; background: var(--raise); color: var(--fg2); }
  .num :global(svg) { width: 20px; height: 20px; stroke-width: 2.6; }
  h2 { font-size: 17px; line-height: 1.35; font-weight: 650; min-height: 40px; align-items: center; }
  [data-state="done"] { padding-block: 3px; }
  [data-state="done"] h2 { min-height: 30px; font-size: 15.5px; font-weight: 600; color: var(--fg2); overflow-wrap: anywhere; }
  [data-state="done"] .num { justify-self: center; width: 30px; height: 30px; background: color-mix(in srgb, var(--ok) 20%, transparent); color: var(--ok); }
  [data-state="done"] .num :global(svg) { width: 16px; height: 16px; }
  [data-state="next"] { padding-block: 6px; opacity: .5; }
  [data-state="now"] { margin-block: 6px; padding-block: 22px; scroll-margin: 20px 0 110px; background: var(--card); border-color: color-mix(in srgb, var(--acc) 45%, var(--line)); box-shadow: 0 14px 40px -24px color-mix(in srgb, var(--acc) 70%, transparent); }
  [data-state="now"] .num { background: var(--acc); color: var(--on-acc); }
  [data-state="now"] h2 { font-size: 22px; letter-spacing: -.02em; }
  .open { display: grid; gap: 16px; margin-top: 8px; font-size: 16px; line-height: 1.55; color: var(--ink2, var(--fg)); }
  .open :global(p) { margin: 0; }
  .open :global(.quiet) { justify-self: center; padding: 6px 10px; border: 0; background: none; color: var(--fg2); font: inherit; font-size: 14.5px; text-align: center; text-decoration: underline; text-underline-offset: .2em; cursor: pointer; }
  .open :global(.quiet:hover) { color: var(--fg); }
  .open :global(.oops) { padding: 12px 14px; border-radius: 14px; background: color-mix(in srgb, var(--bad) 12%, transparent); color: var(--fg); overflow-wrap: anywhere; }
  @media (max-width: 560px) {
    li { grid-template-columns: 34px minmax(0, 1fr); gap: 12px; padding: 10px 14px; }
    .num { width: 34px; height: 34px; font-size: 15px; }
    [data-state="done"] .num { width: 28px; height: 28px; }
    h2 { min-height: 34px; font-size: 16px; }
    [data-state="now"] { padding: 18px 14px 20px; }
    [data-state="now"] h2 { font-size: 20px; }
    [data-state="now"] .open { grid-column: 1 / -1; margin-left: -46px; }
  }
</style>
