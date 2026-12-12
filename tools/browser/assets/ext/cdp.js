// Chrome DevTools Protocol & scripting lifecycle manager per tab.

const IDLE_DETACH_MS = 25 * 1000;
const BUSY_DETACH_MS = 5 * 60 * 1000;
const MAX_CONSOLE_LOGS = 500;
const MAX_NETWORK_ENTRIES = 500;
const STREAMING_TYPES = new Set(["EventSource", "WebSocket", "Ping", "CSPViolationReport", "Preflight"]);
const STALE_CONTEXT_RE = /Cannot find context|context with specified id|Execution context was destroyed|Inspected target navigated/i;

const tabStates = new Map();

export function fault(code, message) {
  const err = new Error(message);
  err.code = code;
  return err;
}

export function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export function getTabState(tabId) {
  let st = tabStates.get(tabId);
  if (!st) {
    st = {
      tabId,
      attached: false,
      attaching: null,
      busy: false,
      idleTimer: 0,
      docKey: "",
      refs: new Map(),
      refKeys: new Map(),
      nextRef: 1,
      consoleEnabled: false,
      consoleLogs: [],
      networkMap: new Map(),
      networkLogs: [],
      inflight: new Map(),
      lastNetAt: 0,
      loading: false,
      mainFrameId: null,
      worlds: new Map(),
      mouse: { x: 0, y: 0 },
      stoppedByUser: false,
    };
    tabStates.set(tabId, st);
  }
  return st;
}

export function forgetTab(tabId) {
  const st = tabStates.get(tabId);
  if (st) clearTimeout(st.idleTimer);
  tabStates.delete(tabId);
}

export function sendCdp(tabId, method, params = {}) {
  return chrome.debugger.sendCommand({ tabId }, method, params).catch((err) => {
    const msg = String((err && err.message) || err);
    if (/Debugger is not attached|No tab with given id|detached/i.test(msg)) {
      const st = tabStates.get(tabId);
      if (st) st.attached = false;
    }
    throw new Error(msg.replace(/^\{"code":-?\d+,"message":"(.*)"\}$/, "$1"));
  });
}

function classifyAttachError(message) {
  if (/chrome:\/\/|chrome-extension:\/\/|Cannot access|Cannot attach/i.test(message)) {
    return fault(
      "PAGE_BLOCKED",
      "Chrome forbids debugger/scripting access on internal pages (chrome://, Web Store, extension pages). Navigate to a regular http(s) page first."
    );
  }
  if (/Another debugger is already attached/i.test(message)) {
    return fault(
      "PAGE_BLOCKED",
      "Another debugger or DevTools instance is attached to this tab. Close DevTools or open a new tab."
    );
  }
  return fault("ATTACH_FAILED", message);
}

export async function attachTab(tabId, { enableConsole = false } = {}) {
  const st = getTabState(tabId);
  if (st.stoppedByUser) {
    st.stoppedByUser = false;
  }
  clearTimeout(st.idleTimer);
  st.idleTimer = setTimeout(() => detachTab(tabId), BUSY_DETACH_MS);
  st.busy = true;

  if (!st.attached) {
    if (!st.attaching) {
      st.attaching = (async () => {
        try {
          await chrome.debugger.attach({ tabId }, "1.3");
        } catch (err) {
          const msg = String((err && err.message) || err);
          if (!/already attached/i.test(msg)) throw classifyAttachError(msg);
        }
        st.attached = true;
        st.worlds.clear();
        await Promise.all([
          sendCdp(tabId, "Page.enable"),
          sendCdp(tabId, "Network.enable"),
          sendCdp(tabId, "Runtime.enable"),
        ]);
        st.consoleEnabled = true;
        await sendCdp(tabId, "Emulation.setFocusEmulationEnabled", { enabled: true }).catch(() => {});
        try {
          const tree = await sendCdp(tabId, "Page.getFrameTree");
          st.mainFrameId = tree?.frameTree?.frame?.id || null;
        } catch {}
      })().finally(() => {
        st.attaching = null;
      });
    }
    await st.attaching;
  }

  if (enableConsole && !st.consoleEnabled) {
    await sendCdp(tabId, "Runtime.enable").catch(() => {});
    st.consoleEnabled = true;
  }
  return st;
}

