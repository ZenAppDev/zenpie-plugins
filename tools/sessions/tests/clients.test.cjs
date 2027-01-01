const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs/promises");
const path = require("node:path");
const { createHash } = require("node:crypto");
const { setup, lines, codexMeta, codexMsg, claudeMsg } = require("./fixtures.cjs");
const { write, sqlite, openCode, editor, kimi } = require("./clients.cjs");
const { searchIndex } = require("../assets/search-index.cjs");
const { matcher } = require("../assets/messages.cjs");
const { supportsReadOnlyUri } = require("../assets/database.cjs");

test("启动时验证内置 SQLite 能打开只读 URI，不把不支持的运行时当成空库", (t) => {
  assert.equal(supportsReadOnlyUri(), true);
  t.mock.method(require("node:sqlite"), "DatabaseSync", function () {
    throw Error("无法打开 file: URI");
  });
  assert.equal(supportsReadOnlyUri(), false);
});

test("五种来源可组合与单独搜索，跨来源隔离、编号和工具可见性一致", async (t) => {
  const f = await setup(t, { sources: "kimi,opencode,cursor,claude,codex" });
  await Promise.all([openCode(f), editor(f), kimi(f)]);
  const all = await f.search("checkout", { context: 2 });
  assert.equal(all.partial, false);
  const previous = await f.search("跨项目样例");
  assert.deepEqual(previous.results.map((x) => x.agent).sort(), [
    "claude",
    "codex",
    "cursor",
    "kimi",
    "opencode",
  ]);
  for (const hit of previous.results) {
    assert.equal(hit.workspace, path.basename(f.other));
    const page = await f.read(hit.session);
    assert.equal(page.workspace, hit.workspace);
    assert.ok(page.messages.some((row) => row.text.includes("跨项目样例")));
    assert.ok(!JSON.stringify(page).includes(f.home));
  }
  assert.deepEqual(all.results.map((m) => m.agent).sort(), ["claude", "codex", "cursor", "kimi", "opencode"]);
  assert.doesNotMatch(JSON.stringify(all), /forbidden|hidden/);
  for (const hit of all.results) {
    assert.ok(hit.session.startsWith(hit.agent + ":"));
    const page = await f.read(hit.session);
    assert.doesNotMatch(JSON.stringify(page), /forbidden|hidden|"role":"tool"/);
    assert.equal((await f.search("checkout", { agent: hit.agent })).results.length, 1);
  }
  assert.deepEqual((await f.search("forbidden", { include_tools: true })).results, []);
  assert.deepEqual((await f.search("read_file")).results, []);
  for (const [name, agent] of [
    ["read_file", "opencode"],
    ["run_test", "kimi"],
  ]) {
    const [hit] = (await f.search(name, { include_tools: true })).results;
    assert.equal(hit.role, "tool");
    assert.equal(hit.agent, agent);
    const page = await f.read(hit.session, { from: hit.index });
    assert.equal(page.messages[0].role, "tool");
    assert.equal(page.messages[0].text, "工具调用 · " + name);
    assert.doesNotMatch(JSON.stringify(page), /forbidden/);
  }
});

test("OpenCode 数据库同时支持两代格式、WAL 追加、改动目录与禁用来源", async (t) => {
  const f = await setup(t, { sources: "opencode" });
  const full = await openCode(f);
  await assert.rejects(f.search("x", { agent: "kimi" }), { status: 403 });
  const db = await sqlite(full);
  try {
    db.exec(
      "PRAGMA journal_mode=WAL; CREATE TABLE session_v2 AS SELECT * FROM session WHERE 0;CREATE TABLE session_message(id TEXT,session_id TEXT,seq INTEGER,type TEXT,data TEXT,time_created INTEGER)"
    );
    db.prepare("INSERT INTO session_v2 VALUES(?,?,NULL,?)").run("s2", f.project, Date.now());
    const msg = db.prepare("INSERT INTO session_message VALUES(?,?,?,?,?,?)");
    msg.run("m1", "s2", 1, "user", JSON.stringify({ text: "版本二" }), Date.now());
    msg.run(
      "m3",
      "s2",
      3,
      "assistant",
      JSON.stringify({
        content: [
          { type: "reasoning", text: "forbidden" },
          { type: "text", text: "验收完成" },
        ],
      }),
      Date.now()
    );
    assert.deepEqual((await f.search("追加")).results, []);
    msg.run("m2", "s2", 2, "user", JSON.stringify({ text: "追加" }), Date.now());
    const [hit] = (await f.search("追加", { context: 2 })).results;
    assert.equal(hit.before[0].snippet, "版本二");
    assert.equal(hit.after[0].snippet, "验收完成");
    assert.doesNotMatch(JSON.stringify(await f.read(hit.session)), /forbidden/);
    db.prepare("UPDATE session_v2 SET directory=?").run(f.other);
    assert.equal((await f.read(hit.session)).workspace, path.basename(f.other));
    assert.equal((await f.search("验收完成")).results.length, 1);
    const [legacy] = (await f.search("Checkout")).results;
    assert.ok(legacy);
    db.prepare("INSERT INTO session_v2 VALUES(?,?,NULL,?)").run("local", f.other, Date.now());
    assert.deepEqual((await f.search("Checkout")).results, []);
    await assert.rejects(f.read(legacy.session), { status: 404 });
  } finally {
    db.close();
  }
});

