// 从可见的对话记录提取纯文本。这里不读取工具输出、附件、系统提示或推理字段。
const path = require("node:path");
const tools = require("./tools.json");

class QueryError extends Error {
  constructor(status) {
    super("会话请求未完成");
    this.status = status;
  }
}

function validate(tool, args) {
  if (!Object.hasOwn(tools, tool) || !args || Array.isArray(args) || typeof args !== "object") {
    throw new QueryError(400);
  }
  const schema = tools[tool].input_schema;
  if (!schema.required.every((k) => Object.hasOwn(args, k))) throw new QueryError(400);
  for (const [k, v] of Object.entries(args)) {
    if (!Object.hasOwn(schema.properties, k)) throw new QueryError(400);
    const spec = schema.properties[k];
    if (spec.type === "boolean") {
      if (typeof v !== "boolean") throw new QueryError(400);
    } else if (spec.type === "string") {
      if (
        typeof v !== "string" ||
        !v.trim() ||
        (spec.maxLength && Array.from(v).length > spec.maxLength) ||
        (spec.enum && !spec.enum.includes(v)) ||
        (spec.pattern && !new RegExp(spec.pattern).test(v))
      ) {
        throw new QueryError(400);
      }
    } else if (!Number.isSafeInteger(v) || v < spec.minimum || v > spec.maximum) {
      throw new QueryError(400);
    }
  }
  if (args.find && (args.from !== undefined || args.offset !== undefined)) throw new QueryError(400);
}

// 普通词在同一条消息内做交集。仅双引号表示连续短语，不执行用户提供的正则表达式。
function matcher(query) {
  const words = [];
  let word = "",
    closing = "";
  function flush() {
    if (word.trim()) words.push(word.trim().toLowerCase());
    word = "";
  }
  for (const char of query) {
    if (closing) {
      if (char === closing) {
        closing = "";
        flush();
      } else word += char;
    } else if (char === '"' || char === "“") {
      flush();
      closing = char === "“" ? "”" : '"';
    } else if (/\s/u.test(char)) flush();
    else word += char;
  }
  flush();
  if (!words.length || closing) throw new QueryError(400);
  const find = (text) => {
    const lower = text.toLowerCase();
    let first = Infinity,
      firstEnd = 0,
      lastEnd = 0;
    for (const w of words) {
      const i = lower.indexOf(w);
      if (i < 0) return null;
      if (i < first) {
        first = i;
        firstEnd = i + w.length;
      } else if (i === first) {
        firstEnd = Math.max(firstEnd, i + w.length);
      }
      lastEnd = Math.max(lastEnd, i + w.length);
    }
    // indexOf 给出小写文本的 UTF-16 偏移。İ 等字符转小写会变长，分页却按原文码点计数。
    let units = 0,
      pos = 0,
      start = 0,
      end = 0;
    for (const c of text) {
      if (units <= first) start = pos;
      units += lower.length === text.length ? c.length : c.toLowerCase().length;
      pos++;
      if (!end && units >= firstEnd) end = pos;
      if (units >= lastEnd) break;
    }
    return { start, end, lastEnd: pos };
  };
  find.words = words;
  return find;
}

// 尽量保留整组关键词，跨度超过一页时至少完整显示第一处命中。
function matchOffset(hit, limit, fromStart = false) {
  const end = hit.lastEnd - hit.start <= limit ? hit.lastEnd : hit.end;
  if (fromStart && end <= limit) return 0;
  return Math.max(0, hit.start - 64, end - limit);
}

