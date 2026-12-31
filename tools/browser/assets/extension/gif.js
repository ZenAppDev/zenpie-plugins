// 全局 3:3:2 调色板。每帧使用独立的 GIF LZW 码表，最多 12 位。
const word = (n) => [n & 255, n >> 8];

function compress(rgba) {
  const out = [];
  let buf = 0,
    bits = 0,
    width = 9,
    next = 258;
  const table = new Map();
  function emit(code) {
    buf |= code << bits;
    bits += width;
    while (bits >= 8) {
      out.push(buf & 255);
      bits -= 8;
      buf >>>= 8;
    }
    if (next === 1 << width && width < 12) width++;
  }
  emit(256);
  let prefix;
  for (let i = 0; i < rgba.length; i += 4) {
    const index = (rgba[i] & 224) | ((rgba[i + 1] >> 3) & 28) | (rgba[i + 2] >> 6);
    if (prefix === undefined) {
      prefix = index;
      continue;
    }
    const key = prefix * 256 + index;
    if (table.has(key)) {
      prefix = table.get(key);
      continue;
    }
    emit(prefix);
    if (next === 4096) {
      emit(256);
      table.clear();
      width = 9;
      next = 258;
    } else table.set(key, next++);
    prefix = index;
  }
  emit(prefix);
  emit(257);
  if (bits) out.push(buf & 255);
  const blocks = [8];
  for (let i = 0; i < out.length; i += 255) {
    const chunk = out.slice(i, i + 255);
    blocks.push(chunk.length, ...chunk);
  }
  blocks.push(0);
  return new Uint8Array(blocks);
}

export async function gif(frames, count) {
  const parts = ["GIF89a"];
  let index = 0,
    size = 0;
  for await (const canvas of frames) {
    const { width, height } = canvas;
    const dims = [...word(width), ...word(height)];
    if (index === 0) {
      const header = [...dims, 0xf7, 0, 0];
      for (let i = 0; i < 256; i++)
        header.push(((i >> 5) * 255) / 7, (((i >> 2) & 7) * 255) / 7, (i & 3) * 85);
      parts.push(new Uint8Array([...header, 33, 255, 11]), "NETSCAPE2.0", new Uint8Array([3, 1, 0, 0, 0]));
    }
    const pixels = canvas.getContext("2d").getImageData(0, 0, width, height).data;
    const codes = compress(pixels);
    size += codes.length;
    if (size > 16 * 1024 * 1024) throw new Error("GIF 超过 16 MiB，请改用 MP4。");
    const delay = ++index === count ? 300 : 100;
    parts.push(new Uint8Array([33, 249, 4, 4, ...word(delay), 0, 0, 44, 0, 0, 0, 0, ...dims, 0]), codes);
  }
  return new Blob([...parts, new Uint8Array([59])], { type: "image/gif" });
}
