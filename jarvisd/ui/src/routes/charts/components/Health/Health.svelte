<script>
  import { onMount } from "svelte";
  import { api } from "#helpers/core.js";
  import { reveal } from "#helpers/reveal.js";
  import { S } from "#state/panelState.js";
  import { cards, period, tipLink } from "./health.js";
  import styles from "./Health.module.css";

  let data = $state.raw(null);
  let failed = $state(false);
  let request;

  let list = $derived(cards(data?.summary));
  let tips = $derived((data?.tips || []).map((tip) => ({ ...tip, href: tipLink(tip, S?.active) })));

  onMount(() => {
    // Общий опрос страницы занят графиками: он держит одного слушателя.
    const timer = setInterval(() => { if (!document.hidden && !request) void refresh(); }, 30000);
    void refresh();
    return () => {
      clearInterval(timer);
      request?.abort();
    };
  });

  async function refresh() {
    const controller = new AbortController();
    request = controller;
    try {
      data = await api("GET", "/api/health", undefined, { signal: controller.signal });
      failed = false;
    } catch {
      if (!controller.signal.aborted && !data) failed = true;
    } finally {
      if (request === controller) request = undefined;
    }
  }
</script>

<section class={["card", styles.health]} aria-busy={!data && !failed}>
  <div class={styles.heading}>
    <h2>Как дела у колонки за сутки</h2>
    <small>{data ? period(data.uptime_s) : failed ? "нет данных" : ""}</small>
  </div>
  <div class={styles.grid}>
    {#each list as card (card.id)}
      <div class={styles.item}>
        <span>{card.title}</span>
        <b>{card.value}</b>
        {#if card.note}<small>{card.note}</small>{/if}
      </div>
    {/each}
  </div>
  {#if tips.length}
    <ul class={styles.tips}>
      {#each tips as tip (tip.id)}
        <li>
          {tip.text}
          {#if tip.href}
            <a href={tip.href} onclick={() => reveal(tip.href, tip.label, tip.tab)}>Где это поменять</a>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
</section>