export function releaseTab(tabId) {
  const st = tabStates.get(tabId);
  if (!st || !st.attached || !st.busy) return;
  st.busy = false;
  clearTimeout(st.idleTimer);
  st.idleTimer = setTimeout(() => detachTab(tabId), IDLE_DETACH_MS);
}

export function releaseAllTabs() {
  for (const tabId of tabStates.keys()) {
    releaseTab(tabId);
  }
}

export async function detachTab(tabId) {
  const st = tabStates.get(tabId);
  if (!st || !st.attached) return;
  clearTimeout(st.idleTimer);
  await sendCdp(tabId, "Emulation.setFocusEmulationEnabled", { enabled: false }).catch(() => {});
  st.attached = false;
  st.worlds.clear();
  try {
    await chrome.debugger.detach({ tabId });
  } catch {}
}

function pushConsole(st, level, text, source = "console") {
  st.consoleLogs.push({
    timestamp_ms: Date.now(),
    level,
    source,
    text: String(text || "").slice(0, 2000),
  });
  if (st.consoleLogs.length > MAX_CONSOLE_LOGS) {
    st.consoleLogs.splice(0, st.consoleLogs.length - MAX_CONSOLE_LOGS);
  }
}

function pushNetwork(st, entry) {
  st.networkLogs.push(entry);
  if (st.networkLogs.length > MAX_NETWORK_ENTRIES) {
    const removed = st.networkLogs.splice(0, st.networkLogs.length - MAX_NETWORK_ENTRIES);
    for (const r of removed) st.networkMap.delete(r.request_id);
  }
}

chrome.debugger.onEvent.addListener((source, method, params) => {
  const st = tabStates.get(source.tabId);
  if (!st) return;
  const now = Date.now();

  switch (method) {
    case "Page.frameStartedLoading":
      if (!params.frameId || !st.mainFrameId || params.frameId === st.mainFrameId) {
        st.loading = true;
      }
      break;
    case "Page.loadEventFired":
      st.loading = false;
      break;
    case "Page.frameNavigated":
      if (params.frame && !params.frame.parentId) {
        st.mainFrameId = params.frame.id;
        st.inflight.clear();
        st.worlds.clear();
      }
      break;
    case "Runtime.consoleAPICalled": {
      const text = (params.args || [])
        .map((arg) => (arg.value !== undefined ? String(arg.value) : arg.description || arg.type))
        .join(" ");
      const level = params.type === "warning" ? "warn" : params.type || "log";
      pushConsole(st, level, text, "console");
      break;
    }
    case "Runtime.exceptionThrown": {
      const details = params.exceptionDetails || {};
      const msg = (details.exception && details.exception.description) || details.text || "Uncaught exception";
      pushConsole(st, "error", msg, "exception");
      break;
    }
    case "Network.requestWillBeSent": {
      const url = params.request?.url || "";
      if (!STREAMING_TYPES.has(params.type) && !/^data:|^blob:/i.test(url)) {
        st.inflight.set(params.requestId, now);
      }
      st.lastNetAt = now;
      const entry = {
        request_id: params.requestId,
        method: params.request?.method || "GET",
        url: url.slice(0, 1000),
        resource_type: params.type || "Other",
        status: null,
        status_text: "",
        mime_type: "",
        failed: false,
        error_text: "",
        started_ms: now,
        duration_ms: null,
      };
      st.networkMap.set(params.requestId, entry);
      pushNetwork(st, entry);
      break;
    }
    case "Network.responseReceived": {
      const entry = st.networkMap.get(params.requestId);
      if (entry && params.response) {
        entry.status = params.response.status;
        entry.status_text = params.response.statusText || "";
        entry.mime_type = params.response.mimeType || "";
        entry.duration_ms = Math.max(0, now - entry.started_ms);
      }
      if (/text\/event-stream/i.test(params.response?.mimeType || "")) {
        st.inflight.delete(params.requestId);
      }
      break;
    }
    case "Network.loadingFinished": {
      st.inflight.delete(params.requestId);
      st.lastNetAt = now;
      const entry = st.networkMap.get(params.requestId);
      if (entry) entry.duration_ms = Math.max(0, now - entry.started_ms);
      break;
    }
    case "Network.loadingFailed": {
      st.inflight.delete(params.requestId);
      st.lastNetAt = now;
      const entry = st.networkMap.get(params.requestId);
      if (entry) {
        entry.failed = true;
        entry.error_text = params.errorText || "failed";
        entry.duration_ms = Math.max(0, now - entry.started_ms);
      }
      break;
    }
  }
});

