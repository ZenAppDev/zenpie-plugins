const { test } = require("node:test");
const assert = require("node:assert/strict");
const { createHash, createHmac, randomBytes } = require("node:crypto");
const http = require("node:http");
const { once } = require("node:events");
const { createServer, configure } = require("../assets/sessions.cjs");
const { pair } = require("../assets/pair.cjs");
const { fixture } = require("./fixtures.cjs");

const key = randomBytes(32).toString("hex");
const options = { sources: "codex,claude", agents: "claude", "key-id": ["key_claude"] };
const sign = (purpose, data) =>
  createHmac("sha256", key)
    .update("zenpie-sessions/v1/" + purpose + "\n" + data)
    .digest("base64");

async function start(t) {
  const f = await fixture();
  const cfg = await configure({ sources: options.sources }, f.home);
  const server = createServer(cfg, key);
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const port = server.address().port;
  t.after(async () => {
    server.close();
    await once(server, "close");
    await f.clean();
  });
  function post(route, data = "{}", extra = {}) {
    return new Promise((resolve, reject) => {
      const options = {
        host: "127.0.0.1",
        port,
        path: "/v1/" + route,
        method: "POST",
        headers: { "content-type": "application/json", "content-length": Buffer.byteLength(data), ...extra },
      };
      const req = http.request(options, (response) => {
        let text = "";
        response.setEncoding("utf8");
        response.on("data", (s) => (text += s));
        response.on("end", () => resolve({ status: response.statusCode, text }));
      });
      req.on("error", reject);
      req.end(data);
    });
  }
  return { post, f };
}

test("按来源启动，兼容模式拒绝模糊绑定或密钥原文", async (t) => {
  const f = await fixture();
  t.after(f.clean);
  for (const managed of [false, true]) {
    const config = await configure({ sources: "claude", managed }, f.home);
    assert.deepEqual(config.sources, ["claude"]);
    assert.equal(config.legacyCallers, null);
    await assert.rejects(configure({ managed }, f.home), /--sources/);
  }
  await assert.rejects(configure({ ...options, managed: true }, f.home), /托管模式/);
  await assert.rejects(configure({ sources: "codex", "key-id": ["no_agent"] }, f.home));
  await assert.rejects(configure({ ...options, project: f.project }, f.home), /已移除 --project/);
  for (const option of [
    { project: "" },
    { sources: "all" },
    { sources: "" },
    { agents: "*" },
    { agents: "" },
    { agents: "codex,.." + "/" },
    { "key-id": undefined },
    { "key-id": [] },
    { "key-id": [""] },
    { "key-id": ["claude="] },
    { "key-id": ["codex=key_a"] },
    { "key-id": ["zpk_test"] },
    { "key-id": ["claude=zpa_test"] },
    { "key-id": ["adm_sample"] },
    { agents: "codex,claude", "key-id": ["key_a", "key_b"] },
    { agents: "codex,claude", "key-id": ["codex=key_a"] },
    { agents: "codex,claude", "key-id": ["codex=key_a", "claude=key_a"] },
    { port: "localhost:1234" },
    { port: "80" },
  ]) {
    await assert.rejects(configure({ ...options, ...option }, f.home));
  }
  assert.throws(() => createServer({}, "weak"));
});

