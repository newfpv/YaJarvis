// Плагины: данные и действия (поставить, обновить, включить, настроить, удалить).
// Своей страницы у плагинов больше нет — они живут на странице «Подключения» рядом с сервисами (connections.js).
import { writable } from "svelte/store";
import { ask } from "#helpers/ask.js";
import { approved as plApproved } from "#helpers/pluginApproval.js";
import { ICONS, act, api, icon, toast, upload } from "#helpers/core.js";
import { S } from "./panelState.js";
import { pluginNav } from "#helpers/preferences.js";

export const pluginUpdates = writable([]);

export const PL = {
  data: null,
  official: { items: null, error: "", request: null },
  community: { items: null, error: "", request: null },
};
export const PL_KIND = { lua: "Lua", rust: "Плагин", module: "Расширение" };
// Своя иконка установленного плагина (icon: "icon.svg"): одноцветная, красится цветом текста.
// Маска в атрибутах SVG, а не в style: CSP панели запрещает встроенные стили.
let maskSeq = 0;
const ownIcon = (n) => typeof n === "string" && /^[a-z0-9_-]{1,32}\.svg$/.test(n);
const maskedIcon = (id, mask) => `<mask id="${mask}" mask-type="alpha"><image href="/api/plugins/${encodeURIComponent(id)}/icon" width="24" height="24"/></mask><rect width="24" height="24" fill="currentColor" stroke="none" mask="url(#${mask})"/>`;
export const plIcon = (n, id = "") => ownIcon(n) && id
  ? `<svg class="ic" viewBox="0 0 24 24" aria-hidden="true">${maskedIcon(id, "pl-mask-" + ++maskSeq)}</svg>`
  : icon(ICONS[n] ? n : "puzzle");
// Меню и поиск рисуют значок по имени, поэтому своя иконка регистрируется как ещё одно имя.
function navIcon(p) {
  if (!ownIcon(p.icon)) return ICONS[p.icon] ? p.icon : "puzzle";
  const name = "plugin:" + p.id;
  Object.defineProperty(ICONS, name, { configurable: true, enumerable: true, get: () => maskedIcon(p.id, "pl-mask-" + ++maskSeq) });
  return name;
}
export const plSize = (b) => (b < 1048576 ? `${Math.max(1, Math.round(b / 1024))} КБ` : `${(b / 1048576).toFixed(1).replace(".", ",")} МБ`);

export async function plLoad() {
  try { PL.data = await api("GET", "/api/plugins"); } catch (e) { toast(e.message, true); }
  syncNav();
  return PL.data;
}

// Каждый установленный плагин — своя вкладка в группе «Плагины».
function syncNav() {
  const installed = PL.data?.installed || [];
  pluginUpdates.set(
    installed
      .filter((p) => plHasUpdate(p))
      .map((p) => {
        const cat = plCatItem(p);
        return {
          id: p.id,
          name: p.name || p.id,
          from: p.version || "",
          to: cat?.version || cat?.release_tag || "",
        };
      }),
  );
  pluginNav.set(installed.map((p) => [
    "Плагины", p.name || p.id, "/plugins/" + encodeURIComponent(p.id), navIcon(p), (p.description || "") + " " + p.id, plHasUpdate(p),
  ]).sort((a, b) => a[1].localeCompare(b[1], "ru")));
}

export function plCatalog(fresh, scope = "official") {
  const catalog = PL[scope];
  if (catalog.request) return catalog.request;
  catalog.request = api("GET", `/api/plugins/catalog?scope=${scope}${fresh ? "&fresh=1" : ""}`).then((r) => {
    if (!Array.isArray(r.items)) throw new Error("Колонка вернула неверный формат каталога.");
    const items = r.items.filter((item) => item.official === (scope === "official"));
    catalog.error = r.error || "";
    if (scope === "official" && !items.length) {
      catalog.error ||= "Колонка вернула пустой официальный каталог.";
    } else if (!catalog.error || items.length) {
      catalog.items = items;
    }
  }).catch((error) => {
    catalog.error = error.message;
  }).finally(() => {
    catalog.request = null;
    syncNav();
  });
  return catalog.request;
}