test("旧版 OpenCode 的分散文件逐级验证，追加独立片段时刷新，迁移后不回退", async (t) => {
  const f = await setup(t, { sources: "opencode" });
  const root = path.join(path.dirname(f.config.roots.opencode), "storage");
  const session = (id, directory, parentID) =>
    write(path.join(root, "session", "p", id + ".json"), {
      id,
      directory,
      parentID,
      projectID: "p",
      time: { updated: Date.now() },
    });
  const message = (id, role, cwd = f.project) =>
    write(path.join(root, "message", "s", id + ".json"), {
      id,
      sessionID: "s",
      role,
      path: { cwd },
      time: { created: role === "user" ? 10 : id === "reply" ? 20 : 30 },
    });
  const part = (messageID, id, fields) =>
    write(path.join(root, "part", messageID, id + ".json"), {
      id,
      messageID,
      sessionID: "s",
      type: "text",
      ...fields,
    });
  await session("s", f.project);
  await session("foreign", f.other);
  await session("child", f.project, "s");
  await message("user", "user");
  await message("reply", "assistant");
  await message("elsewhere", "assistant", f.other);
  await part("user", "a", { text: "用户提问" });
  await part("reply", "a", { text: "旧版答复" });
  await part("reply", "b", { sessionID: "foreign", text: "forbidden session" });
  await part("reply", "c", { messageID: "user", text: "forbidden message" });
  await part("elsewhere", "d", { text: "会话里的跨目录发言" });
  assert.equal((await f.search("跨目录发言")).results.length, 1);
  const [hit] = (await f.search("旧版答复", { context: 1 })).results;
  assert.equal(hit.before[0].snippet, "用户提问");
  assert.equal(hit.after[0].snippet, "会话里的跨目录发言");
  assert.deepEqual((await f.search("review_it", { include_tools: true })).results, []);
  await part("reply", "f", { type: "tool", tool: "review_it", state: { output: "forbidden output" } });
  assert.equal((await f.search("review_it", { include_tools: true })).results.length, 1);
  assert.deepEqual((await f.search("forbidden", { include_tools: true })).results, []);
  await openCode(f);
  assert.deepEqual((await f.search("旧版答复")).results, []);
  await assert.rejects(f.read(hit.session), { status: 404 });
});

test("Cursor CLI 仅沿主会话的引用读取，无目录的 transcript 也可搜索", async (t) => {
  const f = await setup(t, { sources: "cursor" });
  const dir = path.join(f.config.roots.cursor, "chats/a/session");
  await write(path.join(dir, "meta.json"), { cwd: f.project, isSubagent: false });
  const db = await sqlite(path.join(dir, "store.db"));
  db.exec("CREATE TABLE meta(key TEXT, value TEXT);CREATE TABLE blobs(id TEXT PRIMARY KEY,data BLOB)");
  const root = "f0".repeat(32),
    id = "aa".repeat(32);
  db.prepare("INSERT INTO meta VALUES('0',?)").run(
    Buffer.from(JSON.stringify({ agentId: "session", latestRootBlobId: root })).toString("hex")
  );
  const put = db.prepare("INSERT INTO blobs VALUES(?,?)");
  put.run(root, Buffer.concat([Buffer.from([10, 32]), Buffer.from(id, "hex")]));
  put.run(
    id,
    Buffer.from(
      JSON.stringify({
        role: "assistant",
        content: [
          { type: "text", text: "Cursor agent 通过" },
          { type: "tool-call", toolName: "apply_patch", args: "forbidden" },
        ],
      })
    )
  );
  put.run("b1".repeat(32), Buffer.from(JSON.stringify({ role: "user", content: "forbidden orphan" })));
  db.close();
  const projects = path.join(f.config.roots.cursor, "projects/sample/agent-transcripts");
  await write(
    path.join(projects, "bad.jsonl"),
    lines([{ role: "user", message: { content: "无目录的独立记录" } }])
  );
  await write(
    path.join(projects, "chat/chat.jsonl"),
    lines([
      { role: "user", cwd: f.project, message: { content: "带目录的 transcript" } },
      { role: "user", isSubagent: true, message: { content: "forbidden nested" } },
      { role: "user", isMeta: true, message: { content: "forbidden meta" } },
      { role: "assistant", isSidechain: true, message: { content: "forbidden inherited" } },
      { role: "assistant", cwd: f.other, message: { content: "已切换项目" } },
    ])
  );
  assert.equal((await f.search("transcript")).results.length, 1);
  assert.equal((await f.search("无目录的独立记录")).results.length, 1);
  assert.equal((await f.search("已切换项目")).results.length, 1);
  const [hit] = (await f.search("apply_patch", { include_tools: true })).results;
  assert.match((await f.read(hit.session)).messages[0].text, /通过/);
  assert.deepEqual((await f.search("forbidden", { include_tools: true })).results, []);
  await write(path.join(dir, "meta.json"), { cwd: f.other });
  await assert.rejects(f.read(hit.session), { status: 404 });
  assert.equal((await f.search("Cursor")).results[0].workspace, path.basename(f.other));
});

