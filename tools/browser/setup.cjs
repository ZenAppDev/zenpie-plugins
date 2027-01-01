#!/usr/bin/env node
// 可选的本地安装助手，仅依赖 Node.js 22+ 标准库。浏览器和桥接程序均不持有 ZenPie 管理密钥。
const fs = require("node:fs");
const path = require("node:path");
const os = require("node:os");
const { execFileSync } = require("node:child_process");
const { createHash } = require("node:crypto");
const { gunzipSync } = require("node:zlib");
const { parseArgs } = require("node:util");

const pluginId = "tools-browser";
const toolId = "tool:tools-browser::browser";
const label = "ZenPie Browser";
const defaultPort = 3697;

function port(value) {
  if (!/^\d+$/.test(value) || +value < 1024 || +value > 65535) throw Error("端口应为 1024 到 65535。");
  return +value;
}

// 与 zenpie-host 的目录摘要一致。只确认当前包内的清单、Wasm 和资源。
function digest(dir) {
  const paths = ["plugin.toml", "plugin.wasm"];
  function collect(folder) {
    for (const item of fs.readdirSync(path.join(dir, folder), { withFileTypes: true })) {
      const name = folder + "/" + item.name;
      if (item.isDirectory()) collect(name);
      else if (item.isFile()) paths.push(name);
      else throw Error("插件资源应为普通文件。");
    }
  }
  collect("assets");
  const hash = createHash("sha256");
  for (const name of paths.sort()) {
    const file = path.join(dir, name);
    if (!fs.lstatSync(file).isFile()) throw Error("插件入口应为普通文件。");
    for (const buf of [Buffer.from(name), fs.readFileSync(file)]) {
      const len = Buffer.alloc(8);
      len.writeBigUInt64LE(BigInt(buf.length));
      hash.update(len).update(buf);
    }
  }
  return hash.digest("hex");
}

function install(source, home) {
  const dir = path.join(home, "data", "plugins", pluginId);
  const expected = digest(source);
  if (fs.existsSync(dir)) {
    if (!fs.lstatSync(dir).isDirectory() || digest(dir) !== expected) {
      throw Error("已有不同的 tools-browser，请先停用并备份旧目录。未覆盖任何文件。");
    }
    return;
  }
  fs.mkdirSync(path.dirname(dir), { recursive: true });
  fs.cpSync(source, dir, { recursive: true, force: false, errorOnExist: true });
  if (digest(dir) !== expected) throw Error("插件复制校验失败。");
}

// 仅把用户主动安装的本机程序放在固定位置。此目录不属于可热更新的 Wasm 资源。
function installBridge(source, home, checkOnly = false) {
  const suffix = process.platform === "win32" ? ".exe" : "";
  const input = path.join(source, "zenpie-browser" + suffix);
  const bin = path.join(home, "bin");
  const output = path.join(bin, "zenpie-browser-bridge" + suffix);
  if (!fs.lstatSync(input).isFile()) throw Error("桥接程序应为普通文件。");
  if (!checkOnly) fs.mkdirSync(bin, { recursive: true, mode: 0o700 });
  const existing = fs.lstatSync(bin, { throwIfNoEntry: false });
  if (existing && !existing.isDirectory()) throw Error("桥接程序安装目录无效。");
  const target = fs.lstatSync(output, { throwIfNoEntry: false });
  if (target) {
    if (!target.isFile() || target.nlink !== 1 || !fs.readFileSync(input).equals(fs.readFileSync(output))) {
      throw Error("已有其他版本的桥接程序。请先停止并移走旧程序，未覆盖文件。");
    }
  } else if (!checkOnly) {
    fs.copyFileSync(input, output, fs.constants.COPYFILE_EXCL);
    fs.chmodSync(output, 0o700);
  }
  return output;
}

