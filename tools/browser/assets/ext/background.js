// ZenPie Browser MV3 Service Worker: WebSocket auth, keepalive, reconnect, and command dispatch.

import "./zenpie-config.js";
import { buildCommandHandlers, dispatchCommand } from "./actions.js";

const VERSION = chrome.runtime.getManifest().version;
const KEEPALIVE_ALARM = "zenpie-browser-keepalive";
const PING_INTERVAL_MS = 20_000;
const MAX_RETRY_MS = 15_000;

let ws = null;
let connecting = false;
let connId = "";
let retryMs = 1_000;
let retryTimer = 0;

const handlers = buildCommandHandlers(() => ({
  conn_id: connId,
  agent: navigator.userAgent,
  version: VERSION,
}));

function normalizeWsUrl(raw) {
  const trimmed = String(raw || "").trim();
  if (!trimmed) return "";
  if (/^wss?:\/\//i.test(trimmed)) return trimmed;
  if (/^https?:\/\//i.test(trimmed)) {
    const wsBase = trimmed.replace(/^http/i, "ws").replace(/\/+$/, "");
    return wsBase.endsWith("/v1/browser/extension") ? wsBase : `${wsBase}/v1/browser/extension`;
  }
  return trimmed;
}

async function loadConfig() {
  const bundled = globalThis.ZENPIE_BROWSER_CONFIG || {};
  const stored = await chrome.storage.local.get(["wsUrl", "keyId", "key"]).catch(() => ({}));
  const wsUrl = normalizeWsUrl(
    stored.wsUrl !== undefined && String(stored.wsUrl).trim() !== ""
      ? stored.wsUrl
      : bundled.wsUrl || bundled.ws_url || ""
  );
  const keyId = String(
    stored.keyId !== undefined && String(stored.keyId).trim() !== ""
      ? stored.keyId
      : bundled.keyId || bundled.key_id || ""
  ).trim();
  const key = String(
    stored.key !== undefined && String(stored.key).trim() !== ""
      ? stored.key
      : bundled.key || ""
  ).trim();
  return { wsUrl, keyId, key };
}

function updateStatus(patch) {
  chrome.storage.session
    .set({ status: { ...patch, updatedAt: Date.now() } })
    .catch(() => {});
  chrome.action.setBadgeText({ text: patch.connected ? "" : "off" }).catch(() => {});
  chrome.action
    .setBadgeBackgroundColor({ color: patch.connected ? "#16a34a" : "#71717a" })
    .catch(() => {});
}

function scheduleReconnect() {
  clearTimeout(retryTimer);
  retryTimer = setTimeout(connect, retryMs);
  retryMs = Math.min(retryMs * 2, MAX_RETRY_MS);
}

function sendJson(socket, obj) {
  if (socket && socket.readyState === WebSocket.OPEN) {
    socket.send(JSON.stringify(obj));
  }
}

async function connect() {
  if (connecting || (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING))) {
    return;
  }
  const cfg = await loadConfig();
  if (!cfg.wsUrl || !cfg.keyId || !cfg.key) {
    updateStatus({
      connected: false,
      wsUrl: cfg.wsUrl,
      connId: "",
      error: "Missing wsUrl / keyId / key configuration",
    });
    return;
  }

  connecting = true;
  let socket;
  try {
    socket = new WebSocket(cfg.wsUrl);
  } catch (err) {
    connecting = false;
    updateStatus({
      connected: false,
      wsUrl: cfg.wsUrl,
      connId: "",
      error: String((err && err.message) || err),
    });
    scheduleReconnect();
    return;
  }

  ws = socket;

  socket.onopen = () => {
    connecting = false;
    sendJson(socket, {
      type: "auth",
      key_id: cfg.keyId,
      key: cfg.key,
      client: {
        agent: navigator.userAgent,
        version: VERSION,
      },
    });
  };

  socket.onmessage = (event) => {
    let msg;
    try {
      msg = JSON.parse(event.data);
    } catch {
      return;
    }

    if (msg.type === "ready") {
      connId = String(msg.conn_id || "");
      retryMs = 1_000;
      updateStatus({ connected: true, wsUrl: cfg.wsUrl, connId, error: "" });
      return;
    }

    if (msg.type === "ping") {
      sendJson(socket, { type: "pong" });
      return;
    }

    if (msg.type === "pong") {
      return;
    }

    if (msg.type === "error") {
      updateStatus({
        connected: false,
        wsUrl: cfg.wsUrl,
        connId: "",
        error: String(msg.message || msg.code || "Authentication error"),
      });
      return;
    }

    if (msg.id && msg.payload) {
      const reqId = String(msg.id);
      dispatchCommand(handlers, msg.payload).then(
        (result) => {
          sendJson(socket, { id: reqId, ok: true, result });
        },
        (err) => {
          sendJson(socket, {
            id: reqId,
            ok: false,
            error: {
              code: String((err && err.code) || "EXECUTION_ERROR"),
              message: String((err && err.message) || err || "Unknown error"),
            },
          });
        }
      );
    }
  };

  socket.onclose = (ev) => {
    connecting = false;
    if (ws === socket) {
      ws = null;
      connId = "";
    }
    updateStatus({
      connected: false,
      wsUrl: cfg.wsUrl,
      connId: "",
      error: ev.reason ? String(ev.reason) : "",
    });
    scheduleReconnect();
  };

  socket.onerror = () => {};
}

setInterval(() => {
  sendJson(ws, { type: "ping" });
}, PING_INTERVAL_MS);

chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 0.5 });
chrome.alarms.onAlarm.addListener((alarm) => {
  if (alarm.name === KEEPALIVE_ALARM) connect();
});

chrome.runtime.onStartup.addListener(() => connect());
chrome.runtime.onInstalled.addListener(() => connect());

chrome.storage.onChanged.addListener((changes, area) => {
  if (area === "local" && (changes.wsUrl || changes.keyId || changes.key)) {
    retryMs = 1_000;
    if (ws) {
      try {
        ws.close(1000, "config changed");
      } catch {}
    } else {
      connect();
    }
  }
});

chrome.runtime.onMessage.addListener((msg, _sender, reply) => {
  if (msg && msg.type === "reconnect") {
    retryMs = 1_000;
    if (ws) {
      try {
        ws.close(1000, "manual reconnect");
      } catch {}
    }
    connect();
    reply({ ok: true });
  }
});

connect();
