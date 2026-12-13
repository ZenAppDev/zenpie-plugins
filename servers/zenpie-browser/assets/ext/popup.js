import { GATEWAY, KEY } from "./config.js";

const zh = /^zh/i.test(navigator.language);
const copy = zh
  ? {
      on: "已连接 ZenPie Browser",
      off: "未连接 ZenPie Browser",
      onHint: "AI 工具可在各自的 “ZenPie” 独立标签组中使用此浏览器，不会覆盖或关闭你正在浏览的标签页。",
      offHint: "请确认 zenpie-browser 正在运行（或由 MCP 自动拉起），扩展会自动重连。",
      sum: "连接设置",
      gw: "中继服务地址",
      key: "访问密钥（仅远程连接需要）",
      save: "保存并重连",
    }
  : {
      on: "Connected to ZenPie Browser",
      off: "Not connected to ZenPie Browser",
      onHint: "Agents work in isolated \"ZenPie\" tab groups and leave your own open tabs untouched.",
      offHint: "Make sure zenpie-browser is running. This extension reconnects automatically.",
      sum: "Relay settings",
      gw: "Relay address",
      key: "Access key (remote only)",
      save: "Save and reconnect",
    };

async function render() {
  const { status } = await chrome.storage.session.get("status");
  const connected = Boolean(status && status.connected);
  document.getElementById("dot").classList.toggle("on", connected);
  document.getElementById("state").textContent = connected ? copy.on : copy.off;
  document.getElementById("hint").textContent = connected ? copy.onHint : copy.offHint;
}

const gwInput = document.getElementById("gw");
const keyInput = document.getElementById("key");
document.getElementById("sum").textContent = copy.sum;
document.getElementById("gwLabel").textContent = copy.gw;
document.getElementById("keyLabel").textContent = copy.key;
document.getElementById("save").textContent = copy.save;

chrome.storage.local.get(["gateway", "key"]).then(({ gateway, key }) => {
  gwInput.value = gateway || GATEWAY;
  keyInput.value = key !== undefined ? key : KEY;
});

document.getElementById("save").addEventListener("click", async () => {
  const gwVal = gwInput.value.trim();
  if (!gwVal || gwVal === GATEWAY) await chrome.storage.local.remove("gateway");
  else await chrome.storage.local.set({ gateway: gwVal.replace(/^http/i, "ws") });

  const keyVal = keyInput.value.trim();
  if (keyVal === KEY) await chrome.storage.local.remove("key");
  else await chrome.storage.local.set({ key: keyVal });

  chrome.runtime.sendMessage({ type: "reconnect" }).catch(() => {});
});

chrome.storage.onChanged.addListener((changes, area) => {
  if (area === "session" && changes.status) render();
});

render();