export const plOfficialItems = () => PL.official.items || [];
export function plInstalled(id) { return (PL.data?.installed || []).find((p) => p.id === id); }
const repoKey = value => String(value || "").trim().replace(/^https?:\/\/github\.com\//i, "")
  .replace(/\/+$/, "").replace(/\.git$/i, "").toLowerCase();
const sameRepo = (a, b) => !!repoKey(a) && repoKey(a) === repoKey(b);

// For official packages repo is the installer catalog, source is the plugin's own repository.
export function plSourceUrl(x) {
  const owner = plRepo().split("/")[0];
  const sources = x.official
    ? [x.source, x.id && owner + "/yajarvis-plugin-" + x.id]
    : [x.inst?.source, x.repo, x.source, x.url, x.inst?.homepage];
  for (const source of sources) {
    const repo = String(source || "").trim().replace(/^https?:\/\/github\.com\//i, "")
      .replace(/\/+$/, "").replace(/\.git$/i, "");
    if (/^[\w.-]+\/[\w.-]+$/.test(repo) && !repo.split("/").some(part => part === "." || part === "..")) {
      return "https://github.com/" + repo;
    }
  }
  return "";
}

// Only the repository the user installed may supply updates, even if a fork has the same id.
export function plCatItem(p) {
  return p.official ? plOfficial(p.id) : communityCatalog().get(repoKey(p.source));
}

function versionParts(raw) {
  const match = /^v?(\d+(?:\.\d+)*)(?:-([a-z\d.-]+))?(?:\+[a-z\d.-]+)?$/i.exec(String(raw || "").trim());
  return match && [match[1].split(".").map(Number), match[2]?.split(".")];
}

export function plHasUpdate(p, catalog = plCatItem(p)) {
  if (!catalog || p.kind === "module") return false;
  const a = versionParts(catalog.version || catalog.release_tag), b = versionParts(p.version);
  if (!a || !b) return false;
  for (let i = 0; i < Math.max(a[0].length, b[0].length); i++) {
    const diff = (a[0][i] || 0) - (b[0][i] || 0);
    if (diff) return diff > 0;
  }
  if (!a[1] || !b[1]) return !a[1] && !!b[1];
  for (let i = 0; i < Math.max(a[1].length, b[1].length); i++) {
    const x = a[1][i], y = b[1][i];
    if (x === y) continue;
    if (!x || !y) return !!x;
    const nx = /^\d+$/.test(x), ny = /^\d+$/.test(y);
    return nx !== ny ? ny : nx ? Number(x) > Number(y) : x > y;
  }
  return false;
}
export function plUpdateCandidates() {
  return (PL.data?.installed || []).filter((p) => plHasUpdate(p)
    || (!p.official && /^[\w.-]+\/[\w.-]+$/.test(p.source) && !plCatItem(p)?.version && !plCatItem(p)?.release_tag));
}
const updateRequest = (p) => ({ id: p.id, repo: p.source, expected_version: plCatItem(p)?.version || "", update: true });
export function plDescription(p, catalog = plCatItem(p)) {
  const values = p.official ? [catalog?.description, p.description] : [p.description, catalog?.description];
  return values.find((value) => value && !/\?{3,}/.test(value)) || "";
}
export function plOfficial(id) { return plOfficialItems().find((c) => c.id === id); }
export const plRepo = () => PL.data?.repo || S.repo || "newfpv/YaJarvis";

// plItems — всё, что можно показать: каталог плюс установленное, чего в каталоге нет (из файла, снятое с каталога).
function communityCatalog() {
  const community = new Map();
  for (const entry of PL.community.items || []) {
    const key = repoKey(entry.repo) || entry.id;
    const previous = community.get(key);
    if (!previous || !previous.version && entry.version ||
        plHasUpdate({ version: previous.version || previous.release_tag }, entry)) community.set(key, entry);
  }
  return community;
}
export function plItems() {
  const inst = PL.data?.installed || [];
  const out = [...plOfficialItems(), ...communityCatalog().values()].map((c) => {
    const p = inst.find((p) => (c.official ? p.official && p.id === c.id : !p.official && sameRepo(p.source, c.repo)));
    return { ...c, id: p?.id || c.id, name: p?.name || c.name, description: p ? plDescription(p, c) : c.description, inst: p };
  });
  for (const p of inst) {
    if (out.some((x) => x.inst === p)) continue;
    out.push({ id: p.id, repo: p.source, name: p.name, description: plDescription(p), category: p.category, icon: p.icon, kind: p.kind,
      version: p.version, author: p.author, official: p.official, url: p.homepage, inst: p });
  }
  return out;
}

// plState — коротко для плитки: что с плагином сейчас.
export function plState(x) {
  const p = x.inst;
  if (!p) return { cls: "", text: "не установлен" };
  if (p.error) return p.error.startsWith("заработает") ? { cls: "warn", text: "ждёт обновления" } : { cls: "bad", text: "ошибка" };
  if (plHasUpdate(p, x)) return { cls: "warn", text: "доступно " + (x.version || x.release_tag) };
  if (!p.enabled) return { cls: "", text: "выключен" };
  return p.running ? { cls: "ok", text: "работает" } : { cls: "warn", text: "запускается" };
}

export async function plInstall(repo, id, then) {
  await act(null, async () => {
    const r = await plApproved((approved) => api("POST", "/api/plugins/install", { repo, id, approved, ask: true }));
    if (!r) return;
    if (r.restarting && !await waitModuleChange()) return;
    await verifyInstall([r.plugin], r.reboot_from);
    toast(`«${r.plugin?.name || id}» установлен`);
    await then?.();
  });
}

export async function plUpdate(btn, id, then) {
  const p = plInstalled(id);
  if (!p || !plHasUpdate(p)) return;
  await act(btn, async () => {
    const r = await plApproved((approved) => api("POST", "/api/plugins/install", { ...updateRequest(p), approved }));
    if (!r) return;
    await verifyInstall([r.plugin], r.reboot_from);
    await then?.();
    toast(r.changed ? "Плагин обновлён" : "Уже установлена актуальная версия");
  });
}

export async function plUpdateAll(then) {
  const plugins = plUpdateCandidates();
  await act(null, async () => {
    const r = await api("POST", "/api/plugins/update-all", plugins.map(updateRequest));
    // Новые версии, которым нужно больше доступа, ждут решения по одной.
    for (const id of r.consent || []) {
      const p = plugins.find((plugin) => plugin.id === id);
      const one = await plApproved((approved) => api("POST", "/api/plugins/install", { ...updateRequest(p), approved }));
      if (one?.changed) { r.updated.push(one.plugin); r.reboot_from ||= one.reboot_from; }
    }
    await verifyInstall(r.updated, r.reboot_from);
    await then?.();
    const summary = `Обновлено плагинов: ${r.updated.length}`;
    const errors = r.errors.map(({ id, error }) => `${plugins.find((p) => p.id === id)?.name || id}: ${error}`);
    if (errors.length) throw new Error([summary, ...errors].join(". "));
    toast(r.updated.length ? summary : "Плагины уже актуальны");
  });
}

async function verifyInstall(manifests, rebootFrom) {
  if (rebootFrom) {
    toast("Колонка перезагружается. Жду подключения…");
    const deadline = Date.now() + 120_000;
    while (Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 1500));
      try {
        const res = await fetch("/healthz", { cache: "no-store", signal: AbortSignal.timeout(2000) });
        const boot = res.ok && (await res.json()).boot_id;
        if (boot && boot !== rebootFrom) break;
      } catch { /* The speaker is restarting. */ }
    }
  }
  PL.data = await api("GET", "/api/plugins");
  syncNav();
  if (rebootFrom && (!PL.data.boot_id || PL.data.boot_id === rebootFrom)) throw new Error("Колонка не подтвердила перезагрузку");
  for (const m of manifests) {
    const p = plInstalled(m.id);
    if (!p || p.version !== m.version) throw new Error(`Колонка не подтвердила установку «${m.name}» ${m.version}`);
    if (p.enabled && !p.running) throw new Error(`«${p.name}» ${p.version}: ${p.error || "не запустился"}`);
  }
}

