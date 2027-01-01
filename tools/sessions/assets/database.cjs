// 只用 Node 内置的只读 SQLite。事务与连接均在一次请求结束时释放，绝不把 SQL 或路径暴露给工具。
const { MAX_LINE, takeEntry, exhausted, inspect, validGuards } = require("./storage.cjs");
const { QueryError, workspaceName, conversation, cursorMessage } = require("./messages.cjs");
const { pathToFileURL } = require("node:url");

// 早期 node:sqlite 虽能 import，却把 file: URI 当成普通路径。只用只读内存库探测，
// 不在用户目录测试，也不回退到可能为静止数据库创建 WAL 文件的普通路径。
function supportsReadOnlyUri() {
  try {
    const { DatabaseSync } = require("node:sqlite");
    const db = new DatabaseSync("file::memory:?mode=ro", { readOnly: true, allowExtension: false });
    try {
      const list = db.prepare("PRAGMA database_list");
      return typeof list.iterate === "function" && list.get()?.file === "";
    } finally {
      db.close();
    }
  } catch {
    return false;
  }
}

async function databaseState(file) {
  const actual = await inspect(file.full);
  if (actual.dev !== file.dev || actual.ino !== file.ino) throw new QueryError(404);
  let version = actual.stamp;
  let wal = false;
  let shm = false;
  for (const suffix of ["-wal", "-shm", "-journal"]) {
    try {
      const side = await inspect(file.full + suffix);
      if (suffix === "-wal") wal = side.size > 0;
      if (suffix === "-shm") shm = side.size > 0;
      if (suffix === "-journal" && side.size > 0) throw new QueryError(503);
      if (suffix !== "-shm") version += suffix + ":" + side.stamp;
    } catch (e) {
      if (e.code !== "ENOENT") throw e;
    }
  }
  // 单独的 WAL 可能包含未合并的新消息。不能忽略它，也不能替客户端新建共享内存文件。
  if (wal && !shm) throw new QueryError(503);
  return { version, immutable: !wal };
}

async function databaseVersion(file) {
  return (await databaseState(file)).version;
}

async function verifySnapshot({ file, version, immutable }) {
  if (!immutable) return;
  // immutable 不加锁。查询期间有写入或更换文件的情况，拒绝交付这次快照。
  if ((await databaseVersion(file)) !== version) throw new QueryError(503);
}

async function verifyDatabases(b) {
  for (const snapshot of b.databases.values()) await verifySnapshot(snapshot);
}

async function database(file, b) {
  if (b.databases.has(file.full)) return b.databases.get(file.full);
  const { version, immutable } = await databaseState(file);
  const { DatabaseSync } = require("node:sqlite");
  // 只设 readOnly 仍会在已关闭的 WAL 库旁生成 -wal 和 -shm。活跃库必须保留 WAL 视图。
  const uri = pathToFileURL(file.full).href + "?mode=ro" + (immutable ? "&immutable=1" : "");
  const db = new DatabaseSync(uri, { readOnly: true, allowExtension: false, timeout: 250 });
  try {
    db.exec("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY; BEGIN");
    const result = { db, version, immutable, file };
    b.databases.set(file.full, result);
    return result;
  } catch (e) {
    db.close();
    throw e;
  }
}

function closeDatabases(b) {
  for (const { db } of b.databases.values()) db.close();
  b.databases.clear();
}

function parse(value, b, probe = false) {
  if (typeof value !== "string" && !(value instanceof Uint8Array)) {
    b.partial = true;
    return null;
  }
  const size = Buffer.byteLength(value);
  const field = probe ? "probes" : "remaining";
  if (size > MAX_LINE || size > b[field]) {
    b.partial = true;
    return null;
  }
  b[field] -= size;
  try {
    return JSON.parse(typeof value === "string" ? value : Buffer.from(value).toString());
  } catch {
    b.partial = true;
    return null;
  }
}
function safeId(id) {
  return typeof id === "string" && /^[\w.-]{1,192}$/.test(id);
}
function hasTable(db, table) {
  return !!db.prepare("SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?").get(table);
}

function openCodeSessions(db, file, b, version, earliest, out) {
  const modern = hasTable(db, "session_v2");
  for (const kind of ["session_v2", "session"]) {
    if (kind === "session_v2" ? !modern : !hasTable(db, kind)) continue;
    // 迁移可能保留旧表。新版中的归属、子会话标记与时间过滤优先，不能退回旧副本。
    const oldOnly =
      kind === "session" && modern
        ? " AND NOT EXISTS (SELECT 1 FROM session_v2 AS newer WHERE newer.id=session.id)"
        : "";
    const sql =
      "SELECT id, directory, time_updated AS t FROM " +
      kind +
      " WHERE (parent_id IS NULL OR parent_id='') AND time_updated>=?" +
      oldOnly +
      " ORDER BY time_updated DESC LIMIT 30001";
    for (const row of db.prepare(sql).iterate(earliest)) {
      if (!takeEntry(b)) return;
      if (!safeId(row.id)) continue;
      if (!Number.isFinite(row.t) || !Number.isFinite(new Date(row.t).valueOf())) {
        b.partial = true;
        continue;
      }
      out.push({
        ...file,
        agent: "opencode",
        kind,
        id: row.id,
        workspace: workspaceName(row.directory),
        time: row.t,
        version,
      });
    }
  }
}

