// 在主仓 tests/scenes/in-box.sh 隔离环境内运行。只接触临时 HOME、假密钥及打包产物。
const fs = require("node:fs");
const path = require("node:path");
const { randomBytes } = require("node:crypto");
const { spawn, execFileSync } = require("node:child_process");
const { once } = require("node:events");
const assert = require("node:assert/strict");
const { setTimeout: delay } = require("node:timers/promises");
const { admin } = require("../../browser/setup.cjs");
const { fixture, codexMsg, lines } = require("./fixtures.cjs");
const { openCode, editor, kimi } = require("./clients.cjs");

function extract(dir, id, packages) {
  const files = fs
    .readdirSync(packages)
    .filter((f) => f.startsWith(id + "-") && f.endsWith(".zenpie-plugin"));
  assert.equal(files.length, 1, "需要一份插件包 " + id);
  const dest = path.join(dir, "data/plugins", id);
  fs.mkdirSync(dest, { recursive: true });
  execFileSync("tar", ["-xzf", path.resolve(packages, files[0]), "-C", dest]);
  return dest;
}

async function start(children, bin, args, env, marker) {
  const child = spawn(bin, args, { env, stdio: ["ignore", "pipe", "pipe"] });
  children.push(child);
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(Error("测试进程启动超时")), 15000);
    let text = "";
    child.once("error", reject);
    child.once("exit", () => {
      clearTimeout(timer);
      reject(Error("测试进程提前退出，请确认测试端口可用"));
    });
    child.stdout.on("data", (data) => {
      text = (text + data).slice(-4096);
      if (text.includes(marker)) {
        clearTimeout(timer);
        resolve();
      }
    });
  });
  return child;
}

async function stop(child) {
  if (child.exitCode !== null || child.signalCode !== null) return;
  const done = once(child, "close");
  child.kill("SIGTERM");
  await Promise.race([done, delay(1600, null, { ref: false })]);
  if (child.exitCode === null && child.signalCode === null) {
    child.kill("SIGKILL");
    await done;
  }
}

let seq = 0;
async function mcp(caller, method, params = {}) {
  const response = await fetch("http://127.0.0.1:4625/mcp", {
    method: "POST",
    headers: {
      ...caller.headers,
      authorization: "Bearer " + caller.secret,
      ...(caller.agentHint ? { "x-zenpie-agent": caller.agentHint } : {}),
      "content-type": "application/json",
      accept: "application/json, text/event-stream",
    },
    body: JSON.stringify({ jsonrpc: "2.0", id: ++seq, method, params }),
    signal: AbortSignal.timeout(50000),
  });
  if (!response.ok) throw Error("MCP HTTP " + response.status);
  const message = await response.json();
  if (message.error) throw Error("MCP 返回错误 " + message.error.code + " " + message.error.message);
  return message.result;
}

async function call(caller, name, args, error = false) {
  const result = await mcp(caller, "tools/call", { name, arguments: args });
  const text = result.content[0].text;
  assert.equal(!!result.isError, error, name + " " + text.slice(0, 150));
  return error ? text : JSON.parse(text);
}

