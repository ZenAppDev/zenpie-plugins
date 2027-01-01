#!/usr/bin/env node
// 由用户在项目目录显式启动。仅使用 Node.js 内置模块，不在助手进程内接收管理密钥。
"use strict";
const http = require("node:http");
const fs = require("node:fs/promises");
const path = require("node:path");
const os = require("node:os");
const { parseArgs } = require("node:util");
const { createHash, createHmac, randomBytes, timingSafeEqual } = require("node:crypto");
const { history } = require("./history.cjs");
const { QueryError } = require("./messages.cjs");

const HELP = [
  "node assets/sessions.cjs --project . --sources codex,claude --agents codex --key-id key_example [--port 3698]",
  "--project  只读取工作目录与此目录相同的消息。请在要授权的项目中运行，或指定绝对路径。",
  "--sources  允许检索哪些本机记录，取值为 codex、claude 或 codex,claude。",
  "--agents   允许哪些 ZenPie Agent 调用，填写绑定在密钥上的 Agent ID，多项用逗号分隔。",
  "--key-id   必填。只填调用密钥的 ID，可重复。多个 Agent 时分别用 --key-id codex=key_a --key-id claude=key_b。",
  "按 Ctrl+C 停止并撤销会话编号。配对码只交给本机 ZenPie 的 sessions 密钥池。",
].join("\n");

function list(value, valid, label) {
  const items = [...new Set((value || "").split(",").map((v) => v.trim()))];
  if (items.length > 64 || !items.every(valid)) throw Error(label + " 无效。请参考 --help。");
  return items;
}

// 部分网关会用客户端提示补全 Agent，授权必须同时以网关注入的调用密钥 ID 为准。
function bindings(agents, entries = []) {
  const callers = new Map();
  for (const entry of entries) {
    const parts = entry.trim().split("=");
    if (parts.length === 1 && agents.length === 1) parts.unshift(agents[0]);
    const [agent, id] = parts;
    if (parts.length !== 2 || !agents.includes(agent))
      throw Error("请用 --key-id AgentID=密钥ID 为每个已授权的 Agent 指定调用密钥。");
    if (!/^[\w.-]{1,256}$/.test(id) || /^(?:zpk|zpa|adm)_/i.test(id))
      throw Error("只填写 ZenPie 调用密钥的 ID，请勿传入密钥原文或管理密钥 ID。");
    const caller = createHash("sha256").update(id).digest("hex");
    if (callers.has(caller) && callers.get(caller) !== agent)
      throw Error("同一个 --key-id 只能绑定一个 Agent。");
    callers.set(caller, agent);
  }
  if (new Set(callers.values()).size !== agents.length)
    throw Error("每个 Agent 都必须通过 --key-id 指定至少一个调用密钥 ID。");
  return callers;
}

async function configure(values, home) {
  if (!values.project?.trim()) throw Error("必须显式指定 --project。");
  const dir = path.resolve(values.project);
  const project = await fs.realpath(dir).catch(() => null);
  if (!project || !(await fs.stat(project)).isDirectory()) throw Error("项目目录不可用。");
  const sources = list(values.sources, (v) => v === "codex" || v === "claude", "--sources");
  const agents = list(values.agents, (v) => /^[A-Za-z0-9_.-]{1,64}$/.test(v), "--agents");
  const callers = bindings(agents, values["key-id"]);
  const port = values.port ?? "3698";
  if (!/^\d+$/.test(port) || +port < 1024 || +port > 65535) throw Error("端口应为 1024 到 65535 的整数。");
  const base = await fs.realpath(home);
  return {
    project,
    projects: new Set([dir, project]),
    agents,
    sources,
    callers,
    port: +port,
    roots: { codex: path.join(base, ".codex/sessions"), claude: path.join(base, ".claude/projects") },
  };
}

function tag(key, purpose, input) {
  return createHmac("sha256", key)
    .update("zenpie-sessions/v1/" + purpose + "\n")
    .update(input)
    .digest("base64");
}

function envelope(key, purpose, data) {
  return { data, proof: tag(key, purpose, data) };
}

async function body(req) {
  const max = 8192;
  if (+req.headers["content-length"] > max) throw new QueryError(413);
  const parts = [];
  let size = 0;
  for await (const buf of req) {
    size += buf.length;
    if (size > max) throw new QueryError(413);
    parts.push(buf);
  }
  return Buffer.concat(parts);
}

