import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { deflateRawSync } from "node:zlib";
import { ICON_NAMES, LINE_ATTRS, SHAPE_ATTRS, matchIcons, openZip, packFile, parsePath, readIconJson, readPack } from "./iconPack.js";

function zip(files) {
  const parts = [], index = [];
  let at = 0;
  for (const [name, body, stored] of files) {
    const title = Buffer.from(name), raw = Buffer.from(body), data = stored ? raw : deflateRawSync(raw);
    const head = Buffer.alloc(30);
    head.writeUInt32LE(0x04034b50, 0); head.writeUInt16LE(stored ? 0 : 8, 8); head.writeUInt32LE(data.length, 18); head.writeUInt32LE(raw.length, 22); head.writeUInt16LE(title.length, 26);
    const item = Buffer.alloc(46);
    item.writeUInt32LE(0x02014b50, 0); item.writeUInt16LE(stored ? 0 : 8, 10); item.writeUInt32LE(data.length, 20); item.writeUInt32LE(raw.length, 24); item.writeUInt16LE(title.length, 28); item.writeUInt32LE(at, 42);
    parts.push(head, title, data); index.push(item, title); at += 30 + title.length + data.length;
  }
  const dir = Buffer.concat(index), end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0); end.writeUInt16LE(files.length, 8); end.writeUInt16LE(files.length, 10); end.writeUInt32LE(dir.length, 12); end.writeUInt32LE(at, 16);
  const all = Buffer.concat([...parts, dir, end]);
  return all.buffer.slice(all.byteOffset, all.byteOffset + all.length);
}
const svg = (d) => `<svg viewBox="0 0 24 24"><path d="${d}"/></svg>`;

test("file names of popular packs are understood", () => {
  assert.deepEqual(parsePath("lucide/icons/house.svg"), { name: "house", style: "" });
  assert.deepEqual(parsePath("assets/bold/gear-six-bold.svg"), { name: "gear-six", style: "bold bold" });
  assert.deepEqual(parsePath("ic_fluent_home_24_regular.svg"), { name: "home", style: "regular" });
  assert.deepEqual(parsePath("Buildings/home-4-line.svg"), { name: "home-4", style: "line" });
  assert.deepEqual(parsePath("volume-2.svg"), { name: "volume-2", style: "" });
  assert.deepEqual(parsePath("line.svg"), { name: "line", style: "" });
});

test("one style is chosen for the whole pack", () => {
  const found = matchIcons(["a/fill/house-fill.svg", "a/regular/house.svg", "a/regular/heart.svg", "a/fill/heart-fill.svg", "a/fill/gear.svg", "a/regular/gear.svg", "a/regular/x.svg", "a/other.svg"]);
  assert.equal(found.home, "a/regular/house.svg");
  assert.equal(found.heart, "a/regular/heart.svg");
  assert.equal(found.x, "a/regular/x.svg");
  assert.ok(!("moon" in found));
  // Папки по темам не мешают собрать набор целиком.
  assert.equal(Object.keys(matchIcons(["Media/music-2-line.svg", "System/search-line.svg", "Media/music-2-fill.svg"])).length, 2);
});

test("every panel icon can be replaced", () => {
  const core = readFileSync(new URL("./core.js", import.meta.url), "utf8");
  const body = core.slice(core.indexOf("export const ICONS = {"), core.indexOf("\n};", core.indexOf("export const ICONS = {")));
  const model = readFileSync(new URL("../routes/home-assistant/components/model.js", import.meta.url), "utf8");
  const names = [...body.matchAll(/^ {2}(\w+): `/gm), ...model.matchAll(/^ {2}(\w+): '</gm)].map((m) => m[1]);
  assert.ok(names.length > 60);
  assert.deepEqual([...new Set(names)].filter((name) => !(name in ICON_NAMES)), []);
});

test("zip, svg and json files make the same pack", async () => {
  const archive = zip([["my-icons/house.svg", svg("M1 1")], ["my-icons/heart.svg", svg("M2 2"), true], ["my-icons/readme.txt", "hi"], ["__MACOSX/house.svg", "junk"]]);
  assert.equal(await openZip(archive).read("my-icons/heart.svg"), svg("M2 2"));
  const want = { home: svg("M1 1"), heart: svg("M2 2") };
  const fromZip = await readPack([new File([archive], "cool-icons-main.zip")]);
  assert.deepEqual(fromZip, { name: "cool", author: "", icons: want });
  const fromSvg = await readPack([new File([svg("M1 1")], "house.svg"), new File([svg("M2 2")], "heart.svg")]);
  assert.deepEqual(fromSvg.icons, want);
  const saved = packFile("Мои", { home: '<path d="M1 1"/>' }, "Я", LINE_ATTRS);
  const again = await readPack([new File([saved], "x.json")]);
  assert.equal(again.name, "Мои");
  assert.match(again.icons.home, /stroke-width="1.5".*M1 1/);
  // Скачанный с колонки набор: корень без заливки, иначе линии залились бы цветом.
  assert.match(JSON.parse(packFile("x", { home: '<g stroke="currentColor"/>' }, "", SHAPE_ATTRS)).icons.home, /viewBox="0 0 24 24" fill="none"><g/);
  await assert.rejects(readPack([new File([svg("M1 1")], "unknown-thing.svg")]), /подходящими именами/);
  await assert.rejects(readPack([new File(["nope"], "x.zip")]), /не ZIP/);
});

test("Iconify sets keep their canvas size", () => {
  const pack = readIconJson({ prefix: "ph", info: { name: "Phosphor", author: { name: "PI" } }, width: 256, height: 256, icons: { house: { body: "<path/>" }, "house-bold": { body: "<g/>" }, x: { body: "<b/>", width: 128 } } });
  assert.equal(pack.name, "Phosphor");
  assert.equal(pack.author, "PI");
  assert.match(pack.icons.home, /viewBox="0 0 256 256"><path\/>/);
  assert.match(pack.icons.x, /viewBox="0 0 128 256"/);
});
