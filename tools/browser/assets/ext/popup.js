import "./zenpie-config.js";

const badgeEl = document.getElementById("badge");
const connEl = document.getElementById("conn");
const wsUrlEl = document.getElementById("wsUrl");
const keyIdEl = document.getElementById("keyId");
const keyEl = document.getElementById("key");
const errEl = document.getElementById("err");

function bundledConfig() {
  const cfg = globalThis.ZENPIE_BROWSER_CONFIG || {};
  return {
    wsUrl: String(cfg.wsUrl || cfg.ws_url || "").trim(),
    keyId: String(cfg.keyId || cfg.key_id || "").trim(),
    key: String(cfg.key || "").trim(),
  };
}

async function render() {
  const bundled = bundledConfig();
  const stored = await chrome.storage.local.get(["wsUrl", "keyId", "key"]);
  const { status } = await chrome.storage.session.get("status");

  wsUrlEl.value = stored.wsUrl !== undefined ? stored.wsUrl : bundled.wsUrl;
  keyIdEl.value = stored.keyId !== undefined ? stored.keyId : bundled.keyId;
  keyEl.value = stored.key !== undefined ? stored.key : bundled.key;

  const connected = Boolean(status && status.connected);
  badgeEl.textContent = connected ? "在线" : "离线";
  badgeEl.className = "badge " + (connected ? "ok" : "off");
  connEl.textContent = connected
    ? `连接 ID: ${status.connId || "ready"} · ${status.wsUrl || ""}`
    : `连接 ID: —${status && status.wsUrl ? " · " + status.wsUrl : ""}`;
  errEl.textContent = status && status.error ? String(status.error) : "";
}

document.getElementById("save").addEventListener("click", async () => {
  errEl.textContent = "";
  await chrome.storage.local.set({
    wsUrl: wsUrlEl.value.trim(),
    keyId: keyIdEl.value.trim(),
    key: keyEl.value.trim(),
  });
  await chrome.runtime.sendMessage({ type: "reconnect" }).catch(() => {});
  setTimeout(render, 300);
});

document.getElementById("reconnect").addEventListener("click", async () => {
  errEl.textContent = "";
  await chrome.runtime.sendMessage({ type: "reconnect" }).catch(() => {});
  setTimeout(render, 300);
});

render();
