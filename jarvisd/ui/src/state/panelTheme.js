// Темы оформления, онлайн-каталог тем и раскладка виджетов главной страницы.
import { api, toast } from "#helpers/core.js";
import { fontHref } from "#helpers/fonts.js";
import { reload } from "#state/panelState.js";

let appliedRevision = -1;
let latest = null;

export function applyThemeCss(revision) {
  if (typeof document === "undefined") return;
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
  const res = await api("POST", "/api/panel/themes/install", {
    id: item.id || "",
    repo: item.repo || "",
    default_branch: item.default_branch || "main",
    official: Boolean(item.official),
    activate,
  });
  if (activate) forceReloadThemeCss(res.revision);
  await reload().catch(() => {});
  toast(res.warning || `Тема «${res.theme?.name || item.name}» установлена`, Boolean(res.warning));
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