// 脱敏在检索和截取摘要前完成，避免用命中与否探测常见凭据。无法覆盖所有自定义格式。
function redact(text) {
  return (
    text
      .replace(
        /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)/g,
        "[已隐藏私钥]"
      )
      .replace(
        /\b(?:cookie|set-cookie|authorization|proxy-authorization)["']?\s*:[^\r\n]*/gi,
        "[已隐藏请求头]"
      )
      .replace(/\bbearer[ \t]+[a-z0-9._~+/=-]+/gi, "[已隐藏认证信息]")
      // 请求头已整行清除。正文里单独出现的 Basic 后面必须是编码的「用户:密码」。
      .replace(/\bbasic[ \t]+([a-z0-9+/]+={0,2})/gi, (value, payload) => {
        const decoded = Buffer.from(payload, "base64");
        return decoded.includes(58) &&
          decoded.toString("base64").replace(/=+$/, "") === payload.replace(/=+$/, "")
          ? "[已隐藏认证信息]"
          : value;
      })
      .replace(
        /((?:\b[\w.-]{0,60}(?:(?:api|access|sessions?|admin)[_-]?key|token|secret|password|passwd)|密码|密钥|配对码)["']?\s*[:=]\s*)(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s&;,]+)/gi,
        "$1[已隐藏]"
      )
      .replace(
        /\b(?:sk[-_]|gh[pousr]_|github_pat_|xox[baprs]-|zp[ak]_|AIza|AKIA)[A-Za-z0-9_-]{12,}/g,
        "[已隐藏凭据]"
      )
      .replace(/\beyJ[\w-]{6,}\.[\w-]{6,}\.[\w-]{6,}\b/g, "[已隐藏凭据]")
      .replace(/(https?:\/\/)[^/\s@]{1,256}@/gi, "$1[已隐藏]@")
      .replace(/[\x00-\x08\x0b-\x1f\x7f]/g, "")
  );
}

function textOnly(content) {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  return content
    .filter(
      (part) => ["text", "input_text", "output_text"].includes(part?.type) && typeof part.text === "string"
    )
    .map((part) => part.text)
    .join("\n");
}

function message(role, content, timestamp) {
  if (role !== "user" && role !== "assistant") return null;
  const text = textOnly(content).trim();
  if (
    !text ||
    (role === "user" &&
      /^(?:# AGENTS\.md instructions\b|<(?:environment_context|INSTRUCTIONS|system-reminder|local-command-(?:caveat|stdout)|command-name|turn_aborted)\b)/i.test(
        text
      ))
  ) {
    return null;
  }
  const time =
    typeof timestamp === "number"
      ? new Date(timestamp).valueOf()
      : typeof timestamp === "string"
        ? Date.parse(timestamp)
        : NaN;
  const visible = redact(text);
  return visible
    ? { role, timestamp: Number.isFinite(time) ? new Date(time).toISOString() : undefined, text: visible }
    : null;
}

// 只用历史记录提供的目录名作为展示标签。既不返回绝对路径，也不据此访问文件。
function workspaceName(cwd) {
  if (typeof cwd !== "string" || !cwd || cwd.length > 4096) return;
  const style = path.posix.isAbsolute(cwd) ? path.posix : path.win32.isAbsolute(cwd) ? path.win32 : null;
  if (!style) return;
  const name = style.basename(cwd);
  if (!name || name === "." || name === "..") return;
  return (
    Array.from(
      redact(name)
        .replace(/[\r\n\t]/g, " ")
        .trim()
    )
      .slice(0, 96)
      .join("") || undefined
  );
}

// 工具摘要仅取调用名。不要从工具参数、返回值、终端命令或描述字段推导摘要。
function toolCall(name, timestamp) {
  if (typeof name !== "string" || !/^[\w.:-]{1,96}$/.test(name) || redact(name) !== name) return null;
  const item = message("assistant", "工具调用 · " + name, timestamp);
  return { ...item, role: "tool" };
}

function conversation(role, content, timestamp, calls = []) {
  if (role !== "user" && role !== "assistant") return [];
  const parts = Array.isArray(content)
    ? content.filter((part) => part && !part.synthetic && !part.ignored)
    : content;
  const visible = message(role, parts, timestamp);
  const out = visible ? [visible] : [];
  if (role === "assistant") {
    const names = Array.isArray(calls)
      ? calls.slice(0, 64).map((call) => call?.function?.name ?? call?.name)
      : [];
    if (Array.isArray(parts))
      for (const part of parts) {
        if (["tool", "tool_use", "tool-call", "tool_call"].includes(part.type))
          names.push(part.tool ?? part.toolName ?? part.name);
        if (names.length >= 64) break;
      }
    for (const name of names) {
      const tool = toolCall(name, timestamp);
      if (tool) out.push(tool);
    }
  }
  return out;
}

function cursorMessage(role, content, time) {
  if (role === "user") {
    const text = textOnly(content);
    const query = text.match(/<user_query>([\s\S]*?)<\/user_query>/i);
    if (query) content = query[1];
    else if (
      /<(?:user_info|project_layout|rules|system_reminder|attached_files|agent_transcripts|cursor_rules_context|system_notification|user_query|agent_skills)\b/i.test(
        text
      )
    )
      return [];
  }
  return conversation(role, content, time);
}

function decoder(file) {
  let started = false;
  let allowed = false;
  let userTurn = false;
  let last;
  return (row) => {
    if (
      !row ||
      typeof row !== "object" ||
      Array.isArray(row) ||
      (!["kimi", "cursor"].includes(file.agent) && (typeof row.type !== "string" || !row.type.trim()))
    ) {
      // 损坏的记录可能隔断会话。等到下个可识别的回合再继续。
      allowed = false;
      userTurn = false;
      last = null;
      return "unknown";
    }
    if (file.agent === "kimi" || file.agent === "cursor") {
      if (row.isSubagent || row.isSubAgent || row.isSidechain || row.isMeta) return null;
      file.workspace ??= workspaceName(row.cwd ?? row.workDir);
      if (file.agent === "cursor") {
        const role = row.role ?? row.message?.role;
        if (row.message?.role && role !== row.message.role) return null;
        return cursorMessage(role, row.message?.content ?? row.content, row.timestamp ?? row.createdAt);
      }
      if (file.wire) {
        if (row.agentId && row.agentId !== "main") return null;
        if (row.type === "turn.prompt") {
          userTurn = row.origin?.kind === "user";
          return userTurn ? message("user", row.input, row.time) : null;
        }
        if (!userTurn || row.type !== "context.append_loop_event") return null;
        const event = row.event;
        if (event?.type === "content.part" && event.part?.type === "text")
          return message("assistant", event.part.text, row.time);
        if (event?.type === "tool.call") return toolCall(event.name, row.time);
        return null;
      }
      return conversation(row.role, row.content, row.timestamp, row.tool_calls);
    }
    if (file.agent === "claude") {
      if (
        (row.type !== "user" && row.type !== "assistant") ||
        row.isSidechain ||
        row.isMeta ||
        row.isCompactSummary ||
        row.toolUseResult
      )
        return null;
      if (row.sessionId && row.sessionId !== file.name.slice(0, -6)) return null;
      if (row.message?.role && row.message.role !== row.type) return null;
      file.workspace ??= workspaceName(row.cwd);
      return conversation(row.type, row.message?.content, row.timestamp);
    }
    const p = row.payload;
    if (row.type === "session_meta") {
      // 不拼接其他会话。重新读取同一文件时也核对会话 ID，避免文件被原地改写后串号。
      if (started || !p || typeof p !== "object" || Array.isArray(p) || p.source?.subagent) return "stop";
      if (file.sourceId && file.sourceId !== p.id) throw new QueryError(404);
      if (typeof p.id === "string" && p.id.length <= 192) file.sourceId = p.id;
      file.workspace = workspaceName(p.cwd ?? row.cwd);
      started = allowed = true;
      return null;
    }
    if (!started) return null;
    if (row.type === "turn_context") {
      last = null;
      allowed = !!p && typeof p === "object" && !Array.isArray(p);
      return allowed ? null : "unknown";
    }
    if (!allowed || !p) return null;
    let msg;
    if (row.type === "response_item" && ["function_call", "custom_tool_call"].includes(p.type)) {
      return toolCall(p.name, row.timestamp);
    }
    if (row.type === "response_item" && p.type === "message") {
      msg = message(p.role, p.content, row.timestamp);
    } else if (row.type === "event_msg" && (p.type === "agent_message" || p.type === "user_message")) {
      msg = message(p.type === "agent_message" ? "assistant" : "user", p.message, row.timestamp);
    }
    if (!msg) return null;
    // 同一条 Codex 消息常同时写入 response_item 和 event_msg，两种顺序都接受。
    if (last && last.type !== row.type && last.role === msg.role && last.text === msg.text) {
      last = null;
      return null;
    }
    last = { type: row.type, role: msg.role, text: msg.text };
    return msg;
  };
}

module.exports = {
  QueryError,
  validate,
  matcher,
  matchOffset,
  decoder,
  redact,
  workspaceName,
  conversation,
  cursorMessage,
};
