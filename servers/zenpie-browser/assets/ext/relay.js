import { GATEWAY, KEY } from "./config.js";

const VERSION = chrome.runtime.getManifest().version;
const PING_MS = 20000;
const PONG_DEADLINE_MS = 10000;

let ws = null;
let retry = 1000;
let connecting = false;
let connectGen = 0;
let timer = 0;
let pongTimer = 0;
let handler = null;

function isLoopbackHost(hostname) {
  const h = String(hostname || "").toLowerCase();
  if (h === "localhost" || h === "::1" || h === "[::1]") return true;
  const m = /^127\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(h);
  if (!m) return false;
  return Number(m[1]) <= 255 && Number(m[2]) <= 255 && Number(m[3]) <= 255;
}

async function readRelaySettings() {
  try {
    const { gateway, key } = await chrome.storage.local.get(["gateway", "key"]);
    return {
      base: gateway || GATEWAY,
      key: typeof key === "string" ? key : KEY || "",
    };
  } catch {
    return { base: GATEWAY, key: KEY || "" };
  }
}

function clearPongTimer() {
  clearTimeout(pongTimer);
  pongTimer = 0;
}

function setStatus(s) {
  chrome.storage.session.set({ status: { ...s, at: Date.now() } }).catch(() => {});
  chrome.action.setBadgeText({ text: s.connected ? "" : "off" }).catch(() => {});
  chrome.action.setBadgeBackgroundColor({ color: "#8a8a8a" }).catch(() => {});
}

function later() {
  clearTimeout(timer);
  timer = setTimeout(connect, retry);
  retry = Math.min(retry * 2, 15000);
}

function reconnectNow() {
  connectGen++;
  retry = 1000;
  clearTimeout(timer);
  timer = 0;
  clearPongTimer();
  const prev = ws;
  ws = null;
  connecting = false;
  if (prev) {
    prev.onopen = null;
    prev.onmessage = null;
    prev.onclose = null;
    prev.onerror = null;
    try {
      prev.close();
    } catch {}
  }
  connect();
}

async function connect() {
  if (connecting || (ws && ws.readyState <= 1)) return;
  connecting = true;
  const gen = ++connectGen;
  const { base, key } = await readRelaySettings();
  if (gen !== connectGen) return;

  let targetUrl;
  try {
    const u = new URL(base.replace(/\/$/, "") + "/v1/browser/extension");
    if (u.protocol !== "ws:" && u.protocol !== "wss:") {
      throw new Error("Relay URL must use ws:// or wss://");
    }
    if (key && u.protocol !== "wss:" && !isLoopbackHost(u.hostname)) {
      connecting = false;
      setStatus({ connected: false, gateway: base, error: "Remote access key requires wss:// gateway URL" });
      return;
    }
    targetUrl = u.toString();
  } catch (e) {
    connecting = false;
    setStatus({ connected: false, gateway: base, error: String((e && e.message) || e) });
    return;
  }

  let s;
  try {
    s = new WebSocket(targetUrl);
  } catch (e) {
    if (gen !== connectGen) return;
    connecting = false;
    setStatus({ connected: false, gateway: base, error: String((e && e.message) || e) });
    return later();
  }
  if (gen !== connectGen) {
    try {
      s.close();
    } catch {}
    return;
  }
  ws = s;
  s.onopen = () => {
    if (ws !== s || gen !== connectGen) {
      try {
        s.close();
      } catch {}
      return;
    }
    connecting = false;
    retry = 1000;
    clearPongTimer();
    const hello = { type: "hello", version: VERSION, agent: navigator.userAgent };
    if (key) hello.key = key;
    s.send(JSON.stringify(hello));
    setStatus({ connected: true, gateway: base });
  };
  s.onmessage = (ev) => {
    if (ws !== s) return;
    clearPongTimer();
    let m;
    try {
      m = JSON.parse(ev.data);
    } catch {
      return;
    }
    if (m.type === "pong") return;
    if (m.type === "ping") return s.send(JSON.stringify({ type: "pong" }));
    if (!m.id || !m.tool || !handler) return;
    handler(m).then((result) => {
      if (ws === s && s.readyState === 1) s.send(JSON.stringify({ id: m.id, result }));
    });
  };
  s.onclose = () => {
    if (ws !== s) return;
    ws = null;
    connecting = false;
    clearPongTimer();
    setStatus({ connected: false, gateway: base });
    later();
  };
  s.onerror = () => {
    if (ws !== s) return;
  };
}

export function startRelay(onCall) {
  handler = onCall;
  setInterval(() => {
    if (!ws || ws.readyState !== 1) return;
    const target = ws;
    try {
      target.send(JSON.stringify({ type: "ping" }));
    } catch {
      reconnectNow();
      return;
    }
    clearPongTimer();
    pongTimer = setTimeout(() => {
      if (ws === target) reconnectNow();
    }, PONG_DEADLINE_MS);
  }, PING_MS);
  chrome.alarms.create("zenpie-reconnect", { periodInMinutes: 0.5 });
  chrome.alarms.onAlarm.addListener(() => connect());
  chrome.runtime.onStartup.addListener(() => connect());
  chrome.runtime.onInstalled.addListener(() => connect());
  chrome.storage.onChanged.addListener((c, area) => {
    if (area === "local" && (c.gateway || c.key)) reconnectNow();
  });
  chrome.runtime.onMessage.addListener((m, _s, reply) => {
    if (m && m.type === "reconnect") {
      reconnectNow();
      reply({ ok: true });
    }
  });
  connect();
}
