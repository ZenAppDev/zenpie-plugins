const { createHash } = require("node:crypto");
const { configure } = require("../assets/sessions.cjs");
const { history } = require("../assets/history.cjs");
const fs = require("node:fs/promises");
const path = require("node:path");
const os = require("node:os");

function codexMeta(cwd) {
  return { type: "session_meta", payload: { cwd, id: "test-session" } };
}
function codexMsg(role, text) {
  return {
    type: "response_item",
    timestamp: "2026-12-29T08:00:00Z",
    payload: {
      type: "message",
      role,
      content: [{ type: role === "user" ? "input_text" : "output_text", text }],
    },
  };
}
function claudeMsg(cwd, role, content, extra = {}) {
  return {
    type: role,
    sessionId: "chat",
    timestamp: "2026-12-30T08:00:00Z",
    cwd,
    message: { role, content },
    ...extra,
  };
}
function lines(items) {
  return items.map((row) => (typeof row === "string" ? row : JSON.stringify(row))).join("\n") + "\n";
}

async function fixture(projectName = "sample") {
  const home = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), "sessions-test-")));
  const project = path.join(home, projectName);
  const other = path.join(home, projectName + "-more");
  const codex = path.join(home, ".codex/sessions/2026/12/29/rollout-test.jsonl");
  const claude = path.join(home, ".claude/projects/sample/chat.jsonl");
  await Promise.all(
    [project, other, path.dirname(codex), path.dirname(claude)].map((dir) =>
      fs.mkdir(dir, { recursive: true })
    )
  );
  await fs.writeFile(
    codex,
    lines([
      codexMeta(project),
      codexMsg("developer", "hidden-instructions"),
      codexMsg("user", "<environment_context>hidden-environment</environment_context>"),
      codexMsg("user", "修复 Checkout 页面滚动的问题"),
      { type: "event_msg", payload: { type: "user_message", message: "修复 Checkout 页面滚动的问题" } },
      { type: "response_item", payload: { type: "function_call_output", output: "hidden-output" } },
      { type: "response_item", payload: { type: "reasoning", summary: "hidden-reasoning" } },
      {
        type: "event_msg",
        payload: { type: "agent_message", message: "Checkout 已修复，使用 overflow auto" },
      },
      codexMsg("assistant", "Checkout 已修复，使用 overflow auto"),
      { type: "turn_context", payload: { cwd: other } },
      codexMsg("user", "轮次切换到另一个工作区"),
      { type: "turn_context", payload: { cwd: project } },
      codexMsg("user", "API_KEY=hidden-key Authorization: Bearer hidden-bearer"),
    ])
  );
  await fs.writeFile(
    claude,
    lines([
      { type: "file-history-snapshot", snapshot: "hidden-history" },
      claudeMsg(project, "user", "Checkout 需要回归测试"),
      claudeMsg(project, "assistant", [
        { type: "thinking", thinking: "hidden-thinking" },
        { type: "tool_use", input: "hidden-input" },
        { type: "text", text: "Checkout 已验收，移动端可正常滚动。" },
      ]),
      claudeMsg(project, "user", [{ type: "tool_result", content: "hidden-result" }]),
      claudeMsg(project, "user", "hidden-meta", { isMeta: true }),
      claudeMsg(project, "assistant", "hidden-sidechain", { isSidechain: true }),
      claudeMsg(other, "user", "另一工作区的问题"),
      claudeMsg(project, "user", "hidden-session", { sessionId: "other" }),
      claudeMsg("", "user", "没有目录的提问"),
    ])
  );
  await fs.writeFile(
    path.join(path.dirname(codex), "rollout-outside.jsonl"),
    lines([codexMeta(other), codexMsg("assistant", "跨项目样例 Codex")])
  );
  await fs.mkdir(path.join(home, ".claude/projects/old"), { recursive: true });
  await fs.writeFile(
    path.join(home, ".claude/projects/old/earlier.jsonl"),
    lines([claudeMsg(other, "user", "跨项目样例 Claude Code", { sessionId: "earlier" })])
  );
  const now = Date.now() / 1000;
  await fs.utimes(codex, now - 2 * 86400, now - 2 * 86400);
  return {
    home,
    project,
    other,
    codex,
    claude,
    clean: () => fs.rm(home, { recursive: true, force: true }),
  };
}

const callerId = (id) => createHash("sha256").update(id).digest("hex");
const actor = { agent: "codex", local_mcp_agent: "codex", caller: callerId("key_codex") };
async function setup(t, options = {}) {
  const f = await fixture();
  t.after(f.clean);
  const c = await configure({ sources: "codex,claude", ...options }, f.home);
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

module.exports = { fixture, lines, codexMeta, codexMsg, claudeMsg, callerId, actor, setup };
