#!/usr/bin/env node
// 可选的配对命令。兼容没有通用工具密钥输入框的桌面版本，执行完即退出。
const { parseArgs } = require("node:util");
const { gunzipSync } = require("node:zlib");
const { createHash, randomBytes } = require("node:crypto");
const fs = require("node:fs");
const path = require("node:path");

function digest(dir) {
  const hash = createHash("sha256");
  const files = ["plugin.toml", "plugin.wasm"];
  for (const name of fs.readdirSync(path.join(dir, "assets"))) files.push("assets/" + name);
  for (const name of files.sort()) {
    const file = path.join(dir, name);
    if (!fs.lstatSync(file).isFile()) throw Error("插件资源应为普通文件。");
    for (const data of [Buffer.from(name), fs.readFileSync(file)]) {
      const size = Buffer.alloc(8);
      size.writeBigUInt64LE(BigInt(data.length));
      hash.update(size).update(data);
    }
  }
  return hash.digest("hex");
}

function port(s) {
  if (!/^\d+$/.test(s) || +s < 1024 || +s > 65535) throw Error("端口无效。");
  return +s;
}

// 只对本机 WS 管理接口发起串行 RPC，忽略推送帧，不将响应中的错误详情回显至终端。
async function admin(adminPort, key, run) {
  if (!key || !/^[\w.-]+$/.test(key)) throw Error("请通过 ZENPIE_ADMIN_KEY 提供本机管理密钥。");
  const ws = new WebSocket("ws://127.0.0.1:" + port(adminPort) + "/api/v1/ws", {
    headers: { "x-zenpie-admin-key": key },
  });
  ws.binaryType = "arraybuffer";
  let seq = 0;
  function wait(send) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => fail("本机管理请求超时。"), 12000);
      function fail(msg) {
        clearTimeout(timer);
        reject(Error(msg));
      }
      ws.onclose = ws.onerror = () => fail("无法连接本机管理接口，请核对管理端口和密钥。");
      ws.onopen = () => {
        clearTimeout(timer);
        resolve();
      };
      ws.onmessage = ({ data }) => {
        try {
          const raw = Buffer.from(data);
          const msg =
            raw[0] === 1 ? gunzipSync(raw.subarray(1), { maxOutputLength: 16 << 20 }) : raw.subarray(1);
          if (msg[0] !== 2 || msg.readBigUInt64BE(1) !== BigInt(seq)) return;
          const status = msg.readUInt16BE(9);
          if (status < 200 || status >= 300) return fail("管理接口返回状态 " + status);
          clearTimeout(timer);
          resolve(msg.length > 11 ? JSON.parse(msg.subarray(11).toString()) : null);
        } catch {
          fail("无法解析本机管理响应。");
        }
      };
      if (send) ws.send(send);
    });
  }
  try {
    await wait();
    return await run((method, route, value) => {
      const name = Buffer.from("/api/v1/" + route);
      const frame = Buffer.alloc(15 + method.length);
      frame[1] = 1;
      frame.writeBigUInt64BE(BigInt(++seq), 2);
      frame[10] = method.length;
      frame.write(method, 11);
      frame.writeUInt32BE(name.length, 11 + method.length);
      return wait(Buffer.concat([frame, name, Buffer.from(value ? JSON.stringify(value) : "")]));
    });
  } finally {
    ws.close();
  }
}

async function poolKeys(rpc) {
  const pools = await rpc("GET", "keypools");
  return pools.find((p) => p.plugin === "tools-sessions" && p.pool === "sessions")?.keys ?? [];
}

// 删除后网关可能复用数字 ID。配对凭据同时绑定随机标签和网关返回的脱敏预览。
function fingerprint({ id, label, masked }) {
  if (!Number.isSafeInteger(id) || !/^ZenPie Sessions · [0-9a-f]{32}$/.test(label) || !masked)
    throw Error("无法确认已有配对码的来源，请手动核对。");
  return createHash("sha256")
    .update(JSON.stringify([id, label, masked]))
    .digest("hex");
}

async function pair(rpc, expected, secret, helperPort) {
  if (!/^[0-9a-f]{64}$/i.test(secret || "")) throw Error("请通过 ZENPIE_SESSIONS_KEY 提供助手的配对码。");
  const plugins = await rpc("GET", "plugins");
  const plugin = plugins.find((item) => item.id === "tools-sessions");
  if (!plugin || plugin.state !== "active") throw Error("请先在 ZenPie 确认并启用 tools-sessions。");
  if (plugin.sha256 !== expected) throw Error("插件摘要与当前包不一致，已停止配对。");
  const route = "plugins/tools-sessions/settings/default";
  const config = await rpc("GET", route);
  const endpoint = port(helperPort);
  const pool = "keypools/tools-sessions/sessions/keys";
  const keys = await poolKeys(rpc);
  if (keys.length > 1 || (keys.length && fingerprint(keys[0]) !== config.sessions_pair_owner))
    throw Error("已有手动配置或改动过的配对码，请在 ZenPie 中核对，助手不会覆盖。");
  const label = keys[0]?.label ?? "ZenPie Sessions · " + randomBytes(16).toString("hex");
  let id;
  if (keys.length) {
    id = keys[0].id;
    await rpc("PUT", pool + "/" + id, { secret });
  } else {
    id = (await rpc("POST", pool, { label, secret })).id;
  }
  const updated = await poolKeys(rpc);
  if (
    updated.length !== 1 ||
    updated[0].id !== id ||
    updated[0].label !== label ||
    updated[0].masked !== secret.slice(0, 4) + "••••" + secret.slice(-4)
  )
    throw Error("配对期间密钥池发生变更，请在 ZenPie 中核对。");
  const owner = fingerprint(updated[0]);
  if (config.port !== endpoint || config.sessions_pair_owner !== owner)
    await rpc("PUT", route, { ...config, port: endpoint, sessions_pair_owner: owner });
}

async function main() {
  const { values } = parseArgs({
    options: {
      "admin-port": { type: "string", default: "3626" },
      port: { type: "string", default: "3698" },
      help: { type: "boolean", short: "h" },
    },
  });
  if (values.help) {
    return console.log(
      "node assets/pair.cjs [--port 3698] [--admin-port 3626]\n请在本机提供 ZENPIE_ADMIN_KEY 和 ZENPIE_SESSIONS_KEY。仅更新已启用插件的配对码、配对标记及端口。"
    );
  }
  const expected = digest(path.dirname(__dirname));
  await admin(values["admin-port"], process.env.ZENPIE_ADMIN_KEY, (rpc) =>
    pair(rpc, expected, process.env.ZENPIE_SESSIONS_KEY, values.port)
  );
  console.log("已保存配对码和端口。请在 MCP 工具中把两项会话工具分配给可信的 Agent。");
}

module.exports = { pair, digest };
if (require.main === module)
  main().catch((e) => {
    console.error(e.code ? "请检查参数，并在完整的插件包内运行配对命令。" : e.message);
    process.exitCode = 1;
  });
