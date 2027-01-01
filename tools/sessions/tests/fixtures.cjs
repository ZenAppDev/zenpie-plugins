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

async function fixture() {
  const home = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), "sessions-test-")));
  const project = path.join(home, "sample");
  const other = path.join(home, "sample-more");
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
      codexMsg("user", "hidden-turn"),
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
      claudeMsg(other, "user", "hidden-project"),
      claudeMsg(project, "user", "hidden-session", { sessionId: "other" }),
      claudeMsg("", "user", "hidden-unknown"),
    ])
  );
  await fs.writeFile(
    path.join(path.dirname(codex), "rollout-outside.jsonl"),
    lines([codexMeta(other), codexMsg("assistant", "hidden-outside Checkout")])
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

module.exports = { fixture, codexMeta, codexMsg, claudeMsg, lines };
