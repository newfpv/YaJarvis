import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { GOOGLE_FONTS, fileWeight, fontHref, fontName, isVariable, readFont } from "./fonts.js";

test("Google Fonts links ask for every weight the font has", () => {
  assert.equal(fontHref("Golos Text"), "https://fonts.googleapis.com/css2?family=Golos+Text:wght@400..900&display=swap");
  assert.match(fontHref("PT Sans"), /family=PT\+Sans:wght@400;700&/);
  assert.match(fontHref("Some Font"), /\/css\?family=Some\+Font:400,/);
  for (const [name, weights] of Object.entries(GOOGLE_FONTS)) {
    assert.match(name, /^[A-Za-z][A-Za-z0-9 ]{1,39}$/);
    assert.match(weights, /^\d+\.\.\d+$|^\d+(;\d+)*$/);
  }
});

test("weight and name come from the file name", () => {
  assert.deepEqual(["Inter-Bold.ttf", "Inter-SemiBold.woff2", "Inter-ExtraLight.otf", "Inter.ttf", "font-800.woff", "Inter_Light.ttf", "Inter-Regular.ttf"].map(fileWeight),
    ["700", "600", "200", "400", "800", "300", "400"]);
  assert.deepEqual(["Inter-Bold.ttf", "Golos_Text-SemiBold.woff2", "Rubik[wght].ttf", "Rubik-VariableFont_wght.ttf", "Boldini.ttf", "Bold.ttf"].map(fontName),
    ["Inter", "Golos Text", "Rubik", "Rubik", "Boldini", "Свой шрифт"]);
});

test("variable fonts are recognised by their tables", () => {
  const own = readFileSync(new URL("../manrope-latin.woff2", import.meta.url));
  assert.equal(isVariable(own.buffer.slice(own.byteOffset, own.byteOffset + own.length)), true);
  const sfnt = (tags) => { const b = Buffer.alloc(12 + tags.length * 16); b.writeUInt32BE(0x00010000, 0); b.writeUInt16BE(tags.length, 4); tags.forEach((t, i) => b.write(t, 12 + i * 16, "latin1")); return b.buffer.slice(b.byteOffset, b.byteOffset + b.length); };
  assert.equal(isVariable(sfnt(["cmap", "fvar"])), true);
  assert.equal(isVariable(sfnt(["cmap", "glyf"])), false);
  assert.equal(isVariable(new ArrayBuffer(8)), false);
});

test("several files become weights of one font", async () => {
  const file = (name) => new File([new Uint8Array(40)], name);
  const font = await readFont([file("Inter-Regular.ttf"), file("Inter-Bold.ttf"), file("Inter-BoldItalic.ttf")]);
  assert.equal(font.name, "Inter");
  assert.deepEqual(font.faces.map((face) => face.weight), ["400", "700"]);
  assert.equal(Buffer.from(font.faces[0].data, "base64").length, 40);
  await assert.rejects(readFont([]), /не выбраны/);
});
