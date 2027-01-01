const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs/promises");
const { createHash } = require("node:crypto");
const path = require("node:path");
const { configure } = require("../assets/sessions.cjs");
const { history } = require("../assets/history.cjs");
const { redact } = require("../assets/messages.cjs");
const { fixture, lines, codexMeta, codexMsg, claudeMsg } = require("./fixtures.cjs");

const callerId = (id) => createHash("sha256").update(id).digest("hex");
const actor = { agent: "codex", caller: callerId("key_codex") };
async function setup(t, options = {}) {
  const f = await fixture();
  t.after(f.clean);
  const c = await configure(
    {
      project: f.project,
      sources: "codex,claude",
      agents: "codex",
      "key-id": ["key_codex", "key_second"],
      ...options,
    },
    f.home
  );
  const execute = history(c);
  return {
    ...f,
    config: c,
    search: (query, args, ctx = actor) =>
      execute({ ...ctx, tool: "search_sessions", args: { query, ...args } }),
    read: (session, args, ctx = actor) =>
      execute({ ...ctx, tool: "read_session", args: { session, ...args } }),
  };
}

test("按更新时间返回不同来源的最后一次命中，去重并忽略隐藏内容", async (t) => {
  const f = await setup(t);
  const { results, partial } = await f.search("CHECKout");
  assert.equal(partial, false);
  assert.deepEqual(
    results.map((r) => r.agent),
    ["claude", "codex"]
  );
  assert.match(results[0].snippet, /已验收/);
  assert.equal(results[1].index, 1);
  assert.equal((await f.search("hidden")).results.length, 0);
  assert.equal((await f.search("滚动 checkout")).results.length, 2);
  assert.equal((await f.search('"Checkout 页面"')).results.length, 1);
  assert.equal((await f.search("“checkout 滚动”")).results.length, 0);
  assert.equal((await f.search("Checkout", { days: 1 })).results.length, 1);
  const limited = await f.search("checkout", { limit: 1 });
  assert.equal(limited.results.length, 1);
  assert.equal(limited.limited, true);
  assert.equal((await f.search("回归测试", { limit: 1 })).limited, false);
  const page = await f.read(results[1].session);
  assert.deepEqual(
    page.messages.map((m) => m.role),
    ["user", "assistant", "user"]
  );
  assert.match(page.messages[2].text, /已隐藏/);
  assert.doesNotMatch(JSON.stringify(page), /hidden|\.codex|rollout-/);
  assert.equal(page.next, null);
  const claude = await f.read(results[0].session);
  assert.deepEqual(
    claude.messages.map((m) => m.role),
    ["user", "assistant"]
  );
  assert.doesNotMatch(JSON.stringify(claude), /hidden/);
  const hit = await f.read(results[1].session, { find: "OVERFLOW auto" });
  assert.equal(hit.messages[0].index, 1);
  assert.equal((await f.read(results[1].session, { find: "不存在" })).messages.length, 0);
});

test("按 Unicode 字符翻页，不跳过长消息或恰好位于边界的下一条消息", async (t) => {
  const f = await setup(t);
  const text = "😃中".repeat(256) + "结尾";
  await fs.writeFile(
    f.codex,
    lines([codexMeta(f.project), codexMsg("user", text), codexMsg("assistant", "好")])
  );
  const [hit] = (await f.search("结尾")).results;
  const all = [];
  let next = {};
  do {
    const page = await f.read(hit.session, { ...next, max_chars: 256 });
    all.push(...page.messages.map((m) => m.text));
    next = page.next;
  } while (next);
  assert.equal(all.join(""), text + "好");
  assert.equal(all.length, 4);
  const page = await f.read(hit.session, { max_chars: 514 });
  assert.deepEqual(page.next, { from: 1, offset: 0 });
  const end = await f.read(hit.session, { find: "结尾", max_chars: 256 });
  assert.match(end.messages[0].text, /结尾/);
  await assert.rejects(f.read(hit.session, { offset: 9999 }), { status: 400 });
});