export async function plEnable(id, on, then) {
  await act(null, async () => { await api("POST", `/api/plugins/${encodeURIComponent(id)}/enable`, { on }); await plLoad(); await then?.(); }, on ? "Плагин включён" : "Плагин выключен");
}

export async function plSave(btn, id, vals, then) {
  await act(btn, async () => { await api("POST", `/api/plugins/${encodeURIComponent(id)}/settings`, vals); await plLoad(); await then?.(); }, "Сохранено");
}

export async function plRemove(btn, id, then) {
  const p = plInstalled(id);
  const data = ["home", "vpn", "youtube"].includes(p?.id)
    ? "Его настройки и сохранённое в нём сотрутся. Вход в аккаунты и ключи останутся на колонке."
    : "Настройки, токены и всё, что в нём сохранено (например, список), сотрутся: после новой установки их придётся вводить заново.";
  const linked = p?.kind === "module" ? " Код будет освобождён после перехода на точную сборку без этого модуля. Колонка применит её автоматически, если она есть в релизе и автообновление включено." : "";
  if (!await ask(`Удалить плагин «${p?.name || id}»? ${data}${linked}`)) return;
  await act(btn, async () => { const r = await api("DELETE", `/api/plugins/${encodeURIComponent(id)}`); if (r.restarting && !await waitModuleChange()) return; await plLoad(); await then?.(); }, "Плагин удалён");
}

async function waitModuleChange() {
  toast("Применяю изменения. Панель переподключится сама");
  for (let n = 0; n < 90; n++) {
    await new Promise((resolve) => setTimeout(resolve, 1000));
    try {
      const state = await api("GET", "/api/plugins");
      if (!state.composition_pending) { location.reload(); return true; }
    } catch { /* The speaker is restarting. */ }
  }
  throw new Error("Колонка не подтвердила применение изменений");
}

export async function plUpload(file, then) {
  await act(null, async () => {
    const r = await plApproved((approved) => upload("POST", "/api/plugins/upload?approved=" + approved, file));
    if (!r) return;
    await verifyInstall([r.plugin], r.reboot_from);
    toast(`«${r.plugin?.name}» установлен`);
    await then?.(r.plugin);
  });
}
