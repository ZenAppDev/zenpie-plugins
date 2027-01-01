const path = require("node:path");
const { workspaceName } = require("./messages.cjs");
const { walk, metadata, parseLine, exhausted } = require("./storage.cjs");
const { databaseVersion, collectDatabase, safeId } = require("./database.cjs");
const { legacySessions } = require("./opencode-files.cjs");

const folder = /^.+$/;
const jsonl = /^.+\.jsonl$/;
function parent(full, levels = 1) {
  let dir = full;
  for (let n = 0; n < levels; n++) dir = path.dirname(dir);
  return dir;
}

async function inspectJson(full, b) {
  const info = await metadata(full, b);
  if (!info) return null;
  const value = parseLine(info.bytes);
  if (!value || typeof value !== "object" || Array.isArray(value)) throw Error("元数据无效");
  return { guard: info.file, value };
}

async function kimiSessions(config, b, add) {
  const legacy = path.join(config.roots.kimi, "sessions");
  for await (const file of walk(legacy, [folder, folder, /^context\.jsonl$/], b)) {
    if (!safeId(path.basename(parent(file.full)))) continue;
    try {
      const full = path.join(parent(file.full), "state.json");
      const state = await inspectJson(full, b);
      if (state?.value.forkedFrom) continue;
      add({
        ...file,
        agent: "kimi",
        workspace: workspaceName(state?.value.cwd ?? state?.value.workDir),
        guards: [state?.guard ?? { full, absent: true }],
      });
    } catch (e) {
      if (b.signal?.aborted) throw e;
      b.partial = true;
    }
  }
  // 新版 Kimi Code 仅取主线程。目录信息可选，不能成为找回历史的前提。
  const root = config.roots.kimiCode;
  let index;
  async function lookup(dir) {
    if (!index) {
      index = new Map();
      const data = await metadata(path.join(root, "session_index.jsonl"), b);
      if (data)
        for (const line of data.bytes.toString().split("\n")) {
          if (!line) continue;
          let row;
          try {
            row = JSON.parse(line);
          } catch {
            b.partial = true;
            continue;
          }
          if (
            typeof row?.sessionDir === "string" &&
            path.isAbsolute(row.sessionDir) &&
            row.sessionId === path.basename(row.sessionDir)
          )
            index.set(path.resolve(row.sessionDir), { guard: data.file, value: row });
        }
    }
    return index.get(dir);
  }
  const layout = [folder, folder, /^agents$/, /^main$/, /^wire\.jsonl$/];
  for await (const file of walk(path.join(root, "sessions"), layout, b)) {
    try {
      const dir = parent(file.full, 3);
      const full = path.join(dir, "state.json");
      const state = await inspectJson(full, b);
      const indexed = state?.value.cwd || state?.value.workDir ? null : await lookup(dir);
      if (state?.value.forkedFrom || indexed?.value.forkedFrom) continue;
      const guards = [state?.guard ?? { full, absent: true }];
      if (indexed) guards.push(indexed.guard);
      const info = indexed?.value ?? state?.value;
      add({
        ...file,
        agent: "kimi",
        workspace: workspaceName(info?.cwd ?? info?.workDir),
        wire: true,
        guards,
      });
    } catch (e) {
      if (b.signal?.aborted) throw e;
      b.partial = true;
    }
  }
}

async function cursorSessions(config, b, add, seen) {
  const root = config.roots.cursor;
  for await (const file of walk(path.join(root, "chats"), [folder, folder, /^store\.db$/], b)) {
    try {
      const dir = parent(file.full);
      const id = path.basename(dir);
      if (!safeId(id) || seen.has(id)) continue;
      const full = path.join(dir, "meta.json");
      const meta = await inspectJson(full, b);
      if (meta?.value.isSubagent || meta?.value.isSubAgent || meta?.value.hasConversation === false) continue;
      const version = await databaseVersion(file);
      const time = meta?.value.updatedAtMs;
      seen.add(id);
      add({
        ...file,
        id,
        agent: "cursor",
        kind: "cursor-cli",
        workspace: workspaceName(meta?.value.cwd ?? meta?.value.workDir),
        version,
        guards: [meta?.guard ?? { full, absent: true }],
        time: Number.isFinite(time) ? time : file.time,
      });
    } catch (e) {
      if (b.signal?.aborted) throw e;
      b.partial = true;
    }
  }
  // 同一会话按编辑器、CLI、独立 transcript 的顺序去重。
  const projects = path.join(root, "projects");
  for (const ending of [[folder, jsonl], [jsonl]]) {
    for await (const file of walk(projects, [folder, /^agent-transcripts$/, ...ending], b)) {
      const id = file.name.slice(0, -6);
      if (!safeId(id) || seen.has(id) || (ending.length === 2 && path.basename(parent(file.full)) !== id))
        continue;
      try {
        const full = path.join(parent(file.full), "meta.json");
        const meta = await inspectJson(full, b);
        if (meta?.value.isSubagent || meta?.value.isSubAgent || meta?.value.hasConversation === false)
          continue;
        seen.add(id);
        add({
          ...file,
          id,
          agent: "cursor",
          workspace: workspaceName(meta?.value.cwd ?? meta?.value.workDir),
          guards: [meta?.guard ?? { full, absent: true }],
        });
      } catch (e) {
        if (b.signal?.aborted) throw e;
        b.partial = true;
      }
    }
  }
}

async function candidates(config, agent, days, b) {
  const out = [];
  const earliest = days ? Date.now() - days * 86400000 : 0;
  const add = (file) => {
    if (file.time >= earliest && Number.isFinite(new Date(file.time).valueOf())) out.push(file);
  };
  for (const source of config.sources) {
    if (agent && source !== agent) continue;
    if (exhausted(b)) break;
    try {
      if (source === "codex" || source === "claude") {
        const pattern =
          source === "codex" ? [/^\d{4}$/, /^\d{2}$/, /^\d{2}$/, /^rollout-.*\.jsonl$/] : [folder, jsonl];
        for await (const file of walk(config.roots[source], pattern, b)) add({ ...file, agent: source });
      } else if (source === "kimi") await kimiSessions(config, b, add);
      else {
        const seen = new Set();
        const found = await collectDatabase(config, source, b, earliest, out, seen);
        if (source === "opencode" && !found) await legacySessions(config, b, add);
        if (source === "cursor") await cursorSessions(config, b, add, seen);
      }
    } catch (e) {
      if (b.signal?.aborted) throw e;
      b.partial = true;
    }
  }
  return out.sort(
    (a, c) => c.time - a.time || a.full.localeCompare(c.full) || (a.id ?? "").localeCompare(c.id ?? "")
  );
}

module.exports = { candidates };
