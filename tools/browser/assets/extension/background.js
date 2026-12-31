// 只有在双方都证明持有配对码后，才接受来自本机的浏览器动作。
import { setActive } from "./debugger.js";
import { dispatch, reset } from "./dispatcher.js";
import { forgetWorkspace } from "./sessions.js";

let socket;
let timer;
let generation = 0;
let backoff = 1000;
const enc = new TextEncoder();
const hex = (bytes) => [...bytes].map((b) => b.toString(16).padStart(2, "0")).join("");
const nonce = () => hex(crypto.getRandomValues(new Uint8Array(16)));

function status(state, id) {
  chrome.storage.session.set({ status: { state, id, at: Date.now() } });
  chrome.action.setBadgeText({ text: state === "ready" ? "" : state === "paused" ? "Ⅱ" : "!" });
  chrome.action.setBadgeBackgroundColor({ color: state === "rejected" ? "#b2412c" : "#546479" });
}

function sign(key, value) {
  return crypto.subtle.sign("HMAC", key, enc.encode(value)).then((b) => hex(new Uint8Array(b)));
}

async function connect() {
  if (socket && socket.readyState <= WebSocket.OPEN) return;
  const current = ++generation;
  clearTimeout(timer);
  const {
    key,
    port = 3697,
    paused,
    profile,
  } = await chrome.storage.local.get(["key", "port", "paused", "profile"]);
  if (current !== generation) return;
  if (paused) return status("paused");
  if (!key || !/^[a-f0-9]{64}$/i.test(key)) return status("unpaired");
  if (!Number.isInteger(port) || port < 1024 || port > 65535) return status("invalid");
  const profileId = profile || nonce();
  if (!profile) await chrome.storage.local.set({ profile: profileId });
  const mac = await crypto.subtle.importKey(
    "raw",
    enc.encode(key),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"]
  );
  if (current !== generation) return;
  const ws = new WebSocket("ws://127.0.0.1:" + port + "/v1/extension");
  socket = ws;
  let ready = false,
    rejected = false,
    proof = "";
  const send = (obj) => {
    if (ws === socket && ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify(obj));
  };
  const authDeadline = setTimeout(() => {
    if (!ready) ws.close();
  }, 7000);
  let queue = Promise.resolve();
  ws.onmessage = (event) => {
    queue = queue
      .then(async () => {
        if (current !== generation || socket !== ws) return;
        const msg = JSON.parse(event.data);
        if (msg.type === "challenge" && !ready && !proof && /^[a-f0-9]{32}$/.test(msg.nonce)) {
          const name = /Edg\//.test(navigator.userAgent) ? "Edge" : navigator.brave ? "Brave" : "Chrome";
          const version = chrome.runtime.getManifest().version;
          const salt = nonce();
          const data = ["v1", msg.nonce, salt, profileId, name, version].join(":");
          proof = await sign(mac, "bridge:" + data);
          send({
            type: "hello",
            name,
            version,
            profile: profileId,
            nonce: salt,
            proof: await sign(mac, "extension:" + data),
          });
        } else if (msg.type === "ready" && !ready && proof && proof === msg.proof) {
          ready = true;
          clearTimeout(authDeadline);
          backoff = 1000;
          await setActive(true);
          status("ready", msg.id);
        } else if (msg.type === "ping" && ready) {
          send({ type: "pong" });
        } else if (
          msg.type === "call" &&
          ready &&
          /^[a-f0-9]{32}$/.test(msg.id) &&
          /^[a-f0-9]{64}$/.test(msg.session)
        ) {
          // 调用期间仍要响应心跳，不能让一个等待页面的会话阻塞别的会话。
          dispatch(msg.session, msg.args).then((result) => send({ type: "result", id: msg.id, result }));
        } else {
          rejected = true;
          ws.close();
        }
      })
      .catch(() => ws.close());
  };
  ws.onclose = () => {
    clearTimeout(authDeadline);
    if (current !== generation || socket !== ws) return;
    socket = null;
    reset();
    setActive(false);
    status(rejected ? "rejected" : "offline");
    timer = setTimeout(connect, rejected ? 30000 : backoff);
    backoff = Math.min(backoff * 2, 15000);
  };
}

async function restart(unpair = false) {
  const current = ++generation;
  clearTimeout(timer);
  socket?.close();
  socket = null;
  reset();
  await setActive(false);
  if (unpair) await forgetWorkspace();
  if (current === generation) await connect();
}

chrome.storage.onChanged.addListener((changes, area) => {
  if (area === "local" && (changes.key || changes.port || changes.paused)) {
    restart(!!changes.key?.oldValue);
  }
});
chrome.runtime.onMessage.addListener((msg, sender, reply) => {
  if (msg?.type === "reconnect" && sender.url === chrome.runtime.getURL("popup.html")) {
    restart();
    reply({ ok: true });
  }
});
chrome.alarms.create("reconnect", { periodInMinutes: 0.5 });
chrome.alarms.onAlarm.addListener(connect);
chrome.runtime.onStartup.addListener(connect);
chrome.runtime.onInstalled.addListener(connect);
chrome.storage.local.setAccessLevel({ accessLevel: "TRUSTED_CONTEXTS" });
connect();
