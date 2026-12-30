<script>
  // Текст от плагина: ссылки кликабельны, переносы строк держит класс .rich у родителя. Без {@html}.
  import { segments } from "#helpers/richText.js";

  let { text } = $props();
</script>

{#each segments(text) as part, i (i)}{#if part.href}<a class="lnk" href={part.href} target="_blank" rel="noopener noreferrer">{part.text}</a>{:else}{part.text}{/if}{/each}
