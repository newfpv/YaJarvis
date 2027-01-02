<script>
  // Главная кнопка пункта и большая стрелка к ней. На экране она одна.
  let { children, href = undefined, disabled = false, ...rest } = $props();
</script>

<div class="go">
  {#if !disabled}
    <svg class="arrow" viewBox="0 0 48 52" aria-hidden="true"><path d="M24 5v38M7 27l17 18 17-18" /></svg>
  {/if}
  {#if href}
    <a class="btn primary big" {href} {...rest}>{@render children()}</a>
  {:else}
    <button class="btn primary big" type="button" {disabled} {...rest}>{@render children()}</button>
  {/if}
</div>

<style>
  .go { display: grid; justify-items: center; gap: 10px; margin-top: 4px; }
  .arrow { width: 52px; height: 56px; fill: none; stroke: var(--acc); stroke-width: 7; stroke-linecap: round; stroke-linejoin: round; animation: point 1.3s ease-in-out infinite; }
  :global(#view) .go .btn.big { width: 100%; max-width: 440px; min-height: 58px; height: auto; padding: 12px 20px; border-radius: 16px; font-size: 18px; line-height: 1.3; text-align: center; text-decoration: none; white-space: normal; }
  @keyframes point { 50% { transform: translateY(9px); } }
  @media (prefers-reduced-motion: reduce) { .arrow { animation: none; } }
</style>
