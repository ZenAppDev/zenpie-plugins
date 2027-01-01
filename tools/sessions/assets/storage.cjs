// 所有数据源都从固定的本机目录出发。日志中的目录只作比较，不用作新路径。
const fs = require("node:fs/promises");
const { constants } = require("node:fs");
const { isUtf8 } = require("node:buffer");
const path = require("node:path");
const { QueryError } = require("./messages.cjs");

const MiB = 1024 * 1024;
const MAX_LINE = 2 * MiB;

function budget(signal) {
  return {
    signal,
    until: Date.now() + 35_000,
    remaining: 256 * MiB,
    probes: 64 * MiB,
    entries: 30000,
    partial: false,
    databases: new Map(),
  };
}

function exhausted(b) {
  if (b.signal?.aborted) throw new QueryError(503);
  if (Date.now() > b.until || b.remaining <= 0) {
    b.partial = true;
    return true;
  }
  return false;
}

function takeEntry(b) {
  if (--b.entries < 0 || exhausted(b)) {
    b.partial = true;
    return false;
  }
  return true;
}

function stamp(st) {
  return [st.dev, st.ino, st.size, st.mtimeNs, st.ctimeNs].join(":");
}

async function regularDir(dir) {
  return (await fs.lstat(dir)).isDirectory() && (await fs.realpath(dir)) === dir;
}

async function inspect(full) {
  const st = await fs.lstat(full, { bigint: true });
  if (!st.isFile() || st.nlink !== 1n || (await fs.realpath(full)) !== full) throw new QueryError(404);
  return {
    full,
    name: path.basename(full),
    time: Number(st.mtimeNs) / 1e6,
    dev: st.dev,
    ino: st.ino,
    size: Number(st.size),
    stamp: stamp(st),
  };
}

async function open(file) {
  if (!(await regularDir(path.dirname(file.full)))) throw new QueryError(404);
  const flags = constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0);
  const handle = await fs.open(file.full, flags);
  try {
    const st = await handle.stat({ bigint: true });
    if (
      !st.isFile() ||
      st.nlink !== 1n ||
      st.dev !== file.dev ||
      st.ino !== file.ino ||
      (await fs.realpath(file.full)) !== file.full
    )
      throw new QueryError(404);
    return { handle, size: Number(st.size), stamp: stamp(st) };
  } catch (e) {
    await handle.close();
    throw e;
  }
}

function parseLine(bytes) {
  if (!isUtf8(bytes)) return null;
  try {
    return JSON.parse(bytes.toString());
  } catch {
    return null;
  }
}

async function metadata(full, b, field = "probes") {
  let file;
  try {
    file = await inspect(full);
  } catch (e) {
    if (e.code === "ENOENT") return null;
    throw e;
  }
  if (file.size > MAX_LINE || file.size > b[field]) {
    b.partial = true;
    throw new QueryError(503);
  }
  b[field] -= file.size;
  const { handle, stamp: opened } = await open(file);
  try {
    if (opened !== file.stamp) throw new QueryError(404);
    const bytes = Buffer.alloc(file.size);
    const { bytesRead } = await handle.read(bytes, 0, file.size, 0);
    if (bytesRead !== file.size) throw new QueryError(404);
    return { file, bytes };
  } finally {
    await handle.close();
  }
}

// 限制枚举深度和目录布局，每次只走一个明确的路径模板。
async function* walk(root, pattern, b, depth = 0) {
  try {
    if (!(await regularDir(root))) return;
    const dir = await fs.opendir(root);
    for await (const entry of dir) {
      if (!takeEntry(b)) break;
      if (entry.name.startsWith(".") || entry.isSymbolicLink() || !pattern[depth].test(entry.name)) continue;
      const full = path.join(root, entry.name);
      if (depth + 1 < pattern.length) {
        if (entry.isDirectory()) yield* walk(full, pattern, b, depth + 1);
      } else if (entry.isFile()) {
        try {
          yield await inspect(full);
        } catch (e) {
          if (e.code !== "ENOENT" && e.status !== 404) b.partial = true;
        }
      }
    }
  } catch (e) {
    if (b.signal?.aborted) throw e;
    if (e.code !== "ENOENT") b.partial = true;
  }
}

async function validGuards(file) {
  for (const guard of file.guards ?? []) {
    if (guard.absent) {
      try {
        await fs.lstat(guard.full);
        return false;
      } catch (e) {
        if (e.code !== "ENOENT") throw e;
        continue;
      }
    }
    if ((await inspect(guard.full)).stamp !== guard.stamp) return false;
  }
  return true;
}

module.exports = {
  MiB,
  MAX_LINE,
  budget,
  exhausted,
  takeEntry,
  inspect,
  open,
  parseLine,
  metadata,
  walk,
  validGuards,
};
