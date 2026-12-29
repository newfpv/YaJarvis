// Свои наборы иконок: список на колонке, включённый набор и загрузка новых.
import { api, setIconPack } from "#helpers/core.js";
import { reload } from "#state/panelState.js";

let applied = "";

/** Выбор «всегда стандартные»; пустой выбор — как в теме. */
export const STANDARD = "standard";

/** Приводит значки панели к тому, что включено на колонке: свой выбор важнее набора темы. */
export async function applyIconPack(panel) {
  const { active = "", revision = 0 } = panel?.icons || {};
  const theme = active ? "" : `${panel?.theme?.active} ${panel?.theme?.revision}`;
  const key = active === STANDARD ? "" : `${active} ${revision} ${theme}`;
  if (key === applied) return;
  applied = key;
  if (!key) return setIconPack(null);
  try {
    const pack = await api("GET", "/api/panel/icons/current");
    if (applied === key) setIconPack(pack.icons);
  } catch {
    // Без набора панель просто рисует стандартные значки; попробуем при следующем обновлении состояния.
    if (applied === key) applied = "";
  }
}

export const loadIconPacks = () => api("GET", "/api/panel/icons");
export const loadIconPack = (id) => api("GET", "/api/panel/icons/" + encodeURIComponent(id));

export async function addIconPack(pack) {
  const res = await api("POST", "/api/panel/icons", { ...pack, activate: true });
  await reload();
  return res;
}

export async function chooseIconPack(id) {
  await api("PUT", "/api/panel/icons/active", { id });
  await reload();
}

export async function removeIconPack(id) {
  await api("DELETE", "/api/panel/icons/" + encodeURIComponent(id));
  await reload();
}
