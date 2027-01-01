// 在主仓 tests/scenes/in-box.sh 内，使用打包插件和临时项目测试本地 IPC。
// 参数依次为 zenpie、插件包目录、zenpie-browser。Unix 套接字仅用于此测试。
const assert = require("node:assert/strict");
const fs = require("node:fs");
const net = require("node:net");
const path = require("node:path");
const { randomBytes } = require("node:crypto");
const { once } = require("node:events");
const { setTimeout: delay } = require("node:timers/promises");
const { admin, installBridge } = require("../../browser/setup.cjs");
const { extract, start, stop, call } = require("./gateway.cjs");
const { fixture } = require("./fixtures.cjs");
const { editor, openCode, kimi } = require("./clients.cjs");

const { assistant: command } = require("../../browser/tests/gateway.cjs");

async function gone(pid) {
  assert.ok(pid > 1);
  for (let i = 0; i < 65; i++) {
    try {
      process.kill(pid, 0);
    } catch (e) {
      if (e.code === "ESRCH") return;
      throw e;
    }
    await delay(100);
  }
  throw Error("助手未随停用或网关退出停止");
}

async function run() {
  const [bin, packages, bridge] = process.argv.slice(2);
  assert.ok(bin && packages && bridge);
  const f = await fixture("ZenPie 示例项目 #1");
  const dir = path.join(f.home, ".zenpie");
  const children = [];
  const send = (request) => command(dir, request);
  const status = () => send({ action: "status" });
  const external = net.createServer();
  let client;
  try {
    await Promise.all([editor(f), openCode(f), kimi(f)]);
    const ids = ["mcp-hub", "tools-browser", "tools-sessions"];
    for (const id of ids) extract(dir, id, packages);
    const key = "zpa_test_" + randomBytes(24).toString("hex");
    // 模拟从 Finder 启动，PATH 中没有 Node，只提供临时 HOME 内的 fnm 默认版本。
    const nodeDir = path.join(f.home, ".local/share/fnm/aliases/default/bin");
    fs.mkdirSync(nodeDir, { recursive: true });
    fs.symlinkSync(process.execPath, path.join(nodeDir, "node"));
    const env = {
      ...process.env,
      PATH: "/usr/bin:/bin",
      NODE_OPTIONS: "--require=./must-not-inherit.cjs",
      HOME: f.home,
      ZENPIE_HOME: dir,
      ZENPIE_NO_UPDATE: "1",
      ZENPIE_ADMIN_KEY: key,
    };
    const serve = (home, ...extra) =>
      start(
        children,
        bin,
        [
          "--home",
          home,
          "serve",
          "--inference-addr",
          "127.0.0.1:4625",
          "--admin-addr",
          "127.0.0.1:4626",
          ...extra,
        ],
        { ...env, ZENPIE_HOME: home },
        '"event":"ready"'
      );
    const gateway = await serve(dir);
    client = await admin(key, 4626);
    const { rpc } = client;
    assert.equal((await status()).sessions.issue, "pluginInactive");
    for (const id of ids) {
      const plugin = (await rpc("GET", "plugins")).find((p) => p.id === id);
      await rpc("POST", "plugins/" + id + "/confirm", { expected_sha256: plugin.sha256 });
      await rpc("POST", "plugins/" + id + "/enable", {});
    }
    for (const [name, port] of [
      ["browser", 4627],
      ["sessions", 4628],
    ]) {
      await rpc("PUT", "plugins/tools-" + name + "/settings/default", { port });
    }
    const settings = "plugins/mcp-hub/settings/default";
    const defaults = await rpc("GET", settings);
    const assign = (agents, names = ["search_sessions", "read_session"]) =>
      rpc("PUT", settings, {
        ...defaults,
        assignments: names.map((name) => ({
          id: "tool:tools-sessions::" + name,
          enabled: true,
          targets: { mode: "specific", agents },
          load_mode: "static",
        })),
      });
    const initial = await status();
    assert.equal(initial.sessions.port, 4628);
    assert.equal(initial.browser.port, 4627);
    assert.ok(!("keys" in initial) && !("keys" in initial.sessions));
    if (process.env.ZENPIE_TEST_GUI) {
      installBridge(path.dirname(bridge), dir);
      await require("./desktop.cjs").desktop(children, env, bin);
      return;
    }
    const sessions = {
      action: "start",
      kind: "sessions",
      digest: initial.sessions.digest,
      sources: ["codex", "claude", "cursor", "opencode", "kimi"],
    };
    const browser = { action: "start", kind: "browser", digest: initial.browser.digest };
    await assert.rejects(send({ ...sessions, digest: "changed" }), /pluginChanged/);
    const entry = path.join(dir, "data/plugins/tools-sessions/assets/sessions.cjs");
    const approved = fs.readFileSync(entry);
    fs.appendFileSync(entry, "\n// modified after approval\n");
    await assert.rejects(send(sessions), /pluginChanged/);
    fs.writeFileSync(entry, approved);
    await assert.rejects(send({ ...sessions, keys: { stale: "codex" } }), /invalidRequest/);
    await assert.rejects(send({ ...sessions, sources: [] }), /invalidSources/);
    await assert.rejects(send({ ...sessions, project: f.project }), /invalidRequest/);
    await assert.rejects(send({ ...sessions, sources: ["*"] }), /invalidSources/);
    await assert.rejects(send({ ...sessions, executable: "arbitrary" }), /invalidRequest/);
    await assert.rejects(send(browser), /bridgeMissing/);
    assert.equal(installBridge(path.dirname(bridge), dir), initial.browser.installPath);
    external.listen(4628, "127.0.0.1");
    await once(external, "listening");
    await assert.rejects(send(sessions), /portBusy/);
    await send({ action: "stop", kind: "sessions" });
    assert.ok(external.listening);
    assert.equal((await status()).sessions.paired, false);
    external.close();
    await once(external, "close");
    if (process.env.ZENPIE_TEST_OLD_NODE) {
      const node = path.join(nodeDir, "node");
      fs.unlinkSync(node);
      fs.symlinkSync(process.env.ZENPIE_TEST_OLD_NODE, node);
      await assert.rejects(send(sessions), /nodeUnsupported/);
      assert.equal((await status()).sessions.paired, false);
      const legacy = await send({ ...sessions, sources: ["codex", "claude", "kimi"] });
      const temp = await rpc("POST", "api-keys", { label: "Node test", agent: "codex" });
      await assign(["codex"]);
      const { results } = await call(temp, "search_sessions", { query: "checkout" });
      assert.deepEqual(results.map((item) => item.agent).sort(), ["claude", "codex", "kimi"]);
      await send({ action: "stop", kind: "sessions", pid: legacy.sessions.pid });
      await gone(legacy.sessions.pid);
      await rpc("DELETE", "api-keys/" + temp.id);
      await assign([], []);
      fs.unlinkSync(node);
      fs.symlinkSync(process.execPath, node);
      console.log("已验证旧版 Node.js 的提示、失败不初始化密钥和非数据库来源的兼容性");
    }
    console.log("已验证固定入口、拒绝无效授权、更新检测和端口冲突保护");
    const { sessions: one } = await send(sessions);
    assert.ok(one.running && one.paired);
    assert.deepEqual(one.sources, sessions.sources);
    assert.ok(!("keys" in one));
    // 助手先启动，再配置客户端与 MCP 分配。以下变更都不应重启助手。
    const api = await rpc("POST", "api-keys", { label: "test", agent: "codex" });
    const other = await rpc("POST", "api-keys", { label: "second", agent: "codex" });
    const claude = await rpc("POST", "api-keys", { label: "claude", agent: "claude" });
    const unbound = await rpc("POST", "api-keys", { label: "no agent" });
    const search = (client) => call(client, "search_sessions", { query: "checkout" });
    await assert.rejects(search(api), /-32602/);
    await assign(["codex"]);
    await assert.rejects(search(claude), /-32602/);
    await assert.rejects(search({ ...claude, agentHint: "codex" }), /-32602/);
    assert.match(
      await call({ ...unbound, agentHint: "codex" }, "search_sessions", { query: "checkout" }, true),
      /未获/
    );
    assert.equal((await status()).sessions.pid, one.pid);
    console.log("已验证无需预建调用密钥即可启动，未分配工具或仅自报 Agent 时无法查询");
    await assert.rejects(send(sessions), /alreadyRunning/);
    const both = await send(browser);
    assert.ok(both.sessions.running && both.browser.running);
    const pair = (pid) => send({ action: "pair", kind: "browser", pid });
    const { code } = await pair(both.browser.pid);
    assert.match(code, /^[a-f0-9]{64}$/);
    await assert.rejects(send({ action: "pair", kind: "sessions", pid: one.pid }), /notRunning/);
    assert.ok(!("keys" in both) && !("keys" in both.sessions));
    for (const value of [code, api.id, api.secret, key]) assert.ok(!JSON.stringify(both).includes(value));
    const { results, partial } = await call(api, "search_sessions", { query: "checkout", context: 1 });
    assert.equal(partial, false);
    assert.ok(!("project" in both.sessions));
    const across = await call(api, "search_sessions", { query: "跨项目样例" });
    assert.deepEqual(across.results.map((r) => r.agent).sort(), [...sessions.sources].sort());
    assert.ok(across.results.every((r) => r.workspace === path.basename(f.other)));
    assert.ok(!JSON.stringify(across).includes(f.home));
    assert.deepEqual(results.map((item) => item.agent).sort(), [...sessions.sources].sort());
    assert.doesNotMatch(JSON.stringify(results), /forbidden|hidden/);
    const { results: tools } = await call(api, "search_sessions", {
      query: "read_file",
      include_tools: true,
    });
    assert.equal(tools.length, 1);
    assert.equal(tools[0].agent, "opencode");
    const page = await call(api, "read_session", { session: tools[0].session, from: tools[0].index });
    assert.equal(page.messages[0].role, "tool");
    assert.doesNotMatch(JSON.stringify(page), /forbidden|hidden/);
    assert.equal((await search(other)).results.length, 5);
    const read = { session: results[0].session };
    assert.match(await call(other, "read_session", read, true), /过期/);
    await assign(["claude"]);
    await assert.rejects(search(api), /-32602/);
    await assert.rejects(call(api, "read_session", read), /-32602/);
    assert.equal((await search(claude)).results.length, 5);
    assert.match(await call(claude, "read_session", read, true), /过期/);
    await assign(["codex"], ["search_sessions"]);
    assert.equal((await search(api)).results.length, 5);
    await assert.rejects(call(api, "read_session", read), /-32602/);
    await assign(["codex"]);
    assert.equal((await status()).sessions.pid, one.pid);
    console.log("已验证工具分配、按工具撤销、新增连接即时生效，跨调用方的临时编号无法复用");
    const restart = { ...sessions, action: "restart", pid: one.pid, sources: ["codex"] };
    const { sessions: two } = await send(restart);
    assert.notEqual(two.pid, one.pid);
    await gone(one.pid);
    await assert.rejects(send(restart), /processChanged/);
    await assert.rejects(send({ action: "stop", kind: "sessions", pid: one.pid }), /processChanged/);
    assert.equal((await status()).sessions.pid, two.pid);
    await call(api, "read_session", { session: results[0].session }, true);
    assert.deepEqual(
      (await call(api, "search_sessions", { query: "checkout" })).results.map((r) => r.agent),
      ["codex"]
    );
    console.log("已验证双助手并行、MCP 搜索、配对码隔离、重启后授权和编号重置");
    await rpc("DELETE", "api-keys/" + api.id);
    await assert.rejects(search(api), /HTTP 401/);
    assert.equal((await search(other)).results.length, 1);
    const after = await status();
    assert.equal(after.sessions.pid, two.pid);
    await send({ action: "stop", kind: "sessions", pid: two.pid });
    await gone(two.pid);
    assert.equal(after.browser.pid, both.browser.pid);
    await send({ action: "stop", kind: "browser", pid: both.browser.pid });
    await gone(both.browser.pid);
    await assert.rejects(send({ action: "pair", kind: "browser" }), /notRunning/);
    const second = await send(browser);
    await assert.rejects(pair(both.browser.pid), /processChanged/);
    assert.ok((await pair(second.browser.pid)).code === code);
    const pool = "keypools/tools-browser/browser/keys";
    const oldPid = (await status()).browser.pid;
    const manual = await rpc("POST", pool, { label: "manual", secret: randomBytes(32).toString("hex") });
    await gone(oldPid);
    await assert.rejects(send(browser), /pairConflict/);
    const keys = (await rpc("GET", "keypools")).find((p) => p.plugin === "tools-browser").keys;
    assert.equal(keys.length, 2);
    await rpc("DELETE", pool + "/" + manual.id);
    const third = await send(browser);
    assert.ok((await pair(third.browser.pid)).code === code);
    const prior = (await send(sessions)).sessions;
    await rpc("POST", "plugins/tools-sessions/disable", {});
    await gone(prior.pid);
    await assert.rejects(send(sessions), /pluginInactive/);
    await rpc("POST", "plugins/tools-sessions/enable", {});
    console.log("已验证密钥池冲突保护、插件文件变更拒绝和停用时清理");
    const changing = await send(sessions);
    const portSettings = "plugins/tools-sessions/settings/default";
    await rpc("PUT", portSettings, { port: 4627 });
    await gone(changing.sessions.pid);
    const changed = await status();
    assert.equal(changed.sessions.last, "authorizationChanged");
    assert.equal(changed.browser.pid, third.browser.pid);
    await assert.rejects(send(sessions), /portBusy/);
    await rpc("PUT", portSettings, { port: 4628 });
    const active = await send(sessions);
    await rpc("POST", "plugins/mcp-hub/disable", {});
    await Promise.all([gone(active.sessions.pid), gone(active.browser.pid)]);
    await assert.rejects(send(browser), /hubInactive/);
    await rpc("POST", "plugins/mcp-hub/enable", {});
    const stopped = await status();
    assert.ok(!stopped.browser.running && !stopped.sessions.running);
    await send(browser);
    console.log("已验证端口变更只停止对应助手，停用 MCP 停止两者，重新启用不会自动恢复授权");
    const beforeExit = await send(sessions);
    client.close();
    if (process.env.TEST_GATEWAY_CRASH === "1") {
      const exited = once(gateway, "close");
      gateway.kill("SIGKILL");
      await exited;
    } else await stop(gateway);
    await Promise.all([gone(beforeExit.browser.pid), gone(beforeExit.sessions.pid)]);
    console.log("已验证密钥撤销、手工停止、配对码复用和网关退出清理");
    const headless = path.join(f.home, ".server");
    await serve(headless, "--headless");
    await assert.rejects(command(headless, { action: "status" }), /localOnly/);
    await assert.rejects(command(headless, browser), /localOnly/);
    console.log("已验证无本机功能的服务器拒绝助手管理");
  } finally {
    if (external.listening) external.close();
    client?.close();
    for (const child of children.reverse()) await stop(child);
    await f.clean();
  }
}

if (require.main === module)
  run().catch((err) => {
    console.error(err.stack);
    process.exitCode = 1;
  });