function createServer(config, key) {
  if (!/^[a-f0-9]{64}$/i.test(key)) throw Error("配对码必须为 64 位十六进制。");
  const query = history(config);
  const pending = new Map();
  let busy = 0;
  async function handle(req, res) {
    const h = req.headers;
    if (
      req.method !== "POST" ||
      h.host !== "127.0.0.1:" + req.socket.localPort ||
      h.origin !== undefined ||
      h.referer !== undefined ||
      h["sec-fetch-site"] !== undefined ||
      h["content-type"]?.split(";")[0].trim() !== "application/json"
    )
      throw new QueryError(403);
    if (req.url === "/v1/challenge") {
      if ((await body(req)).toString() !== "{}") throw new QueryError(400);
      const now = Date.now();
      for (const [nonce, until] of pending) if (until <= now) pending.delete(nonce);
      if (pending.size >= 128) pending.delete(pending.keys().next().value);
      const nonce = randomBytes(16).toString("hex");
      pending.set(nonce, now + 15000);
      return envelope(key, "challenge", nonce);
    }
    if (req.url !== "/v1/query") throw new QueryError(404);
    const data = await body(req);
    const actual = Buffer.from(h.authorization || "");
    const expected = Buffer.from("Session " + tag(key, "query", data));
    if (actual.length !== expected.length || !timingSafeEqual(actual, expected)) throw new QueryError(401);
    let call;
    try {
      call = JSON.parse(data.toString());
    } catch {
      throw new QueryError(400);
    }
    const nonce = call?.nonce;
    const until = pending.get(nonce);
    if (!pending.delete(nonce) || until <= Date.now()) throw new QueryError(401);
    if (busy >= 2) throw new QueryError(429);
    const abort = new AbortController();
    res.once("close", () => abort.abort());
    busy++;
    try {
      const result = await query(call, abort.signal);
      return envelope(key, "result/" + nonce, JSON.stringify(result));
    } finally {
      busy--;
    }
  }
  const server = http.createServer(
    { requestTimeout: 10000, headersTimeout: 5000, maxHeaderSize: 4096 },
    async (req, res) => {
      res.setHeader("Cache-Control", "no-store");
      res.setHeader("Content-Type", "application/json");
      try {
        const reply = await handle(req, res);
        res.end(JSON.stringify(reply));
      } catch (e) {
        // 不把日志内容、路径、请求或系统错误返回给客户端。
        req.resume();
        res.statusCode = e instanceof QueryError ? e.status : 503;
        res.end("{}");
      }
    }
  );
  server.maxConnections = 32;
  server.setTimeout(45000);
  return server;
}

async function main() {
  delete process.env.ZENPIE_ADMIN_KEY;
  const { values } = parseArgs({
    options: {
      project: { type: "string" },
      sources: { type: "string" },
      agents: { type: "string" },
      "key-id": { type: "string", multiple: true },
      port: { type: "string" },
      help: { type: "boolean", short: "h" },
    },
  });
  if (values.help) return console.log(HELP);
  const config = await configure(values, os.homedir());
  const givenKey = process.env.ZENPIE_SESSIONS_KEY;
  delete process.env.ZENPIE_SESSIONS_KEY;
  if (givenKey === undefined && !process.stdout.isTTY) {
    throw Error("请在交互终端启动助手，或通过 ZENPIE_SESSIONS_KEY 提供随机配对码。");
  }
  const key = givenKey ?? randomBytes(32).toString("hex");
  const server = createServer(config, key);
  server.on("error", () => {
    console.error("无法监听本机端口，请确认端口可用。");
    process.exitCode = 1;
  });
  server.listen(config.port, "127.0.0.1", () => {
    console.log("ZenPie Sessions 已启动，端口 " + config.port + "。按 Ctrl+C 停止。");
    console.log(
      "项目 " + JSON.stringify(config.project) + "，来源 " + config.sources + "，授权 Agent " + config.agents
    );
    if (!givenKey) console.log("仅在本机配对，请勿分享或发给 Agent。\n" + key);
  });
}

module.exports = { configure, createServer };
if (require.main === module)
  main().catch((e) => {
    console.error(e.code ? "启动失败，请检查参数和目录权限。运行 --help 查看说明。" : e.message);
    process.exitCode = 1;
  });