test("调用方、Agent、来源和项目隔离，错误的参数不能变成路径", async (t) => {
  const f = await setup(t, { sources: "codex" });
  const [hit] = (await f.search("Checkout")).results;
  await assert.rejects(f.read(hit.session, {}, { ...actor, caller: callerId("key_second") }), {
    status: 404,
  });
  await assert.rejects(f.read(hit.session, {}, { ...actor, agent: "claude" }), { status: 403 });
  await assert.rejects(f.search("x", {}, { ...actor, agent: "other" }), { status: 403 });
  await assert.rejects(f.search("x", { agent: "claude" }), { status: 403 });
  await assert.rejects(f.read("../chat.jsonl"), { status: 400 });
  await assert.rejects(f.search("x", { project: f.other }), { status: 400 });
  await assert.rejects(f.search('""'), { status: 400 });
  await assert.rejects(f.search('"未闭合'), { status: 400 });
  await assert.rejects(f.search("x", { limit: 500 }), { status: 400 });
  await assert.rejects(f.read(hit.session, { from: 0, find: "x" }), { status: 400 });
  await fs.writeFile(f.codex, lines([codexMeta(f.other), codexMsg("user", "hidden")]));
  assert.deepEqual((await f.read(hit.session)).messages, []);
});

test("跳过链接、目录替换和无会话头的 Codex 文件", { skip: process.platform === "win32" }, async (t) => {
  const f = await setup(t);
  const [hit] = (await f.search("Checkout", { agent: "codex" })).results;
  const dir = path.dirname(f.codex);
  const outside = path.join(f.home, "external.jsonl");
  await fs.writeFile(outside, lines([codexMeta(f.project), codexMsg("user", "forbidden")]));
  await fs.writeFile(path.join(dir, "rollout-no-meta.jsonl"), lines([codexMsg("user", "forbidden")]));
  await fs.link(outside, path.join(dir, "rollout-hard.jsonl"));
  await fs.rename(f.codex, f.codex + ".old");
  await fs.symlink(outside, f.codex);
  assert.equal((await f.search("forbidden")).results.length, 0);
  await assert.rejects(f.read(hit.session), { status: 404 });
  await fs.rename(dir, dir + ".old");
  await fs.symlink(dir + ".old", dir);
  assert.equal((await f.search("Checkout", { agent: "codex" })).results.length, 0);
});

test("忽略超大或损坏的行，安全处理跨块字符和没有末尾换行的文件", async (t) => {
  const f = await setup(t);
  const long = "长".repeat(30000) + "🚀成功";
  await fs.writeFile(
    f.claude,
    lines(["{", "x".repeat(2 ** 21 + 1), claudeMsg(f.project, "user", long)]).trimEnd()
  );
  const data = await f.search("🚀成功");
  assert.equal(data.partial, true);
  assert.equal(data.results.length, 1);
  assert.match(data.results[0].snippet, /🚀成功/);
  assert.doesNotMatch(data.results[0].snippet, /�/);
});

test("每个 Agent 只接受单独绑定的调用密钥，拒绝同名未授权调用方和交叉使用", async (t) => {
  const f = await setup(t, { agents: "codex,claude", "key-id": ["codex=key_codex", "claude=key_claude"] });
  const claude = { agent: "claude", caller: callerId("key_claude") };
  const [hit] = (await f.search("Checkout")).results;
  assert.equal((await f.search("Checkout", {}, claude)).results.length, 2);
  await assert.rejects(f.read(hit.session, {}, claude), { status: 404 });
  for (const ctx of [
    { ...actor, caller: callerId("key_unbound") },
    { ...actor, caller: claude.caller },
    { ...claude, caller: actor.caller },
    { agent: "codex" },
  ]) {
    await assert.rejects(f.search("Checkout", {}, ctx), { status: 403 });
    await assert.rejects(f.read(hit.session, {}, ctx), { status: 403 });
  }
});

