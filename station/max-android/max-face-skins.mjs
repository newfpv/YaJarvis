import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const [output, encoder, source] = process.argv.slice(2);
const { encodeGif } = await import(pathToFileURL(encoder));
const themes = JSON.parse(readFileSync(source, "utf8"));
for (const [id, presets] of Object.entries(themes)) {
  const directory = join(output, "skins", id);
  mkdirSync(directory, { recursive: true });
  for (const [name, frames] of Object.entries(presets)) {
    const data = frames.map(({ data, delay }) => ({ data: Uint8Array.from(data), delay }));
    writeFileSync(join(directory, name + ".gif"), encodeGif(data));
  }
}
