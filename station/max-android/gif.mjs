export const width = 25;
export const height = 16;
const pixels = width * height;

export function encodeGif(frames) {
  if (!frames.length || frames.length > 40 || frames.some(({ data, delay }) =>
    !(data instanceof Uint8Array) || data.length !== pixels || !Number.isInteger(delay) || delay < 2 || delay > 500)) {
    throw new Error("Неверные параметры кадров");
  }

  const bytes = [...new TextEncoder().encode("GIF89a"), width, 0, height, 0, 0xf7, 0, 0];
  for (let gray = 0; gray < 256; gray++) bytes.push(gray, gray, gray);

  for (const { data, delay } of frames) {
    bytes.push(0x21, 0xf9, 4, 4, delay & 255, delay >> 8, 0, 0);
    bytes.push(0x2c, 0, 0, 0, 0, width, 0, height, 0, 0, 8);

    // Reset the LZW dictionary before a tenth bit is needed.
    // Full-size frames are deliberate for the Max animation decoder.
    const codes = [256, ...data.slice(0, 250), 256, ...data.slice(250), 257];
    const packed = [];
    let bits = 0;
    let buffer = 0;
    for (const code of codes) {
      buffer |= code << bits;
      bits += 9;
      while (bits >= 8) {
        packed.push(buffer & 255);
        buffer >>>= 8;
        bits -= 8;
      }
    }
    if (bits) packed.push(buffer & 255);
    for (let offset = 0; offset < packed.length; offset += 255) {
      const block = packed.slice(offset, offset + 255);
      bytes.push(block.length, ...block);
    }
    bytes.push(0);
  }
  bytes.push(0x3b);
  return Uint8Array.from(bytes);
}
