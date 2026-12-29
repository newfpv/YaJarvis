import assert from "node:assert/strict";
import test from "node:test";
import { SCHEME_COLORS, contrast, schemeColors, switchScheme, themeVars, unreadable } from "./themeColors.js";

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
