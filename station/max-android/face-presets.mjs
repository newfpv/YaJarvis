import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const [output, encoder] = process.argv.slice(2);
const { encodeGif, width, height } = await import(pathToFileURL(encoder));

const brightness = { ".": 0, ":": 55, "+": 125, "#": 198, "@": 255 };
const eyes = [
  ".+##+.",
  "+#@@#+",
  "#@@@@#",
  "+#@@#+",
  ".+##+.",
];
const blink = ["......", "......", ":####:", ".++++.", "......"];
const expressions = {
  joy: ["......", "..##..", ".#@@#.", "#@++@#", ".+..+."],
  surprise: [".####.", "#@@@@#", "@@@@@@", "#@@@@#", ".####."],
  empathy: ["......", "....++", "..+###", ".+#@@+", ".+##+."],
};
const mouths = [
  ["+.....+", ".#####.", "..+++.."],
  [".+###+.", "+#:::#+", ".+###+."],
  ["..+#+..", ".+:::+.", ".#...#.", ".+###+."],
  ["..+#+..", ".#:::#.", "+#...#+", ".#:::#.", "..###.."],
];

function face({ mouth = 0, eyesClosed = false, look = 0, expression } = {}) {
  const data = new Uint8Array(width * height);
  const paint = (x, y, rows) => {
    for (const [dy, row] of rows.entries()) {
      for (const [dx, shade] of [...row].entries()) {
        data[(y + dy) * width + x + dx] = brightness[shade];
      }
    }
  };
  const leftEye = eyesClosed ? blink : expressions[expression] ?? eyes;
  const rightEye = expression === "empathy" ? leftEye.map(row => [...row].reverse().join("")) : leftEye;
  paint(4 + look, 4, leftEye);
  paint(15 + look, 4, rightEye);
  paint(9, mouth === 3 ? 10 : 11, mouths[mouth]);
  return data;
}

function save(name, frames) {
  writeFileSync(join(output, name + ".gif"), encodeGif(frames));
}

save("listening", [
  { data: face(), delay: 82 },
  { data: face({ eyesClosed: true }), delay: 10 },
  { data: face(), delay: 68 },
]);

save("thinking", [
  { data: face({ look: -1 }), delay: 42 },
  { data: face(), delay: 24 },
  { data: face({ look: 1 }), delay: 58 },
  { data: face(), delay: 36 },
]);

save("speaking", [{ data: face(), delay: 160 }, { data: face(), delay: 2 }]);
for (let mouth = 0; mouth < mouths.length; mouth++) {
  save("mouth-" + mouth, [{ data: face({ mouth }), delay: 160 }]);
  for (const expression of Object.keys(expressions)) {
    save(expression + "-" + mouth, [{ data: face({ mouth, expression }), delay: 160 }]);
  }
}