chrome.debugger.onDetach.addListener((source, reason) => {
  const st = tabStates.get(source.tabId);
  if (!st) return;
  st.attached = false;
  st.worlds.clear();
  if (reason === "canceled_by_user") st.stoppedByUser = true;
});

async function ensureMainFrame(st) {
  if (st.mainFrameId) return st.mainFrameId;
  try {
    const tree = await sendCdp(st.tabId, "Page.getFrameTree");
    st.mainFrameId = tree?.frameTree?.frame?.id || null;
  } catch {}
  return st.mainFrameId;
}

export async function getIsolatedWorld(st, frameId) {
  const fid = frameId || (await ensureMainFrame(st));
  if (!fid) throw fault("NO_FRAME", "Unable to resolve main frame");
  const existing = st.worlds.get(fid);
  if (existing) return existing;
  const created = await sendCdp(st.tabId, "Page.createIsolatedWorld", {
    frameId: fid,
    worldName: "zenpie-browser",
  });
  st.worlds.set(fid, created.executionContextId);
  return created.executionContextId;
}

export async function evalInIsolatedWorld(st, expression) {
  for (let attempt = 0; attempt < 2; attempt++) {
    try {
      const contextId = await getIsolatedWorld(st);
      const res = await sendCdp(st.tabId, "Runtime.evaluate", {
        expression,
        contextId,
        returnByValue: true,
        awaitPromise: true,
      });
      if (res.exceptionDetails) {
        const msg =
          (res.exceptionDetails.exception && res.exceptionDetails.exception.description) ||
          res.exceptionDetails.text ||
          "Evaluation error";
        throw fault("SCRIPT_ERROR", msg);
      }
      return res.result ? res.result.value : undefined;
    } catch (err) {
      if (attempt === 0 && STALE_CONTEXT_RE.test(String(err.message || err))) {
        st.worlds.clear();
        st.mainFrameId = null;
        continue;
      }
      throw err;
    }
  }
}

export async function execScripting(tabId, func, args = [], world = "ISOLATED") {
  const results = await chrome.scripting.executeScript({
    target: { tabId },
    func,
    args,
    world,
  });
  return results && results[0] ? results[0].result : undefined;
}

export async function waitPageLoad(st, maxMs = 25000) {
  const deadline = Date.now() + maxMs;
  await sleep(100);
  while (Date.now() < deadline) {
    if (!st.loading) {
      try {
        const readyState = await evalInIsolatedWorld(st, "document.readyState");
        if (readyState === "complete" || readyState === "interactive") return true;
      } catch {}
    }
    await sleep(150);
  }
  return false;
}

export async function settleTab(st, maxMs = 2000, quietMs = 350) {
  const deadline = Date.now() + maxMs;
  await sleep(80);
  while (Date.now() < deadline) {
    const now = Date.now();
    for (const [id, started] of st.inflight) {
      if (now - started > 10000) st.inflight.delete(id);
    }
    if (!st.loading && st.inflight.size === 0 && now - st.lastNetAt >= quietMs) {
      return;
    }
    await sleep(80);
  }
}
