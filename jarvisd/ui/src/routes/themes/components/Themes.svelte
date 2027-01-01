<script>
  import { onMount } from "svelte";
  import { icon, toast } from "#helpers/core.js";
  import { askLeave, trackDraft } from "#helpers/drafts.js";
  import { EXTRA_COLORS, SCHEME_COLORS, accentOf, autoColor, extraColors, fromHsl, paletteFrom, schemeColors, switchScheme, themeVars, unreadable } from "#helpers/themeColors.js";
  import {
    activateTheme,
    deleteCustomTheme,
    deleteThemeWallpaper,
    endThemeTrial,
    exportThemeUrl,
    importThemeFile,
    installCatalogTheme,
    loadThemeCatalog,
    loadThemes,
    saveCustomTheme,
    tryTheme,
    uploadThemeWallpaper,
  } from "#state/panelTheme.js";
  import { loadIconPacks } from "#state/iconPack.js";
  import { speaker } from "#state/panelState.js";
  import { fontOptions, loadFonts } from "#state/fonts.js";
  import { DEFAULT_FONT } from "#helpers/fonts.js";
  import FontPicker from "./FontPicker.svelte";
  import HomeWidgetsSettings from "./HomeWidgetsSettings.svelte";
  import IconPacks from "./IconPacks.svelte";
  import ThemePreview from "./ThemePreview.svelte";
  import ThemeStyle from "./ThemeStyle.svelte";

  // 1-в-1 структура фильтров и источников как в Catalog.svelte (каталог плагинов)
  const schemes = [
    ["", "Все схемы"],
    ["light", "Светлые"],
    ["dark", "Тёмные"],
  ];
  const sources = [
    ["all", "Все"],
    ["official", "Официальные"],
    ["community", "От сообщества"],
    ["installed", "Установленные"],
  ];
  const sorts = [
    ["installed", "По установке"],
    ["popular", "По популярности"],
    ["name", "По названию"],
  ];

  let loading = $state(true);
  let catLoading = $state(false);
  let catError = $state("");
  let busy = $state("");
  let activeId = $state("default");
  let installedThemes = $state.raw([]);
  let officialItems = $state.raw([]);
  let communityItems = $state.raw([]);

  // Каталог / редактор (редактор открывается как отдельная страница с возвратом в каталог, как PluginPage)
  let view = $state("catalog"); // "catalog" | "editor"
  let query = $state("");
  let queryInput = $state(null);
  let schemeFilter = $state("");
  let source = $state("all");
  let sort = $state("installed");
  let confirmDeleteId = $state("");
  let confirmTimer;

  // Карточка темы и свайп-галерея скриншотов
  let galleryTheme = $state.raw(null);
  let galleryIdx = $state(0);
  let galleryDialog = $state();
  let touchStartX = 0;
  let touchStartY = 0;

  // Редактор
  let editId = $state("");
  let editName = $state("Моя тема");
  let editScheme = $state("dark");
  let editPreviewScreen = $state("home");
  let editColors = $state.raw(SCHEME_COLORS.dark);
  let editOriginal = $state.raw(null); // тема, из которой открыли редактор: её оттенки не теряем
  let editExtra = $state.raw({}); // дополнительные цвета, заданные вручную
  let editStyle = $state.raw({}); // рамки, тени, кнопки, фон
  let editTrial = $state(true); // примерять на самой панели
  let editRadius = $state(16);
  let editBlur = $state(0);
  let editBgOpacity = $state(30);
  let editCustomCss = $state("");
  let editHasBg = $state(false);
  let editIcons = $state("");
  let editFont = $state("");
  let fonts = $state.raw({ active: "", fonts: [] });
  let themeKey = $derived(`${$speaker?.panel?.theme?.active} ${$speaker?.panel?.theme?.revision}`);
  let iconPacks = $state.raw({ active: "", packs: [] });
  let savedDraft = "";
  let fileInput = $state();
  let bgInput = $state();

  const norm = (value) => String(value || "").toLowerCase().replaceAll("ё", "е");

  let liveEditTheme = $derived({
    id: editId || "preview",
    name: editName || "Моя тема",
    scheme: editScheme,
    vars: themeVars(editOriginal, editColors, editRadius, editExtra),
    style: editStyle,
  });
  let poorText = $derived(unreadable(editColors));

  const draftState = () => JSON.stringify([editName, editScheme, editColors, editRadius, editBlur, editBgOpacity, editCustomCss, editIcons, editFont, editExtra, editStyle]);
  const draftChanged = () => view === "editor" && draftState() !== savedDraft;
  onMount(() => trackDraft(draftChanged));

  const themePayload = () => ({
    id: editId,
    name: editName.trim(),
    scheme: editScheme,
    vars: themeVars(editOriginal, editColors, editRadius, editExtra),
    backdrop_blur: Number(editBlur) || 0,
    bg_opacity: Math.max(5, Math.min(100, Number(editBgOpacity) || 30)) / 100,
    custom_css: editCustomCss,
    icon_pack: editIcons,
    font: editFont,
    style: editStyle,
  });

  // Примерка на панели: чуть ждём, чтобы не слать запрос на каждое движение ползунка.
  $effect(() => {
    if (view !== "editor" || !editTrial) return endThemeTrial();
    const payload = themePayload();
    // Недописанный CSS колонка не примет: на панели остаётся последний верный вид.
    const timer = setTimeout(() => { tryTheme({ ...payload, name: payload.name || "Тема" }).catch(() => {}); }, 200);
    return () => clearTimeout(timer);
  });
  onMount(() => endThemeTrial);

  function openEditorFor(theme) {
    if (!theme) return;
    editOriginal = theme;
    editId = theme.builtin ? "" : (theme.installed ? theme.id : "");
    editName = theme.builtin ? `${theme.name} (копия)` : theme.name;
    editScheme = theme.scheme === "light" ? "light" : "dark";
    editColors = schemeColors(theme.vars, editScheme);
    editExtra = theme.builtin ? {} : extraColors(theme.vars);
    editStyle = { ...theme.style };
    editRadius = parseInt(String(theme.vars?.["--radius"] || "16"), 10) || 16;
    editBlur = Number(theme.backdrop_blur || 0);
    editBgOpacity = Math.round(Number(theme.bg_opacity ?? 0.3) * 100);
    editCustomCss = theme.custom_css || "";
    editHasBg = Boolean(editId && theme.has_bg);
    editIcons = theme.icon_pack || "";
    editFont = theme.font || "";
    void loadFonts().then((res) => { fonts = res; }).catch((e) => toast(e.message, true));
    void loadIconPacks().then((res) => { iconPacks = res; }).catch((e) => toast(e.message, true));
    savedDraft = draftState();
    view = "editor";
  }

  function startNewTheme() {
    openEditorFor({ name: "Моя тема", scheme: "dark", vars: {} });
  }

  async function closeEditor() {
    if (draftChanged() && !await askLeave()) return;
    view = "catalog";
  }

  function pickScheme(event) {
    editScheme = event.currentTarget.value;
    editColors = switchScheme(editColors, editScheme);
  }

  function pickPalette(accent) {
    editColors = paletteFrom(accent, editScheme);
    editExtra = {};
  }

  const randomPalette = () => pickPalette(fromHsl(Math.floor(Math.random() * 360), 0.55 + Math.random() * 0.4, editScheme === "light" ? 0.4 : 0.6));

  function paletteFromWallpaper() {
    void run("fromBg", async () => {
      const image = new Image();
      image.src = `/api/panel/themes/${encodeURIComponent(editId)}/bg?t=${Date.now()}`;
      await image.decode().catch(() => { throw new Error("Не удалось прочитать обои"); });
      const canvas = document.createElement("canvas");
      canvas.width = canvas.height = 64;
      const context = canvas.getContext("2d");
      context.drawImage(image, 0, 0, 64, 64);
      const accent = accentOf(context.getImageData(0, 0, 64, 64).data);
      if (!accent) throw new Error("В обоях нет яркого цвета: выберите акцент сами");
      pickPalette(accent);
    });
  }

  async function refreshThemes() {
    loading = true;
    try {
      const data = await loadThemes();
      activeId = data.active || "default";
      installedThemes = data.themes || [];
    } catch (e) {
      toast(e.message, true);
    } finally {
      loading = false;
    }
  }

  async function refreshCatalog(fresh = false) {
    catLoading = true;
    catError = "";
    try {
      const [off, com] = await Promise.all([
        loadThemeCatalog("official", fresh),
        loadThemeCatalog("community", fresh),
      ]);
      officialItems = off.items || [];
      communityItems = com.items || [];
      catError = off.error || com.error || "";
    } catch (e) {
      catError = e.message;
    } finally {
      catLoading = false;
    }
  }

  onMount(() => {
    void refreshThemes();
    void refreshCatalog(false);
  });

  async function run(key, fn) {
    if (busy) return;
    busy = key;
    try { await fn(); }
    catch (e) { toast(e.message, true); }
    finally { busy = ""; }
  }

  let mergedThemes = $derived.by(() => {
    const byId = new Map();
    for (const t of installedThemes) {
      byId.set(t.id, {
        ...t,
        installed: true,
        official: Boolean(t.builtin),
        description: t.description || (t.builtin
          ? (t.scheme === "light" ? "Встроенная светлая тема панели YaJarvis." : "Встроенная тёмная тема панели YaJarvis.")
          : "Установлена на колонке."),
      });
    }
    for (const item of [...officialItems, ...communityItems]) {
      const prev = byId.get(item.id);
      if (prev) {
        byId.set(item.id, {
          ...item,
          ...prev,
          description: prev.description && prev.description !== "Установлена на колонке." ? prev.description : (item.description || prev.description),
          official: Boolean(prev.builtin || item.official),
          stars: item.stars,
          url: item.url || prev.url,
          repo: item.repo || prev.repo,
          screenshots: (prev.screenshots?.length ? prev.screenshots : item.screenshots) || [],
        });
      } else {
        byId.set(item.id, {
          ...item,
          installed: false,
          builtin: false,
          screenshots: item.screenshots || [],
        });
      }
    }
    return [...byId.values()];
  });

  let installedCount = $derived(installedThemes.length);

  let visibleThemes = $derived.by(() => {
    const words = norm(query).split(/\s+/).filter(Boolean);
    const list = mergedThemes.filter((t) => {
      if (source === "official" && !t.official) return false;
      if (source === "community" && t.official) return false;
      if (source === "installed" && !t.installed) return false;
      if (schemeFilter && t.scheme !== schemeFilter) return false;
      if (!words.length) return true;
      const hay = norm([t.name, t.description, t.author, t.id, t.scheme === "light" ? "светлая light" : "темная dark"].join(" "));
      return words.every((w) => hay.includes(w));
    });
    const by = {
      installed: (a, b) => Number(b.id === activeId) - Number(a.id === activeId)
        || Number(Boolean(b.installed)) - Number(Boolean(a.installed))
        || Number(Boolean(b.builtin)) - Number(Boolean(a.builtin))
        || (Number(b.stars) || 0) - (Number(a.stars) || 0),
      popular: (a, b) => (Number(b.stars) || 0) - (Number(a.stars) || 0)
        || Number(Boolean(b.official)) - Number(Boolean(a.official)),
      name: (a, b) => a.name.localeCompare(b.name, "ru"),
    }[sort];
    return list.sort((a, b) => by(a, b) || a.name.localeCompare(b.name, "ru"));
  });

  function slidesFor(theme) {
    if (!theme) return [];
    const slides = [];
    if (Array.isArray(theme.screenshots)) {
      for (let i = 0; i < theme.screenshots.length; i++) {
        slides.push({ kind: "image", src: theme.screenshots[i], label: `Скриншот ${i + 1}` });
      }
    }
    if (theme.bg_url) {
      slides.push({ kind: "image", src: theme.bg_url, label: "Обои темы" });
    }
    slides.push({ kind: "screen", screen: "home", label: "Главная страница" });
    slides.push({ kind: "screen", screen: "settings", label: "Окно настроек" });
    slides.push({ kind: "screen", screen: "palette", label: "Виджеты и палитра" });
    return slides;
  }

  let gallerySlides = $derived(slidesFor(galleryTheme));

  function openGallery(theme, startIdx = 0) {
    galleryTheme = theme;
    galleryIdx = startIdx;
    if (galleryDialog && !galleryDialog.open) {
      galleryDialog.showModal();
    }
  }

  function closeGallery() {
    if (galleryDialog?.open) galleryDialog.close();
    galleryTheme = null;
  }

  function stepGallery(delta) {
    const len = gallerySlides.length;
    if (!len) return;
    galleryIdx = (galleryIdx + delta + len) % len;
  }

  function onGalleryKeydown(e) {
    if (!galleryTheme) return;
    if (e.key === "ArrowRight") { e.preventDefault(); stepGallery(1); }
    else if (e.key === "ArrowLeft") { e.preventDefault(); stepGallery(-1); }
    else if (e.key === "Escape") { e.preventDefault(); closeGallery(); }
  }

  function onStageTouchStart(e) {
    const t = e.touches?.[0];
    if (!t) return;
    touchStartX = t.clientX;
    touchStartY = t.clientY;
  }

  function onStageTouchEnd(e) {
    const t = e.changedTouches?.[0];
    if (!t) return;
    const dx = t.clientX - touchStartX;
    const dy = t.clientY - touchStartY;
    if (Math.abs(dx) > 40 && Math.abs(dx) > Math.abs(dy)) {
      stepGallery(dx < 0 ? 1 : -1);
    }
  }

  async function pickTheme(id) {
    await run("use:" + id, async () => {
      await activateTheme(id, { resetOverrides: true });
      activeId = id;
      toast("Тема применена");
    });
  }

  async function installTheme(item) {
    await run("inst:" + item.id, async () => {
      // Стили темы могли не пройти проверку, но сама тема уже стоит: список обновляем в любом случае.
      try { await installCatalogTheme(item, true); } finally { await refreshThemes(); }
      if (galleryTheme?.id === item.id) {
        galleryTheme = mergedThemes.find((t) => t.id === item.id) || galleryTheme;
      }
    });
  }

  function askDelete(theme) {
    if (confirmDeleteId === theme.id) {
      clearTimeout(confirmTimer);
      confirmDeleteId = "";
      void removeTheme(theme);
      return;
    }
    confirmDeleteId = theme.id;
    clearTimeout(confirmTimer);
    confirmTimer = setTimeout(() => {
      if (confirmDeleteId === theme.id) confirmDeleteId = "";
    }, 4000);
  }

  async function removeTheme(theme) {
    await run("del:" + theme.id, async () => {
      await deleteCustomTheme(theme.id);
      installedThemes = installedThemes.filter((t) => t.id !== theme.id);
      if (activeId === theme.id) activeId = "default";
      if (editId === theme.id) { editId = ""; view = "catalog"; }
      if (galleryTheme?.id === theme.id) closeGallery();
      await refreshThemes();
      toast(`Тема «${theme.name}» удалена`);
    });
  }

  function onImportFile(event) {
    const input = event.currentTarget;
    const file = input.files?.[0];
    input.value = "";
    if (!file) return;
    void run("import", async () => {
      const res = await importThemeFile(file, true);
      await refreshThemes();
      toast(res.warning || `Тема «${res.theme?.name || file.name}» импортирована`, Boolean(res.warning));
    });
  }

  function onUploadBg(event) {
    const input = event.currentTarget;
    const file = input.files?.[0];
    input.value = "";
    if (!file || !editId) return;
    void run("bg", async () => {
      const res = await uploadThemeWallpaper(editId, file);
      // Редактор не перечитываем: в нём могут быть несохранённые цвета.
      editHasBg = Boolean(res.theme?.has_bg);
      await refreshThemes();
      toast("Обои загружены");
    });
  }

  async function saveEditor() {
    if (!editName.trim()) {
      toast("Укажите название темы", true);
      return;
    }
    await run("save", async () => {
      const res = await saveCustomTheme({ ...themePayload(), activate: true });
      await refreshThemes();
      if (res.theme) openEditorFor({ ...res.theme, installed: true });
      toast("Тема сохранена и применена");
    });
  }

  const paletteFields = [
    ["--bg0", "Фон страницы"],
    ["--bg", "Область окна"],
    ["--card", "Карточки"],
    ["--side-bg", "Боковое меню"],
    ["--chat-bg", "Фон чата"],
    ["--fg", "Основной текст"],
    ["--fg2", "Вторичный текст"],
    ["--acc", "Акцент"],
  ];
