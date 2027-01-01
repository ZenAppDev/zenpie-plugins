// 仅在未迁移到 SQLite 时使用旧版 OpenCode 的分散 JSON。目录名来自枚举到的文件名，
// 记录中的 ID 必须逐级匹配，不将记录提供的字符串拼入文件路径。
const path = require("node:path");
const { createHash } = require("node:crypto");
const { QueryError, workspaceName, conversation } = require("./messages.cjs");
const { metadata, parseLine, walk, validGuards, exhausted, MAX_LINE } = require("./storage.cjs");

const record = /^[\w-]{1,192}\.json$/;
const idOf = (file) => file.name.slice(0, -5);
const byName = (a, b) => (a.name < b.name ? -1 : a.name === b.name ? 0 : 1);

async function document(file, b, field = "remaining") {
  const info = await metadata(file.full, b, field);
  if (!info || info.file.stamp !== file.stamp) throw new QueryError(404);
  const value = parseLine(info.bytes);
  if (!value || value.id !== idOf(file)) {
    b.partial = true;
    return null;
  }
  return value;
}

async function legacySessions(config, b, add) {
  const db = config.roots.opencode;
  const root = path.join(path.dirname(db), "storage");
  for await (const file of walk(path.join(root, "session"), [/^[\w-]{1,192}$/, record], b)) {
    try {
      const meta = await document(file, b, "probes");
      if (!meta || meta.parentID || meta.parentId || meta.time?.archived) continue;
      if (meta.projectID && meta.projectID !== path.basename(path.dirname(file.full))) continue;
      const time = meta.time?.updated;
      add({
        ...file,
        agent: "opencode",
        kind: "opencode-files",
        workspace: workspaceName(meta.directory),
        id: idOf(file),
        root,
        guards: [file, { full: db, absent: true }],
        time: Number.isFinite(time) ? time : file.time,
      });
    } catch (e) {
      if (b.signal?.aborted) throw e;
      b.partial = true;
    }
  }
}

// 正文与父会话可以独立追加。用本次枚举的文件身份构造增量索引版本，编号只保留父记录。
async function inventory(file, b) {
  if (!(await validGuards(file))) throw new QueryError(404);
  const items = [];
  const hash = createHash("sha256");
  for await (const message of walk(path.join(file.root, "message", file.id), [record], b)) {
    const parts = [];
    for await (const part of walk(path.join(file.root, "part", idOf(message)), [record], b)) parts.push(part);
    items.push({ ...message, parts: parts.sort(byName) });
  }
  for (const item of items.sort(byName)) {
    hash.update(JSON.stringify([item.name, item.stamp, item.parts.map((p) => [p.name, p.stamp])]));
  }
  return { ...file, items, version: hash.digest("hex") };
}

async function* legacyMessages(file, b) {
  const { items } = file.items ? file : await inventory(file, b);
  const visible = [];
  for (const item of items) {
    if (exhausted(b)) break;
    const msg = await document(item, b);
    if (
      !msg ||
      msg.sessionID !== file.id ||
      msg.summary ||
      msg.synthetic ||
      !["user", "assistant"].includes(msg.role)
    )
      continue;
    visible.push({
      item,
      role: msg.role,
      time: typeof msg.time?.created === "number" ? msg.time.created : item.time,
    });
  }
  visible.sort((a, b) => a.time - b.time);
  for (const { item, role, time } of visible) {
    if (exhausted(b)) break;
    const content = [];
    let bytes = 0;
    for (const part of item.parts) {
      if (exhausted(b) || content.length >= 1024 || (bytes += part.size) > MAX_LINE) {
        b.partial = true;
        break;
      }
      const piece = await document(part, b);
      if (
        piece?.sessionID === file.id &&
        piece.messageID === idOf(item) &&
        ["text", "tool"].includes(piece.type)
      )
        content.push(piece);
    }
    yield* conversation(role, content, time);
  }
}

module.exports = { legacySessions, inventory, legacyMessages };