function* openCodeRows(db, file, b) {
  const meta = db.prepare("SELECT directory, parent_id FROM " + file.kind + " WHERE id=?").get(file.id);
  if (!meta || meta.parent_id) throw new QueryError(404);
  file.workspace = workspaceName(meta.directory);
  const v2 = file.kind === "session_v2";
  if (!v2 && hasTable(db, "session_v2") && db.prepare("SELECT 1 FROM session_v2 WHERE id=?").get(file.id))
    throw new QueryError(404);
  const created =
    v2 &&
    !db
      .prepare("PRAGMA table_info(session_message)")
      .all()
      .some((row) => row.name === "time_created")
      ? "NULL"
      : "time_created";
  const rows = db.prepare(
    v2
      ? "SELECT id,type," +
          created +
          " AS t,CASE WHEN length(CAST(data AS BLOB))<=? THEN data END AS data FROM session_message WHERE session_id=? AND type IN ('user','assistant') ORDER BY seq"
      : "SELECT id,time_created AS t,CASE WHEN length(CAST(data AS BLOB))<=? THEN data END AS data FROM message WHERE session_id=? ORDER BY time_created,id"
  );
  const hasSession =
    !v2 &&
    db
      .prepare("PRAGMA table_info(part)")
      .all()
      .some((col) => col.name === "session_id");
  const parts =
    !v2 &&
    db.prepare(
      "SELECT CASE WHEN length(CAST(data AS BLOB))<=? THEN data END AS data FROM part WHERE message_id=?" +
        (hasSession ? " AND session_id=?" : "") +
        " ORDER BY id"
    );
  for (const row of rows.iterate(MAX_LINE, file.id)) {
    if (exhausted(b)) break;
    const value = parse(row.data, b);
    if (!value || value.summary || value.synthetic || value.metadata?.forkOrigin) continue;
    const role = v2 ? row.type : value.role;
    if (role !== "user" && role !== "assistant") continue;
    if (v2) {
      yield* conversation(role, value.content ?? value.text, row.t ?? value.time?.created);
      continue;
    }
    const content = [];
    let bytes = 0;
    for (const part of parts.iterate(MAX_LINE, row.id, ...(hasSession ? [file.id] : []))) {
      if (exhausted(b) || content.length >= 1024 || (bytes += part.data?.length ?? 0) > MAX_LINE) {
        b.partial = true;
        break;
      }
      const piece = parse(part.data, b);
      if (piece && ["text", "tool"].includes(piece.type)) content.push(piece);
    }
    yield* conversation(role, content, row.t);
  }
}

function mainComposer(meta, id) {
  return (
    meta?.composerId === id &&
    !meta.isSubagent &&
    !meta.isSubAgent &&
    Array.isArray(meta.fullConversationHeadersOnly)
  );
}

function editorSessions(db, file, b, version, earliest, out, seen) {
  if (!hasTable(db, "cursorDiskKV")) return;
  const rows = db.prepare(
    "SELECT key,CASE WHEN length(CAST(value AS BLOB))<=? THEN value END AS data FROM cursorDiskKV WHERE key >= 'composerData:' AND key < 'composerData;' LIMIT 30001"
  );
  for (const row of rows.iterate(MAX_LINE)) {
    if (!takeEntry(b) || !b.probes) break;
    const id = row.key.slice("composerData:".length);
    const meta = parse(row.data, b, true);
    if (!safeId(id) || !mainComposer(meta, id) || !meta.fullConversationHeadersOnly.length) continue;
    const time = meta.lastUpdatedAt ?? meta.createdAt;
    if (!Number.isFinite(time) || !Number.isFinite(new Date(time).valueOf()) || time < earliest) continue;
    seen.add(id);
    out.push({ ...file, agent: "cursor", kind: "editor", id, time, version });
  }
}

