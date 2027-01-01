const { decoder, QueryError } = require("./messages.cjs");
const { MiB, MAX_LINE, exhausted, open, parseLine, validGuards } = require("./storage.cjs");
const { databaseRows } = require("./database.cjs");
const { legacyMessages } = require("./opencode-files.cjs");
const CHUNK = 64 * 1024;

// 遍历获准客户端的会话，不按工作目录筛选。单文件和整个查询均有读取上限。
async function* lines(handle, bytes, b) {
  const chunk = Buffer.allocUnsafe(CHUNK);
  let remaining = Math.min(bytes, 128 * MiB);
  let parts = [],
    length = 0;
  while (remaining > 0 && !exhausted(b)) {
    const limit = Math.min(b.remaining, CHUNK);
    if (!limit) break;
    const { bytesRead } = await handle.read(chunk, 0, Math.min(remaining, limit));
    if (!bytesRead) break;
    remaining -= bytesRead;
    b.remaining -= bytesRead;
    const buf = chunk.subarray(0, bytesRead);
    let start = 0;
    while (start < buf.length) {
      const end = buf.indexOf(10, start);
      const piece = buf.subarray(start, end < 0 ? buf.length : end);
      const before = length;
      length += piece.length;
      if (length <= MAX_LINE) {
        if (end < 0) parts.push(Buffer.from(piece));
        else if (length) yield parseLine(parts.length ? Buffer.concat([...parts, piece]) : piece);
      } else if (before <= MAX_LINE) {
        parts = [];
        yield null;
      }
      if (end < 0) break;
      start = end + 1;
      parts = [];
      length = 0;
    }
  }
  if (remaining || bytes > 128 * MiB) b.partial = true;
  else if (length > 0 && length <= MAX_LINE) yield parseLine(Buffer.concat(parts));
}

async function* messages(file, b) {
  if (file.kind === "opencode-files") {
    yield* legacyMessages(file, b);
    return;
  }
  if (file.kind) {
    yield* databaseRows(file, b);
    return;
  }
  if (!(await validGuards(file))) throw new QueryError(404);
  const { handle, size } = await open(file);
  const decode = decoder(file);
  try {
    for await (const row of lines(handle, size, b)) {
      const item = decode(row);
      if (item === "stop") return;
      if (item === "unknown") b.partial = true;
      else if (Array.isArray(item)) yield* item;
      else if (item) yield item;
    }
  } finally {
    await handle.close();
  }
}

module.exports = { messages };
