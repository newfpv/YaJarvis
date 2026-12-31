import assert from "node:assert/strict";
import test from "node:test";
import { EXTRA_COLORS, SCHEME_COLORS, accentOf, autoColor, contrast, extraColors, fromHsl, paletteFrom, schemeColors, switchScheme, themeVars, unreadable } from "./themeColors.js";

const emerald = { vars: { "--bg0": "#0c1311", "--card": "#16221E", "--fg": "#edf7f3", "--fg2": "#9fbdb2", "--acc": "#3ccf7a",
  "--raise": "#1e2e29", "--acc-soft": "#173626", "--on-acc": "#082013", "--ok": "#45e08a", "--radius": "12px" } };

test("a copied theme keeps its own shades until their source colour changes", () => {
  const colors = schemeColors(emerald.vars, "dark");
  const same = themeVars(emerald, colors, 12);
  assert.equal(same["--raise"], "#1e2e29");
  assert.equal(same["--acc-soft"], "#173626");
  assert.equal(same["--radius"], "12px");
  const blue = themeVars(emerald, { ...colors, "--acc": "#4080ff" }, 16);
  assert.equal(blue["--raise"], "#1e2e29");
  assert.ok(!("--acc-soft" in blue) && !("--on-acc" in blue), "оттенки старого акцента должен вывести сервер");
  assert.ok(!("--raise" in themeVars(emerald, { ...colors, "--card": "#222222" }, 16)));
  assert.deepEqual(Object.keys(themeVars(null, colors, 16)).length, 9);
});

test("switching the scheme never leaves dark text on a dark page", () => {
  const dark = { ...SCHEME_COLORS.dark, "--acc": "#4080ff" };
  const light = switchScheme(dark, "light");
  assert.equal(light["--bg0"], SCHEME_COLORS.light["--bg0"]);
  assert.equal(light["--acc"], "#4080ff");
  assert.deepEqual(unreadable(light), []);
  assert.equal(switchScheme(light, "light"), light);
});

test("unreadable palettes are reported", () => {
  assert.deepEqual(unreadable(SCHEME_COLORS.dark), []);
  assert.ok(contrast("#000000", "#ffffff") > 20.9);
  assert.equal(unreadable({ ...SCHEME_COLORS.dark, "--fg2": "#33333d" }).length, 2);
});

test("a palette from any accent is readable in both schemes", () => {
  for (const scheme of ["dark", "light"]) {
    for (let h = 0; h < 360; h += 20) {
      for (const [s, l] of [[1, 0.5], [0.4, 0.2], [0.9, 0.85], [0, 0.5]]) {
        const colors = paletteFrom(fromHsl(h, s, l), scheme);
        assert.deepEqual(unreadable(colors), [], `${scheme} ${h} ${s} ${l}`);
        assert.ok(contrast(colors["--acc"], colors["--card"]) >= 3, `акцент виден: ${scheme} ${h} ${s} ${l}`);
      }
    }
  }
});

test("extra colours are saved only when they are picked", () => {
  const colors = schemeColors(emerald.vars, "dark");
  assert.deepEqual(extraColors(emerald.vars), { "--raise": "#1e2e29", "--ok": "#45e08a" });
  assert.equal(themeVars(emerald, colors, 12, { "--ok": "#00ff00" })["--ok"], "#00ff00");
  const auto = themeVars(emerald, colors, 12, {});
  assert.ok(!("--ok" in auto) && !("--raise" in auto) && auto["--acc-soft"] === "#173626");
  assert.equal(themeVars(null, colors, 12, { "--line": "#ff0000" })["--soft-line"], "#ff0000");
  for (const [key] of EXTRA_COLORS) assert.match(autoColor(key, colors, "dark"), /^#[0-9a-f]{6}$/, key);
});

test("the accent of a picture is its most vivid colour", () => {
  const paint = (parts) => parts.flatMap(([rgb, n]) => Array.from({ length: n }, () => [...rgb, 255]).flat());
  assert.equal(accentOf(paint([[[128, 128, 128], 900], [[20, 90, 220], 60], [[200, 190, 190], 300]])), "#145adc");
  assert.equal(accentOf(paint([[[90, 90, 90], 500]])), "", "чёрно-белая картинка");
  assert.equal(accentOf([]), "");
});
