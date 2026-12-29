<script>
  import Fold from "#components/Fold.svelte";
  import SettingSelect from "#components/SettingSelect.svelte";
  import { api } from "#helpers/core.js";

  const MEMORY_LIMITS = [
    [0, "Стандартный (10 000 симв.)"],
    [6000, "Средний (6 000 симв.)"],
    [3000, "Компактный (3 000 симв.)"],
    [1500, "Минимальный (1 500 симв.)"],
  ];

  let { context = {}, busy = false, onsave } = $props();

  let current = $derived({
    compact_rules: !!context.compact_rules,
    dynamic_via_tool: !!context.dynamic_via_tool,
    include_smart_home: context.include_smart_home !== false,
    include_time: context.include_time !== false,
    include_profile: context.include_profile !== false,
    include_summary: context.include_summary !== false,
    include_recent: context.include_recent !== false,
    include_video_rules: context.include_video_rules !== false,
    memory_chars: Number(context.memory_chars || 0),
  });
  let contextKey = $derived(JSON.stringify(current));

  let previewOpen = $state(false);
  let previewLoading = $state(false);
  let previewError = $state("");
  let preview = $state.raw(null);
  let lastPreviewKey = "";
  let reqSeq = 0;

  function update(patch, message = "Настройки контекста сохранены") {
    onsave?.({ ...current, ...patch }, message);
  }

  async function loadPreview(key = contextKey) {
    const seq = ++reqSeq;
    lastPreviewKey = key;
    previewLoading = true;
    previewError = "";
    try {
      const res = await api("GET", "/api/memory/context-preview");
      if (seq === reqSeq) preview = res;
    } catch (error) {
      if (seq === reqSeq) previewError = error.message || "Не удалось загрузить предпросмотр";
    } finally {
      if (seq === reqSeq) previewLoading = false;
    }
  }

  function handleFoldToggle(opened) {
    previewOpen = opened;
    if (opened && (!preview || contextKey !== lastPreviewKey)) {
      void loadPreview(contextKey);
    }
  }

  $effect(() => {
    const key = contextKey;
    if (previewOpen && key !== lastPreviewKey) {
      void loadPreview(key);
    }
  });
</script>

