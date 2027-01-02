<script>
  // Крупный сигнал во время записи: видно с нескольких шагов.
  let { cue, text } = $props();
  const words = { ready: "Приготовьтесь", say: "Говорите", ok: "Есть", wait: "Слушаю" };
</script>

<div class="say" data-cue={cue} role="status">
  <span class="halo" aria-hidden="true"></span>
  <b>{words[cue]}</b>
  {#if cue === "say" && text}<span class="text">«{text}»</span>{/if}
</div>

<style>
  .say { position: relative; justify-self: center; display: grid; place-content: center; justify-items: center; gap: 4px; width: min(230px, 72vw); aspect-ratio: 1; padding: 20px; border-radius: 50%; background: var(--raise); text-align: center; transition: background-color .18s, color .18s; }
  b { font-size: 26px; line-height: 1.2; font-weight: 720; letter-spacing: -.02em; }
  .text { font-size: 17px; line-height: 1.3; overflow-wrap: anywhere; }
  .halo { position: absolute; inset: 0; border-radius: inherit; }
  [data-cue="say"] { background: var(--acc); color: var(--on-acc); }
  [data-cue="say"] .halo { animation: wave 1.2s ease-out infinite; }
  [data-cue="ok"] { background: color-mix(in srgb, var(--ok) 26%, var(--card)); color: var(--ok); }
  @keyframes wave { from { box-shadow: 0 0 0 0 color-mix(in srgb, var(--acc) 50%, transparent); } to { box-shadow: 0 0 0 26px transparent; } }
  @media (prefers-reduced-motion: reduce) { [data-cue="say"] .halo { animation: none; } }
</style>
