// Темы оформления, онлайн-каталог тем и раскладка виджетов главной страницы.
import { ask } from "#helpers/ask.js";
import { api, toast } from "#helpers/core.js";
import { fontHref } from "#helpers/fonts.js";
import { keepStyles } from "#helpers/keepStyles.js";
import { reload } from "#state/panelState.js";

let appliedRevision = -1;
let latest = null;
// «/themes?plain» открывает панель без темы: сменить её можно, даже если чужие стили спрятали кнопки.
let plain = typeof location !== "undefined" && new URLSearchParams(location.search).has("plain");

export function applyThemeCss(revision) {
  if (typeof document === "undefined") return;
  if (plain) return document.getElementById("jarvis-theme-css")?.remove();
  const rev = Number(revision ?? 0);
  if (appliedRevision === rev && document.getElementById("jarvis-theme-css")) return;
  appliedRevision = rev;

  const next = document.createElement("link");
  next.rel = "stylesheet";
  next.href = `/api/panel/theme.css?v=${rev}-${Date.now()}`;
  next.dataset.theme = "";
  latest = next;
  next.addEventListener("load", () => {
    // Тему успели сменить ещё раз: эти стили уже не нужны. Иначе от прошлой темы оставался её CSS.
    if (latest !== next) return next.remove();
    for (const old of document.querySelectorAll("#jarvis-theme-css, link[data-theme]")) {
      if (old !== next) old.remove();
    }
    next.id = "jarvis-theme-css";
    syncMetaColors();
    syncGoogleFont();
  }, { once: true });
  next.addEventListener("error", () => {
    next.remove();
    if (latest === next) appliedRevision = -1;
  }, { once: true });
  document.head.appendChild(next);
}

export function forceReloadThemeCss(revision) {
  plain = false;
  appliedRevision = -1;
  applyThemeCss(revision ?? Date.now());
}

function syncMetaColors() {
  try {
    const cs = getComputedStyle(document.documentElement);
    const bg = cs.getPropertyValue("--bg").trim();
    const scheme = cs.colorScheme || "dark";
    const metaTheme = document.querySelector('meta[name="theme-color"]');
    if (metaTheme && bg) metaTheme.setAttribute("content", bg);
    const metaScheme = document.querySelector('meta[name="color-scheme"]');
    if (metaScheme) metaScheme.setAttribute("content", scheme);
  } catch { /* ignore */ }
}

// Шрифт Google подключаем отдельной ссылкой: пока он грузится или недоступен, панель уже работает.
function syncGoogleFont() {
  const name = getComputedStyle(document.documentElement).getPropertyValue("--google-font").trim();
  const old = document.querySelector("link[data-google-font]");
  if ((old?.dataset.googleFont || "") === name) return;
  old?.remove();
  if (!name) return;
  const link = document.createElement("link");
  link.rel = "stylesheet";
  link.href = fontHref(name);
  link.dataset.googleFont = name;
  document.head.append(link);
}

export async function loadThemes() {
  return api("GET", "/api/panel/themes");
}

export async function activateTheme(id, { overrides, resetOverrides = false } = {}) {
  const res = await api("PUT", "/api/panel/themes/active", {
    id,
    overrides,
    reset_overrides: resetOverrides,
  });
  forceReloadThemeCss(res.theme?.revision);
  await reload().catch(() => {});
  return res;
}

// Примерка: стили несохранённой темы лежат отдельным листом, а листок включённой темы на это время выключен.
let trial = null;
let trialTurn = 0;

export async function tryTheme(payload) {
  const turn = ++trialTurn;
  const { css } = await api("POST", "/api/panel/themes/preview", payload);
  if (turn !== trialTurn) return;
  trial ??= new CSSStyleSheet();
  trial.replaceSync(css);
  if (!document.adoptedStyleSheets.includes(trial)) document.adoptedStyleSheets = [...document.adoptedStyleSheets, trial];
  const link = document.getElementById("jarvis-theme-css");
  if (link) link.disabled = true;
  syncMetaColors();
  syncGoogleFont();
}

export function endThemeTrial() {
  trialTurn++;
  if (!trial || !document.adoptedStyleSheets.includes(trial)) return;
  document.adoptedStyleSheets = document.adoptedStyleSheets.filter((sheet) => sheet !== trial);
  const link = document.getElementById("jarvis-theme-css");
  if (link) link.disabled = false;
  syncMetaColors();
  syncGoogleFont();
}

export async function saveCustomTheme(payload) {
  const res = await api("POST", "/api/panel/themes", payload);
  if (payload.activate !== false) {
    forceReloadThemeCss(res.revision);
  }
  await reload().catch(() => {});
  return res;
}