<section class="sec">
  <div class="sec-h">
    <h2>Контекст и системный промпт</h2>
    <p>По умолчанию все переключатели выключены (стандартный промпт). Включение любого из них сокращает контекст и расход токенов.</p>
  </div>
  <div class="sec-b">
    <div class="f">
      <label for="ctx-dyn-tool">Вынести динамику в инструмент get_context (для кэша)</label>
      <SettingSelect id="ctx-dyn-tool" label="Вынести динамику в инструмент get_context (для кэша)"
        value={current.dynamic_via_tool} disabled={busy}
        onchange={(v) => update({ dynamic_via_tool: v })} />
      <small>Убирает дату/время и снимок умного дома из системного промпта в вызов инструмента — база остаётся неизменной и кэшируется.</small>
    </div>

    <div class="f">
      <label for="ctx-compact">Сжать системные правила</label>
      <SettingSelect id="ctx-compact" label="Сжать системные правила"
        value={current.compact_rules} disabled={busy}
        onchange={(v) => update({ compact_rules: v })} />
      <small>Убирает повторяющиеся абзацы правил ожидания и оставляет компактный набор инструкций. Характер из вкладки «Характеры» не сжимается.</small>
    </div>

    <div class="f">
      <label for="ctx-video">Убрать длинные правила подбора видео (YouTube)</label>
      <SettingSelect id="ctx-video" label="Убрать длинные правила подбора видео (YouTube)"
        value={!current.include_video_rules} disabled={busy}
        onchange={(v) => update({ include_video_rules: !v })} />
      <small>Заменяет подробную инструкцию про YouTube двумя короткими строками.</small>
    </div>

    <div class="f">
      <label for="ctx-recent">Не подставлять прошлые реплики (только текущий диалог)</label>
      <SettingSelect id="ctx-recent" label="Не подставлять прошлые реплики (только текущий диалог)"
        value={!current.include_recent} disabled={busy}
        onchange={(v) => update({ include_recent: !v })} />
      <small>Модель не получает дословный хвост прошлых разговоров; прошлое доступно через поиск по архиву.</small>
    </div>

    <div class="f">
      <label for="ctx-profile">Убрать досье о хозяине из промпта</label>
      <SettingSelect id="ctx-profile" label="Убрать досье о хозяине из промпта"
        value={!current.include_profile} disabled={busy}
        onchange={(v) => update({ include_profile: !v })} />
      <small>Не вставляет досье в каждый запрос (доступно через get_context и поиск по памяти).</small>
    </div>

    <div class="f">
      <label for="ctx-summary">Убрать конспект разговоров из промпта</label>
      <SettingSelect id="ctx-summary" label="Убрать конспект разговоров из промпта"
        value={!current.include_summary} disabled={busy}
        onchange={(v) => update({ include_summary: !v })} />
      <small>Не вставляет сжатый конспект прошлых дней в каждый запрос.</small>
    </div>

    {#if !current.dynamic_via_tool}
      <div class="f">
        <label for="ctx-time">Убрать дату и время из промпта</label>
        <SettingSelect id="ctx-time" label="Убрать дату и время из промпта"
          value={!current.include_time} disabled={busy}
          onchange={(v) => update({ include_time: !v })} />
        <small>Не добавляет строку с текущим временем, чтобы системный промпт не менялся каждую минуту.</small>
      </div>

      <div class="f">
        <label for="ctx-home">Убрать снимок умного дома из промпта</label>
        <SettingSelect id="ctx-home" label="Убрать снимок умного дома из промпта"
          value={!current.include_smart_home} disabled={busy}
          onchange={(v) => update({ include_smart_home: !v })} />
        <small>Не вставляет список устройств и датчиков в системный промпт.</small>
      </div>
    {/if}

    <div class="f">
      <label for="ctx-limit">Лимит памяти в промпте</label>
      <SettingSelect id="ctx-limit" label="Лимит памяти в промпте"
        value={current.memory_chars} options={MEMORY_LIMITS} disabled={busy}
        onchange={(v) => update({ memory_chars: Number(v) })} />
    </div>

    <Fold title="Предпросмотр системного промпта" kind="card" open={false} onchange={handleFoldToggle}>
      <div class="row ctx-preview-head">
        {#if preview}
          <small class="muted">
            {preview.total_chars} симв. · ~{preview.approx_tokens} токенов
            (база: {preview.base_chars}, динамика: {preview.dynamic_chars})
          </small>
          {#if preview.cache_friendly}
            <span class="ctx-badge">стабильный для кэша</span>
          {/if}
        {/if}
        <span class="spacer"></span>
        <button class="btn sm" type="button" disabled={previewLoading} onclick={() => loadPreview(contextKey)}>
          {previewLoading ? "Обновляю…" : "Обновить"}
        </button>
      </div>

      {#if previewError}
        <p class="err" role="alert">{previewError}</p>
      {:else if previewLoading && !preview}
        <p class="muted" role="status"><span class="spin"></span> Собираю предпросмотр…</p>
      {:else if preview}
        <pre class="ctx-pre">{preview.text}</pre>
      {/if}
    </Fold>
  </div>
</section>

<style>
  .ctx-preview-head {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px;
  }
  .ctx-badge {
    font-size: 11px;
    line-height: 1;
    padding: 4px 8px;
    border-radius: 999px;
    border: 1px solid var(--line2);
    color: var(--fg);
  }
  .ctx-pre {
    margin: 0;
    padding: 12px;
    border: 1px solid var(--line2);
    border-radius: 10px;
    background: var(--card);
    color: var(--fg);
    white-space: pre-wrap;
    word-break: break-word;
    max-height: 360px;
    overflow: auto;
    font-size: 12px;
    line-height: 1.45;
  }
</style>
