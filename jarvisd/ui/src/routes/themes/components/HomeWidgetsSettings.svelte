<script>
  // Настройка виджетов главной страницы внутри «Темы».
  import { onMount } from "svelte";
  import { goto } from "$app/navigation";
  import { icon, toast } from "#helpers/core.js";
  import {
    BUILTIN_WIDGETS,
    DEFAULT_MOBILE_PLACEMENTS,
    DEFAULT_PLACEMENTS,
    moveWidgetInList,
    normalizePlacements,
    serializePlacements,
    toggleWidgetInList,
  } from "#helpers/homeWidgets.js";
  import { speaker } from "#state/panelState.js";
  import { loadHomeWidgetsMeta, saveHomeLayout } from "#state/panelTheme.js";

  let isMobileViewport = $state(false);
  let target = $state("desktop");
  let pluginWidgets = $state.raw([]);
  let busy = $state(false);
  let confirmReset = $state(false);
  let confirmTimer;

  let savedHome = $derived($speaker?.panel?.home || { columns: 0, widgets: [], mobile_widgets: [] });
  let isMobile = $derived(isMobileViewport || target === "mobile");
  let rawSaved = $derived(isMobile ? (savedHome.mobile_widgets || []) : (savedHome.widgets || []));
  let hasCustom = $derived(Array.isArray(rawSaved) && rawSaved.length > 0);
  let activeList = $derived(
    normalizePlacements(
      hasCustom
        ? rawSaved.filter((w) => w.enabled !== false)
        : (isMobile ? DEFAULT_MOBILE_PLACEMENTS : DEFAULT_PLACEMENTS),
    ),
  );
  let playerWidget = $derived(activeList.find((w) => w.id === "player") || null);
  let playerCover = $derived(playerWidget?.config?.cover === "full" ? "full" : "card");
  let metricsWidget = $derived(activeList.find((w) => w.id === "metrics") || null);
  let metricsStorage = $derived(Boolean(metricsWidget?.config?.storage));

  function widgetInfo(w) {
    if (w.kind === "plugin") {
      const pw = pluginWidgets.find((p) => p.id === w.id);
      return {
        title: pw ? `${pw.title}` : w.id,
        description: pw ? `Плагин «${pw.plugin_name}»` : "Виджет плагина",
      };
    }
    const def = BUILTIN_WIDGETS.find((b) => b.id === w.id);
    return { title: def?.title || w.id, description: def?.description || "" };
  }

  let disabledBuiltins = $derived(
    BUILTIN_WIDGETS.filter((b) => !activeList.some((w) => w.id === b.id)),
  );
  let disabledPlugins = $derived(
    pluginWidgets.filter((p) => !activeList.some((w) => w.id === p.id)),
  );

  onMount(() => {
    const mq = matchMedia("(max-width: 860px)");
    const sync = () => {
      isMobileViewport = mq.matches;
      if (isMobileViewport) target = "mobile";
    };
    sync();
    mq.addEventListener("change", sync);
    void loadHomeWidgetsMeta()
      .then((res) => { pluginWidgets = res.plugin_widgets || []; })
      .catch(() => {});
    return () => {
      mq.removeEventListener("change", sync);
      clearTimeout(confirmTimer);
    };
  });

  $effect(() => {
    void target;
    confirmReset = false;
  });

  async function save(nextList, message = "") {
    if (busy) return;
    busy = true;
    try {
      const serialized = serializePlacements(nextList, isMobile);
      await saveHomeLayout(
        isMobile
          ? { mobile_widgets: serialized }
          : { columns: Number(savedHome.columns || 0), widgets: serialized },
      );
      if (message) toast(message);
    } catch (e) {
      toast(e.message, true);
    } finally {
      busy = false;
    }
  }

  function toggleWidget(id, plugin = null) {
    const next = toggleWidgetInList(activeList, id, { mobile: isMobile, plugin });
    if (!next.length) {
      toast("Оставьте на главной хотя бы один виджет", true);
      return;
    }
    void save(next);
  }

  function moveWidget(idx, delta) {
    const next = moveWidgetInList(activeList, idx, delta, isMobile);
    if (next !== activeList) void save(next);
  }

  function changeCover(event) {
    const value = event.currentTarget.value === "full" ? "full" : "card";
    const next = activeList.map((w) =>
      w.id === "player" ? { ...w, config: { ...w.config, cover: value } } : w,
    );
    void save(next);
  }

  function toggleMetricsStorage(event) {
    const checked = Boolean(event.currentTarget.checked);
    const next = activeList.map((w) =>
      w.id === "metrics" ? { ...w, config: { ...w.config, storage: checked } } : w,
    );
    void save(next);
  }

  async function resetLayout() {
    clearTimeout(confirmTimer);
    if (!confirmReset) {
      confirmReset = true;
      confirmTimer = setTimeout(() => { confirmReset = false; }, 4000);
      return;
    }
    confirmReset = false;
    if (busy) return;
    busy = true;
    try {
      await saveHomeLayout(isMobile ? { mobile_widgets: [] } : { columns: 0, widgets: [] });
      toast(isMobile ? "Раскладка телефона сброшена" : "Раскладка ПК сброшена");
    } catch (e) {
      toast(e.message, true);
    } finally {
      busy = false;
    }
  }

  function openGridEditor() {
    void goto(`/?edit=widgets&target=${isMobile ? "mobile" : "desktop"}`);
  }
</script>

