<script>
  import { setArt } from "#state/player.js";

  let { image, fallback } = $props();
  let art = $state();
  $effect(() => {
    if (art) setArt(art, image, fallback);
  });
</script>

<div class="artwork" aria-hidden="true"><img bind:this={art} alt=""/></div>

<style>
  /* Свой слой: размытая обложка рисуется один раз и не пересчитывается, когда рядом меняется текст или идёт прокрутка. */
  .artwork {position:absolute;inset:0;z-index:-1;overflow:hidden;border-radius:inherit;pointer-events:none;will-change:transform}
  img {position:absolute;inset:-26%;width:152%;height:152%;object-fit:cover;filter:blur(33px) saturate(1.7);opacity:0;transition:opacity .32s ease}
  img:global(.ok) {opacity:.84}
  .artwork:has(img:global(.ok))::after {content:"";position:absolute;inset:0;background:linear-gradient(125deg,rgb(14 14 21 / .36),rgb(16 16 22 / .20) 72%,rgb(21 21 28 / .38))}
</style>