test("旧版 Cursor CLI 无项目元数据也能跨目录查询，仍排除子代理", async (t) => {
  const f = await setup(t, { sources: "cursor" });
  const create = async (cwd, id, subagentInfo, extra = {}, record = {}) => {
    const digest = createHash("md5").update(cwd).digest("hex");
    const dir = path.join(f.config.roots.cursor, "chats", digest, id);
    const db = await sqlite(path.join(dir, "store.db"));
    const root = "a0".repeat(32),
      msg = "1f".repeat(32);
    db.exec("CREATE TABLE meta(key TEXT, value TEXT);CREATE TABLE blobs(id TEXT PRIMARY KEY,data BLOB)");
    db.prepare("INSERT INTO meta VALUES('0',?)").run(
      JSON.stringify({ agentId: id, latestRootBlobId: root, subagentInfo, ...extra })
    );
    const put = db.prepare("INSERT INTO blobs VALUES(?,?)");
    put.run(root, Buffer.concat([Buffer.from([10, 32]), Buffer.from(msg, "hex")]));
    put.run(msg, Buffer.from(JSON.stringify({ role: "assistant", content: "早期会话 " + id, ...record })));
    db.close();
    return dir;
  };
  const local = await create(f.project, "local");
  await create(f.other, "other");
  await create(f.project, "child", { parentAgentId: "local" });
  await create(f.project, "moved", undefined, { cwd: f.other });
  await create(f.project, "conflict", undefined, { cwd: f.project, workDir: f.other });
  await create(f.project, "nested", undefined, {}, { workDir: f.other });
  const { results } = await f.search("早期会话");
  assert.equal(results.length, 5);
  assert.ok(results.every((r) => !r.snippet.includes("child")));
  const hit = results.find((r) => r.snippet.includes("local"));
  await write(path.join(local, "meta.json"), { cwd: f.other });
  await assert.rejects(f.read(hit.session), { status: 404 });
  assert.equal((await f.search("早期会话")).results.length, 5);
});

test("Kimi Code 读取主线程用户回合，排除后台和子代理，重验会话元数据", async (t) => {
  const f = await setup(t, { sources: "kimi" });
  const root = f.config.roots.kimiCode;
  const dir = path.join(root, "sessions/sample/chat");
  const log = lines([
    { type: "turn.prompt", origin: { kind: "system_trigger" }, input: [{ type: "text", text: "forbidden" }] },
    {
      type: "context.append_loop_event",
      event: { type: "content.part", part: { type: "text", text: "forbidden" } },
    },
    { type: "turn.prompt", origin: { kind: "user" }, input: [{ type: "text", text: "搜索按钮" }] },
    {
      type: "context.append_loop_event",
      event: { type: "content.part", part: { type: "think", text: "forbidden" } },
    },
    {
      type: "context.append_loop_event",
      event: { type: "tool.call", name: "ReadFile", args: { text: "forbidden" } },
    },
    {
      type: "context.append_loop_event",
      event: { type: "content.part", part: { type: "text", text: "已验证" } },
    },
  ]);
  await write(path.join(dir, "agents/main/wire.jsonl"), log);
  await write(path.join(dir, "agents/sub/wire.jsonl"), log.replace("搜索按钮", "forbidden"));
  await write(path.join(dir, "state.json"), { workDir: f.project });
  const [hit] = (await f.search("ReadFile", { include_tools: true, context: 1 })).results;
  assert.equal(hit.before[0].snippet, "搜索按钮");
  assert.equal(hit.after[0].snippet, "已验证");
  assert.doesNotMatch(JSON.stringify(await f.read(hit.session)), /forbidden/);
  await write(path.join(dir, "state.json"), { cwd: f.other });
  await assert.rejects(f.read(hit.session), { status: 404 });
  assert.equal((await f.search("已验证")).results[0].workspace, path.basename(f.other));
  await write(path.join(dir, "state.json"), {});
  await write(
    path.join(root, "session_index.jsonl"),
    lines([{ sessionDir: dir, sessionId: "chat", workDir: f.project }])
  );
  assert.equal((await f.search("已验证")).results.length, 1);
});

