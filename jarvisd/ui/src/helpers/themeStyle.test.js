import assert from "node:assert/strict";
import { test } from "node:test";
import { readFileSync } from "node:fs";
import { BACKGROUNDS, BUTTONS, DENSITY, HEADERS, SHADOWS, WALLPAPER_FIT, backgroundColors, withStyle } from "./themeStyle.js";

test("an empty choice leaves no field in the theme", () => {
  assert.deepEqual(withStyle({ shadow: "deep", border: 2 }, "shadow", ""), { border: 2 });
  assert.deepEqual(withStyle({}, "border", 0), { border: 0 }, "ноль — это выбор «без рамки»");
  assert.deepEqual(withStyle({ still: true }, "still", false), {});
  assert.equal(backgroundColors("gradient"), 2);
  assert.equal(backgroundColors(""), 0);
});

test("the core knows every option of the editor", () => {
  const core = readFileSync(new URL("../../../../jarvis/core/src/web/theme_style.rs", import.meta.url), "utf8");
  for (const [field, options] of Object.entries({ shadow: SHADOWS, buttons: BUTTONS, headers: HEADERS, density: DENSITY, background: BACKGROUNDS, wallpaper_fit: WALLPAPER_FIT })) {
    const known = new RegExp(`known\\(&mut self\\.${field}, &\\[([^\\]]*)\\]`).exec(core)?.[1].match(/[a-z]+/g);
    assert.deepEqual([...known].sort(), options.map(([id]) => id).filter(Boolean).sort(), field);
  }
});
