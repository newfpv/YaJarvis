<script>
  let { phrase } = $props();
</script>

<aside class="guide" aria-label="Как проверять записи">
  <ul>
    <li><b>«{phrase}».</b> Отметьте только запись, где отчётливо слышно фразу «{phrase}» и человек явно обращается к колонке. Подходит «{phrase}, включи свет» или просто «{phrase}», если после оклика ждали ответа.</li>
    <li><b>«Не {phrase}».</b> Выберите, если фразы «{phrase}» не было или оно прозвучало без обращения к колонке. Например, в разговоре с человеком («У меня „{phrase}“ уже настроен»), в песне или по телевизору.</li>
    <li><b>«Удалить запись».</b> Если запись обрезана, речь неразборчива или сложно понять, к кому обращались, можно удалить запись и перейти к следующей.</li>
  </ul>
</aside>

<style>
  .guide {
    min-width: 0;
    padding: 10px 14px;
    border: 0;
    border-radius: var(--pref-r, 8px);
    background: color-mix(in srgb, var(--fg) 3.5%, transparent);
    color: var(--fg2);
    font-size: 13px;
    line-height: 1.5;
  }

  ul {
    display: grid;
    gap: 5px;
    margin: 0;
    padding-inline-start: 1.15em;
  }

  b {
    color: var(--fg);
  }
</style>