// 本机管理接口使用 zenpie.v1 二进制信封。只执行安装时的一次性、串行请求。
async function admin(key, adminPort) {
  if (!key || !/^[\w.-]+$/.test(key)) throw Error("请用环境变量 ZENPIE_ADMIN_KEY 提供当前本机的管理密钥。");
  if (typeof WebSocket === "undefined") throw Error("配置助手需要 Node.js 22 或更新版本。");
  // 0.2.4 和 0.4.2 都接受管理请求头。旧版网关不支持通过 WebSocket 子协议传密钥。
  const ws = new WebSocket("ws://127.0.0.1:" + port(adminPort) + "/api/v1/ws", {
    headers: { "x-zenpie-admin-key": key },
  });
  ws.binaryType = "arraybuffer";
  const pending = new Map();
  let seq = 0;
  function wait(id) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        pending.delete(id);
        ws.close();
        reject(Error("ZenPie 管理请求超时，请检查本机网关。"));
      }, 12000);
      pending.set(id, (err, value) => {
        clearTimeout(timer);
        pending.delete(id);
        if (err) reject(err);
        else resolve(value);
      });
    });
  }
  ws.onerror = ws.onclose = () => {
    for (const finish of pending.values())
      finish(Error("连接本机 ZenPie 失败，请检查网关、端口和管理密钥。"));
  };
  ws.onopen = () => pending.get(0)?.();
  ws.onmessage = ({ data }) => {
    try {
      const raw = Buffer.from(data);
      const b = raw[0] === 1 ? gunzipSync(raw.subarray(1), { maxOutputLength: 16777216 }) : raw.subarray(1);
      if (b[0] !== 2) return;
      const finish = pending.get(Number(b.readBigUInt64BE(1)));
      const status = b.readUInt16BE(9);
      if (status < 200 || status >= 300) finish?.(Error("ZenPie 管理操作失败，状态码 " + status));
      else finish?.(null, b.length > 11 ? JSON.parse(b.subarray(11).toString()) : null);
    } catch {
      for (const finish of pending.values()) finish(Error("ZenPie 管理响应格式不兼容。"));
      ws.close();
    }
  };
  await wait(0);
  function rpc(method, name, payload) {
    if (ws.readyState !== WebSocket.OPEN) throw Error("ZenPie 管理连接已断开。");
    const route = Buffer.from("/api/v1/" + name);
    const prefix = Buffer.alloc(11);
    prefix[1] = 1;
    prefix.writeBigUInt64BE(BigInt(++seq), 2);
    prefix[10] = method.length;
    const len = Buffer.alloc(4);
    len.writeUInt32BE(route.length);
    const frame = Buffer.concat([
      prefix,
      Buffer.from(method),
      len,
      route,
      Buffer.from(payload ? JSON.stringify(payload) : ""),
    ]);
    const result = wait(seq);
    ws.send(frame);
    return result;
  }
  return { rpc, close: () => ws.close() };
}

async function configure(rpc, { expected, enable, agent, bridgePort, secret }) {
  if (!/^[a-f0-9]{64}$/i.test(secret)) throw Error("需要桥接程序生成的 64 位配对码。");
  const endpoint = port(bridgePort);
  if (agent !== undefined && !/^[\w.-]{1,80}$/.test(agent)) throw Error("请指定一个有效的 Agent ID。");
  const plugins = await rpc("GET", "plugins");
  const plugin = plugins.find((p) => p.id === pluginId);
  if (!plugin) throw Error("未发现 tools-browser，请先安装并重启 ZenPie。");
  if (plugin.sha256 !== expected) throw Error("网关当前加载的插件摘要与本地包不一致，已停止配置。");
  if (!plugins.some((p) => p.id === "mcp-hub" && p.state === "active"))
    throw Error("请先在 ZenPie 中启用 mcp-hub。");
  if (plugin.state !== "active" && !enable) {
    throw Error("请先在 ZenPie 确认并启用插件，或在配置命令中加入 --enable。");
  }
  const pools = await rpc("GET", "keypools");
  const keys = pools.find((p) => p.plugin === pluginId && p.pool === "browser")?.keys || [];
  const preview = secret.slice(0, 4) + "••••" + secret.slice(-4);
  if (keys.length > 1 || (keys.length && (keys[0].label !== label || keys[0].masked !== preview))) {
    throw Error("已有手动添加的配对码，请在插件密钥池中核对，助手不会覆盖。");
  }
  const toolConfig = "plugins/tools-browser/settings/default";
  const hubConfig = "plugins/mcp-hub/settings/default";
  const previous = agent && (await rpc("GET", hubConfig));
  const hub = agent && structuredClone(previous);
  if (agent) {
    const entries = (hub.assignments ??= []);
    const existing = entries.filter((a) => [toolId, "tool:tools-browser", "browser"].includes(a.id));
    if (existing.length > 1) throw Error("已有多条浏览器分配，请先在 ZenPie 内核对。");
    const [item] = existing;
    if (!item) {
      entries.push({
        id: toolId,
        enabled: true,
        targets: { mode: "specific", agents: [agent] },
        load_mode: "static",
      });
    } else if (
      item.targets?.mode === "specific" &&
      item.enabled !== false &&
      Array.isArray(item.targets.agents)
    ) {
      if (!item.targets.agents.includes(agent)) item.targets.agents.push(agent);
    } else {
      throw Error("已有全局、停用或自定义分配，请在 ZenPie 内手动调整，或省略 --agent。");
    }
  }
  // 先检查钥匙和授权范围，避免先启用旧的全局分配再因冲突中断。
  if (plugin.state !== "active") {
    await rpc("POST", "plugins/tools-browser/confirm", { expected_sha256: expected });
    await rpc("POST", "plugins/tools-browser/enable", {});
  }
  const config = await rpc("GET", toolConfig);
  const pool = "keypools/tools-browser/browser/keys";
  // 现有配对码即使同名也不覆盖。轮换由用户在密钥池中显式处理。
  if (!keys.length) await rpc("POST", pool, { label, secret });
  if (config.port !== endpoint) await rpc("PUT", toolConfig, { ...config, port: endpoint });
  if (agent && JSON.stringify(previous) !== JSON.stringify(hub)) {
    const latest = await rpc("GET", hubConfig);
    if (JSON.stringify(previous) !== JSON.stringify(latest)) {
      throw Error("MCP 分配在配置期间有其他修改，已保留最新分配，请重新运行配置助手。");
    }
    await rpc("PUT", hubConfig, hub);
  }
}