test("最后一次命中的双侧摘要按可见序号排列，拒绝越界的上下文和非布尔参数", async (t) => {
  const f = await setup(t);
  const tool = (name) => ({
    type: "response_item",
    payload: { type: "function_call", name, arguments: "forbidden" },
  });
  await fs.writeFile(
    f.codex,
    lines([
      codexMeta(f.project),
      tool("find_docs"),
      codexMsg("user", "请求"),
      tool("find_docs"),
      codexMsg("assistant", "结果"),
      codexMsg("user", "继续"),
    ])
  );
  await fs.appendFile(
    f.claude,
    lines([claudeMsg(f.project, "assistant", [{ type: "tool_use", name: "find_docs", input: "forbidden" }])])
  );
  const results = (await f.search("find_docs", { include_tools: true, context: 1 })).results;
  assert.equal(results.length, 2);
  const hit = results.find((r) => r.agent === "codex");
  assert.equal(hit.index, 2);
  assert.equal(hit.before[0].snippet, "请求");
  assert.equal(hit.after[0].snippet, "结果");
  assert.doesNotMatch(JSON.stringify(results), /forbidden/);
  assert.deepEqual((await f.search("find_docs")).results, []);
  assert.equal((await f.search("请求")).results[0].index, 0);
  for (const opts of [{ context: 4 }, { context: -1 }, { include_tools: "true" }])
    await assert.rejects(f.search("请求", opts), { status: 400 });
});

test("已关闭的 WAL 库不会生成旁路文件，不完整的活动库报告部分结果", async (t) => {
  const f = await setup(t, { sources: "opencode" });
  const full = await openCode(f);
  const db = await sqlite(full);
  db.exec("PRAGMA journal_mode=WAL");
  db.close();
  const dir = path.dirname(full);
  const original = await fs.readdir(dir);
  const stamp = (await fs.stat(full, { bigint: true })).mtimeNs;
  const [hit] = (await f.search("Checkout")).results;
  assert.ok(hit);
  await f.read(hit.session);
  assert.deepEqual(await fs.readdir(dir), original);
  assert.equal((await fs.stat(full, { bigint: true })).mtimeNs, stamp);
  await fs.writeFile(full + "-wal", "incomplete");
  const partial = await f.search("Checkout");
  assert.ok(partial.partial);
  assert.deepEqual(partial.results, []);
  await assert.rejects(fs.stat(full + "-shm"), { code: "ENOENT" });
});

test("更改会话元数据撤销旧编号，新搜索允许其他项目，损坏时报告部分结果", async (t) => {
  const f = await setup(t, { sources: "kimi" });
  const file = await kimi(f);
  const state = path.join(path.dirname(file), "state.json");
  const [hit] = (await f.search("Checkout")).results;
  await write(state, { cwd: f.other });
  await assert.rejects(f.read(hit.session), { status: 404 });
  assert.equal((await f.search("Checkout")).results[0].workspace, path.basename(f.other));
  await fs.writeFile(state, " ".repeat(2 * 1024 * 1024 + 1));
  const invalid = await f.search("Checkout");
  assert.ok(invalid.partial);
  assert.deepEqual(invalid.results, []);
});

test("增量索引跳过未改动且不含关键词的文件，追加或重写后即时失效", async (t) => {
  const f = await setup(t, { sources: "codex" });
  const index = searchIndex();
  const entry = { agent: "codex", full: f.codex, stamp: "1" };
  const a = index(entry, ["跑"]);
  a.add("HELLO 🚀正在跑");
  a.complete();
  assert.equal(index(entry, matcher("🚀正在跑 hello").words).skip, false);
  assert.equal(index(entry, ["新内容"]).skip, true);
  assert.ok(index({ ...entry, stamp: "2" }, ["新内容"]).add);
  const opened = t.mock.method(fs, "open");
  assert.deepEqual((await f.search("新内容")).results, []);
  assert.ok(opened.mock.callCount() >= 2);
  opened.mock.resetCalls();
  assert.deepEqual((await f.search("新内容")).results, []);
  assert.equal(opened.mock.callCount(), 0);
  await fs.appendFile(f.codex, lines([codexMsg("assistant", "新内容")]));
  assert.equal((await f.search("新内容")).results.length, 1);
  assert.deepEqual(
    opened.mock.calls.map((call) => call.arguments[0]),
    [f.codex]
  );
  await fs.writeFile(f.codex, lines([codexMeta(f.other), codexMsg("user", "新内容")]));
  assert.equal((await f.search("新内容")).results[0].workspace, path.basename(f.other));
});