test("只接受本机配对请求，一次性随机数和签名绑定查询与回复", async (t) => {
  const { post } = await start(t);
  for (const headers of [
    { origin: "https://example.com" },
    { host: "example.com" },
    { "sec-fetch-site": "cross-site" },
    { "content-type": "text/plain" },
  ]) {
    assert.equal((await post("challenge", "{}", headers)).status, 403);
  }
  assert.equal((await post("query", "x".repeat(8193))).status, 413);
  const challenge = JSON.parse((await post("challenge")).text);
  assert.equal(challenge.proof, sign("challenge", challenge.data));
  const request = {
    caller: createHash("sha256").update("key_claude").digest("hex"),
    agent: "claude",
    local_mcp_agent: "claude",
    nonce: challenge.data,
    tool: "search_sessions",
    args: { query: "checkout", agent: "codex" },
  };
  const data = JSON.stringify(request);
  const headers = { authorization: "Session " + sign("query", data) };
  assert.equal((await post("query", data)).status, 401);
  assert.equal((await post("query", data.replace("checkout", "other"), headers)).status, 401);
  const result = await post("query", data, headers);
  assert.equal(result.status, 200);
  const reply = JSON.parse(result.text);
  assert.equal(reply.proof, sign("result/" + request.nonce, reply.data));
  assert.equal(JSON.parse(reply.data).results.length, 1);
  assert.ok(!result.text.includes(key));
  assert.equal((await post("query", data, headers)).status, 401);
  const blocked = JSON.stringify({
    ...request,
    agent: "codex",
    nonce: JSON.parse((await post("challenge")).text).data,
  });
  assert.deepEqual(await post("query", blocked, { authorization: "Session " + sign("query", blocked) }), {
    status: 403,
    text: "{}",
  });
});

test("只轮换本工具创建的配对码，拒绝同名、复用 ID 和已被手动修改的密钥", async () => {
  const writes = [];
  const pool = "keypools/tools-sessions/sessions/keys";
  const settings = "plugins/tools-sessions/settings/default";
  let config = { keep: 17 };
  let keys = [{ id: 1, label: "ZenPie Sessions", masked: "manual" }];
  const preview = (value) => value.slice(0, 4) + "••••" + value.slice(-4);
  const rpc = async (method, route, value) => {
    if (method !== "GET") {
      writes.push([method, route]);
      if (method === "POST" && route === pool) {
        keys.push({ id: 1, label: value.label, masked: preview(value.secret) });
        return { id: 1 };
      }
      if (method === "PUT" && route === pool + "/1") {
        keys[0].masked = preview(value.secret);
        return;
      }
      if (method === "PUT" && route === settings) {
        config = value;
        return;
      }
      throw Error("意外的写入");
    }
    if (route === "plugins") return [{ id: "tools-sessions", state: "active", sha256: "digest" }];
    if (route === "keypools") return [{ plugin: "tools-sessions", pool: "sessions", keys }];
    if (route === settings) return config;
    throw Error("未知的管理请求");
  };
  await assert.rejects(pair(rpc, "wrong", key, 4628), /摘要/);
  await assert.rejects(pair(rpc, "digest", key, 4628), /手动/);
  keys = [];
  await assert.rejects(pair(rpc, "digest", key, "bad"), /端口/);
  assert.deepEqual(writes, []);
  await pair(rpc, "digest", key, 4628);
  assert.deepEqual(writes, [
    ["POST", pool],
    ["PUT", settings],
  ]);
  assert.equal(keys[0].masked, preview(key));
  assert.match(keys[0].label, /^ZenPie Sessions · [a-f0-9]{32}$/);
  assert.equal(config.keep, 17);
  assert.equal(config.port, 4628);
  assert.match(config.sessions_pair_owner, /^[a-f0-9]{64}$/);
  assert.ok(!JSON.stringify(config).includes(key));
  writes.length = 0;
  const rotated = randomBytes(32).toString("hex");
  await pair(rpc, "digest", rotated, 4629);
  assert.deepEqual(writes, [
    ["PUT", pool + "/1"],
    ["PUT", settings],
  ]);
  assert.equal(config.port, 4629);
  assert.equal(keys[0].masked, preview(rotated));
  writes.length = 0;
  const [owned] = keys;
  for (const existing of [
    [owned, { ...owned, id: 2 }],
    [{ ...owned, id: 2 }],
    [{ ...owned, label: "ZenPie Sessions" }],
    [{ ...owned, label: "ZenPie Sessions · " + randomBytes(16).toString("hex") }],
    [{ ...owned, masked: "manual" }],
  ]) {
    keys = existing;
    await assert.rejects(pair(rpc, "digest", key, 4628), /手动/);
  }
  keys = [owned];
  delete config.sessions_pair_owner;
  await assert.rejects(pair(rpc, "digest", key, 4628), /手动/);
  assert.deepEqual(writes, []);
});