<section class="sec" id="widgets">
  <div class="sec-h">
    <h2>Виджеты главной</h2>
    <p>Выберите, какие блоки показывать на главной. Расположение и размер можно поменять вручную.</p>
  </div>
  <div class="sec-b">
    {#if !isMobileViewport}
      <div class="f">
        <label for="hw-device">Устройство</label>
        <div class="ctl" id="hw-device">
          <div class="seg" role="tablist" aria-label="Для какого устройства настраивать виджеты">
            <button type="button" role="tab" aria-selected={target === "desktop"} class:on={target === "desktop"} onclick={() => (target = "desktop")}>Компьютер</button>
            <button type="button" role="tab" aria-selected={target === "mobile"} class:on={target === "mobile"} onclick={() => (target = "mobile")}>Телефон</button>
          </div>
        </div>
        <small>Для компьютера и телефона списки хранятся отдельно.</small>
      </div>
    {/if}

    {#each activeList as w, idx (w.id)}
      {@const info = widgetInfo(w)}
      <div class="hw-set-row">
        <div class="hw-set-text">
          <b>{info.title}</b>
          {#if info.description}<small>{info.description}</small>{/if}
        </div>
        <div class="hw-set-ctl">
          <button type="button" class="ib" disabled={busy || idx === 0} onclick={() => moveWidget(idx, -1)} aria-label={`Поднять «${info.title}»`}>{@html icon("up")}</button>
          <button type="button" class="ib" disabled={busy || idx === activeList.length - 1} onclick={() => moveWidget(idx, 1)} aria-label={`Опустить «${info.title}»`}>{@html icon("down")}</button>
          <label class="sw" title={activeList.length <= 1 ? "Нужен хотя бы один виджет" : "Показывать на главной"}>
            <input type="checkbox" checked disabled={busy || activeList.length <= 1} onchange={() => toggleWidget(w.id)} aria-label={`Показывать «${info.title}»`} />
            <span class="tr"></span>
          </label>
        </div>
      </div>
    {/each}

    {#each disabledBuiltins as b (b.id)}
      <div class="hw-set-row is-off">
        <div class="hw-set-text">
          <b>{b.title}</b>
          <small>{b.description}</small>
        </div>
        <div class="hw-set-ctl">
          <label class="sw">
            <input type="checkbox" checked={false} disabled={busy} onchange={() => toggleWidget(b.id)} aria-label={`Показывать «${b.title}»`} />
            <span class="tr"></span>
          </label>
        </div>
      </div>
    {/each}

    {#each disabledPlugins as pw (pw.id)}
      <div class="hw-set-row is-off">
        <div class="hw-set-text">
          <b>{pw.title}</b>
          <small>Плагин «{pw.plugin_name}»</small>
        </div>
        <div class="hw-set-ctl">
          <label class="sw">
            <input type="checkbox" checked={false} disabled={busy} onchange={() => toggleWidget(pw.id, pw)} aria-label={`Показывать «${pw.title}»`} />
            <span class="tr"></span>
          </label>
        </div>
      </div>
    {/each}

    {#if metricsWidget}
      <div class="f">
        <label for="hw-metrics-storage">Хранилище в метриках колонки</label>
        <label class="sw">
          <input id="hw-metrics-storage" type="checkbox" checked={metricsStorage} disabled={busy}
            onchange={toggleMetricsStorage} aria-label="Хранилище в метриках колонки" />
          <span class="tr"></span>
        </label>
        <small>По умолчанию выключено. Показывает занятое место на флеше колонки шестой карточкой.</small>
      </div>
    {/if}

    {#if playerWidget}
      <div class="f">
        <label for="hw-player-cover">Обложка в большом плеере</label>
        <select id="hw-player-cover" class="fit" value={playerCover} disabled={busy} onchange={changeCover}>
          <option value="card">С краями</option>
          <option value="full">Во весь виджет</option>
        </select>
        <small>Вид обложки, когда плеер на главной вытянут в высоту.</small>
      </div>
    {/if}

    <div class="f">
      <label for="hw-arrange-btn">Расположение на сетке</label>
      <span class="ctl hw-arrange-ctl">
        <button id="hw-arrange-btn" type="button" class="btn even" disabled={busy} onclick={openGridEditor}>
          Расставить на главной
        </button>
        {#if hasCustom}
          <button type="button" class={["btn", confirmReset ? "danger" : "ghost danger"]} disabled={busy} onclick={resetLayout}>
            {confirmReset ? "Точно сбросить?" : "Сбросить"}
          </button>
        {/if}
      </span>
      <small>Откроет главную в режиме перетаскивания и изменения размеров.</small>
    </div>
  </div>
</section>

<style>
  .hw-set-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding-block: 11px;
    min-width: 0;
  }
  .hw-set-text {
    display: grid;
    gap: 2px;
    min-width: 0;
  }
  .hw-set-text b {
    font-size: 14px;
    font-weight: 520;
    color: var(--fg);
    overflow-wrap: anywhere;
  }
  .hw-set-text small {
    font-size: 12.5px;
    line-height: 1.4;
    color: var(--fg2);
  }
  .hw-set-row.is-off .hw-set-text b {
    color: var(--fg2);
  }
  .hw-set-ctl {
    display: flex;
    align-items: center;
    gap: 6px;
    flex: none;
  }
  .hw-set-ctl .ib {
    width: 30px;
    height: 30px;
    border-radius: 8px;
  }
  .hw-set-ctl .sw {
    margin-left: 6px;
  }
  .hw-arrange-ctl {
    flex-wrap: wrap;
    justify-content: flex-end;
  }
  @media (max-width: 560px) {
    .hw-arrange-ctl {
      width: 100%;
    }
    .hw-arrange-ctl .btn {
      flex: 1;
    }
  }
</style>