</script>

{#if view === "editor"}
  <header class="ph ph-row ed-ph">
    <div>
      <h1>{editId ? (editName || "Редактор темы") : (editName && editName !== "Моя тема" ? editName : "Новая тема")}</h1>
      <p class="sub">Тема сохраняется на колонке и сразу применяется на ПК и телефоне.</p>
    </div>
    <div class="actions">
      <button type="button" class="btn sm ghost ed-back-btn" onclick={closeEditor}>
        {@html icon("right")} К каталогу тем
      </button>
    </div>
  </header>

  <div class="ed-grid">
  <section class="sec ed-preview">
    <div class="sec-h">
      <h2>Предпросмотр</h2>
      <p>{editTrial ? "Изменения сразу видны на макете и на самой панели. Другим они не видны, пока не сохраните." : "Изменения видны на макете."}</p>
    </div>
    <div class="sec-b ed-preview-box">
      <div class="ed-preview-bar">
        <div class="seg sm" role="tablist" aria-label="Экран предпросмотра">
          <button type="button" role="tab" aria-selected={editPreviewScreen === "home"} class:on={editPreviewScreen === "home"} onclick={() => (editPreviewScreen = "home")}>Главная</button>
          <button type="button" role="tab" aria-selected={editPreviewScreen === "settings"} class:on={editPreviewScreen === "settings"} onclick={() => (editPreviewScreen = "settings")}>Настройки</button>
          <button type="button" role="tab" aria-selected={editPreviewScreen === "palette"} class:on={editPreviewScreen === "palette"} onclick={() => (editPreviewScreen = "palette")}>Виджеты</button>
        </div>
        <label class="sw ed-trial" for="th-trial"><input id="th-trial" type="checkbox" bind:checked={editTrial}><span class="tr"></span><span>Примерять на панели</span></label>
      </div>
      <div class="ed-preview-stage">
        <ThemePreview theme={liveEditTheme} screen={editPreviewScreen} />
      </div>
    </div>
  </section>

  <div class="ed-form">
  <section class="sec">
    <div class="sec-h"><h2>Основные параметры</h2></div>
    <div class="sec-b">
      <div class="f">
        <label for="th-name">Название</label>
        <input id="th-name" type="text" maxlength="60" bind:value={editName} placeholder="Моя тема">
      </div>
      <div class="f">
        <label for="th-scheme">Базовая схема</label>
        <select id="th-scheme" value={editScheme} onchange={pickScheme}>
          <option value="dark">Тёмная</option>
          <option value="light">Светлая</option>
        </select>
      </div>
      <div class="f">
        <label for="th-radius">Скругление карточек</label>
        <div class="ctl rng">
          <input id="th-radius" type="range" min="4" max="28" step="2" bind:value={editRadius}>
          <span class="val">{editRadius} px</span>
        </div>
      </div>
      <div class="f">
        <label for="th-blur">Эффект стекла</label>
        <div class="ctl rng">
          <input id="th-blur" type="range" min="0" max="28" step="2" bind:value={editBlur}>
          <span class="val">{editBlur ? `${editBlur} px` : "нет"}</span>
        </div>
        <small>Карточки становятся полупрозрачными, фон под ними размывается. Заметнее всего с обоями.</small>
      </div>
    </div>
  </section>

  <section class="sec">
    <div class="sec-h">
      <h2>Палитра цветов</h2>
      <p>Нажмите на цветной кружок, чтобы подобрать оттенок. Или получите всю палитру из одного цвета.</p>
    </div>
    <div class="sec-b ed-palette-wrap">
      <div class="ed-palette-tools">
        <button type="button" class="btn" onclick={() => pickPalette(editColors["--acc"])}>Подобрать по акценту</button>
        <button type="button" class="btn" onclick={randomPalette}>Случайная</button>
        {#if editHasBg && editId}<button type="button" class="btn" disabled={!!busy} onclick={paletteFromWallpaper}>Из обоев</button>{/if}
      </div>
      <div class="color-grid">
        {#each paletteFields as [key, label] (key)}
          <label class="color-card">
            <span class="color-dot-wrap">
              <svg class="color-dot" viewBox="0 0 28 28" aria-hidden="true">
                <circle cx="14" cy="14" r="12.5" fill={editColors[key]} stroke="currentColor" stroke-opacity="0.22" stroke-width="1.5" />
              </svg>
              <input type="color" value={editColors[key]} oninput={(e) => { editColors = { ...editColors, [key]: e.currentTarget.value }; }}>
            </span>
            <span class="color-info">
              <b>{label}</b>
              <code>{editColors[key]}</code>
            </span>
          </label>
        {/each}
      </div>
      {#if poorText.length}
        <p class="note bad ed-poor" role="status">Плохо читается: {poorText.join(", ").toLowerCase()}. Сделайте текст контрастнее.</p>
      {/if}
      <details class="ed-more">
        <summary>Ещё цвета</summary>
        <div class="color-grid">
          {#each EXTRA_COLORS as [key, label] (key)}
            {@const shown = editExtra[key] || autoColor(key, editColors, editScheme)}
            <div class="color-card">
              <label class="color-dot-wrap" aria-label={label}>
                <svg class="color-dot" viewBox="0 0 28 28" aria-hidden="true"><circle cx="14" cy="14" r="12.5" fill={shown} stroke="currentColor" stroke-opacity="0.22" stroke-width="1.5" /></svg>
                <input type="color" value={shown} oninput={(e) => { editExtra = { ...editExtra, [key]: e.currentTarget.value }; }}>
              </label>
              <span class="color-info"><b>{label}</b><code>{editExtra[key] || "сам"}</code></span>
              {#if editExtra[key]}
                <button type="button" class="btn sm ghost" aria-label={`${label}: подбирать самому`} onclick={() => { const { [key]: _, ...rest } = editExtra; editExtra = rest; }}>Сам</button>
              {/if}
            </div>
          {/each}
        </div>
      </details>
    </div>
  </section>

  <ThemeStyle bind:style={editStyle} hasWallpaper={editHasBg && !!editId} blur={editBlur} accent={editColors["--acc"]} page={editColors["--bg0"]} />

  <section class="sec">
    <div class="sec-h">
      <h2>Обои, шрифт, иконки и CSS</h2>
      <p>Всё это попадает в файл темы при экспорте.</p>
    </div>
    <div class="sec-b">
      <div class="f">
        <label for="th-bg-btn">Фоновое изображение</label>
        <span class="ctl ed-bg">
          <input type="file" bind:this={bgInput} accept=".png,.jpg,.jpeg,.webp,.svg,image/*" hidden onchange={onUploadBg}>
          <button id="th-bg-btn" type="button" class="btn" disabled={!editId || !!busy} onclick={() => bgInput.click()}>
            {editHasBg ? "Заменить обои" : "Загрузить обои"}
          </button>
          {#if editHasBg && editId}
            <button type="button" class="btn ghost danger" disabled={!!busy} onclick={() => run("rmbg", async () => { await deleteThemeWallpaper(editId); editHasBg = false; await refreshThemes(); toast("Обои удалены"); })}>Убрать</button>
          {/if}
        </span>
        <small>{editId ? "PNG / JPEG / WebP / SVG до 3 МБ." : "Сначала нажмите «Сохранить и применить», затем можно прикрепить обои."}</small>
      </div>
      <div class="f">
        <label for="th-font">Шрифт темы</label>
        <select id="th-font" bind:value={editFont}>
          <option value="">Стандартный: {DEFAULT_FONT}</option>
          {#each fontOptions(fonts.fonts, editFont) as option (option.value)}<option value={option.value}>{option.label}</option>{/each}
        </select>
        <small>{fonts.active
          ? "Сейчас в разделе «Шрифт» выбран свой вариант, он важнее темы. Чтобы видеть шрифт темы, включите там «Как в теме»."
          : "Готовые шрифты загружаются с Google Fonts, свой файл попадает в тему при экспорте."}</small>
      </div>
      <div class="f">
        <label for="th-icons">Иконки темы</label>
        <select id="th-icons" bind:value={editIcons}>
          <option value="">Стандартные</option>
          {#each iconPacks.packs as pack (pack.id)}<option value={pack.id}>{pack.name}</option>{/each}
        </select>
        <small>{iconPacks.active
          ? "Сейчас в разделе «Иконки» выбран свой вариант, он важнее темы. Чтобы видеть иконки темы, включите там «Как в теме»."
          : "Включаются вместе с темой и попадают в файл при экспорте. Свои наборы добавляются в разделе «Иконки»."}</small>
      </div>
      <div class="f">
        <label for="th-bg-op">Яркость обоев</label>
        <div class="ctl rng">
          <input id="th-bg-op" type="range" min="5" max="100" step="1" bind:value={editBgOpacity}>
          <span class="val">{editBgOpacity}%</span>
        </div>
      </div>
      <div class="f wide">
        <label for="th-css">Дополнительный CSS (опционально)</label>
        <textarea id="th-css" class="code" rows="4" spellcheck="false" bind:value={editCustomCss} placeholder="/* Например: .dashboard .kpi &#123; border-width: 2px; &#125; */"></textarea>
        <small>Внешние @import и http(s) URL запрещены политикой безопасности.</small>
      </div>
      <div class="ed-save-row">
        <button type="button" class="btn primary" disabled={!!busy} onclick={saveEditor}>
          {busy === "save" ? "Сохраняю…" : "Сохранить и применить"}
        </button>
        {#if editId}
          <a class="btn" href={exportThemeUrl(editId, "zip")} download>{@html icon("download")} .zip</a>
          <a class="btn ghost" href={exportThemeUrl(editId, "json")} download>.json</a>
          <button
            type="button"
            class={["btn", confirmDeleteId === editId ? "danger" : "ghost danger"]}
            disabled={!!busy}
            onclick={() => askDelete({ id: editId, name: editOriginal?.name || editName })}
          >
            {confirmDeleteId === editId ? "Точно удалить?" : "Удалить"}
          </button>
        {/if}
      </div>
    </div>
  </section>
  </div>
  </div>
{:else}
  <header class="ph">
    <h1>Темы</h1>
    <p class="sub">Бесплатные темы оформления для панели YaJarvis. Ставятся в одно нажатие.</p>
  </header>

  <section class="sec">
    <div class="sec-h"><h2>Управление</h2></div>
    <div class="sec-b">
      <div class="f">
        <label for="th-refresh">Каталог</label>
        <button id="th-refresh" class="btn even" type="button" disabled={catLoading || !!busy} onclick={() => refreshCatalog(true)}>
          {catLoading ? "Обновляю…" : "Обновить"}
        </button>
        <small>Список официальных тем и репозиториев GitHub с темой <code>yajarvis-theme</code>.</small>
      </div>
      <div class="f">
        <label for="th-file">Тема из файла</label>
        <input type="file" bind:this={fileInput} accept=".json,.css,.zip,application/json,text/css,application/zip" hidden onchange={onImportFile}>
        <button id="th-file" class="btn even" type="button" disabled={!!busy} onclick={() => fileInput.click()}>
          {busy === "import" ? "Импортирую…" : "Выбрать файл"}
        </button>
        <small>Поддерживаются <code>.json</code>, <code>.css</code> и архивы <code>.zip</code> с обоями.</small>
      </div>
      <div class="f">
        <label for="th-new">Своя тема</label>
        <button id="th-new" class="btn even" type="button" onclick={startNewTheme}>Создать тему</button>
        <small>Настройте цвета, скругления, обои и CSS во встроенном редакторе.</small>
      </div>
    </div>
  </section>

  <HomeWidgetsSettings />
  <FontPicker {themeKey} />
  <IconPacks {themeKey} />

  <div class="cat-bar">
    <div class="cat-tools">
      <div class="cat-search">{@html icon("search")}<input type="search" placeholder="Найти тему" aria-label="Найти тему" bind:value={query} bind:this={queryInput}/>{#if query}<button type="button" class="pref-clear" aria-label="Очистить поиск" title="Очистить поиск" onclick={()=>{query="";queryInput?.focus()}}>{@html icon("x")}</button>{/if}</div>
      <select aria-label="Схема" bind:value={schemeFilter}>
        {#each schemes as [id, name] (id)}<option value={id}>{name}</option>{/each}
      </select>
      <select aria-label="Сортировка" bind:value={sort}>
        {#each sorts as [id, name] (id)}<option value={id}>{name}</option>{/each}
      </select>
    </div>
    <div class="seg cat-sources" role="tablist" aria-label="Источник">
      {#each sources as [id, name] (id)}
        <button type="button" role="tab" aria-selected={source === id} class:on={source === id} onclick={() => (source = id)}>
          {name}{#if id === "installed" && installedCount}<small>{installedCount}</small>{/if}
        </button>
      {/each}
    </div>
  </div>

  {#if catError}
    <p class="note bad" role="status">Каталог обновился не полностью: {catError}</p>
  {/if}

  <section class="sec cat-sec">
    <div class="sec-h">
      <h2>{source === "installed" ? "Установленные" : "Темы"}</h2>
      <p>{visibleThemes.length ? `Показано: ${visibleThemes.length}` : "Пусто"}</p>
    </div>
    <div class="sec-b cat-list">
      {#each visibleThemes as theme (theme.id)}
        {@const isActive = activeId === theme.id}
        {@const slides = slidesFor(theme)}
        {@const firstImg = theme.screenshots?.[0] || theme.bg_url || ""}
        <div class="cat-row">
          <div class="th-thumb-wrap">
            <button
              type="button"
              class="cat-ic th-thumb"
              class:installed={isActive}
              onclick={() => openGallery(theme, 0)}
              aria-label={`Скриншоты темы ${theme.name}`}
            >
              {#if firstImg}
                <img src={firstImg} alt="" loading="lazy" />
              {:else}
                <ThemePreview {theme} compact={true} />
              {/if}
            </button>
            <div class="th-hover-pop" role="tooltip">
              <div class="th-hover-stage">
                {#if firstImg}
                  <img src={firstImg} alt="" />
                {:else}
                  <ThemePreview {theme} screen="home" />
                {/if}
              </div>
              <div class="th-hover-cap">
                <b>{theme.name}</b>
                <small>{slides.length} скрин. · нажмите, чтобы листать</small>
              </div>
            </div>
          </div>

          <div class="cat-t">
            <b>
              <button type="button" class="th-name-btn" onclick={() => openGallery(theme, 0)}>{theme.name}</button>
              <span class="cat-badge">{theme.builtin ? "встроенная" : theme.official ? "официальная" : "сообщество"}</span>
              <span class="cat-badge">{theme.scheme === "light" ? "светлая" : "тёмная"}</span>
              {#if theme.icon_pack}<span class="cat-badge">свои иконки</span>{/if}{#if isActive}<span class="cat-badge cat-upd">активна</span>{/if}
            </b>
            <small>{theme.description || "Без описания"}</small>
            <small class="cat-meta">
              {[
                theme.author || "YaJarvis",
                typeof theme.stars === "number" ? `★ ${theme.stars}` : "",
                theme.has_bg ? "обои" : "",
                theme.has_custom_css ? "CSS" : "",
              ].filter(Boolean).join(" · ")}
            </small>
          </div>

          {#if theme.installed}
            <div class="cat-actions">
              {#if !isActive}
                <button class="btn primary" type="button" disabled={!!busy} onclick={() => pickTheme(theme.id)}>
                  {busy === "use:" + theme.id ? "Ставлю…" : "Применить"}
                </button>
              {/if}
              <button class="btn even" type="button" onclick={() => openEditorFor(theme)}>Редактировать</button>
              {#if !theme.builtin}
                <button
                  class={["btn", confirmDeleteId === theme.id ? "danger" : "ghost danger"]}
                  type="button"
                  disabled={!!busy}
                  aria-label={`Удалить тему ${theme.name}`}
                  onclick={() => askDelete(theme)}
                >
                  {busy === "del:" + theme.id ? "Удаляю…" : confirmDeleteId === theme.id ? "Точно удалить?" : "Удалить"}
                </button>
              {/if}
            </div>
          {:else}
            <button class="btn cat-install even" type="button" disabled={!!busy} onclick={() => installTheme(theme)}>
              {busy === "inst:" + theme.id ? "Ставлю…" : "Установить"}
            </button>
          {/if}
        </div>
      {:else}
        <p class="muted">{loading ? "Загружаю каталог…" : query || schemeFilter || source !== "all" ? "Ничего не найдено." : "Каталог пуст."}</p>
      {/each}
    </div>
  </section>
{/if}

<dialog
  class="th-dialog"
  bind:this={galleryDialog}
  onkeydown={onGalleryKeydown}
  onclick={(e) => { if (e.target === galleryDialog) closeGallery(); }}
>
  {#if galleryTheme}
    {@const cur = gallerySlides[galleryIdx] || gallerySlides[0]}
    {@const isActive = activeId === galleryTheme.id}
    <div class="th-modal">
      <div class="th-modal-head">
        <div>
          <h2>{galleryTheme.name}</h2>
          <small>
            {[
              galleryTheme.scheme === "light" ? "светлая" : "тёмная",
              galleryTheme.builtin ? "встроенная" : galleryTheme.official ? "официальная" : "сообщество",
              galleryTheme.author || "YaJarvis",
              typeof galleryTheme.stars === "number" ? `★ ${galleryTheme.stars}` : "",
            ].filter(Boolean).join(" · ")}
          </small>
        </div>
        <button type="button" class="ib" onclick={closeGallery} aria-label="Закрыть">{@html icon("x")}</button>
      </div>

      <div
        class="th-stage"
        role="region"
        aria-label="Скриншоты темы"
        ontouchstart={onStageTouchStart}
        ontouchend={onStageTouchEnd}
      >
        {#if gallerySlides.length > 1}
          <button type="button" class="th-nav prev" onclick={() => stepGallery(-1)} aria-label="Предыдущий скриншот">‹</button>
        {/if}

        <div class="th-slide">
          {#if cur?.kind === "image"}
            <img src={cur.src} alt={cur.label} />
          {:else if cur}
            <ThemePreview theme={galleryTheme} screen={cur.screen} />
          {/if}
        </div>

        {#if gallerySlides.length > 1}
          <button type="button" class="th-nav next" onclick={() => stepGallery(1)} aria-label="Следующий скриншот">›</button>
        {/if}
      </div>

      <div class="th-dots-bar">
        <small>{galleryIdx + 1} / {gallerySlides.length} · {cur?.label || ""}</small>
        <div class="th-dots" role="tablist" aria-label="Выбор скриншота">
          {#each gallerySlides as sl, i (i)}
            <button
              type="button"
              role="tab"
              class="th-dot"
              class:on={i === galleryIdx}
              onclick={() => (galleryIdx = i)}
              aria-label={sl.label}
              aria-selected={i === galleryIdx}
            ></button>
          {/each}
        </div>
      </div>

      {#if galleryTheme.description}
        <p class="th-modal-desc">{galleryTheme.description}</p>
      {/if}

      <div class="th-modal-foot">
        {#if isActive}
          <span class="badge ok">Активна</span>
        {:else if galleryTheme.installed}
          <button type="button" class="btn primary" disabled={!!busy} onclick={() => pickTheme(galleryTheme.id)}>
            {busy === "use:" + galleryTheme.id ? "Применяю…" : "Применить"}
          </button>
        {:else}
          <button type="button" class="btn primary" disabled={!!busy} onclick={() => installTheme(galleryTheme)}>
            {busy === "inst:" + galleryTheme.id ? "Устанавливаю…" : "Установить"}
          </button>
        {/if}
        <button type="button" class="btn" onclick={() => { const t = galleryTheme; closeGallery(); openEditorFor(t); }}>
          В редактор
        </button>
        {#if galleryTheme.installed}
          <a class="btn ghost" href={exportThemeUrl(galleryTheme.id)} download>{@html icon("download")} Экспорт</a>
        {/if}
        {#if galleryTheme.url}
          <a class="btn ghost" href={galleryTheme.url} target="_blank" rel="noopener noreferrer">{@html icon("ext")} GitHub</a>
        {/if}
        {#if galleryTheme.installed && !galleryTheme.builtin}
          <button
            type="button"
            class={["btn", confirmDeleteId === galleryTheme.id ? "danger" : "ghost danger"]}
            disabled={!!busy}
            onclick={() => askDelete(galleryTheme)}
          >
            {confirmDeleteId === galleryTheme.id ? "Точно удалить?" : "Удалить"}
          </button>
        {/if}
      </div>
    </div>
  {/if}
</dialog>

<style>
  /* 1-в-1 стили Catalog.svelte (каталог плагинов) */
  .cat-bar { display: grid; gap: 10px; margin: 0 0 22px; }
  .cat-tools { display: grid; grid-template-columns: minmax(0, 1fr) auto auto; gap: 8px; }
  .cat-tools select { padding: 0 32px 0 12px; text-align: left; text-align-last: left; width: auto; height: var(--pref-h, 34px); min-height: var(--pref-h, 34px); border-radius: var(--pref-r, 8px); font-size: 13.5px; }
  .cat-sources { margin: 0; width: fit-content; max-width: 100%; flex-wrap: wrap; border-radius: var(--pref-r, 8px); }
  .cat-sources button { height: calc(var(--pref-h, 34px) - 6px); min-height: 0; padding: 0 12px; border-radius: calc(var(--pref-r, 8px) - 2px); font-size: 13px; }
  .cat-sources small { margin-left: 6px; color: var(--fg2); }
  .cat-row { display: grid; grid-template-columns: 44px minmax(0, 1fr) auto; align-items: center; gap: 14px; padding: 13px 0; border-top: 1px solid var(--soft-line); border-radius: 0; box-shadow: none; }
  .cat-row:first-child { border-top: 0; }
  .cat-ic { display: grid; place-items: center; width: 44px; height: 34px; padding: 0; border-radius: 9px; border: 1px solid var(--line2); background: var(--raise); overflow: hidden; cursor: pointer; transition: transform .15s, border-color .15s; }
  .cat-ic:hover, .cat-ic:focus-visible { transform: scale(1.06); border-color: var(--acc); }
  .cat-ic.installed { border-color: var(--acc); box-shadow: 0 0 0 2px var(--acc-soft); }
  .cat-ic img { width: 100%; height: 100%; object-fit: cover; display: block; }
  .cat-t { display: grid; gap: 2px; min-width: 0; }
  .cat-t b { font-size: 14px; font-weight: 620; display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .th-name-btn { border: 0; padding: 0; background: none; color: inherit; font: inherit; cursor: pointer; text-align: left; }
  .th-name-btn:hover { color: var(--acc-ink); }
  .cat-t small { font-size: 12.5px; line-height: 1.45; color: var(--fg2); }
  .cat-t .cat-meta { font-size: 12px; color: var(--fg3); }
  .cat-badge { font-size: 11px; font-weight: 550; color: var(--fg3); border: 1px solid var(--line2); border-radius: 999px; padding: 0 7px; }
  .cat-upd { color: var(--acc-ink); border-color: var(--acc); background: var(--acc-soft); }
  .cat-actions { display: flex; gap: 8px; flex-wrap: wrap; justify-content: flex-end; }
  .cat-row .btn { min-width: 112px; min-height: var(--pref-h, 34px); border-radius: var(--pref-r, 8px); font-size: 13.5px; justify-content: center; }
  .cat-install:hover:not(:disabled) { border-color: var(--acc); color: var(--acc-ink); }

  /* Всплывающее превью при наведении на миниатюру */
  .th-thumb-wrap { position: relative; }
  .th-hover-pop {
    display: none; position: absolute; left: calc(100% + 12px); top: 50%; transform: translateY(-50%);
    z-index: 60; width: 280px; padding: 8px; border-radius: 14px; background: var(--card);
    border: 1px solid var(--line2); box-shadow: 0 18px 44px rgb(0 0 0 / .36);
    pointer-events: none;
  }
  @media (hover: hover) and (min-width: 720px) {
    .th-thumb-wrap:hover .th-hover-pop,
    .th-thumb-wrap:focus-within .th-hover-pop { display: grid; gap: 6px; }
  }
  .th-hover-stage { width: 100%; aspect-ratio: 16 / 9.3; border-radius: 10px; overflow: hidden; border: 1px solid var(--soft-line); background: var(--bg0); }
  .th-hover-stage img { width: 100%; height: 100%; object-fit: cover; display: block; }
  .th-hover-cap { display: flex; align-items: baseline; justify-content: space-between; gap: 8px; padding: 0 2px; }
  .th-hover-cap b { font-size: 12.5px; color: var(--fg); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .th-hover-cap small { font-size: 11px; color: var(--fg2); white-space: nowrap; }

  /* Редактор темы */
  :global(#view.pinned-page) .ed-ph h1 { display: block; }
  .ed-back-btn { white-space: nowrap; }
  .ed-back-btn :global(.ic) { width: 14px; height: 14px; transform: rotate(180deg); }
  /* Макет рядом с настройками: цвет меняется на виду, без прокрутки туда и обратно. */
  .ed-grid, .ed-form { min-width: 0; }
  @container (min-width: 860px) {
    .ed-grid { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 44%); gap: 0 28px; align-items: start; }
    .ed-form { grid-column: 1; grid-row: 1; }
    .ed-preview { grid-column: 2; grid-row: 1; position: sticky; top: 12px; }
  }
  .ed-preview-box { padding: 14px 16px !important; display: grid; gap: 10px; }
  .ed-preview-bar { display: flex; align-items: center; justify-content: space-between; gap: 10px; flex-wrap: wrap; border: 0 !important; padding: 0 !important; }
  .ed-trial { font-size: 13px; }
  .ed-palette-tools { display: flex; flex-wrap: wrap; gap: 8px; margin-bottom: 12px; border: 0 !important; padding: 0 !important; }
  .ed-more { border: 0 !important; padding: 12px 0 0 !important; }
  .ed-more summary { cursor: pointer; font-size: 13.5px; font-weight: 600; color: var(--fg2); margin-bottom: 10px; }
  .ed-more .color-card { cursor: default; }
  .ed-more .color-info { flex: 1; }
  .ed-preview-stage { border: 1px solid var(--soft-line) !important; border-radius: 14px; overflow: hidden; padding: 0 !important; }
  .ed-palette-wrap { padding: 14px 16px !important; }
  .color-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 10px; border: 0 !important; padding: 0 !important; }
  .color-card {
    display: flex; align-items: center; gap: 12px; padding: 10px 12px;
    border-radius: 12px; border: 1px solid var(--soft-line); background: color-mix(in srgb, var(--fg) 4%, var(--card));
    cursor: pointer; transition: border-color .15s, background .15s; min-width: 0;
  }
  .color-card:hover { border-color: var(--acc); background: var(--raise); }
  .color-dot-wrap { position: relative; width: 30px; height: 30px; flex: none; display: grid; place-items: center; }
  .color-dot { width: 30px; height: 30px; display: block; color: var(--fg); }
  .color-dot-wrap input[type="color"] { position: absolute; inset: 0; opacity: 0; width: 100%; height: 100%; cursor: pointer; border: 0; padding: 0; }
  .color-info { display: grid; gap: 1px; min-width: 0; }
  .color-info b { font-size: 13px; font-weight: 600; color: var(--fg); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .ed-poor { margin: 12px 0 0; }
  .color-info code { font-size: 11.5px; color: var(--fg2); text-transform: uppercase; }
  .ed-save-row { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; padding-block: 14px !important; }

  /* Модальная карточка темы и свайп-галерея */
  .th-dialog {
    width: min(94vw, 680px); max-height: 92dvh; margin: auto; padding: 0;
    border: 1px solid var(--line2); border-radius: 20px; background: var(--card); color: var(--fg);
    box-shadow: 0 28px 90px rgb(0 0 0 / .45); overflow: auto;
  }
  .th-dialog::backdrop { background: rgb(8 10 16 / .65); backdrop-filter: blur(6px); }
  .th-modal { display: grid; gap: 14px; padding: 18px 20px 20px; }
  .th-modal-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 12px; }
  .th-modal-head h2 { margin: 0; font-size: 18px; }
  .th-modal-head small { display: block; margin-top: 2px; font-size: 12.5px; color: var(--fg2); }
  .th-stage {
    position: relative; display: grid; place-items: center;
    border-radius: 14px; overflow: hidden; border: 1px solid var(--soft-line);
    background: var(--bg0); touch-action: pan-y; user-select: none;
  }
  .th-slide { width: 100%; aspect-ratio: 16 / 9.3; display: grid; place-items: center; overflow: hidden; }
  .th-slide img { width: 100%; height: 100%; object-fit: contain; display: block; }
  .th-nav {
    position: absolute; top: 50%; transform: translateY(-50%); z-index: 2;
    width: 36px; height: 36px; border-radius: 999px; border: 1px solid var(--soft-line);
    background: color-mix(in srgb, var(--card) 82%, transparent); color: var(--fg);
    font-size: 22px; line-height: 1; display: grid; place-items: center; cursor: pointer;
    backdrop-filter: blur(8px); transition: background .15s, border-color .15s;
  }
  .th-nav:hover { background: var(--card); border-color: var(--acc); color: var(--acc-ink); }
  .th-nav.prev { left: 10px; }
  .th-nav.next { right: 10px; }
  .th-dots-bar { display: flex; align-items: center; justify-content: space-between; gap: 12px; flex-wrap: wrap; }
  .th-dots-bar small { font-size: 12.5px; color: var(--fg2); }
  .th-dots { display: flex; align-items: center; gap: 6px; }
  .th-dot { width: 8px; height: 8px; padding: 0; border-radius: 999px; border: 0; background: var(--line3); cursor: pointer; transition: width .16s, background .16s; }
  .th-dot.on { width: 22px; background: var(--acc); }
  .th-modal-desc { margin: 0; font-size: 13.5px; line-height: 1.5; color: var(--fg2); }
  .th-modal-foot { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; padding-top: 6px; border-top: 1px solid var(--soft-line); }

  @media (min-width: 861px) {
    :global(#view.pinned-page) .cat-bar { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 12px; margin-bottom: 24px; }
    :global(#view.pinned-page) .cat-tools { flex: 1 1 400px; max-width: 660px; }
    :global(#view.pinned-page) .cat-row { padding: 15px 0; }
  }
  @media (max-width: 560px) {
    .ed-ph .ed-back-btn { margin-left: -13px; }
    .ed-form .ctl > .btn { flex: 1; }
    .cat-tools { grid-template-columns: repeat(2, minmax(0, 1fr)); }
    .cat-sources { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); width: 100%; }
    .cat-sources button { height: 40px; padding: 0 6px; white-space: nowrap; }
    .cat-search { grid-column: 1 / -1; }
    .cat-tools select { width: 100%; height: 42px; padding: 0 28px 0 10px; font-weight: 500; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
    .cat-row { grid-template-columns: 44px minmax(0, 1fr); }
    .cat-row .btn, .cat-actions { grid-column: 2; justify-self: start; justify-content: flex-start; }
    .color-grid { grid-template-columns: 1fr; }
    .th-dialog {
      width: 100%; max-width: none; max-height: 92dvh;
      margin: auto 0 0; border-radius: 24px 24px 0 0; border-bottom: 0;
    }
    .th-modal { padding: 16px 14px calc(18px + env(safe-area-inset-bottom)); gap: 12px; }
    .th-modal-foot { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); align-items: stretch; gap: 8px; }
    .th-modal-foot > :first-child { grid-column: 1 / -1; }
    .th-modal-foot > :nth-child(even):last-child { grid-column: 1 / -1; }
    .th-modal-foot .btn, .th-modal-foot .badge { width: 100%; min-height: 42px; white-space: nowrap; justify-content: center; text-align: center; }
  }
</style>