async function run() {
  const [bin, packages] = process.argv.slice(2);
  assert.ok(bin && packages, "参数为测试网关与插件包目录。");
  const f = await fixture();
  const dir = path.join(f.home, ".zenpie");
  const children = [];
  let client;
  try {
    const src = extract(dir, "tools-sessions", packages);
    extract(dir, "mcp-hub", packages);
    const key = "zpa_test_" + randomBytes(24).toString("hex");
    const secret = randomBytes(32).toString("hex");
    const env = { ...process.env, HOME: f.home, ZENPIE_HOME: dir, ZENPIE_NO_UPDATE: "1" };
    await start(
      children,
      bin,
      ["--home", dir, "serve", "--inference-addr", "127.0.0.1:4625", "--admin-addr", "127.0.0.1:4626"],
      { ...env, ZENPIE_ADMIN_KEY: key },
      '"event":"ready"'
    );
    client = await admin(key, 4626);
    const { rpc } = client;
    for (const id of ["mcp-hub", "tools-sessions"]) {
      const plugin = (await rpc("GET", "plugins")).find((p) => p.id === id);
      assert.ok(plugin);
      await rpc("POST", "plugins/" + id + "/confirm", { expected_sha256: plugin.sha256 });
      await rpc("POST", "plugins/" + id + "/enable", {});
    }
    const launchHelper = (...options) =>
      start(
        children,
        process.execPath,
        [
          path.join(src, "assets/sessions.cjs"),
          "--sources",
          "claude,codex,cursor,opencode,kimi",
          "--port",
          "4628",
          ...options,
        ],
        { ...env, ZENPIE_SESSIONS_KEY: secret },
        "ZenPie Sessions 已启动"
      );
    const api = await rpc("POST", "api-keys", { label: "test", agent: "codex" });
    const second = await rpc("POST", "api-keys", { label: "second", agent: "codex" });
    const other = await rpc("POST", "api-keys", { label: "other", agent: "claude" });
    const unbound = await rpc("POST", "api-keys", { label: "unbound" });
    const summary = JSON.parse(
      execFileSync(bin, ["--home", dir, "key", "list", "--json"], {
        env,
        timeout: 8000,
        stdio: "pipe",
        encoding: "utf-8",
      })
    );
    assert.ok(summary.api_keys.some((row) => row.id === api.id && row.agent === "codex"));
    assert.ok(!JSON.stringify(summary).includes(api.secret));
    const legacy = process.env.ZENPIE_TEST_LEGACY_GATEWAY === "1";
    let proc = await launchHelper();
    const pair = (value) =>
      execFileSync(
        process.execPath,
        [path.join(src, "assets/pair.cjs"), "--port", "4628", "--admin-port", "4626"],
        {
          env: {
            ...env,
            ZENPIE_ADMIN_KEY: key,
            ZENPIE_SESSIONS_KEY: value,
          },
          stdio: "pipe",
          timeout: 20000,
        }
      );
    pair(randomBytes(32).toString("hex"));
    pair(secret);
    const poolKeys = async () =>
      (await rpc("GET", "keypools")).find((p) => p.plugin === "tools-sessions").keys;
    assert.equal((await poolKeys()).length, 1);
    const names = ["search_sessions", "read_session"];
    const settings = "plugins/mcp-hub/settings/default";
    const config = await rpc("GET", settings);
    const assign = (mode) =>
      rpc("PUT", settings, {
        ...config,
        assignments: names.map((name) => ({
          id: "tool:tools-sessions::" + name,
          enabled: true,
          targets: { mode: "specific", agents: ["codex"] },
          load_mode: mode,
        })),
      });
    await assign("static");
    const list = (await mcp(api, "tools/list")).tools;
    for (const name of names) {
      const d = list.find((t) => t.name === name);
      assert.ok(d, "未发现 " + name);
      assert.equal(d.annotations.readOnlyHint, true);
    }
    assert.ok(!(await mcp(other, "tools/list")).tools.some((d) => names.includes(d.name)));
    if (legacy) {
      assert.match(await call(api, "search_sessions", { query: "checkout" }, true), /升级网关/);
      await stop(proc);
      proc = await launchHelper("--agents", "codex", "--key-id", api.id, "--key-id", second.id);
      console.log("已验证旧网关无法自动扩大访问范围，显式兼容模式可用");
    } else {
      assert.equal((await call(second, "search_sessions", { query: "Checkout" })).results.length, 2);
      for (const headers of [
        { origin: "https://example.test" },
        { "sec-fetch-site": "cross-site" },
        { "x-zenpie-via": "test-peer" },
        { "x-forwarded-for": "192.0.2.1" },
      ]) {
        assert.match(await call({ ...api, headers }, "search_sessions", { query: "checkout" }, true), /未获/);
      }
      console.log("已验证仅指定来源启动、同一 Agent 多连接和网页及转发请求隔离");
    }
    // 网关能用客户端提示补全 Agent 名称，但提示不能作为已绑定身份。
    const hinted = { ...unbound, agentHint: "codex" };
    assert.match(await call(hinted, "search_sessions", { query: "checkout" }, true), /未获/);
    console.log("已验证包内助手、配对、重复配置、按 Agent 分配和工具声明");
    const { results } = await call(api, "search_sessions", { query: "checkout" });
    assert.deepEqual(
      results.map((r) => r.agent),
      ["claude", "codex"]
    );
    const session = results[0].session;
    const page = await call(api, "read_session", { session, from: results[0].index });
    assert.equal(page.messages[0].text, "Checkout 已验收，移动端可正常滚动。");
    assert.doesNotMatch(JSON.stringify(page), /hidden/);
    assert.match(await call(hinted, "read_session", { session }, true), /未获/);
    await call(second, "read_session", { session }, true);
    await call(api, "read_session", { session: "../.zenpie" }, true);
    assert.deepEqual((await call(api, "search_sessions", { query: "hidden" })).results, []);
    const long = "🧪测".repeat(16250) + "分页验证";
    fs.appendFileSync(f.codex, lines([codexMsg("assistant", long)]));
    const [hit] = (await call(api, "search_sessions", { query: "分页验证" })).results;
    const first = await call(api, "read_session", {
      session: hit.session,
      from: hit.index,
      max_chars: 32000,
    });
    assert.deepEqual(first.next, { from: hit.index, offset: 32000 });
    const last = await call(api, "read_session", { session: hit.session, ...first.next });
    assert.equal(first.messages[0].text + last.messages[0].text, long);
    assert.equal(last.next, null);
    console.log("已验证跨 Agent 检索、分页、不同调用方隔离和敏感内容过滤");
    await assign("dynamic");
    const onDemand = await mcp(api, "tools/list");
    assert.ok(onDemand.tools.some((t) => t.name === "zenpie_find_tools"));
    const found = await mcp(api, "tools/call", {
      name: "zenpie_find_tools",
      arguments: { query: "sessions" },
    });
    assert.match(JSON.stringify(found), /search_sessions/);
    const indirect = await mcp(api, "tools/call", {
      name: "zenpie_call_tool",
      arguments: { name: "search_sessions", arguments: { query: "checkout", agent: "codex" } },
    });
    assert.match(JSON.stringify(indirect), /overflow auto/);
    console.log("已验证按需工具检索和调用");
    await assign("static");
    await stop(proc);
    assert.match(await call(api, "read_session", { session }, true), /无法连接/);
    assert.ok(api.id);
    await launchHelper("--agents", "codex", "--key-id", api.id);
    assert.match(await call(api, "read_session", { session }, true), /过期/);
    assert.match(await call(second, "search_sessions", { query: "Checkout" }, true), /未获/);
    assert.equal((await call(api, "search_sessions", { query: "Checkout" })).results.length, 2);
    console.log("已验证助手离线、重启撤销编号及密钥 ID 白名单");
    await Promise.all([openCode(f), editor(f), kimi(f)]);
    const all = await call(api, "search_sessions", { query: "Checkout", context: 1 });
    assert.deepEqual(all.results.map((row) => row.agent).sort(), [
      "claude",
      "codex",
      "cursor",
      "kimi",
      "opencode",
    ]);
    for (const row of all.results) {
      const page = await call(api, "read_session", { session: row.session });
      assert.doesNotMatch(JSON.stringify(page), /hidden|forbidden/);
    }
    const [summaryHit] = (
      await call(api, "search_sessions", {
        agent: "opencode",
        query: "read_file",
        include_tools: true,
        context: 1,
      })
    ).results;
    assert.equal(summaryHit.before[0].snippet, "Checkout OpenCode");
    assert.equal(
      (await call(api, "read_session", { session: summaryHit.session, from: summaryHit.index })).messages[0]
        .role,
      "tool"
    );
    console.log("已验证五种来源的检索、相邻摘要和只显示名称的工具调用");
    if (!legacy) {
      await rpc("POST", "plugins/mcp-hub/disable", {});
      // 停用 MCP 后的兼容反射目录可能仍列出工具，但调用不得读取记录。
      assert.match(await call(api, "search_sessions", { query: "checkout" }, true), /未获/);
      await rpc("POST", "plugins/mcp-hub/enable", {});
      console.log("已验证手动启动时停用 MCP 仍会拒绝访问");
    }
    // 只操作本测试临时网关内创建的合成配对码。
    const route = "keypools/tools-sessions/sessions/keys";
    const [owned] = await poolKeys();
    await rpc("DELETE", route + "/" + owned.id);
    await rpc("POST", route, { label: owned.label, secret: randomBytes(32).toString("hex") });
    const [manual] = await poolKeys();
    assert.equal(manual.id, owned.id);
    assert.throws(
      () => pair(secret),
      (err) => err.status === 1 && err.stderr.toString().includes("手动")
    );
    assert.equal((await poolKeys())[0].masked, manual.masked);
    console.log("已验证同名且复用 ID 的手工配对码不会被覆盖");
  } finally {
    client?.close();
    for (const child of children.reverse()) await stop(child);
    await f.clean();
  }
}

module.exports = { extract, start, stop, call };
if (require.main === module)
  run().catch((err) => {
    console.error(err.message);
    process.exitCode = 1;
  });
