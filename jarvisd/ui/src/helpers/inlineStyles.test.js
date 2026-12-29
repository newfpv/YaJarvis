// node --test jarvisd/ui/src/helpers/inlineStyles.test.js
// Панель отдаётся с Content-Security-Policy без 'unsafe-inline' для стилей (jarvis/core/src/web/mod.rs),
// поэтому style="…" в разметке на колонке не применяется: скрытое остаётся видимым, цвета пропадают.
// Стили, которые Svelte ставит сам (style={…}, style:свойство), идут через CSSOM и работают.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

function files(dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    return entry.isDirectory() ? files(path) : path.endsWith(".svelte") ? [path] : [];
  });
}

test("в разметке панели нет встроенных стилей", () => {
  const root = join(import.meta.dirname, "..");
  for (const path of files(root)) {
    const found = readFileSync(path, "utf8").split("\n").findIndex((line) => /\sstyle="[^"{]*"/.test(line));
    assert.equal(found, -1, `${path}:${found + 1}: перенесите стиль в класс`);
  }
});
