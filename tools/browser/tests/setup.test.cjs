// 配置助手不得在检测到冲突时启用插件，不得重置其他工具的授权。
const { test } = require("node:test");
const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const { configure, installBridge } = require("../setup.cjs");
const fs = require("node:fs");
const path = require("node:path");
const os = require("node:os");

const input = { expected: "test", enable: true, agent: "codex", bridgePort: 3697, secret: "0".repeat(64) };
const hubPath = "plugins/mcp-hub/settings/default";
function fixture(assignments = [], keys = []) {
  const changes = [];
  const settings = { unrelated: 42, assignments };
  const rpc = async (method, route, payload) => {
    if (method !== "GET") {
      changes.push({ method, route, payload });
      return {};
    }
    if (route === "plugins")
      return [
        { id: "tools-browser", state: "inactive", sha256: input.expected },
        { id: "mcp-hub", state: "active" },
      ];
    if (route === "keypools") return [{ plugin: "tools-browser", pool: "browser", keys }];
    if (route === hubPath) return structuredClone(settings);
    return {};
  };
  return { changes, rpc, settings };
}

test("配置冲突时不写入，不启用旧全局权限", async () => {
  for (const { rpc, changes } of [
    fixture([{ id: "tool:tools-browser", enabled: true, targets: { mode: "global" } }]),
    fixture([
      { id: "tool:tools-browser::browser", enabled: false, targets: { mode: "specific", agents: ["other"] } },
    ]),
    fixture([{ id: "browser" }, { id: "tool:tools-browser" }]),
    fixture([], [{ id: 3, label: "用户自选的密钥" }]),
    fixture([], [{ id: 3, label: "ZenPie Browser", masked: "1234••••5678" }]),
    fixture([], [{ id: 4, label: "ZenPie Desktop", masked: "0000••••0000" }]),
  ]) {
    await assert.rejects(configure(rpc, input));
    assert.deepEqual(changes, []);
  }
});

test("重复配置保留已有配对码，不按标签覆盖手动密钥", async () => {
  const { rpc, changes } = fixture([], [{ id: 5, label: "ZenPie Browser", masked: "0000••••0000" }]);
  await configure(rpc, input);
  assert.ok(!changes.some((c) => c.route.startsWith("keypools/")));
});

test("安装命令说明如何启动和查看配对码，单独安装桥接程序不要求重启网关", (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "browser-install-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const home = path.join(dir, ".zenpie");
  const bridge = process.platform === "win32" ? "zenpie-browser.exe" : "zenpie-browser";
  fs.copyFileSync(require.resolve("../setup.cjs"), path.join(dir, "setup.cjs"));
  fs.writeFileSync(path.join(dir, bridge), "bridge");
  fs.mkdirSync(path.join(dir, "plugin", "assets"), { recursive: true });
  for (const file of ["plugin.toml", "plugin.wasm"]) fs.writeFileSync(path.join(dir, "plugin", file), file);
  for (const command of ["install-bridge", "install"]) {
    const output = execFileSync(process.execPath, ["setup.cjs", command], {
      cwd: dir,
      env: { ...process.env, ZENPIE_HOME: home },
      encoding: "utf8",
    });
    assert.ok(output.includes(bridge + " --pair"));
    assert.equal(output.includes("重启"), command === "install");
    assert.equal(fs.existsSync(path.join(home, "data", "plugins", "tools-browser")), command === "install");
  }
});

test("桥接程序可单独安装，预检与重复安装不修改原文件", (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "bridge-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const home = path.join(dir, ".zenpie");
  const suffix = process.platform === "win32" ? ".exe" : "";
  const src = path.join(dir, "zenpie-browser" + suffix);
  fs.writeFileSync(src, "bridge");
  const dest = installBridge(dir, home, true);
  assert.ok(!fs.existsSync(home));
  assert.equal(installBridge(dir, home), path.join(home, "bin", "zenpie-browser-bridge" + suffix));
  const initial = fs.statSync(dest);
  if (process.platform !== "win32") assert.equal(initial.mode & 0o777, 0o700);
  assert.equal(installBridge(dir, home), dest);
  assert.equal(fs.statSync(dest).ino, initial.ino);
  fs.writeFileSync(src, "replacement");
  assert.throws(() => installBridge(dir, home), /未覆盖/);
  assert.equal(fs.readFileSync(dest, "utf8"), "bridge");
  fs.unlinkSync(dest);
  fs.linkSync(src, dest);
  assert.throws(() => installBridge(dir, home), /未覆盖/);
  if (process.platform !== "win32") {
    fs.unlinkSync(dest);
    fs.symlinkSync(src, dest);
    assert.throws(() => installBridge(dir, home), /未覆盖/);
    fs.unlinkSync(dest);
    fs.rmdirSync(path.dirname(dest));
    fs.symlinkSync(dir, path.dirname(dest));
    assert.throws(() => installBridge(dir, home), /安装目录/);
  }
});

test("合并现有工具分配，保留加载方式、其他 Agent 和无关设置", async () => {
  const other = { id: "other", targets: { mode: "global" } };
  const { rpc, changes } = fixture([
    other,
    {
      id: "tool:tools-browser",
      enabled: true,
      targets: { mode: "specific", agents: ["claude"] },
      load_mode: "dynamic",
    },
  ]);
  await configure(rpc, input);
  const hub = changes.find((c) => c.route === hubPath).payload;
  assert.equal(hub.unrelated, 42);
  assert.deepEqual(hub.assignments[0], other);
  assert.deepEqual(hub.assignments[1].targets.agents, ["claude", "codex"]);
  assert.equal(hub.assignments[1].load_mode, "dynamic");
  assert.equal(hub.assignments.length, 2);
});

test("不指定 Agent 时只配对，不改变分配", async () => {
  const { rpc, changes } = fixture();
  await configure(rpc, { ...input, agent: undefined });
  assert.ok(changes.some((c) => c.route === "keypools/tools-browser/browser/keys"));
  assert.ok(changes.every((c) => c.route !== hubPath));
});

test("检测到外部修改时拒绝覆盖 MCP 配置", async () => {
  const { changes, rpc, settings } = fixture();
  await assert.rejects(
    configure(async (method, route, payload) => {
      if (method === "POST") settings.unrelated = 12;
      return rpc(method, route, payload);
    }, input),
    /其他修改/
  );
  assert.ok(changes.every((c) => c.route !== hubPath));
});
