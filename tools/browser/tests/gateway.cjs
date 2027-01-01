// 只允许为测试新建独立的网关和插件目录。使用真实插件包和 /mcp，不接管已有实例。
const { spawn, execFileSync } = require("node:child_process");
const { once } = require("node:events");
const { setTimeout: delay } = require("node:timers/promises");
const crypto = require("node:crypto");
const path = require("node:path");
const fs = require("node:fs");
const assert = require("node:assert/strict");
const net = require("node:net");
const { admin, install, installBridge, configure, digest } = require("../setup.cjs");

// Unix 上的本机助手管理仅通过测试网关的 IPC 调用。
async function assistant(home, request) {
  const socket = net.createConnection(path.join(home, "run/zenpie.sock"));
  socket.setTimeout(15000, () => socket.destroy(Error("IPC 超时")));
  try {
    socket.write(JSON.stringify({ cmd: "assistants", request }) + "\n");
    let data = "";
    for await (const chunk of socket) {
      data += chunk;
      if (data.includes("\n")) {
        const result = JSON.parse(data);
        if (result.err) throw Error(result.err);
        assert.ok(result.ok);
        return result.ok;
      }
    }
    throw Error("IPC 未响应");
  } finally {
    socket.destroy();
  }
}

function extract(id, dest) {
  const dir = process.env.ZENPIE_TEST_PACKAGES;
  const packages = fs.readdirSync(dir).filter((f) => f.startsWith(id + "-") && f.endsWith(".zenpie-plugin"));
  assert.equal(packages.length, 1, "测试目录需要恰好一份 " + id + " 插件包");
  fs.mkdirSync(dest, { recursive: true });
  execFileSync("tar", ["-xzf", path.join(dir, packages[0]), "-C", dest]);
}

async function start(secret, bridgePort, dir, managedBin) {
  const home = fs.mkdtempSync(path.join(dir, "gateway-"));
  const source = path.join(dir, "plugin");
  extract("tools-browser", source);
  extract("mcp-hub", path.join(home, "data/plugins/mcp-hub"));
  install(source, home);
  install(source, home);
  const key = "zpa_test_" + crypto.randomBytes(24).toString("hex");
  const gateway = spawn(
    process.env.ZENPIE_TEST_BIN,
    ["--home", home, "serve", "--inference-addr", "127.0.0.1:4625", "--admin-addr", "127.0.0.1:4626"],
    {
      env: { ...process.env, HOME: home, ZENPIE_HOME: home, ZENPIE_ADMIN_KEY: key, ZENPIE_NO_UPDATE: "1" },
      stdio: ["ignore", "pipe", "ignore"],
    }
  );
  let client;
  async function close() {
    client?.close();
    if (gateway.exitCode !== null || gateway.signalCode !== null) return;
    const closed = once(gateway, "close");
    gateway.kill("SIGTERM");
    await Promise.race([closed, delay(1800, null, { ref: false })]);
    if (gateway.exitCode === null && gateway.signalCode === null) {
      gateway.kill("SIGKILL");
      await closed;
    }
  }
  try {
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(Error("测试网关启动超时。")), 15000);
      let log = "";
      gateway.once("error", reject);
      gateway.once("exit", () => {
        clearTimeout(timer);
        reject(Error("测试网关已退出，请检查 4625、4626 端口。"));
      });
      gateway.stdout.on("data", (data) => {
        log = (log + data).slice(-4096);
        if (log.includes('"event":"ready"')) {
          clearTimeout(timer);
          resolve();
        }
      });
    });
    client = await admin(key, 4626);
    const { rpc } = client;
    const hub = (await rpc("GET", "plugins")).find((p) => p.id === "mcp-hub");
    assert.ok(hub);
    await rpc("POST", "plugins/mcp-hub/confirm", { expected_sha256: hub.sha256 });
    await rpc("POST", "plugins/mcp-hub/enable", {});
    const settings = { expected: digest(source), enable: true, agent: "codex", bridgePort, secret };
    await assert.rejects(configure(rpc, { ...settings, expected: "invalid" }), /摘要/);
    await configure(rpc, settings);
    await configure(rpc, settings);
    assert.equal((await rpc("GET", "keypools")).find((p) => p.plugin === "tools-browser").keys.length, 1);
    if (managedBin) {
      installBridge(path.dirname(managedBin), home);
      const { browser } = await assistant(home, {
        action: "start",
        kind: "browser",
        digest: settings.expected,
      });
      assert.ok(browser.running && browser.port === bridgePort);
      const pair = await assistant(home, { action: "pair", kind: "browser", pid: browser.pid });
      assert.ok(pair.code === secret && pair.pid === browser.pid);
      console.log("网关托管桥接程序，沿用已有手动配对码");
    }
    const api = await rpc("POST", "api-keys", { label: "qa", agent: "codex" });
    const other = await rpc("POST", "api-keys", { label: "other", agent: "claude" });
    let seq = 0;
    async function mcp(caller, method, params = {}) {
      const r = await fetch("http://127.0.0.1:4625/mcp", {
        method: "POST",
        headers: {
          authorization: "Bearer " + caller.secret,
          "content-type": "application/json",
          accept: "application/json, text/event-stream",
        },
        body: JSON.stringify({ jsonrpc: "2.0", method, id: ++seq, params }),
      });
      const response = await r.json();
      if (response.error) throw Error("MCP 错误 " + response.error.code + " " + response.error.message);
      return response.result;
    }
    const tools = (await mcp(api, "tools/list")).tools;
    const tool = tools.find((t) => t.name === "browser");
    assert.ok(tool, "MCP 未发现 browser 工具。");
    assert.equal(tool.inputSchema.properties.action.enum.length, 28);
    assert.ok(!(await mcp(other, "tools/list")).tools.some((t) => t.name === tool.name));
    console.log("插件安装、摘要校验、重复配置和指定 Agent 分配通过");
    return {
      close,
      call: (action, args) => mcp(api, "tools/call", { name: tool.name, arguments: { action, ...args } }),
    };
  } catch (e) {
    await close();
    throw e;
  }
}

module.exports = { start, assistant };