test("Codex 遇到不可信记录后停止继承目录，直到下次明确授权的工作目录", async (t) => {
  const f = await setup(t, { sources: "codex" });
  const resume = { type: "turn_context", payload: { cwd: f.project } };
  const damaged = [
    { type: "turn_context", payload: {} },
    { type: "turn_context", payload: { cwd: "." } },
    "{",
    { type: "turn_context", payload: { cwd: f.other, large: "x".repeat(2 ** 21) } },
    null,
    { type: "turn_context", payload: { cwd: f.other } },
  ];
  const records = [codexMeta(f.project), codexMsg("user", "local")];
  for (const [i, item] of damaged.entries())
    records.push(item, codexMsg("assistant", "foreign " + i), resume, codexMsg("user", "local " + i));
  const invalid = Buffer.concat([
    Buffer.from('{"type":"event_msg","text":"'),
    Buffer.from([0xff]),
    Buffer.from('"}\n'),
  ]);
  await fs.writeFile(
    f.codex,
    Buffer.concat([
      Buffer.from(lines(records)),
      invalid,
      Buffer.from(
        lines([
          codexMsg("assistant", "foreign tail"),
          resume,
          codexMsg("assistant", "local tail"),
          codexMeta(f.other),
          resume,
          codexMsg("user", "foreign appended session"),
        ])
      ),
    ])
  );
  const result = await f.search("foreign");
  assert.equal(result.partial, true);
  assert.deepEqual(result.results, []);
  const [hit] = (await f.search("local")).results;
  assert.equal(hit.snippet, "local tail");
  const page = await f.read(hit.session);
  assert.equal(page.partial, true);
  assert.equal(page.messages.length, damaged.length + 2);
  assert.ok(page.messages.every((m) => m.text.startsWith("local")));
  assert.deepEqual((await f.read(hit.session, { find: "foreign" })).messages, []);
});

test("更近的其他项目大文件不占用正文扫描预算", async (t) => {
  const f = await setup(t);
  const dir = path.join(path.dirname(path.dirname(f.claude)), "sample-more");
  await fs.mkdir(dir);
  const future = Date.now() / 1000 + 1;
  for (const id of ["a", "b"]) {
    const file = path.join(dir, id + ".jsonl");
    await fs.writeFile(
      file,
      lines([
        { type: "file-history-snapshot" },
        claudeMsg(f.other, "user", "Checkout outside", { sessionId: id }),
      ])
    );
    await fs.truncate(file, 128 * 1024 * 1024);
    await fs.utimes(file, future, future);
  }
  const found = await f.search("Checkout");
  assert.equal(found.partial, false);
  assert.deepEqual(
    found.results.map((r) => r.agent),
    ["claude", "codex"]
  );
  assert.doesNotMatch(JSON.stringify(found), /outside/);
});

test("摘要和 find 按原文定位大小写展开、表情和页尾处的完整短语", async (t) => {
  const f = await setup(t);
  for (const [prefix, term] of [
    ["İ".repeat(350), "验收完成"],
    ["😃".repeat(254), "验收完成"],
    ["A".repeat(318), "验收完成"],
    ["İ😃".repeat(168), "终".repeat(256)],
  ]) {
    const text = prefix + term + "B".repeat(480);
    await fs.writeFile(f.codex, lines([codexMeta(f.project), codexMsg("user", text)]));
    const [hit] = (await f.search(term)).results;
    assert.ok(hit.snippet.includes(term));
    const page = await f.read(hit.session, { find: term, max_chars: 256 });
    const [msg] = page.messages;
    assert.ok(msg.text.includes(term));
    assert.equal(msg.text, Array.from(text).slice(msg.offset, page.next.offset).join(""));
    const next = await f.read(hit.session, page.next);
    assert.equal(msg.text + next.messages[0].text, Array.from(text).slice(msg.offset).join(""));
  }
});

test("普通 basic settings 可正常搜索，Basic 认证头和独立的认证信息在匹配前隐藏", async (t) => {
  const f = await setup(t);
  const encoded = Buffer.from("example:synthetic").toString("base64");
  await fs.writeFile(
    f.codex,
    lines([
      codexMeta(f.project),
      codexMsg("user", "Review the basic settings"),
      codexMsg("assistant", "Authorization: Basic " + encoded),
      codexMsg("user", "Basic " + encoded),
    ])
  );
  const [hit] = (await f.search('"basic settings"')).results;
  assert.equal(hit.snippet, "Review the basic settings");
  assert.deepEqual((await f.search(encoded)).results, []);
  assert.ok(!JSON.stringify(await f.read(hit.session)).includes(encoded));
});

test("常见凭据在匹配前脱敏", () => {
  for (const value of [
    "Authorization: Bearer secret123",
    "OPENAI_API_KEY=secret123",
    '{"password":"secret123"}',
    "Cookie: login=secret123",
    "https://user:secret123@localhost",
    "github_pat_secret1234567890",
    "zpk_secret1234567890",
    "eyJ1234567.secret123.abcdefg",
    '{"cookie":"secret123"}',
    "ZENPIE_SESSIONS_KEY={{SECRET_c8zmex8t}}",
    "-----BEGIN PRIVATE KEY-----\nsecret123\n-----END PRIVATE KEY-----",
  ])
    assert.doesNotMatch(redact(value), /secret123/);
});