async function main() {
  const { positionals, values } = parseArgs({
    allowPositionals: true,
    options: {
      enable: { type: "boolean" },
      agent: { type: "string" },
      port: { type: "string" },
      "admin-port": { type: "string" },
      help: { type: "boolean", short: "h" },
    },
  });
  const [cmd] = positionals;
  const source = path.join(__dirname, "plugin");
  if (!cmd || values.help) {
    console.log(
      "node setup.cjs install\nnode setup.cjs install-bridge\nnode setup.cjs configure [--enable] [--agent codex] [--port 3697] [--admin-port 3626]"
    );
    return;
  }
  if (positionals.length !== 1) throw Error("请勿传入额外参数或密钥，请运行 node setup.cjs --help。");
  if (!fs.existsSync(source))
    throw Error("请在解压后的配套包目录执行。源码目录先运行 bash tools/browser/bundle.sh。");
  if (cmd === "install" || cmd === "install-bridge") {
    if (Object.keys(values).length) throw Error("安装命令不接受配置参数。");
    const home = process.env.ZENPIE_HOME || path.join(os.homedir(), ".zenpie");
    if (cmd === "install") {
      installBridge(__dirname, home, true);
      install(source, home);
    }
    installBridge(__dirname, home);
    console.log(
      cmd === "install"
        ? "已安装 tools-browser 和本机桥接程序。请重启本机 ZenPie 网关。"
        : "已安装本机桥接程序，插件和授权设置保持不变。"
    );
    const start = process.platform === "win32" ? ".\\zenpie-browser.exe" : "./zenpie-browser";
    console.log(
      `手动启动时，在解压目录运行 ${start} 并保持终端开启。可在另一终端运行 ${start} --pair 查看配对码。`
    );
    return;
  }
  if (cmd !== "configure") throw Error("未知命令，请运行 node setup.cjs --help。");
  const expected = digest(source);
  const gateway = await admin(process.env.ZENPIE_ADMIN_KEY, values["admin-port"] || 3626);
  try {
    const env = { ...process.env };
    delete env.ZENPIE_ADMIN_KEY;
    const bin = process.platform === "win32" ? "zenpie-browser.exe" : "zenpie-browser";
    const secret = execFileSync(path.join(__dirname, bin), ["--pair"], { encoding: "utf8", env }).trim();
    await configure(gateway.rpc, { expected, secret, ...values, bridgePort: values.port || defaultPort });
    console.log(
      "本机配对码和端口已保存。" + (values.agent ? "已分配给 " + values.agent + "。" : "未改变 Agent 分配。")
    );
  } finally {
    gateway.close();
  }
}

module.exports = { admin, configure, digest, install, installBridge };
if (require.main === module)
  main().catch((e) => {
    console.error(e.message);
    process.exitCode = 1;
  });
