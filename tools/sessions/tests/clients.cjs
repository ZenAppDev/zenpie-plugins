const fs = require("node:fs/promises");
const path = require("node:path");
const { createHash } = require("node:crypto");
const { lines } = require("./fixtures.cjs");

async function write(file, data) {
  await fs.mkdir(path.dirname(file), { recursive: true });
  await fs.writeFile(file, typeof data === "string" ? data : JSON.stringify(data));
}

async function sqlite(full) {
  const { DatabaseSync } = require("node:sqlite");
  await fs.mkdir(path.dirname(full), { recursive: true });
  return new DatabaseSync(full);
}

async function openCode(f) {
  const full = path.join(f.home, ".local/share/opencode/opencode.db");
  const db = await sqlite(full);
  const time = Date.now();
  db.exec(
    "CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT, parent_id TEXT, time_updated INTEGER);" +
      "CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);" +
      "CREATE TABLE part(id TEXT PRIMARY KEY,message_id TEXT, session_id TEXT,data TEXT)"
  );
  const session = db.prepare("INSERT INTO session VALUES(?,?,?,?)");
  for (const [id, dir, parent] of [
    ["local", f.project, null],
    ["other", f.other, null],
    ["child", f.project, "local"],
  ]) {
    session.run(id, dir, parent, time);
    db.prepare("INSERT INTO message VALUES(?,?,?,?)").run(
      id,
      id,
      time,
      JSON.stringify({ role: "assistant", path: { cwd: dir } })
    );
    const parts = [
      {
        type: "text",
        text:
          id === "local" ? "Checkout OpenCode" : id === "other" ? "跨项目样例 OpenCode" : "forbidden " + id,
      },
      { type: "reasoning", text: "forbidden thought" },
      {
        type: "tool",
        tool: id === "other" ? "edit_file" : "read_file",
        state: { input: "forbidden args", output: "forbidden reply" },
      },
      { type: "text", text: "forbidden synthetic", synthetic: true },
    ];
    for (const [n, part] of parts.entries())
      db.prepare("INSERT INTO part VALUES(?,?,?,?)").run(id + n, id, id, JSON.stringify(part));
  }
  db.close();
  return full;
}

async function editor(f) {
  const full = path.join(
    f.home,
    process.platform === "darwin"
      ? "Library/Application Support"
      : process.platform === "win32"
        ? "AppData/Roaming"
        : ".config",
    "Cursor/User/globalStorage/state.vscdb"
  );
  const db = await sqlite(full);
  db.exec("CREATE TABLE cursorDiskKV(key TEXT PRIMARY KEY, value BLOB)");
  const put = (key, v) =>
    db.prepare("INSERT INTO cursorDiskKV VALUES(?,?)").run(key, Buffer.from(JSON.stringify(v)));
  for (const [id, dir] of [
    ["mine", f.project],
    ["unrelated", f.other],
  ]) {
    put("composerData:" + id, {
      composerId: id,
      workspaceIdentifier: { uri: { fsPath: dir } },
      lastUpdatedAt: Date.now(),
      fullConversationHeadersOnly: [{ bubbleId: "1" }, { bubbleId: "2" }],
    });
    put("bubbleId:" + id + ":1", {
      type: 1,
      text:
        "<user_info>forbidden</user_info><user_query>" +
        (dir === f.project ? "Checkout Cursor" : "跨项目样例 Cursor") +
        "</user_query>",
    });
    put("bubbleId:" + id + ":2", { type: 2, text: "验收通过" });
    put("bubbleId:" + id + ":orphan", { type: 2, text: "forbidden orphan" });
  }
  db.close();
  return full;
}

async function kimi(f) {
  const previous = createHash("md5").update(f.other).digest("hex");
  const dir = path.join(f.home, ".kimi/sessions", previous, "earlier");
  await write(path.join(dir, "state.json"), { cwd: f.other });
  await write(path.join(dir, "context.jsonl"), lines([{ role: "user", content: "跨项目样例 Kimi CLI" }]));
  const name = createHash("md5").update(f.project).digest("hex");
  const full = path.join(f.home, ".kimi/sessions", name, "case/context.jsonl");
  await write(
    full,
    lines([
      { role: "system", content: "forbidden system" },
      { role: "user", content: "Checkout Kimi" },
      {
        role: "assistant",
        content: [
          { type: "think", think: "forbidden thought" },
          { type: "text", text: "Kimi 完成" },
        ],
        tool_calls: [{ function: { name: "run_test", arguments: "forbidden argument" } }],
      },
      { role: "tool", content: "forbidden output" },
    ])
  );
  return full;
}

module.exports = { write, sqlite, openCode, editor, kimi };
