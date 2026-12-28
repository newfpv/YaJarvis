<script>
  import { onMount } from "svelte";
  import { api, icon, TELEGRAM_URL, toast } from "#helpers/core.js";
  import { QUESTION, trackDraft } from "#helpers/drafts.js";
  import { COLS, MAX_H, clamp, resizeBox, shrinkNeighbours } from "#helpers/homeGrid.js";
  import { PL, plCatalog, plHasUpdate } from "#state/plugins.js";
  import { getPanel } from "#state/panelContext.js";
  import { household } from "#state/house.js";
  import { loadHomeWidgetsMeta, saveHomeLayout } from "#state/panelTheme.js";
  import { S, speaker } from "#state/panelState.js";
  import HomeChat from "./HomeChat/HomeChat.svelte";
  import HomeLogs from "./HomeLogs/HomeLogs.svelte";
  import HomeMetrics from "./HomeMetrics/HomeMetrics.svelte";
  import { readOverview } from "./HomeOverview/overview.js";
  import HomePlayer from "./HomePlayer/HomePlayer.svelte";
  import HomeSchedule from "./HomeSchedule.svelte";
  import ClockWidget from "./HomeWidgets/ClockWidget.svelte";
  import NotesWidget from "./HomeWidgets/NotesWidget.svelte";
  import PluginWidget from "./HomeWidgets/PluginWidget.svelte";
  import SmartHomeWidget from "./HomeWidgets/SmartHomeWidget.svelte";
  import WeatherWidget from "./HomeWidgets/WeatherWidget.svelte";

  const ROW_PX = 64;
  const MAX_ROW = 120;

  const BUILTIN_WIDGETS = [
    { id: "metrics", title: "Метрики колонки", defaultW: 12, defaultH: 2 },
    { id: "chat", title: "Чат с ассистентом", defaultW: 8, defaultH: 7 },
    { id: "player", title: "Плеер", defaultW: 4, defaultH: 4 },
    { id: "schedule", title: "Расписание", defaultW: 4, defaultH: 3 },
    { id: "logs", title: "Журнал", defaultW: 12, defaultH: 3 },
    { id: "clock", title: "Часы", defaultW: 4, defaultH: 3 },
    { id: "weather", title: "Погода", defaultW: 4, defaultH: 4 },
    { id: "smart_home", title: "Умный дом", defaultW: 6, defaultH: 4 },
    { id: "notes", title: "Заметки", defaultW: 6, defaultH: 4 },
  ];

  const DEFAULT_PLACEMENTS = [
    { id: "metrics", kind: "builtin", enabled: true, size: "full", col: 1, row: 1, w: 12, h: 2 },
    { id: "chat", kind: "builtin", enabled: true, size: "lg", col: 1, row: 3, w: 8, h: 7 },
    { id: "player", kind: "builtin", enabled: true, size: "sm", col: 9, row: 3, w: 4, h: 4 },
    { id: "schedule", kind: "builtin", enabled: true, size: "sm", col: 9, row: 7, w: 4, h: 3 },
    { id: "logs", kind: "builtin", enabled: true, size: "full", col: 1, row: 10, w: 12, h: 3 },
  ];

  const DEFAULT_MOBILE_PLACEMENTS = [
    { id: "player", kind: "builtin", enabled: true, size: "full", col: 1, row: 1, w: 12, h: 4 },
    { id: "schedule", kind: "builtin", enabled: true, size: "full", col: 1, row: 5, w: 12, h: 3 },
    { id: "chat", kind: "builtin", enabled: true, size: "full", col: 1, row: 8, w: 12, h: 6 },
    { id: "logs", kind: "builtin", enabled: true, size: "full", col: 1, row: 14, w: 12, h: 3 },
    { id: "metrics", kind: "builtin", enabled: true, size: "full", col: 1, row: 17, w: 12, h: 4 },
  ];

  const SIZE_TO_W = { sm: 4, md: 6, lg: 8, full: 12 };
  const HEIGHT_TO_H = { sm: 3, md: 5, lg: 7, xl: 9 };
  const MOBILE_H_ORDER = [2, 3, 4, 5, 7];
  const MOBILE_H_LABELS = { 2: "S", 3: "M", 4: "L", 5: "XL", 7: "XXL" };
  // Высоты слота на телефоне в режиме правки (см. .is-mobile-grid .hw-slot.is-editing).
  const MOBILE_H_PX = { 2: 249, 3: 324, 4: 399, 5: 484, 7: 604 };
  const mobileHLabel = (h) => MOBILE_H_LABELS[h] || (h <= 2 ? "S" : h <= 3 ? "M" : h <= 4 ? "L" : h <= 6 ? "XL" : "XXL");
  const snapMobileH = (px) => MOBILE_H_ORDER.reduce((best, h) =>
    Math.abs(MOBILE_H_PX[h] - px) < Math.abs(MOBILE_H_PX[best] - px) ? h : best);

  const wToSize = (w) => (w <= 4 ? "sm" : w <= 6 ? "md" : w <= 9 ? "lg" : "full");
  const defaultDims = (w) => {
    const def = BUILTIN_WIDGETS.find((b) => b.id === w.id);
    return {
      w: clamp(Number(w.w) || SIZE_TO_W[w.size] || def?.defaultW || 6, 3, COLS),
      h: clamp(Number(w.h) || HEIGHT_TO_H[w.height] || def?.defaultH || 4, 2, MAX_H),
    };
  };

  function overlaps(a, b) {
    return a.col < b.col + b.w && a.col + a.w > b.col && a.row < b.row + b.h && a.row + a.h > b.row;
  }

  function findFreeSpot(placed, w, h, startRow = 1) {
    for (let r = Math.max(1, startRow); r <= MAX_ROW; r++) {
      for (let c = 1; c <= COLS - w + 1; c++) {
        const cand = { col: c, row: r, w, h };
        if (!placed.some((p) => overlaps(p, cand))) return { col: c, row: r };
      }
    }
    const maxR = placed.reduce((m, p) => Math.max(m, p.row + p.h), 1);
    return { col: 1, row: clamp(maxR, 1, MAX_ROW) };
  }

  function normalizePlacements(raw) {
    const out = [];
    for (const item of raw || []) {
      const dims = defaultDims(item);
      let col = Number(item.col) || 0;
      let row = Number(item.row) || 0;
      if (col >= 1 && row >= 1) {
        col = clamp(col, 1, COLS - dims.w + 1);
        row = clamp(row, 1, MAX_ROW);
      } else {
        const spot = findFreeSpot(out, dims.w, dims.h);
        col = spot.col;
        row = spot.row;
      }
      out.push({ ...item, col, row, w: dims.w, h: dims.h, size: wToSize(dims.w) });
    }
    return resolveCollisions(out, null);
  }

  function resolveCollisions(list, anchorId) {
    const items = list.map((x) => ({ ...x }));
    const anchor = anchorId ? items.find((x) => x.id === anchorId) : null;
    // Сначала сдвигаем тех, кто пересекается с перетащенным виджетом
    for (let pass = 0; pass < 16; pass++) {
      let moved = false;
      if (anchor) {
        for (const other of items) {
          if (other.id === anchor.id) continue;
          if (overlaps(anchor, other)) {
            other.row = clamp(anchor.row + anchor.h, 1, MAX_ROW);
            moved = true;
          }
        }
      }
      items.sort((a, b) => (a.row - b.row) || (a.col - b.col));
      for (let i = 0; i < items.length; i++) {
        for (let j = i + 1; j < items.length; j++) {
          if (overlaps(items[i], items[j])) {
            const mover = items[j].id === anchorId ? items[i] : items[j];
            const blocker = mover === items[j] ? items[i] : items[j];
            mover.row = clamp(blocker.row + blocker.h, 1, MAX_ROW);
            moved = true;
          }
        }
      }
      if (!moved) break;
    }
    // Сохраняем стабильный порядок по строкам/колонкам
    return items.sort((a, b) => (a.row - b.row) || (a.col - b.col));
  }

  function reflowColumns(list, cols) {
    const span = cols === 2 ? 6 : cols === 3 ? 4 : 0;
    if (!span) return normalizePlacements(DEFAULT_PLACEMENTS.filter((d) => list.some((x) => x.id === d.id))
      .concat(list.filter((x) => !DEFAULT_PLACEMENTS.some((d) => d.id === x.id)).map((x) => ({ ...x, col: 0, row: 0 }))));
    const placed = [];
    for (const item of list) {
      const w = item.id === "metrics" ? 12 : span;
      const h = defaultDims(item).h;
      const spot = findFreeSpot(placed, w, h);
      placed.push({ ...item, col: spot.col, row: spot.row, w, h, size: wToSize(w) });
    }
    return placed;
  }

  const star = "yajarvis.star.dismissed";
  const telegram = "yajarvis.telegram.dismissed";
  let invitation = $state("");
  function readInvitation() {
    try {
      if (!localStorage.getItem(star)) return "github";
      if (!localStorage.getItem(telegram) && Date.now() - Number(localStorage.getItem(star+"_at")) >= 86400000) return "telegram";
    } catch {}
    return "";
  }
  function dismiss() {
    try {
      if (invitation === "github") localStorage.setItem(star+"_at",String(Date.now()));
      localStorage.setItem(invitation === "github" ? star : telegram, "1");
    } catch {}
    invitation = "";
  }
  onMount(() => {
    invitation = readInvitation();
    const id = setInterval(() => { if (!invitation && readInvitation() === "telegram") invitation="telegram"; },60000);
    return () => clearInterval(id);
  });

  const seenUpdates = "yajarvis.updates.dismissed";
  let updates = $state.raw(null);
  let updateKey = $derived(updates ? [updates.core, ...updates.official, ...updates.community].map(u => u?.key || u).filter(Boolean).join(",") : "");
  let dismissedUpdates = $state("");
  let showUpdates = $derived(!!updateKey && updateKey !== dismissedUpdates);
  async function loadUpdates() {
    try { dismissedUpdates = localStorage.getItem(seenUpdates) || ""; } catch {}
    try {
      const core = await api("GET", "/api/update");
      if (!core?.check) return;
      PL.data = await api("GET", "/api/plugins");
      await Promise.all([plCatalog(false, "official"), plCatalog(false, "community")]);
      const fresh = (PL.data?.installed || []).filter(p => plHasUpdate(p)).map(p => ({
        name: p.name || p.id, official: !!p.official, key: `${p.id}@${p.version}`,
      }));
      updates = {
        core: core.available && core.latest ? { key: "core@" + core.latest, version: core.latest } : null,
        official: fresh.filter(p => p.official),
        community: fresh.filter(p => !p.official),
      };
    } catch { /* ignore */ }
  }
  function dismissUpdates() {
    try { localStorage.setItem(seenUpdates, updateKey); } catch {}
    dismissedUpdates = updateKey;
  }
  function names(list) {
    return list.length > 2 ? `${list[0].name}, ${list[1].name} и ещё ${list.length - 2}` : list.map(p => p.name).join(", ");
  }
  onMount(() => { void loadUpdates(); });

  const { poll, onPoll } = getPanel();
  let overview = $state.raw(readOverview(S));
  let chat = $state();
  let metrics = $state();
  let logs = $state();
  let schedule = $state();
  let weatherRef = $state();
  let smartHomeRef = $state();
  let notesRef = $state();

  // Настройка главной страницы и виджетов (независимые раскладки для ПК и телефона)
  let isMobileViewport = $state(false);
  let editing = $state(false);
  let editTarget = $state("desktop"); // "desktop" | "mobile"
  let savingLayout = $state(false);
  let pluginWidgets = $state.raw([]);
  let draftColumns = $state(0);
  let draftDesktopWidgets = $state([]);
  let draftMobileWidgets = $state([]);
  let desktopDirty = $state(false);
  let mobileDirty = $state(false);
  let gridEl = $state();

  // Pointer-based перетаскивание и ресайз (ПК: 12-колоночная сетка + ghost; Телефон: touch drag-reorder + live height bar)
  let pointerOp = $state.raw(null);
  let ghost = $state.raw(null);
  let mobDrag = $state.raw(null); // { id, fromIdx, overIdx }
  let mobResize = $state.raw(null); // { id, startY, startH }

  let savedHome = $derived($speaker?.panel?.home || { columns: 0, widgets: [], mobile_widgets: [] });
  let activeMobileMode = $derived(editing ? editTarget === "mobile" : isMobileViewport);
  let currentSavedWidgets = $derived(isMobileViewport ? (savedHome.mobile_widgets || []) : (savedHome.widgets || []));
  let isCustomLayout = $derived(editing || (Array.isArray(currentSavedWidgets) && currentSavedWidgets.length > 0));
  let draftWidgets = $derived(editTarget === "mobile" ? draftMobileWidgets : draftDesktopWidgets);
  let activeWidgets = $derived(
    editing
      ? draftWidgets
      : normalizePlacements(currentSavedWidgets.filter((w) => w.enabled !== false))
  );

  function setDraftWidgets(next) {
    if (editTarget === "mobile") {
      draftMobileWidgets = next;
      mobileDirty = true;
    } else {
      draftDesktopWidgets = next;
      desktopDirty = true;
    }
  }

  // Кол-во строк для фоновой сетки-разметки в режиме редактирования (всегда +3 пустых ряда снизу)
  let guideRows = $derived.by(() => {
    let maxBottom = 10;
    for (const w of draftWidgets) maxBottom = Math.max(maxBottom, (w.row || 1) + (w.h || 3) - 1);
    if (ghost) maxBottom = Math.max(maxBottom, ghost.row + ghost.h - 1);
    return clamp(maxBottom + 3, 12, MAX_ROW);
  });

  async function loadPluginWidgets() {
    try {
      const res = await loadHomeWidgetsMeta();
      pluginWidgets = res.plugin_widgets || [];
    } catch { /* ignore */ }
  }

  onMount(() => {
    const mq = matchMedia("(max-width: 860px)");
    const syncMq = () => {
      isMobileViewport = mq.matches;
      if (isMobileViewport && editing) editTarget = "mobile";
    };
    syncMq();
    mq.addEventListener("change", syncMq);
    void loadPluginWidgets();
    const stopPoll = onPoll(() => {
      overview = readOverview(S);
      chat?.refresh();
      metrics?.refresh();
      logs?.refresh();
      schedule?.refresh();
      weatherRef?.refresh();
      smartHomeRef?.refresh();
      notesRef?.refresh();
    });
    return () => {
      mq.removeEventListener("change", syncMq);
      stopPoll();
    };
  });

  function startEdit() {
    editTarget = isMobileViewport ? "mobile" : "desktop";
    draftColumns = Number(savedHome.columns || 0);
    draftDesktopWidgets = normalizePlacements(savedHome.widgets?.length ? savedHome.widgets : DEFAULT_PLACEMENTS);
    draftMobileWidgets = normalizePlacements(savedHome.mobile_widgets?.length ? savedHome.mobile_widgets : DEFAULT_MOBILE_PLACEMENTS);
    desktopDirty = false;
    mobileDirty = false;
    pointerOp = null;
    ghost = null;
    editing = true;
    void loadPluginWidgets();
  }

  const layoutChanged = () => editing && (desktopDirty || mobileDirty);
  onMount(() => trackDraft(layoutChanged));

  function cancelEdit() {
    if (layoutChanged() && !confirm(QUESTION)) return;
    editing = false;
    pointerOp = null;
    ghost = null;
    mobDrag = null;
    mobResize = null;
  }

  function serializePlacements(list, forMobile) {
    return list.map((w, idx) => ({
      ...w,
      size: forMobile ? "full" : wToSize(w.w || 6),
      col: forMobile ? 1 : clamp(w.col || 1, 1, COLS),
      row: forMobile ? idx + 1 : clamp(w.row || 1, 1, MAX_ROW),
      w: forMobile ? 12 : clamp(w.w || 6, 3, COLS),
      h: clamp(w.h || 4, 2, MAX_H),
    }));
  }

  async function saveEdit() {
    savingLayout = true;
    try {
      const saveDesktop = desktopDirty || editTarget === "desktop";
      const saveMobile = mobileDirty || editTarget === "mobile";
      const nextDesktop = saveDesktop
        ? serializePlacements(draftDesktopWidgets, false)
        : (savedHome.widgets || []);
      const nextMobile = saveMobile
        ? serializePlacements(draftMobileWidgets, true)
        : (savedHome.mobile_widgets || []);
      const nextCols = saveDesktop ? draftColumns : Number(savedHome.columns || 0);
      await saveHomeLayout({
        columns: nextCols,
        widgets: nextDesktop,
        mobile_widgets: nextMobile,
      });
      editing = false;
      pointerOp = null;
      ghost = null;
      const msg = saveDesktop && saveMobile
        ? "Раскладки для ПК и телефона сохранены"
        : saveMobile
          ? "Раскладка для телефона сохранена"
          : "Раскладка для ПК сохранена";
      toast(msg);
    } catch (e) {
      toast(e.message, true);
    } finally {
      savingLayout = false;
    }
  }

  // Сброс стирает раскладку насовсем, поэтому просим нажать дважды.
  let confirmReset = $state(false);
  let confirmTimer;
  $effect(() => {
    void editTarget;
    void editing;
    confirmReset = false;
  });

  async function resetLayout() {
    clearTimeout(confirmTimer);
    if (!confirmReset) {
      confirmReset = true;
      confirmTimer = setTimeout(() => { confirmReset = false; }, 4000);
      return;
    }
    confirmReset = false;
    savingLayout = true;
    try {
      const payload = editTarget === "mobile"
        ? { columns: Number(savedHome.columns || 0), widgets: savedHome.widgets || [], mobile_widgets: [] }
        : { columns: 0, widgets: [], mobile_widgets: savedHome.mobile_widgets || [] };
      await saveHomeLayout(payload);
      editing = false;
      pointerOp = null;
      ghost = null;
      toast(editTarget === "mobile" ? "Сброшена раскладка телефона" : "Сброшена раскладка ПК");
    } catch (e) {
      toast(e.message, true);
    } finally {
      savingLayout = false;
    }
  }

  function applyColumnsPreset(cols) {
    draftColumns = cols;
    setDraftWidgets(reflowColumns(draftWidgets, cols));
  }

  function gridMetrics() {
    if (!gridEl) return { colStep: 90, rowStep: ROW_PX + 14 };
    const cs = getComputedStyle(gridEl);
    const gapX = parseFloat(cs.columnGap) || 14;
    const gapY = parseFloat(cs.rowGap) || 14;
    const rect = gridEl.getBoundingClientRect();
    const colW = (rect.width - gapX * (COLS - 1)) / COLS;
    return { colStep: Math.max(colW + gapX, 20), rowStep: ROW_PX + gapY };
  }

  // Тянуть можно за любую сторону и угол; остальное значение mode — "drag".
  const SIDES = ["n", "e", "s", "w", "ne", "se", "sw", "nw"];

  function beginPointerOp(e, w, mode) {
    if (!editing || e.button !== 0) return;
    if (mode === "drag" && activeMobileMode) return;
    if (mode === "drag" && e.target?.closest?.(".hw-bar-btns button, .hw-rs")) return;
    e.preventDefault();
    e.stopPropagation();
    const { colStep, rowStep } = gridMetrics();
    pointerOp = {
      mode,
      id: w.id,
      startX: e.clientX,
      startY: e.clientY + scrollY,
      origCol: w.col,
      origRow: w.row,
      origW: w.w,
      origH: w.h,
      colStep,
      rowStep,
      // Ниже остальных виджетов уносить некуда: иначе страница листалась бы без конца.
      lastRow: draftWidgets.reduce((row, x) => (x.id === w.id ? row : Math.max(row, x.row + x.h)), 1) + 2,
      moved: false,
    };
    ghost = { id: w.id, col: w.col, row: w.row, w: w.w, h: w.h };
    try { e.currentTarget.setPointerCapture(e.pointerId); } catch { /* ignore */ }
  }

  let pointer = { clientX: 0, clientY: 0 };
  let scrollFrame = 0;

  // У верхнего и нижнего края окна страница листается сама: иначе виджет не донести до низа длинной раскладки.
  function edgeScroll() {
    scrollFrame = 0;
    if (!pointerOp?.moved && !mobDrag) return;
    // На телефоне низ окна закрывает меню.
    const top = 70;
    const bottom = innerHeight - (isMobileViewport ? 130 : 70);
    const speed = pointer.clientY < top ? pointer.clientY - top : Math.max(0, pointer.clientY - bottom);
    if (!speed) return;
    const before = scrollY;
    scrollBy(0, speed / 5);
    if (scrollY === before) return;
    if (mobDrag) moveMobDrag(pointer);
    else onPointerMove(pointer);
  }

  function onPointerMove(e) {
    const op = pointerOp;
    if (!op || !ghost) return;
    pointer = { clientX: e.clientX, clientY: e.clientY };
    scrollFrame ||= requestAnimationFrame(edgeScroll);
    const dx = e.clientX - op.startX;
    const dy = e.clientY + scrollY - op.startY;
    if (!op.moved && Math.hypot(dx, dy) < 4) return;
    op.moved = true;

    const dCols = Math.round(dx / op.colStep);
    const dRows = Math.round(dy / op.rowStep);

    const box = { col: op.origCol, row: op.origRow, w: op.origW, h: op.origH };
    const next = op.mode === "drag"
      ? { ...box, col: clamp(op.origCol + dCols, 1, COLS - op.origW + 1), row: clamp(op.origRow + dRows, 1, op.lastRow) }
      : resizeBox(box, op.mode, dCols, dRows);
    if (next.col !== ghost.col || next.row !== ghost.row || next.w !== ghost.w || next.h !== ghost.h) {
      ghost = { id: op.id, ...next };
    }
  }

  function endPointerOp(e) {
    const op = pointerOp;
    const g = ghost;
    try { e?.currentTarget?.releasePointerCapture?.(e.pointerId); } catch { /* ignore */ }
    pointerOp = null;
    ghost = null;
    if (!op || !g || !op.moved) return;

    let updated = draftWidgets.map((w) =>
      w.id === op.id ? { ...w, col: g.col, row: g.row, w: g.w, h: g.h, size: wToSize(g.w) } : w
    );
    if (op.mode !== "drag") {
      const before = { col: op.origCol, row: op.origRow, w: op.origW, h: op.origH };
      updated = shrinkNeighbours(updated, op.id, before, g).map((w) => ({ ...w, size: wToSize(w.w) }));
    }
    setDraftWidgets(resolveCollisions(updated, op.id));
  }

  // Esc бросает начатое перетаскивание, а без него закрывает редактор.
  function onEditKeydown(e) {
    if (e.key !== "Escape" || !editing || savingLayout) return;
    e.preventDefault();
    if (pointerOp || mobDrag || mobResize) {
      pointerOp = null;
      ghost = null;
      mobDrag = null;
      mobResize = null;
    } else cancelEdit();
  }

  function startMobDrag(e, w, idx) {
    if (!editing || !activeMobileMode) return;
    if (e.pointerType === "mouse" && e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    mobDrag = { id: w.id, fromIdx: idx, overIdx: idx };
    try { e.currentTarget.setPointerCapture(e.pointerId); } catch { /* ignore */ }
  }

  function moveMobDrag(e) {
    const md = mobDrag;
    if (!md || !gridEl) return;
    pointer = { clientX: e.clientX, clientY: e.clientY };
    scrollFrame ||= requestAnimationFrame(edgeScroll);
    const slots = [...gridEl.querySelectorAll(".hw-slot[data-hw-idx]")];
    if (!slots.length) return;
    let target = md.overIdx;
    for (let i = 0; i < slots.length; i++) {
      const rect = slots[i].getBoundingClientRect();
      if (e.clientY < rect.top + rect.height / 2) {
        target = i;
        break;
      }
      target = i;
    }
    if (target !== md.overIdx) {
      mobDrag = { ...md, overIdx: target };
    }
  }

  function endMobDrag(e) {
    const md = mobDrag;
    try { e?.currentTarget?.releasePointerCapture?.(e.pointerId); } catch { /* ignore */ }
    mobDrag = null;
    if (!md || md.fromIdx === md.overIdx) return;
    const copy = [...draftWidgets];
    const [moved] = copy.splice(md.fromIdx, 1);
    if (!moved) return;
    copy.splice(md.overIdx, 0, moved);
    setDraftWidgets(copy);
  }

  function startMobResize(e, w) {
    if (!editing || !activeMobileMode) return;
    if (e.pointerType === "mouse" && e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    const slot = e.currentTarget.closest(".hw-slot");
    const startH = slot ? slot.getBoundingClientRect().height : (MOBILE_H_PX[w.h] || 220);
    mobResize = { id: w.id, startY: e.clientY, startH };
    try { e.currentTarget.setPointerCapture(e.pointerId); } catch { /* ignore */ }
  }

  function moveMobResize(e) {
    const mr = mobResize;
    if (!mr) return;
    const nextH = snapMobileH(mr.startH + (e.clientY - mr.startY));
    const idx = draftWidgets.findIndex((w) => w.id === mr.id);
    if (idx >= 0 && draftWidgets[idx].h !== nextH) {
      setDraftWidgets(draftWidgets.map((w, i) => (i === idx ? { ...w, h: nextH } : w)));
    }
  }

  function endMobResize(e) {
    try { e?.currentTarget?.releasePointerCapture?.(e.pointerId); } catch { /* ignore */ }
    mobResize = null;
  }

  function moveWidgetOrder(idx, delta) {
    const next = idx + delta;
    if (next < 0 || next >= draftWidgets.length) return;
    const copy = [...draftWidgets];
    if (activeMobileMode) {
      [copy[idx], copy[next]] = [copy[next], copy[idx]];
      setDraftWidgets(copy);
      return;
    }
    const a = copy[idx];
    const b = copy[next];
    copy[idx] = { ...b, col: a.col, row: a.row };
    copy[next] = { ...a, col: b.col, row: b.row };
    setDraftWidgets(resolveCollisions(copy, a.id));
  }

  function cycleMobileHeight(idx) {
    const cur = draftWidgets[idx];
    const pos = MOBILE_H_ORDER.indexOf(cur.h);
    const nextH = MOBILE_H_ORDER[(pos + 1) % MOBILE_H_ORDER.length];
    const updated = draftWidgets.map((w, i) => (i === idx ? { ...w, h: nextH } : w));
    setDraftWidgets(activeMobileMode ? updated : resolveCollisions(updated, cur.id));
  }

  // Вид обложки хранится в настройках самого виджета, поэтому у ПК и телефона он свой.
  const coverOf = (w) => (w.config?.cover === "full" ? "full" : "card");
  function toggleCover(idx) {
    setDraftWidgets(draftWidgets.map((w, i) => (i === idx
      ? { ...w, config: { ...w.config, cover: coverOf(w) === "full" ? "card" : "full" } } : w)));
  }

  function removeWidget(idx) {
    setDraftWidgets(draftWidgets.filter((_, i) => i !== idx));
  }

  function addBuiltinWidget(def) {
    if (draftWidgets.some((w) => w.id === def.id)) return;
    if (activeMobileMode) {
      setDraftWidgets([
        ...draftWidgets,
        { id: def.id, kind: "builtin", enabled: true, size: "full", col: 1, row: draftWidgets.length + 1, w: 12, h: def.defaultH },
      ]);
      return;
    }
    const spot = findFreeSpot(draftWidgets, def.defaultW, def.defaultH);
    setDraftWidgets([
      ...draftWidgets,
      {
        id: def.id,
        kind: "builtin",
        enabled: true,
        size: wToSize(def.defaultW),
        col: spot.col,
        row: spot.row,
        w: def.defaultW,
        h: def.defaultH,
      },
    ]);
  }

  function addPluginWidget(pw) {
    if (draftWidgets.some((w) => w.id === pw.id)) return;
    const w = activeMobileMode ? 12 : (SIZE_TO_W[pw.default_size] || 6);
    const h = 4;
    if (activeMobileMode) {
      setDraftWidgets([
        ...draftWidgets,
        { id: pw.id, kind: "plugin", plugin_id: pw.plugin_id, enabled: true, size: "full", col: 1, row: draftWidgets.length + 1, w: 12, h },
      ]);
      return;
    }
    const spot = findFreeSpot(draftWidgets, w, h);
    setDraftWidgets([
      ...draftWidgets,
      {
        id: pw.id,
        kind: "plugin",
        plugin_id: pw.plugin_id,
        enabled: true,
        size: wToSize(w),
        col: spot.col,
        row: spot.row,
        w,
        h,
      },
    ]);
  }

  function widgetTitle(w) {
    if (w.kind === "plugin") {
      const found = pluginWidgets.find((p) => p.id === w.id);
      return found ? `${found.title} (${found.plugin_name})` : w.id;
    }
    return BUILTIN_WIDGETS.find((b) => b.id === w.id)?.title || w.id;
  }

  function pluginMeta(w) {
    const found = pluginWidgets.find((p) => p.id === w.id);
    if (found) return found;
    const parts = String(w.id || "").split(":");
    return { plugin_id: w.plugin_id || parts[1] || "", widget_id: parts[2] || "", title: w.id, refresh_s: 60 };
  }

  let availableBuiltins = $derived(BUILTIN_WIDGETS.filter((b) => !draftWidgets.some((w) => w.id === b.id)));
  let availablePlugins = $derived(pluginWidgets.filter((p) => !draftWidgets.some((w) => w.id === p.id)));
</script>

<svelte:window onkeydown={onEditKeydown} />

<header class={["ph", "ph-row", "overview-heading", editing && "is-editing"]}>
  <div class="overview-title">
    <h1>Главная</h1>
    <p class="sub" id="home-sub">{[$household?.name !== "Колонка" && $household?.name, overview.summary].filter(Boolean).join(" · ")}</p>
  </div>
  <div class="home-head-actions">
    <a class="btn sm ghost home-head-btn home-hide-edit-mob" href="/themes" title="Темы и оформление">{@html icon("palette")}<span>Темы</span></a>
    {#if editing}
      <button type="button" class="btn sm primary home-edit-act" disabled={savingLayout} onclick={saveEdit}>{savingLayout ? "Сохраняю…" : "Сохранить"}</button>
      <button type="button" class="btn sm ghost home-edit-act" disabled={savingLayout} onclick={cancelEdit}>Отмена</button>
    {:else}
      <button type="button" class="btn sm ghost home-head-btn" onclick={startEdit} title="Настроить виджеты главной">{@html icon("grid")}<span>Виджеты</span></button>
    {/if}
    <a class="device-status home-hide-edit-mob" href="/speaker">
      <i class:online={overview.micOnline && !overview.micMuted}></i>
      {overview.micMuted ? "Микрофон выкл." : overview.micOnline ? "На связи" : "Нет микрофона"}
      {@html icon("tune")}
    </a>
  </div>
</header>

{#if editing}
  <section class="card home-editor" aria-label="Настройка главной страницы">
    <div class="he-top">
      <div class="he-group">
        {#if !isMobileViewport}
          <span class="he-target-ctl">
            <span>Устройство:</span>
            <div class="seg" role="tablist" aria-label="Для какого устройства настраивать">
              <button type="button" role="tab" aria-selected={editTarget === "desktop"} class:on={editTarget === "desktop"} onclick={() => { editTarget = "desktop"; pointerOp = null; ghost = null; }}>ПК</button>
              <button type="button" role="tab" aria-selected={editTarget === "mobile"} class:on={editTarget === "mobile"} onclick={() => { editTarget = "mobile"; pointerOp = null; ghost = null; }}>Телефон</button>
            </div>
          </span>
        {:else}
          <span class="badge">Раскладка телефона</span>
        {/if}
        {#if !activeMobileMode}
          <span class="he-grid-ctl">
            <span>Сетка:</span>
            <div class="seg">
              <button type="button" class:on={draftColumns === 0} onclick={() => applyColumnsPreset(0)}>Авто</button>
              <button type="button" class:on={draftColumns === 2} onclick={() => applyColumnsPreset(2)}>2 кол.</button>
              <button type="button" class:on={draftColumns === 3} onclick={() => applyColumnsPreset(3)}>3 кол.</button>
            </div>
          </span>
        {/if}
      </div>
      <button type="button" class={["btn sm he-reset", confirmReset ? "danger" : "ghost danger"]} disabled={savingLayout} onclick={resetLayout}>
        {confirmReset ? "Точно сбросить?" : "Сбросить"}
      </button>
    </div>
    <p class="he-hint">
      {!activeMobileMode
        ? "Перетаскивайте виджет в любую клетку сетки, тяните любой край или угол для размера."
        : "Отдельно от ПК: за точки слева от названия меняют порядок, за нижнюю полосу — высоту."}
    </p>

    {#if availableBuiltins.length || availablePlugins.length}
      <div class="he-add">
        <small>Добавить виджет:</small>
        <div class="he-chips">
          {#each availableBuiltins as def (def.id)}
            <button type="button" class="btn sm" onclick={() => addBuiltinWidget(def)}>{@html icon("plus")} {def.title}</button>
          {/each}
          {#each availablePlugins as pw (pw.id)}
            <button type="button" class="btn sm" onclick={() => addPluginWidget(pw)}>{@html icon("puzzle")} {pw.title} ({pw.plugin_name})</button>
          {/each}
        </div>
      </div>
    {/if}
  </section>
{/if}

{#if !isCustomLayout}
  <div class="dashboard">
    <HomeMetrics bind:this={metrics} />
    <section class="tg" id="home-chat" aria-label="Переписка с ассистентом">
      <HomeChat {poll} {overview} bind:this={chat} />
    </section>
    <div class="music-panel"><HomePlayer /></div>
    <HomeSchedule bind:this={schedule} />
    <HomeLogs bind:this={logs} />
  </div>
{:else}
  <div
    class={[
      "dashboard",
      "custom-grid",
      editing && "is-editing-grid",
      activeMobileMode && "is-mobile-grid",
      pointerOp && "is-interacting",
    ]}
    role="list"
    bind:this={gridEl}
  >
    {#if editing && !activeMobileMode}
      <!-- Фоновая сетка-разметка: показывает доступные клетки, включая пустые зоны -->
      {#each Array(guideRows) as _, rIdx}
        {#each Array(COLS) as __, cIdx}
          <div class={["hw-cell", `gc-${cIdx + 1}`]} style:grid-row-start={rIdx + 1} aria-hidden="true"></div>
        {/each}
      {/each}
    {/if}

    {#if editing && !activeMobileMode && ghost && pointerOp?.moved}
      <div
        class={["hw-ghost", `gc-${ghost.col}`, `gw-${ghost.w}`, `gh-${ghost.h}`]}
        style:grid-row-start={ghost.row}
        aria-hidden="true"
      >
        <span>{ghost.w} × {ghost.h}</span>
      </div>
    {/if}

    {#each activeWidgets as w, idx (w.id)}
      <div
        role="listitem"
        data-hw-idx={idx}
        style:grid-row-start={clamp(w.row || 1, 1, MAX_ROW)}
        class={[
          "hw-slot",
          `gc-${clamp(w.col || 1, 1, COLS)}`,
          `gw-${clamp(w.w || 6, 3, COLS)}`,
          `gh-${clamp(w.h || 4, 2, MAX_H)}`,
          editing && "is-editing",
          pointerOp?.id === w.id && pointerOp?.moved && "is-active-op",
          mobDrag?.id === w.id && "is-mob-dragging",
          mobDrag && mobDrag.id !== w.id && mobDrag.overIdx === idx && (mobDrag.fromIdx > idx ? "is-drop-before" : "is-drop-after"),
          mobResize?.id === w.id && "is-mob-resizing",
        ]}
        onpointerdown={(e) => beginPointerOp(e, w, "drag")}
        onpointermove={onPointerMove}
        onpointerup={endPointerOp}
        onpointercancel={endPointerOp}
      >
        {#if editing}
          <div class="hw-bar">
            <span
              role="presentation"
              class={["hw-title", activeMobileMode && "hw-mob-handle"]}
              onpointerdown={(e) => startMobDrag(e, w, idx)}
              onpointermove={moveMobDrag}
              onpointerup={endMobDrag}
              onpointercancel={endMobDrag}
            >
              <svg class="hw-grip" viewBox="0 0 12 16" width="12" height="16" fill="currentColor" aria-hidden="true">
                <circle cx="3.5" cy="3" r="1.3"/><circle cx="8.5" cy="3" r="1.3"/>
                <circle cx="3.5" cy="8" r="1.3"/><circle cx="8.5" cy="8" r="1.3"/>
                <circle cx="3.5" cy="13" r="1.3"/><circle cx="8.5" cy="13" r="1.3"/>
              </svg>
              <b>{widgetTitle(w)}</b>
              <span class="hw-dim">{w.w}×{w.h}</span>
            </span>
            <div class="hw-bar-btns">
              {#if w.id === "player"}
                <button type="button" class="btn sm ghost hw-cover-btn" onclick={() => toggleCover(idx)}
                  title="Обложка в большом виджете: с краями или во весь виджет">Обложка: {coverOf(w) === "full" ? "во весь виджет" : "с краями"}</button>
              {/if}
              <button type="button" class="btn sm ghost hw-mob-btn" disabled={idx === 0} onclick={() => moveWidgetOrder(idx, -1)} aria-label="Выше">{@html icon("up")}</button>
              <button type="button" class="btn sm ghost hw-mob-btn" disabled={idx === activeWidgets.length - 1} onclick={() => moveWidgetOrder(idx, 1)} aria-label="Ниже">{@html icon("down")}</button>
              <button type="button" class="btn sm hw-mob-btn" onclick={() => cycleMobileHeight(idx)} title="Изменить высоту">↕ {mobileHLabel(w.h)}</button>
              <button type="button" class="btn sm ghost danger" onclick={() => removeWidget(idx)} aria-label="Убрать виджет">{@html icon("x")}</button>
            </div>
          </div>
        {/if}

        <div class="hw-body" inert={editing || undefined}>
          {#if w.kind === "plugin"}
            {@const pm = pluginMeta(w)}
            <PluginWidget pluginId={pm.plugin_id} widgetId={pm.widget_id} title={pm.title} refreshS={pm.refresh_s} />
          {:else if w.id === "metrics"}
            <HomeMetrics bind:this={metrics} />
          {:else if w.id === "chat"}
            <section class="tg" id="home-chat" aria-label="Переписка с ассистентом">
              <HomeChat {poll} {overview} bind:this={chat} />
            </section>
          {:else if w.id === "player"}
            <div class="music-panel"><HomePlayer coverView={coverOf(w)} /></div>
          {:else if w.id === "schedule"}
            <HomeSchedule bind:this={schedule} />
          {:else if w.id === "logs"}
            <HomeLogs bind:this={logs} />
          {:else if w.id === "clock"}
            <ClockWidget />
          {:else if w.id === "weather"}
            <WeatherWidget bind:this={weatherRef} />
          {:else if w.id === "smart_home"}
            <SmartHomeWidget bind:this={smartHomeRef} />
          {:else if w.id === "notes"}
            <NotesWidget bind:this={notesRef} />
          {/if}
        </div>

        {#if editing && !activeMobileMode}
          {#each SIDES as side (side)}
            <div
              class={["hw-rs", `hw-rs-${side}`]}
              role="presentation"
              onpointerdown={(e) => beginPointerOp(e, w, side)}
              onpointermove={onPointerMove}
              onpointerup={endPointerOp}
              onpointercancel={endPointerOp}
            ></div>
          {/each}
        {:else if editing && activeMobileMode}
          <div
            class="hw-mob-resize"
            role="presentation"
            onpointerdown={(e) => startMobResize(e, w)}
            onpointermove={moveMobResize}
            onpointerup={endMobResize}
            onpointercancel={endMobResize}
          >
            <i aria-hidden="true"></i>
            <span>↕ {mobileHLabel(w.h)}</span>
          </div>
        {/if}
      </div>
    {/each}
  </div>
{/if}

{#if showUpdates}
  <aside class="notice update-notice" id="update-notice">
    <b>Вышли обновления</b>
    <span class="update-links">
      {#if updates.core}
        <a href="/security#updates">Ядро {updates.core.version} {@html icon("right")}</a>
      {/if}
      {#if updates.official.length}
        <a href="/plugins" title={names(updates.official)}>{updates.official.length === 1 ? updates.official[0].name : "Плагины: " + names(updates.official)} {@html icon("right")}</a>
      {/if}
      {#if updates.community.length}
        <a href="/plugins" title={names(updates.community)}>Сообщество: {names(updates.community)} {@html icon("right")}</a>
      {/if}
    </span>
    <button type="button" id="update-dismiss" onclick={dismissUpdates} aria-label="Скрыть до следующих версий">{@html icon("x")}</button>
  </aside>
{:else if invitation}
  {@const github = invitation === "github"}
  <aside class="notice" id={invitation+"-support"}>
    <b>{github ? "Нравится YaJarvis?" : "Telegram-канал YaJarvis"}</b>
    <a href={github ? "https://github.com/newfpv/YaJarvis" : TELEGRAM_URL} rel="noopener noreferrer" target="_blank">
      {github ? "Поставить звезду на GitHub" : "Подписаться на новости"} {@html icon("ext")}
    </a>
    <button type="button" id={invitation+"-dismiss"} onclick={dismiss} aria-label="Больше не показывать">{@html icon("x")}</button>
  </aside>
{:else}
<footer class="project-links">
  <a href="https://github.com/newfpv/YaJarvis" target="_blank" rel="noopener noreferrer">YaJarvis на GitHub {@html icon("ext")}</a>
  <a href={TELEGRAM_URL} target="_blank" rel="noopener noreferrer">Telegram {@html icon("ext")}</a>
</footer>
{/if}

<style>
  .home-head-actions { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; justify-content: flex-end; }
  .home-head-btn { min-height: 36px; gap: 6px; white-space: nowrap; }
  .home-editor { display: grid; gap: 8px; margin-bottom: var(--space); padding: 11px 15px; }
  .he-top { display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: center; gap: 10px; }
  .he-group { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; font-size: 13px; color: var(--fg2); min-width: 0; }
  .he-reset { white-space: nowrap; flex: none; }
  .he-target-ctl, .he-grid-ctl { display: flex; align-items: center; gap: 8px; flex-wrap: nowrap; }
  .he-hint { margin: 0; font-size: 12px; line-height: 1.35; color: var(--fg3); }
  .he-add { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; padding-top: 8px; border-top: 1px solid var(--soft-line); }
  .he-add small { font-size: 12.5px; color: var(--fg2); white-space: nowrap; }
  .he-chips { display: flex; flex-wrap: wrap; gap: 6px; }

  .dashboard.custom-grid {
    display: grid;
    grid-template-columns: repeat(12, minmax(0, 1fr));
    grid-auto-rows: 64px;
    grid-template-areas: none;
    gap: var(--space);
    align-items: stretch;
  }
  .dashboard.custom-grid.is-interacting { user-select: none; }

  /* Мобильный предпросмотр (и на самом телефоне, и при переключении «Телефон» с ПК) */
  .dashboard.custom-grid.is-mobile-grid {
    grid-template-columns: minmax(0, 1fr);
    grid-auto-rows: auto;
    max-width: 440px;
    margin-inline: auto;
    gap: 14px;
  }
  .dashboard.custom-grid.is-mobile-grid .hw-slot {
    grid-column: 1 / -1 !important;
    grid-row: auto !important;
    cursor: default;
    touch-action: pan-y;
    transition: height .12s ease-out, opacity .15s, box-shadow .15s;
  }
  .dashboard.custom-grid.is-mobile-grid .hw-slot.gh-2 { height: 165px; }
  .dashboard.custom-grid.is-mobile-grid .hw-slot.gh-3 { height: 240px; }
  .dashboard.custom-grid.is-mobile-grid .hw-slot.gh-4 { height: 315px; }
  .dashboard.custom-grid.is-mobile-grid .hw-slot.gh-5,
  .dashboard.custom-grid.is-mobile-grid .hw-slot.gh-6 { height: 400px; }
  .dashboard.custom-grid.is-mobile-grid .hw-slot.gh-7,
  .dashboard.custom-grid.is-mobile-grid .hw-slot.gh-8,
  .dashboard.custom-grid.is-mobile-grid .hw-slot.gh-9,
  .dashboard.custom-grid.is-mobile-grid .hw-slot.gh-10 { height: 520px; }
  .dashboard.custom-grid.is-mobile-grid .hw-slot.is-editing.gh-2 { height: 249px; }
  .dashboard.custom-grid.is-mobile-grid .hw-slot.is-editing.gh-3 { height: 324px; }
  .dashboard.custom-grid.is-mobile-grid .hw-slot.is-editing.gh-4 { height: 399px; }
  .dashboard.custom-grid.is-mobile-grid .hw-slot.is-editing.gh-5,
  .dashboard.custom-grid.is-mobile-grid .hw-slot.is-editing.gh-6 { height: 484px; }
  .dashboard.custom-grid.is-mobile-grid .hw-slot.is-editing.gh-7,
  .dashboard.custom-grid.is-mobile-grid .hw-slot.is-editing.gh-8,
  .dashboard.custom-grid.is-mobile-grid .hw-slot.is-editing.gh-9,
  .dashboard.custom-grid.is-mobile-grid .hw-slot.is-editing.gh-10 { height: 604px; }
  .dashboard.custom-grid.is-mobile-grid .hw-dim { display: none; }
  .dashboard.custom-grid.is-mobile-grid .hw-mob-btn { display: inline-flex; }
  .hw-mob-handle {
    flex: 1;
    min-height: 36px;
    padding-right: 6px;
    touch-action: none;
    cursor: grab;
    user-select: none;
  }
  .hw-slot.is-mob-dragging { opacity: .48; }
  .hw-slot.is-mob-dragging .hw-mob-handle { cursor: grabbing; }
  .hw-slot.is-drop-before::before,
  .hw-slot.is-drop-after::before {
    content: ""; position: absolute; inset-inline: 18px; height: 4px; border-radius: 999px; background: var(--acc);
  }
  .hw-slot.is-drop-before::before { top: -10px; }
  .hw-slot.is-drop-after::before { bottom: -10px; }

  /* На телефоне название, виджет и ручка высоты лежат на одной подложке с общим скруглением */
  .is-mobile-grid .hw-slot.is-editing {
    margin-inline: -6px; padding: 6px;
    border-radius: calc(var(--radius, 16px) + 6px);
    background: color-mix(in srgb, var(--fg) 6%, var(--bg0));
    cursor: default; touch-action: auto;
  }
  .is-mobile-grid .hw-bar { min-height: 36px; padding: 0 2px 0 8px; }
  .hw-mob-resize {
    display: flex; align-items: center; justify-content: center; gap: 8px; height: 24px;
    color: var(--fg2); font-size: 11.5px; font-weight: 650;
    cursor: ns-resize; touch-action: none; user-select: none; flex: none;
  }
  .hw-mob-resize i {
    width: 40px; height: 4px; border-radius: 999px; background: color-mix(in srgb, var(--fg) 32%, transparent);
    transition: width .15s, background .15s;
  }
  .hw-mob-resize:hover i, .hw-slot.is-mob-resizing .hw-mob-resize i { width: 60px; background: var(--acc); }
  .hw-slot.is-mob-resizing .hw-mob-resize { color: var(--acc-ink); }

  /* Ячейки фоновой сетки-подсказки */
  .hw-cell {
    border-radius: 10px;
    background: color-mix(in srgb, var(--fg) 3%, transparent);
    pointer-events: none;
    z-index: 0;
  }

  /* Призрак целевой позиции (примагничивается к клеткам, включая пустые зоны) */
  .hw-ghost {
    z-index: 8;
    border-radius: var(--radius, 16px);
    border: 1.5px solid var(--acc);
    background: color-mix(in srgb, var(--acc) 14%, transparent);
    display: grid;
    place-items: center;
    pointer-events: none;
    transition: all .08s ease-out;
  }
  .hw-ghost span {
    padding: 4px 10px;
    border-radius: 999px;
    background: var(--acc);
    color: var(--on-acc);
    font-size: 12px;
    font-weight: 700;
    letter-spacing: .02em;
  }

  .hw-slot { position: relative; z-index: 2; display: flex; flex-direction: column; min-width: 0; min-height: 0; gap: 6px; }
  .hw-body { container: hw / size; flex: 1; display: flex; flex-direction: column; min-width: 0; min-height: 0; overflow: hidden; border-radius: var(--radius, 16px); }
  .hw-body > :global(.card),
  .hw-body > :global(.music-panel),
  .hw-body > :global(.tg),
  .hw-body > :global(.kpis) { flex: 1; height: 100%; min-height: 0; }
  .hw-slot :global(.kpis),
  .hw-slot :global(.tg),
  .hw-slot :global(.music-panel),
  .hw-slot :global(.agenda),
  .hw-slot :global(.home-logs) { grid-area: auto; }

  /* Общий каркас виджетов: одинаковый отступ со всех сторон, шапка всегда в одну строку. */
  .hw-body > :global(.hw-w) {
    display: flex; flex-direction: column; gap: clamp(6px, 3.2cqh, 12px);
    padding: clamp(10px, min(5cqi, 7cqh), 18px) !important; overflow: hidden;
  }
  .hw-body > :global(.hw-w > .card-head) { flex: none; flex-wrap: nowrap; gap: 8px; min-height: 28px; margin: 0; padding: 0; }
  .hw-body > :global(.hw-w > .card-head > *) { min-width: 0; }
  .hw-body > :global(.hw-w .card-head h2) { flex: 1 1 0; min-width: 0; gap: 8px; font-size: clamp(14px, 5.6cqi, 16px); line-height: 1.3; }
  .hw-body > :global(.hw-w .card-head h2 .ic) { flex: none; }
  .hw-body > :global(.hw-w .hw-tl) { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .hw-body > :global(.hw-w .card-head .ib) { width: 28px; height: 28px; min-width: 28px; min-height: 28px; flex: none; border-radius: 9px; }
  .hw-body > :global(.hw-w > p) { margin: 0; font-size: 13px; line-height: 1.45; overflow: hidden; }
  .hw-body :global(input::placeholder) { text-overflow: ellipsis; }
  @container hw (max-width: 230px) {
    .hw-body > :global(.hw-w .hw-refresh) { display: none; }
  }

  /* Метрики: число не ложится на график. В низких плитках график справа, в высоких снизу. */
  .hw-body > :global(.kpis) { height: 100%; align-content: stretch; grid-auto-rows: minmax(0, 1fr) !important; grid-template-columns: repeat(5, minmax(0, 1fr)) !important; gap: clamp(6px, 1.6cqi, 14px) !important; }
  .hw-body > :global(.kpis .kpi) { display: flex !important; min-height: 0 !important; height: 100%; justify-content: flex-start; gap: clamp(1px, 1.5cqh, 6px) !important; padding: clamp(10px, 9cqh, 16px) clamp(10px, 1.8cqi, 18px) !important; overflow: hidden; }
  .hw-body > :global(.kpis .kpi:last-child:nth-child(odd)) { grid-column: auto !important; }
  .hw-body > :global(.kpis .kpi .value b) { font-size: clamp(19px, min(3cqi, 18cqh), 36px) !important; line-height: 1.15 !important; }
  .hw-body > :global(.kpis .kpi .spark) { height: 34% !important; }
  @container hw (max-width: 560px) {
    .hw-body > :global(.kpis) { grid-template-columns: repeat(6, minmax(0, 1fr)) !important; }
    .hw-body > :global(.kpis .kpi) { grid-column: span 3 !important; }
    .hw-body > :global(.kpis .kpi:last-child:nth-child(odd)) { grid-column: 1 / -1 !important; }
    .hw-body > :global(.kpis .kpi .value b) { font-size: clamp(19px, min(7cqi, 8.5cqh), 36px) !important; }
    .hw-body > :global(.kpis .kpi .spark) { height: 28% !important; }
  }
  @container hw (max-width: 560px) and (max-height: 290px) {
    .hw-body > :global(.kpis) { gap: 6px !important; }
    .hw-body > :global(.kpis .kpi) { justify-content: center; gap: 1px !important; padding: 4px 8px !important; border-radius: 12px !important; }
    .hw-body > :global(.kpis .kpi .label) { font-size: 11px !important; line-height: 14px !important; }
    .hw-body > :global(.kpis .kpi .value b) { font-size: clamp(15px, 8cqh, 20px) !important; }
    .hw-body > :global(.kpis .kpi .value span) { font-size: 10.5px !important; }
    .hw-body > :global(.kpis .kpi .detail) { display: none; }
    .hw-body > :global(.kpis .kpi .spark) { left: auto; right: 0; width: 38% !important; height: 60% !important; opacity: .5 !important; }
  }
  /* Два ряда: три плитки и две пошире, без дыры в углу */
  @container hw (max-width: 560px) and (min-width: 321px) and (max-height: 195px) {
    .hw-body > :global(.kpis .kpi) { grid-column: span 2 !important; }
    .hw-body > :global(.kpis .kpi:nth-child(n+4):nth-child(-n+5)) { grid-column: span 3 !important; }
  }

  /* Плеер: от компактного S до обложки по центру в высоких слотах */
  .hw-body > :global(.music-panel .np) {
    height: 100%;
    justify-content: space-between;
    gap: clamp(6px, 2cqh, 12px);
    padding: clamp(10px, min(5cqi, 6cqh), 18px) !important;
    overflow: hidden;
  }
  @container hw (max-width: 280px) {
    .hw-body > :global(.music-panel .np .op-prefix) { display: none !important; }
    .hw-body > :global(.music-panel .np .np-form input) { padding-inline: 10px !important; font-size: 13px !important; }
    .hw-body > :global(.music-panel .np .np-quick-open) { display: none !important; }
  }
  @container hw (max-width: 190px) {
    .hw-body > :global(.music-panel .np .open-player) { display: none !important; }
    .hw-body > :global(.agenda .event .symbol) { display: none; }
    .hw-body > :global(.agenda .event .summary) { grid-template-columns: minmax(0, 1fr); padding-inline: 0; }
    .hw-body > :global(.agenda .event .summary > *) { grid-column: 1; }
    .hw-body > :global(.agenda .event button:not(.summary)) { min-width: 28px; padding: 0 3px; }
    .hw-body > :global(.agenda .event .sw) { padding: 0; }
  }
  @container hw (max-height: 195px) {
    .hw-body > :global(.music-panel .np) { gap: 6px !important; }
    .hw-body > :global(.music-panel .np .op-pill),
    .hw-body > :global(.music-panel .np #np-vol),
    .hw-body > :global(.music-panel .np .np-quick) { display: none !important; }
    .hw-body > :global(.music-panel .np .mu-top) { margin-bottom: 0 !important; gap: 10px !important; }
    .hw-body > :global(.music-panel .np .cover) { width: 38px !important; border-radius: 10px !important; }
    .hw-body > :global(.music-panel .np .np-form) { margin: 0 !important; }
    .hw-body > :global(.music-panel .np .np-form input) { height: 34px !important; }
    .hw-body > :global(.music-panel .np .np-form .cbtn.big) { width: 34px !important; height: 34px !important; }
  }
  @container hw (max-height: 152px) {
    .hw-body > :global(.music-panel .np) { gap: 3px !important; }
    .hw-body > :global(.music-panel .np .controls),
    .hw-body > :global(.music-panel .np .controls .cbtn) { height: 36px !important; min-height: 0 !important; }
    .hw-body > :global(.music-panel .np .progress),
    .hw-body > :global(.music-panel .np .progress .jelly) { height: 24px !important; min-height: 0 !important; }
  }
  @container hw (min-height: 255px) {
    .hw-body > :global(.music-panel .np[data-state="idle"] .np-quick) { display: flex !important; }
    .hw-body > :global(.music-panel .np .np-quick-play),
    .hw-body > :global(.music-panel .np .np-quick-open) { height: 36px; }
  }
  /* Большой плеер. Обложка занимает всё свободное место: квадратом с краями или во весь виджет. */
  @container hw (min-height: 365px) {
    .hw-body > :global(.music-panel .np) { gap: clamp(8px, 2cqh, 14px) !important; }
    .hw-body > :global(.music-panel .np .np-quick-play),
    .hw-body > :global(.music-panel .np .np-quick-open) { height: 40px; }
  }
  @container hw (min-height: 365px) and (aspect-ratio < 3/2) {
    .hw-body > :global(.music-panel .np .mu-top) {
      grid-template-columns: minmax(0, 1fr) auto !important;
      grid-template-areas: "cover cover" "info open" !important;
      align-content: center; gap: 12px !important; margin: 0 !important;
    }
    .hw-body > :global(.music-panel .np[data-cover="full"] .open-player) { position: absolute !important; z-index: 1; top: 10px; right: 10px; }
    .hw-body > :global(.music-panel .np .cover .ic) { width: 25%; height: 25%; stroke-width: 1; }
    .hw-body > :global(.music-panel .np .np-info) { width: 100%; max-width: 100%; justify-items: start; text-align: left; }
    .hw-body > :global(.music-panel .np .np-title) { font-size: clamp(19px, 5.5cqi, 27px) !important; }
    .hw-body > :global(.music-panel .np .np-artist) { font-size: clamp(13px, 3.8cqi, 16px) !important; }
    /* Всё содержимое — одна колонка с общими краями. Она не шире, чем позволяет высота: иначе обложка стала бы полосой. */
    .hw-body > :global(.music-panel .np[data-cover="card"] > :not(.artwork)) {
      width: clamp(min(100%, 260px), (100cqh - 270px) * 1.36, 100%) !important; align-self: center;
    }
    .hw-body > :global(.music-panel .np[data-cover="card"] .mu-top) { flex: 1; min-height: 0; grid-template-rows: minmax(0, 1fr) auto; gap: 10px !important; }
    /* Промежутки между строками одинаковые на вид: у ползунков сверху и снизу есть невидимые поля */
    .hw-body > :global(.music-panel .np[data-cover="card"]) { gap: 14px !important; padding: 16px !important; }
    .hw-body > :global(.music-panel .np[data-cover="card"] :is(.progress, #np-vol)) { margin-block: -7px !important; }
    .hw-body > :global(.music-panel .np[data-cover="card"] .np-form) { margin: 0 !important; }
    .hw-body > :global(.music-panel .np[data-cover="card"] .cover) {
      align-self: end; width: 100% !important; max-height: 100%; border-radius: clamp(14px, 5cqw, 22px) !important;
    }
    /* Текст чуть отступает от края: рядом со скруглённым углом обложки он иначе кажется выступающим. */
    .hw-body > :global(.music-panel .np[data-cover="card"] .np-info) { padding-left: 5px; }
    .hw-body > :global(.music-panel .np[data-cover="full"] .mu-top) { margin-top: auto !important; }
    /* Обложка растворяется вниз: под ней её же размытая копия */
    .hw-body > :global(.music-panel .np[data-cover="full"] .cover) {
      position: absolute; z-index: -1; inset: 0 0 auto; width: 100% !important; max-height: 100%;
      border-radius: 0 !important; box-shadow: none; transform: none !important;
      -webkit-mask-image: linear-gradient(to bottom, #000 12%, rgb(0 0 0 / .96) 24%, rgb(0 0 0 / .84) 36%, rgb(0 0 0 / .64) 48%, rgb(0 0 0 / .4) 60%, rgb(0 0 0 / .18) 72%, rgb(0 0 0 / .05) 84%, transparent 94%);
      mask-image: linear-gradient(to bottom, #000 12%, rgb(0 0 0 / .96) 24%, rgb(0 0 0 / .84) 36%, rgb(0 0 0 / .64) 48%, rgb(0 0 0 / .4) 60%, rgb(0 0 0 / .18) 72%, rgb(0 0 0 / .05) 84%, transparent 94%);
    }
  }
  /* За большой обложкой — один ровный тёмный тон в её цвет, без пятен картинки и без тени под обложкой */
  @container hw (min-height: 255px) {
    .hw-body > :global(.music-panel .np .cover) { box-shadow: none; }
    .hw-body > :global(.music-panel .np .artwork img.ok) {
      inset: -250%; width: 600%; height: 600%; opacity: 1; filter: blur(90px) brightness(.38);
    }
    .hw-body > :global(.music-panel .np .artwork)::after { background: none; }
    .hw-body > :global(.music-panel .np[data-cover="full"]:has(img.ok) .open-player) {
      min-width: 0; height: 32px; padding: 0 8px 0 12px; border-radius: 999px; background: rgb(12 12 16 / .38); backdrop-filter: blur(10px);
    }
  }
  /* Музыки нет: вместо пустой плитки — мягкое свечение в цвет темы и значок в кольцах, как у колонки */
  @container hw ((min-height: 255px) and (aspect-ratio >= 3/2)) or (min-height: 365px) {
    .hw-body > :global(.music-panel .np .cover:not(:has(img.ok))) {
      color: var(--acc-ink);
      background: radial-gradient(75% 75% at 50% 50%, color-mix(in srgb, var(--acc) 24%, var(--raise)), var(--raise) 78%);
    }
    .hw-body > :global(.music-panel .np .cover:not(:has(img.ok)))::before {
      content: ""; position: absolute; inset: 0; margin: auto; width: 88px; height: 88px; border-radius: 50%;
      background: color-mix(in srgb, var(--acc) 20%, transparent);
      box-shadow: 0 0 0 20px color-mix(in srgb, var(--acc) 9%, transparent), 0 0 0 44px color-mix(in srgb, var(--acc) 5%, transparent);
    }
    .hw-body > :global(.music-panel .np .cover:not(:has(img.ok)) .ic) { position: relative; width: 38px !important; height: 38px !important; stroke-width: 1.5; }
    /* «Открыть плеер» уже есть кнопкой ниже */
    .hw-body > :global(.music-panel .np[data-state="idle"] .open-player) { display: none !important; }
  }
  /* Широкий плеер: обложка слева, остальное справа. Обложка не выше карточки и оставляет тексту с кнопками 262px. */
  @container hw (min-height: 255px) and (aspect-ratio >= 3/2) {
    .hw-body > :global(.music-panel .np) {
      --np-cover: clamp(96px, 100cqw - 320px, 100cqh - 36px);
      padding-left: calc(var(--np-cover) + 40px) !important; justify-content: center !important;
    }
    .hw-body > :global(.music-panel .np .mu-top) {
      grid-template-columns: minmax(0, 1fr) auto !important; grid-template-areas: "info open" !important;
      margin: 0 !important; flex: none !important; container: none !important;
    }
    .hw-body > :global(.music-panel .np[data-cover="full"] .open-player) { position: absolute !important; z-index: 1; top: 10px; right: 10px; }
    .hw-body > :global(.music-panel .np .cover) {
      position: absolute; inset: calc(50% - var(--np-cover) / 2) auto auto 18px; width: var(--np-cover) !important; height: var(--np-cover);
      border-radius: clamp(14px, 5cqh, 24px) !important;
    }
    .hw-body > :global(.music-panel .np .cover .ic) { width: 25%; height: 25%; stroke-width: 1; }
    .hw-body > :global(.music-panel .np .np-title) { font-size: clamp(19px, 8cqh, 30px) !important; }
    .hw-body > :global(.music-panel .np .np-artist) { font-size: clamp(13px, 5cqh, 17px) !important; }
    .hw-body > :global(.music-panel .np[data-cover="full"]) { padding-left: min(100cqh - 24px, 100cqw - 280px) !important; }
    .hw-body > :global(.music-panel .np[data-cover="full"] .cover) {
      z-index: -1; inset: 0 auto 0 0; width: auto !important; height: auto; border-radius: 0 !important; box-shadow: none; transform: none !important;
      -webkit-mask-image: linear-gradient(to right, #000 22%, rgb(0 0 0 / .9) 36%, rgb(0 0 0 / .66) 52%, rgb(0 0 0 / .36) 68%, rgb(0 0 0 / .12) 84%, transparent);
      mask-image: linear-gradient(to right, #000 22%, rgb(0 0 0 / .9) 36%, rgb(0 0 0 / .66) 52%, rgb(0 0 0 / .36) 68%, rgb(0 0 0 / .12) 84%, transparent);
    }
  }

  /* Расписание: видно целое число строк (fitRows), остальные прокручиваются */
  .hw-body > :global(.agenda) { height: 100%; justify-content: flex-start; padding: 0 clamp(10px, 5cqi, 18px) !important; overflow: hidden; }
  .hw-body > :global(.agenda .agenda-top) { padding: clamp(8px, 4cqh, 13px) 0 clamp(2px, 2cqh, 6px); }
  .hw-body > :global(.agenda .events) {
    --row-min: 48px;
    flex: 1 !important; display: grid; grid-template-columns: minmax(0, 1fr); grid-auto-rows: var(--row, 48px); align-content: start;
    max-height: none !important; padding: 0 !important; scroll-snap-type: y mandatory;
    -webkit-mask-image: none; mask-image: none;
  }
  .hw-body > :global(.agenda .events:has(.ringing)) { grid-template-rows: auto; }
  .hw-body > :global(.agenda .events > .event) { min-height: 0 !important; padding: 0 !important; scroll-snap-align: start; }
  .hw-body > :global(.agenda .events > .event button),
  .hw-body > :global(.agenda .events > .event .sw) { min-height: 0; height: 100%; padding-block: 0; }
  .hw-body > :global(.agenda .none) { min-height: 0; overflow: hidden; }
  .hw-body > :global(.agenda .create) { padding: 4px 0; }
  .hw-body > :global(.agenda .create button) { min-height: 36px; }
  @container hw (max-height: 195px) {
    .hw-body > :global(.agenda .events) { --row-min: 34px; }
    .hw-body > :global(.agenda .create button) { min-height: 30px; }
  }
  @container hw (max-height: 195px) and (min-width: 366px) {
    .hw-body > :global(.agenda .event .summary small) { display: none; }
  }
  @container hw (max-height: 195px) and (max-width: 365px) {
    .hw-body > :global(.agenda .events) { --row-min: 38px; }
  }
  @container hw (min-height: 360px) {
    .hw-body > :global(.agenda .events) { --row-min: 56px; gap: 8px; margin-block: 4px 8px; }
    .hw-body > :global(.agenda .events > div + div) { border-top: 0; }
    .hw-body > :global(.agenda .events > .event) { padding-inline: clamp(6px, 2cqi, 12px) !important; border-radius: 12px; background: var(--raise); border: 1px solid var(--soft-line); }
    .hw-body > :global(.agenda .events > div.event + div.event) { border-top: 1px solid var(--soft-line); }
    .hw-body > :global(.agenda .summary b) { font-size: clamp(17px, 5.2cqi, 22px) !important; }
  }

  /* Чат: в низком виджете остаются последний ответ и строка ввода */
  .hw-body > :global(.tg .tg-body) {
    -webkit-mask-image: linear-gradient(to bottom, transparent 0, #000 12px); mask-image: linear-gradient(to bottom, transparent 0, #000 12px);
  }
  .hw-body > :global(.tg .b .m) { max-width: 100%; white-space: normal; justify-content: flex-end; text-align: right; }
  @container hw (max-width: 260px) {
    .hw-body > :global(.tg .tg-f #say-voice) { display: none; }
    .hw-body > :global(.tg .b) { max-width: 94%; }
  }
  @container hw (max-height: 240px) {
    .hw-body > :global(.tg .tg-h) { height: 44px !important; min-height: 44px; padding: 0 10px !important; }
    .hw-body > :global(.tg .tg-h .ib) { width: 30px; height: 30px; min-width: 30px; min-height: 30px; }
    .hw-body > :global(.tg .tg-av) { width: 30px; height: 30px; }
    .hw-body > :global(.tg .tg-av .av) { width: 22px; height: 22px; font-size: 11px; }
    .hw-body > :global(.tg .tg-av svg) { width: 30px; height: 30px; }
    .hw-body > :global(.tg .tg-st) { display: none; }
    .hw-body > :global(.tg .tg-body) { padding: 10px !important; }
    .hw-body > :global(.tg .tg-f) { min-height: 50px !important; padding: 8px 10px !important; }
    .hw-body > :global(.tg .tg-f input[type=text]) { height: 34px !important; padding-inline: 12px; font-size: 13px; }
    .hw-body > :global(.tg .tg-f .rb),
    .hw-body > :global(.tg .tg-f .ib) { width: 34px !important; height: 34px !important; min-width: 34px; min-height: 34px; }
    .hw-body > :global(.tg .voice-mark),
    .hw-body > :global(.tg .tg-empty > span),
    .hw-body > :global(.tg .tg-empty p),
    .hw-body > :global(.tg .tg-empty small) { display: none !important; }
    .hw-body > :global(.tg .tg-empty) { padding: 0 !important; gap: 4px !important; }
  }
  @container hw (max-height: 172px) {
    .hw-body > :global(.tg .tg-h) { display: none; }
  }

  /* Журнал */
  .hw-body > :global(.home-logs) { padding-block: clamp(8px, 4cqh, 14px) 0 !important; }
  .hw-body > :global(.home-logs .card-head) { flex-wrap: nowrap; padding: 0 clamp(10px, 5cqi, 18px) 4px !important; }
  .hw-body > :global(.home-logs .ll) { padding-inline: clamp(10px, 5cqi, 18px) !important; }
  @container hw (max-width: 300px) {
    .hw-body > :global(.home-logs .ll) { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  }

  /* Карточка в редакторе такая же, как после сохранения: контур идёт ровно по её краю и загорается под курсором */
  .hw-slot.is-editing {
    border-radius: var(--radius, 16px);
    cursor: grab;
    user-select: none;
    touch-action: none;
  }
  .custom-grid:not(.is-mobile-grid) .hw-slot.is-editing::after {
    content: ""; position: absolute; inset: 0; z-index: 5; pointer-events: none; border-radius: inherit;
    border: 1px solid color-mix(in srgb, var(--fg) 14%, transparent); transition: border-color .15s;
  }
  .custom-grid:not(.is-mobile-grid, .is-interacting) .hw-slot.is-editing:hover { z-index: 4; }
  .custom-grid:not(.is-mobile-grid, .is-interacting) .hw-slot.is-editing:hover::after { border-color: var(--acc); }
  .hw-slot.is-editing .hw-body { pointer-events: none; user-select: none; }
  .hw-slot.is-active-op { opacity: .35; cursor: grabbing; z-index: 5; }

  .hw-bar { display: flex; align-items: center; justify-content: space-between; gap: 8px; font-size: 12.5px; flex: none; }
  /* На ПК название сидит на верхнем крае, в промежутке между карточками, и не закрывает содержимое */
  .custom-grid:not(.is-mobile-grid) .hw-bar {
    position: absolute; top: calc(-1 * var(--space, 14px)); left: 22px; z-index: 7;
    max-width: calc(100% - 44px); height: 22px; padding: 0 2px 0 8px; gap: 4px; font-size: 12px;
    border-radius: 999px; background: var(--raise);
    box-shadow: 0 0 0 1px color-mix(in srgb, var(--fg) 14%, transparent), 0 3px 10px rgb(0 0 0 / .14);
    transition: box-shadow .15s;
  }
  .custom-grid:not(.is-mobile-grid) .hw-bar .hw-bar-btns button { min-height: 18px; height: 18px; padding: 0 5px; border-radius: 999px; }
  .custom-grid:not(.is-mobile-grid, .is-interacting) .hw-slot.is-editing:hover .hw-bar { box-shadow: 0 0 0 1px var(--acc), 0 3px 10px rgb(0 0 0 / .14); }
  .hw-title { display: flex; align-items: center; gap: 6px; min-width: 0; }
  .hw-grip { flex: none; color: var(--fg3); }
  .hw-dim { flex: none; font-size: 11px; color: var(--fg3); font-variant-numeric: tabular-nums; }
  .hw-bar b { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .hw-bar-btns { display: flex; align-items: center; gap: 4px; flex: none; }
  .hw-bar-btns button { cursor: pointer; min-height: 26px; padding: 0 7px; }
  .hw-mob-btn { display: none; }
  .hw-bar-btns .hw-cover-btn { min-width: 0; color: var(--acc-ink); font-size: inherit; font-weight: 600; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }

  /* Ручки размера: четыре стороны и четыре угла */
  .hw-rs { position: absolute; z-index: 6; touch-action: none; }
  .hw-rs-n, .hw-rs-s { left: 20px; right: 20px; height: 14px; cursor: ns-resize; }
  .hw-rs-e, .hw-rs-w { top: 20px; bottom: 20px; width: 14px; cursor: ew-resize; }
  .hw-rs-n { top: -7px; } .hw-rs-s { bottom: -7px; } .hw-rs-e { right: -7px; } .hw-rs-w { left: -7px; }
  .hw-rs::after { content: ""; position: absolute; opacity: 0; transition: opacity .15s, width .15s, height .15s; }
  :is(.hw-rs-n, .hw-rs-e, .hw-rs-s, .hw-rs-w)::after {
    top: 50%; left: 50%; transform: translate(-50%, -50%); border-radius: 999px; background: var(--acc);
  }
  :is(.hw-rs-n, .hw-rs-s)::after { width: 34px; height: 4px; }
  :is(.hw-rs-e, .hw-rs-w)::after { width: 4px; height: 32px; }
  :is(.hw-rs-n, .hw-rs-s):hover::after { width: 52px; }
  :is(.hw-rs-e, .hw-rs-w):hover::after { height: 48px; }

  /* Углы повторяют скругление карточки; правый нижний виден всегда, чтобы размер было легко найти */
  .hw-rs-ne, .hw-rs-se, .hw-rs-sw, .hw-rs-nw { width: 26px; height: 26px; }
  .hw-rs-ne, .hw-rs-nw { top: -5px; } .hw-rs-se, .hw-rs-sw { bottom: -5px; }
  .hw-rs-ne, .hw-rs-se { right: -5px; } .hw-rs-nw, .hw-rs-sw { left: -5px; }
  .hw-rs-ne, .hw-rs-sw { cursor: nesw-resize; } .hw-rs-se, .hw-rs-nw { cursor: nwse-resize; }
  :is(.hw-rs-ne, .hw-rs-se, .hw-rs-sw, .hw-rs-nw)::after {
    width: max(12px, var(--radius, 16px)); height: max(12px, var(--radius, 16px)); box-sizing: border-box;
    border: 0 solid var(--acc);
  }
  .hw-rs-ne::after { top: 4px; right: 4px; border-width: 3px 3px 0 0; border-top-right-radius: var(--radius, 16px); }
  .hw-rs-se::after { bottom: 4px; right: 4px; border-width: 0 3px 3px 0; border-bottom-right-radius: var(--radius, 16px); }
  .hw-rs-sw::after { bottom: 4px; left: 4px; border-width: 0 0 3px 3px; border-bottom-left-radius: var(--radius, 16px); }
  .hw-rs-nw::after { top: 4px; left: 4px; border-width: 3px 0 0 3px; border-top-left-radius: var(--radius, 16px); }
  .hw-rs-se::after { opacity: 1; border-color: color-mix(in srgb, var(--fg) 42%, transparent); }
  .hw-slot:hover .hw-rs::after { opacity: .6; }
  .hw-slot:hover .hw-rs-se::after { border-color: var(--acc); }
  .hw-slot .hw-rs:hover::after { opacity: 1; }

  /* Координаты 12-колоночной сетки (без inline-стилей ради строгого CSP) */
  .gc-1 { grid-column-start: 1; } .gc-2 { grid-column-start: 2; } .gc-3 { grid-column-start: 3; }
  .gc-4 { grid-column-start: 4; } .gc-5 { grid-column-start: 5; } .gc-6 { grid-column-start: 6; }
  .gc-7 { grid-column-start: 7; } .gc-8 { grid-column-start: 8; } .gc-9 { grid-column-start: 9; }
  .gc-10 { grid-column-start: 10; } .gc-11 { grid-column-start: 11; } .gc-12 { grid-column-start: 12; }

  .gw-3 { grid-column-end: span 3; } .gw-4 { grid-column-end: span 4; } .gw-5 { grid-column-end: span 5; }
  .gw-6 { grid-column-end: span 6; } .gw-7 { grid-column-end: span 7; } .gw-8 { grid-column-end: span 8; }
  .gw-9 { grid-column-end: span 9; } .gw-10 { grid-column-end: span 10; } .gw-11 { grid-column-end: span 11; }
  .gw-12 { grid-column-end: span 12; }

  .gh-2 { grid-row-end: span 2; } .gh-3 { grid-row-end: span 3; } .gh-4 { grid-row-end: span 4; }
  .gh-5 { grid-row-end: span 5; } .gh-6 { grid-row-end: span 6; } .gh-7 { grid-row-end: span 7; }
  .gh-8 { grid-row-end: span 8; } .gh-9 { grid-row-end: span 9; } .gh-10 { grid-row-end: span 10; }

  .update-links { display: flex; flex-wrap: wrap; column-gap: 14px; min-width: 0; }
  .update-links a { white-space: nowrap; max-width: 100%; overflow: hidden; text-overflow: ellipsis; }

  @media (min-width: 861px) and (max-width: 1180px) {
    .home-head-btn span { display: none; }
  }
  @media (min-width: 861px) and (max-width: 990px) {
    .overview-heading .sub { display: none; }
  }
  @media (max-width: 860px) {
    .home-head-btn span { display: none; }
    .home-head-btn { min-width: 38px; min-height: 38px; padding: 0 9px; }
    .home-head-actions { gap: 6px; }
    .overview-heading.is-editing .home-hide-edit-mob { display: none; }
    .overview-heading.is-editing .home-edit-act { flex: 1; min-height: 40px; justify-content: center; }
    .home-editor { padding: 10px 12px; gap: 8px; }
    .he-hint { display: none; }
    .he-chips .btn { min-height: 34px; font-size: 12.5px; }
    .dashboard.custom-grid.is-mobile-grid { max-width: none; margin-inline: 0; }
    .hw-bar-btns .btn { min-width: 36px; min-height: 36px; padding: 0 8px; }
    .update-links { grid-column: 1; flex-direction: column; }
  }
</style>
