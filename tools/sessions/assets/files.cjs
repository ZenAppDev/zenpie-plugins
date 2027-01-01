// 仅枚举两个已知的 JSONL 目录布局。生成的候选路径只来自本机目录项，不接受 MCP 文件参数。
const fs = require("node:fs/promises");
const { constants } = require("node:fs");
const { isUtf8 } = require("node:buffer");
const path = require("node:path");
const { decoder, QueryError } = require("./messages.cjs");

const MiB = 1024 * 1024;
const CHUNK = 64 * 1024;
const MAX_LINE = 2 * MiB;

function budget(signal) {
  return {
    signal,
    until: Date.now() + 35_000,
    remaining: 256 * MiB,
    probes: 64 * MiB,
    entries: 30000,
    partial: false,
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

async function regularDir(dir) {
  // 上级目录也不经过符号链接。根目录在助手启动时已经规范化。
  return (await fs.lstat(dir)).isDirectory() && (await fs.realpath(dir)) === dir;
}

async function candidates(config, agent, days, b) {
  const out = [];
  const earliest = days ? Date.now() - days * 86400000 : 0;
  async function visit(source, dir, depth) {
    try {
      if (!(await regularDir(dir))) return;
      const handle = await fs.opendir(dir);
      for await (const entry of handle) {
        if (--b.entries < 0 || exhausted(b)) {
          b.partial = true;
          break;
        }
        if (entry.isSymbolicLink() || entry.name.startsWith(".")) continue;
        const full = path.join(dir, entry.name);
        if (entry.isDirectory()) {
          const descend =
            source === "codex"
              ? depth < 3 && (depth === 0 ? /^\d{4}$/ : /^\d{2}$/).test(entry.name)
              : depth === 0;
          if (descend) await visit(source, full, depth + 1);
          continue;
        }
        if (!entry.isFile() || !entry.name.endsWith(".jsonl")) continue;
        if (source === "claude" && depth !== 1) continue;
        if (source === "codex" && !entry.name.startsWith("rollout-")) continue;
        const stat = await fs.lstat(full).catch(() => null);
        if (!stat?.isFile() || stat.nlink !== 1 || stat.mtimeMs < earliest) continue;
        out.push({ agent: source, full, name: entry.name, time: stat.mtimeMs, dev: stat.dev, ino: stat.ino });
      }
    } catch (e) {
      if (e instanceof QueryError) throw e;
      if (e.code !== "ENOENT") b.partial = true;
    }
  }
  for (const source of config.sources) {
    if (!agent || source === agent) await visit(source, config.roots[source], 0);
  }
  return out.sort((a, c) => c.time - a.time || a.full.localeCompare(c.full));
}

async function open(file) {
  if (!(await regularDir(path.dirname(file.full)))) throw new QueryError(404);
  const flags = constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0);
  const handle = await fs.open(file.full, flags);
  try {
    const st = await handle.stat();
    if (
      !st.isFile() ||
      st.nlink !== 1 ||
      st.dev !== file.dev ||
      st.ino !== file.ino ||
      (await fs.realpath(file.full)) !== file.full
    )
      throw new QueryError(404);
    return { handle, size: st.size };
  } catch (e) {
    await handle.close();
    throw e;
  }
}

// 无效记录也必须传给解码器，它可能是一条被截断的工作目录切换记录。
function parseLine(bytes) {
  if (!isUtf8(bytes)) return null;
  try {
    return JSON.parse(bytes.toString());
  } catch {
    return null;
  }
}

// 先小块探测归属，只有本项目的文件才继续读取正文。两种读取都有独立上限。
async function* lines(handle, bytes, b, scope) {
  const chunk = Buffer.allocUnsafe(CHUNK);
  let remaining = Math.min(bytes, 128 * MiB);
  let probe = 4 * MiB;
  let parts = [],
    length = 0;
  while (remaining > 0 && !exhausted(b)) {
    const limit = scope.owned ? Math.min(b.remaining, CHUNK) : Math.min(b.probes, probe, 2048);
    if (!limit) break;
    const { bytesRead } = await handle.read(chunk, 0, Math.min(remaining, limit));
    if (!bytesRead) break;
    remaining -= bytesRead;
    if (scope.owned) b.remaining -= bytesRead;
    else {
      probe -= bytesRead;
      b.probes -= bytesRead;
    }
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

async function* messages(file, projects, b) {
  const { handle, size } = await open(file);
  const scope = { owned: false };
  const decode = decoder(file, projects, scope);
  let index = 0;
  try {
    for await (const row of lines(handle, size, b, scope)) {
      const item = decode(row);
      if (item === "stop") return;
      if (item === "unknown") {
        b.partial = true;
        continue;
      }
      if (item) yield { index: index++, ...item };
    }
  } finally {
    await handle.close();
  }
}

module.exports = { budget, exhausted, candidates, messages };
