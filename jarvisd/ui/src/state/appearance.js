import { writable } from "svelte/store";
import { appearanceKey, defaultAppearance, normalizeAppearance, parseAppearance } from "#helpers/appearance.js";

export const appearance = writable(defaultAppearance());

export function initAppearance() {
  const root = document.documentElement;
  try { appearance.set(parseAppearance(localStorage.getItem(appearanceKey))); } catch {}
  const unsubscribe = appearance.subscribe(value => {
    if (value.theme === "meow") {
      root.dataset.yajarvisTheme = "meow";
      root.dataset.yajarvisPalette = value.palette;
      root.dataset.yajarvisDensity = value.density;
    } else {
      delete root.dataset.yajarvisTheme;
      delete root.dataset.yajarvisPalette;
      delete root.dataset.yajarvisDensity;
    }
  });
  function sync(event) {
    if (event.key === appearanceKey || event.key === null) {
      try { appearance.set(parseAppearance(localStorage.getItem(appearanceKey))); } catch {}
    }
  }
  window.addEventListener("storage", sync);
  return () => {
    unsubscribe();
    window.removeEventListener("storage", sync);
    delete root.dataset.yajarvisTheme;
    delete root.dataset.yajarvisPalette;
    delete root.dataset.yajarvisDensity;
  };
}

export function saveAppearance(value) {
  const next = normalizeAppearance(value);
  appearance.set(next);
  try {
    localStorage.setItem(appearanceKey, JSON.stringify(next));
    return true;
  } catch {
    return false;
  }
}