export async function deleteCustomTheme(id) {
  const res = await api("DELETE", `/api/panel/themes/${encodeURIComponent(id)}`);
  forceReloadThemeCss(res.revision);
  await reload().catch(() => {});
  return res;
}

export async function importThemeFile(file, activate = true) {
  const buf = await file.arrayBuffer();
  const baseName = file.name.replace(/\.(theme\.)?(json|css|zip)$/i, "") || "Тема";
  const r = await fetch(`/api/panel/themes/import?activate=${Boolean(activate)}`, {
    method: "POST",
    headers: {
      "X-Jarvis": "1",
      "X-Theme-Name": encodeURIComponent(baseName),
      "Content-Type": file.type || "application/octet-stream",
    },
    body: buf,
    credentials: "same-origin",
  });
  let d = {};
  try { d = await r.json(); } catch {}
  if (!r.ok) throw new Error(d.error || `Ошибка ${r.status}`);
  if (activate) forceReloadThemeCss(d.revision);
  await reload().catch(() => {});
  return d;
}

export async function uploadThemeWallpaper(id, file) {
  const buf = await file.arrayBuffer();
  const r = await fetch(`/api/panel/themes/${encodeURIComponent(id)}/wallpaper`, {
    method: "POST",
    headers: {
      "X-Jarvis": "1",
      "X-File-Name": encodeURIComponent(file.name),
      "Content-Type": file.type || "application/octet-stream",
    },
    body: buf,
    credentials: "same-origin",
  });
  let d = {};
  try { d = await r.json(); } catch {}
  if (!r.ok) throw new Error(d.error || `Ошибка ${r.status}`);
  forceReloadThemeCss(d.revision);
  await reload().catch(() => {});
  return d;
}

export async function deleteThemeWallpaper(id) {
  const res = await api("DELETE", `/api/panel/themes/${encodeURIComponent(id)}/wallpaper`);
  forceReloadThemeCss(res.revision);
  await reload().catch(() => {});
  return res;
}

export function exportThemeUrl(id, format = "") {
  const q = format ? `?format=${encodeURIComponent(format)}` : "";
  return `/api/panel/themes/${encodeURIComponent(id)}/export${q}`;
}

export async function loadThemeCatalog(scope = "official", fresh = false) {
  return api("GET", `/api/panel/themes/catalog?scope=${encodeURIComponent(scope)}${fresh ? "&fresh=true" : ""}`);
}

export async function installCatalogTheme(item, activate = true) {
  const install = async (allow_css) => {
    const res = await api("POST", "/api/panel/themes/install", {
      id: item.id || "",
      repo: item.repo || "",
      default_branch: item.default_branch || "main",
      official: Boolean(item.official),
      activate,
      allow_css,
    });
    if (activate) forceReloadThemeCss(res.revision);
    await reload().catch(() => {});
    return res;
  };
  let res = await install(false);
  const name = res.theme?.name || item.name;
  // Чужие стили подключаем, только когда человек прочитал, чем они опасны (#594).
  if (res.css_skipped && await ask({
    title: `У темы «${name}» есть свои стили`,
    text: "Сейчас поставлены цвета, обои, шрифт и иконки. Свои стили меняют саму панель: могут спрятать кнопку или подменить надпись. "
      + "Загружать что-то с чужих сайтов они не могут. Подключайте, если доверяете автору темы.\n\n"
      + "Не понравятся — отключатся сами: через 20 секунд панель вернёт всё как было, если вы не нажмёте «Оставить». "
      + "Позже хватит сказать «Джарвис, сбрось тему».",
    ok: "Подключить стили",
    no: "Только цвета",
    danger: true, // по случайному Enter останутся только цвета
  })) {
    res = await install(true);
    if (!await keepStyles(name)) {
      const off = await api("DELETE", `/api/panel/themes/${encodeURIComponent(res.theme.id)}/css`);
      forceReloadThemeCss(off.revision);
      await reload().catch(() => {});
      res = { ...res, css_skipped: true };
    }
  }
  toast(res.css_skipped ? `Тема «${name}» установлена без своих стилей` : res.warning || `Тема «${name}» установлена`,
    !res.css_skipped && Boolean(res.warning));
  return res;
}

export async function loadHomeWidgetsMeta() {
  return api("GET", "/api/panel/widgets");
}

export async function saveHomeLayout(home) {
  const res = await api("PUT", "/api/panel/home", home);
  await reload().catch(() => {});
  return res;
}