function* editorRows(db, file, b) {
  const select = db.prepare(
    "SELECT CASE WHEN length(CAST(value AS BLOB))<=? THEN value END AS data FROM cursorDiskKV WHERE key=?"
  );
  const get = (key) => parse(select.get(MAX_LINE, key)?.data, b);
  const meta = get("composerData:" + file.id);
  if (!mainComposer(meta, file.id)) throw new QueryError(404);
  file.workspace = workspaceName(meta.workspaceIdentifier?.uri?.fsPath);
  for (const header of meta.fullConversationHeadersOnly) {
    if (exhausted(b)) break;
    if (!safeId(header?.bubbleId)) continue;
    const row = get("bubbleId:" + file.id + ":" + header.bubbleId);
    if (!row || row.isSynthetic || row.isSubagent || ![1, 2].includes(row.type)) continue;
    if (row.isSubAgent || row.isMeta || row.isSidechain) continue;
    yield* cursorMessage(row.type === 1 ? "user" : "assistant", row.text, row.createdAt ?? file.time);
  }
}

async function collectDatabase(config, source, b, earliest, out, seen) {
  try {
    const file = await inspect(source === "cursor" ? config.roots.editor : config.roots.opencode);
    const { db, version } = await database(file, b);
    if (source === "cursor") editorSessions(db, file, b, version, earliest, out, seen);
    else openCodeSessions(db, file, b, version, earliest, out);
  } catch (e) {
    if (b.signal?.aborted) throw e;
    if (e.code === "ENOENT") return false;
    b.partial = true;
  }
  return true;
}

// Cursor CLI 的根对象按序引用消息块。只读取指定字段中的定长引用，不遍历数据库的其他文本。
function references(data, field) {
  const ids = [];
  let pos = 0;
  function integer() {
    let n = 0;
    for (let bits = 0; pos < data.length && bits < 70; bits += 7) {
      const byte = data[pos++];
      n += (byte & 127) * 2 ** bits;
      if (byte < 128) return n;
    }
    throw new QueryError(503);
  }
  while (pos < data.length) {
    const tag = integer();
    switch (tag % 8) {
      case 0:
        integer();
        break;
      case 1:
        pos += 8;
        break;
      case 2: {
        const length = integer();
        if (length > data.length - pos) throw new QueryError(503);
        if (Math.floor(tag / 8) === field && length === 32) ids.push(data.subarray(pos, pos + length));
        pos += length;
        break;
      }
      case 5:
        pos += 4;
        break;
      default:
        throw new QueryError(503);
    }
    if (pos > data.length) throw new QueryError(503);
  }
  return ids;
}

function* cliRows(db, file, b) {
  const raw = db.prepare("SELECT value FROM meta WHERE key='0' AND length(value)<=?").get(MAX_LINE)?.value;
  if (!raw) {
    b.partial = true;
    return;
  }
  const text = Buffer.from(raw).toString();
  const meta = parse(/^[a-fA-F0-9]+$/.test(text) ? Buffer.from(text, "hex") : text, b);
  if (
    meta?.isSubagent ||
    meta?.isSubAgent ||
    meta?.subagentInfo?.parentAgentId ||
    meta?.subagentInfo?.rootParentAgentId ||
    (meta?.agentId && meta.agentId !== file.id)
  )
    return;
  if (!/^[\da-f]{64}$/i.test(meta?.latestRootBlobId ?? "")) {
    b.partial = true;
    return;
  }
  file.workspace ??= workspaceName(meta.cwd ?? meta.workDir);
  const select = db.prepare("SELECT data FROM blobs WHERE id=? AND length(data)<=?");
  const load = (id) => {
    const data = select.get(id, MAX_LINE)?.data;
    if (!data || data.length > b.remaining) {
      b.partial = true;
      return Buffer.alloc(0);
    }
    b.remaining -= data.length;
    return Buffer.from(data);
  };
  const root = load(meta.latestRootBlobId);
  const blocks = [...references(root, 13), null];
  for (const ref of blocks) {
    if (exhausted(b)) break;
    for (const id of references(ref ? load(ref.toString("hex")) : root, 1)) {
      if (exhausted(b)) break;
      const data = load(id.toString("hex"));
      let row;
      try {
        row = JSON.parse(data.toString());
      } catch {
        b.partial = true;
        continue;
      }
      if (row && !row.isSubagent && !row.isSubAgent && !row.isMeta && !row.isSidechain)
        yield* cursorMessage(row.role, row.content, row.timestamp);
    }
  }
}

async function* databaseRows(file, b) {
  if (!(await validGuards(file))) throw new QueryError(404);
  const snapshot = await database(file, b);
  const { db } = snapshot;
  if (file.kind === "editor") yield* editorRows(db, file, b);
  else if (file.kind === "cursor-cli") {
    try {
      yield* cliRows(db, file, b);
    } finally {
      b.databases.delete(file.full);
      db.close();
      await verifySnapshot(snapshot);
    }
  } else yield* openCodeRows(db, file, b);
}

module.exports = {
  supportsReadOnlyUri,
  databaseVersion,
  databaseRows,
  collectDatabase,
  closeDatabases,
  verifyDatabases,
  safeId,
};
