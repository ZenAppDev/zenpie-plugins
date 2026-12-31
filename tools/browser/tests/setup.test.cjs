// 配置助手不得在检测到冲突时启用插件，不得重置其他工具的授权。
const { test } = require("node:test");
const assert = require("node:assert/strict");
const { configure } = require("../setup.cjs");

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
  ]) {
    await assert.rejects(configure(rpc, input));
    assert.deepEqual(changes, []);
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
