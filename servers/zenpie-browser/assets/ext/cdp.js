const IDLE_MS = 20 * 1000;
const BUSY_MS = 5 * 60 * 1000;
const CDP_TIMEOUT_MS = 25 * 1000;
const LOG_KEPT = 300;

const tabs = new Map();

export function state(tabId) {
  let t = tabs.get(tabId);
  if (!t) {
    t = {
      tabId,
      attached: false,
      attaching: null,
      detaching: null,
      busy: false,
      idle: 0,
      activeCalls: 0,
      queue: Promise.resolve(),
      refs: new Map(),
      keys: new Map(),
      next: 1,
      doc: "",
      docStatus: 0,
      mainFrame: null,
      logs: [],
      dialog: null,
      answer: null,
      answered: null,
      dialogWaiters: [],
      inputSignal: null,
      chooser: null,
      chooserReject: null,
      inflight: new Map(),
      lastNet: 0,
      loading: false,
      reqs: 0,
      stoppedByUser: false,
      typing: null,
      typingEnds: 0,
      typingFailed: null,
      by: null,
      children: new Map(),
      frameOf: new Map(),
      worlds: new Map(),
      objectGroups: new Map(),
      sentInput: false,
      console: false,
      mouse: null,
      lastInput: 0,
      lastWheel: 0,
    };
    tabs.set(tabId, t);
  }
  return t;
}

function resetAttachment(t) {
  clearTimeout(t.idle);
  t.idle = 0;
  t.attached = false;
  t.busy = false;
  t.children.clear();
  t.frameOf.clear();
  t.worlds.clear();
  t.objectGroups.clear();
  t.inflight.clear();
  t.loading = false;
  t.mainFrame = null;
  t.dialog = null;
  t.answer = null;
  t.answered = null;
  if (t.chooser || t.chooserReject) {
    const reject = t.chooserReject;
    t.chooser = null;
    t.chooserReject = null;
    if (reject) reject(fault("PAGE_BLOCKED", "debugger detached before file picker opened"));
  }
  if (t.inputSignal) t.inputSignal.aborted = true;
  const waiters = t.dialogWaiters.splice(0);
  for (const w of waiters) {
    if (w && w.onDetach) w.onDetach();
  }
}

export function forget(tabId) {
  const t = tabs.get(tabId);
  if (t) resetAttachment(t);
  tabs.delete(tabId);
}

export function serializeTab(t, fn) {
  t.activeCalls++;
  const prev = t.queue || Promise.resolve();
  let done;
  const gate = new Promise((r) => {
    done = r;
  });
  t.queue = prev.then(() => gate);
  return prev.then(async () => {
    try {
      return await fn();
    } finally {
      t.activeCalls--;
      done();
      if (t.activeCalls === 0 && !t.typing) release(t.tabId);
    }
  });
}

export async function attach(tabId) {
  const t = state(tabId);
  while (t.detaching) await t.detaching;
  clearTimeout(t.idle);
  t.idle = setTimeout(() => detach(tabId), BUSY_MS);
  t.busy = true;
  if (t.attached) return t;
  if (!t.attaching) {
    t.attaching = (async () => {
      try {
        await chrome.debugger.attach({ tabId }, "1.3");
      } catch (e) {
        const m = String((e && e.message) || e);
        if (!(/already attached/i.test(m) && !/Another debugger/i.test(m))) {
          throw fault("PAGE_BLOCKED", why(m));
        }
      }
      resetAttachment(t);
      t.stoppedByUser = false;
      if (!t.console) t.console = await devHost(tabId);
      try {
        await Promise.all([
          send(tabId, "Page.enable"),
          ...(t.console ? [send(tabId, "Runtime.enable")] : []),
          send(tabId, "Network.enable"),
        ]);
        await send(tabId, "Emulation.setFocusEmulationEnabled", { enabled: true }).catch(() => {});
        await send(tabId, "Page.setInterceptFileChooserDialog", { enabled: false }).catch(() => {});
        await autoAttach(tabId);
        t.attached = true;
        t.busy = true;
        t.idle = setTimeout(() => detach(tabId), BUSY_MS);
      } catch (e) {
        resetAttachment(t);
        await chrome.debugger.detach({ tabId }).catch(() => {});
        throw e;
      }
    })().finally(() => {
      t.attaching = null;
    });
  }
  await t.attaching;
  clearTimeout(t.idle);
  t.idle = setTimeout(() => detach(tabId), BUSY_MS);
  t.busy = true;
  return t;
}

const DEV = /^(localhost|127\.\d+\.\d+\.\d+|\[::1\]|.+\.localhost|.+\.test)$/i;
async function devHost(tabId) {
  const tab = await chrome.tabs.get(tabId).catch(() => null);
  try {
    return DEV.test(new URL(tab && (tab.pendingUrl || tab.url)).hostname);
  } catch {
    return false;
  }
}

export async function watchConsole(t) {
  if (t.console) return false;
  t.console = true;
  await send(t.tabId, "Runtime.enable").catch(() => {});
  for (const sid of t.frameOf.keys()) send(t.tabId, "Runtime.enable", {}, sid).catch(() => {});
  return true;
}

function why(m) {
  if (/chrome:\/\/|chrome-extension:\/\/|Cannot access|Cannot attach/i.test(m)) {
    return "Chrome doesn't let an extension control this page (a chrome:// page, the Web Store, or another extension's page): open a web page in the tab first";
  }
  if (/Another debugger is already attached/i.test(m)) {
    return "DevTools or another debugger is attached to this tab: close DevTools in it, or use another tab";
  }
  return m;
}

export function hold(tabId) {
  const t = tabs.get(tabId);
  if (!t || !t.attached || t.stoppedByUser || t.attaching || t.detaching) return false;
  clearTimeout(t.idle);
  t.idle = setTimeout(() => detach(tabId), BUSY_MS);
  t.busy = true;
  return true;
}

export function release(tabId) {
  const t = tabs.get(tabId);
  if (!t || !t.attached || !t.busy || t.typing || t.activeCalls > 0) return;
  t.busy = false;
  clearTimeout(t.idle);
  t.idle = setTimeout(() => detach(tabId), IDLE_MS);
}

export async function detach(tabId) {
  const t = tabs.get(tabId);
  if (!t) return;
  if (t.detaching) return t.detaching;
  if (!t.attached && !t.attaching) {
    resetAttachment(t);
    return;
  }
  const wasAttached = t.attached;
  resetAttachment(t);
  t.detaching = (async () => {
    if (wasAttached) {
      await send(tabId, "Emulation.setFocusEmulationEnabled", { enabled: false }, undefined, 2000).catch(() => {});
    }
    try {
      await chrome.debugger.detach({ tabId });
    } catch {}
  })().finally(() => {
    t.detaching = null;
  });
  await t.detaching;
}

function autoAttach(tabId, sid) {
  return send(
    tabId,
    "Target.setAutoAttach",
    {
      autoAttach: true,
      waitForDebuggerOnStart: false,
      flatten: true,
      filter: [{ type: "iframe", exclude: false }, { exclude: true }],
    },
    sid,
  ).catch(() => {});
}

async function child(t, sid) {
  await Promise.all([
    ...(t.console ? [send(t.tabId, "Runtime.enable", {}, sid)] : []),
    send(t.tabId, "Network.enable", {}, sid),
  ]).catch(() => {});
  await autoAttach(t.tabId, sid);
}

export function fault(code, message) {
  const e = new Error(message);
  e.code = code;
  return e;
}

export function send(tabId, method, params = {}, sid, timeoutMs = CDP_TIMEOUT_MS) {
  const to = sid ? { tabId, sessionId: sid } : { tabId };
  if (method.startsWith("Input.")) {
    const t = tabs.get(tabId);
    if (t) t.sentInput = true;
  }
  const cmd = chrome.debugger.sendCommand(to, method, params).catch((e) => {
    const m = String((e && e.message) || e);
    if (!sid && /Debugger is not attached|No tab with given id|detached/i.test(m)) {
      const t = tabs.get(tabId);
      if (t) resetAttachment(t);
    }
    throw new Error(m.replace(/^\{"code":-?\d+,"message":"(.*)"\}$/, "$1"));
  });
  if (!timeoutMs || timeoutMs <= 0) return cmd;
  let timer = 0;
  const deadline = new Promise((_, reject) => {
    timer = setTimeout(() => {
      reject(fault("WAIT_TIMEOUT", `CDP ${method} timed out after ${Math.round(timeoutMs / 1000)}s`));
    }, timeoutMs);
  });
  cmd.catch(() => {});
  return Promise.race([cmd, deadline]).finally(() => clearTimeout(timer));
}

export function trackObjectGroup(t, objectGroup, sid) {
  let set = t.objectGroups.get(objectGroup);
  if (!set) {
    set = new Set();
    t.objectGroups.set(objectGroup, set);
  }
  set.add(sid || "");
}

export function releaseObjectGroup(t, objectGroup) {
  const set = t.objectGroups.get(objectGroup);
  if (!set) return;
  t.objectGroups.delete(objectGroup);
  if (!t.attached) return;
  for (const key of set) {
    const sid = key || undefined;
    send(t.tabId, "Runtime.releaseObjectGroup", { objectGroup }, sid, 2000).catch(() => {});
  }
}

const STREAMING = new Set(["EventSource", "WebSocket", "Ping", "CSPViolationReport", "Preflight"]);

chrome.debugger.onEvent.addListener((src, method, p) => {
  const t = tabs.get(src.tabId);
  if (!t) return;
  const sid = src.sessionId;
  if (sid && method.startsWith("Page.") && method !== "Page.fileChooserOpened") return;
  const req = (id) => (sid ? sid + ":" + id : id);
  switch (method) {
    case "Target.attachedToTarget": {
      const info = p.targetInfo || {};
      if (info.type !== "iframe") break;
      t.children.set(info.targetId, p.sessionId);
      t.frameOf.set(p.sessionId, { frame: info.targetId, parent: sid });
      child(t, p.sessionId);
      break;
    }
    case "Target.detachedFromTarget": {
      const f = t.frameOf.get(p.sessionId);
      if (f) {
        if (t.children.get(f.frame) === p.sessionId) t.children.delete(f.frame);
        t.frameOf.delete(p.sessionId);
      }
      for (const k of t.worlds.keys()) {
        if (k.startsWith(p.sessionId + "|")) t.worlds.delete(k);
      }
      break;
    }
    case "Network.requestWillBeSent":
      if (!STREAMING.has(p.type) && !/^data:|^blob:/.test(p.request.url)) t.inflight.set(req(p.requestId), Date.now());
      t.lastNet = Date.now();
      t.reqs++;
      break;
    case "Network.loadingFinished":
    case "Network.loadingFailed":
      t.inflight.delete(req(p.requestId));
      t.lastNet = Date.now();
      if (method === "Network.loadingFailed" && !p.canceled && p.type === "Document") {
        log(t, "network", `failed: ${p.errorText}`);
      }
      break;
    case "Network.responseReceived":
      if (p.response.status >= 400) log(t, "network", `${p.response.status} ${p.type} ${p.response.url.slice(0, 300)}`);
      if (!sid && p.type === "Document" && (!t.mainFrame || p.frameId === t.mainFrame)) t.docStatus = p.response.status;
      if (/text\/event-stream/i.test(p.response.mimeType || "")) t.inflight.delete(req(p.requestId));
      break;
    case "Page.frameStartedLoading":
      if (!p.frameId || p.frameId === t.mainFrame) t.loading = true;
      break;
    case "Page.loadEventFired":
      t.loading = false;
      break;
    case "Page.frameNavigated":
      if (!p.frame.parentId) {
        t.mainFrame = p.frame.id;
        t.inflight.clear();
        try {
          if (!t.console && DEV.test(new URL(p.frame.url).hostname)) watchConsole(t);
        } catch {}
      }
      break;
    case "Runtime.consoleAPICalled": {
      const text = (p.args || [])
        .map((a) => (a.value !== undefined ? String(a.value) : a.description || a.type))
        .join(" ");
      log(t, p.type === "warning" ? "warn" : p.type, text);
      break;
    }
    case "Runtime.exceptionThrown": {
      const d = p.exceptionDetails || {};
      log(t, "error", (d.exception && d.exception.description) || d.text || "exception");
      break;
    }
    case "Page.javascriptDialogOpening":
      if (t.answer) {
        const a = t.answer;
        t.answer = null;
        send(src.tabId, "Page.handleJavaScriptDialog", { accept: a.accept, promptText: a.promptText }).catch(() => {});
        t.answered = { type: p.type, message: p.message, accept: a.accept };
      } else {
        t.dialog = { type: p.type, message: p.message, defaultPrompt: p.defaultPrompt };
        if (t.inputSignal) t.inputSignal.aborted = true;
        const waiters = t.dialogWaiters.splice(0);
        for (const w of waiters) {
          if (w && w.onDialog) w.onDialog(t.dialog);
        }
      }
      break;
    case "Page.javascriptDialogClosed":
      t.dialog = null;
      break;
    case "Page.fileChooserOpened":
      if (t.chooser) {
        const resolveChooser = t.chooser;
        t.chooser = null;
        t.chooserReject = null;
        resolveChooser({ ...p, sid });
      }
      break;
  }
});

chrome.debugger.onDetach.addListener((src, reason) => {
  const t = tabs.get(src.tabId);
  if (!t) return;
  if (reason === "canceled_by_user") t.stoppedByUser = true;
  resetAttachment(t);
});

function log(t, level, text) {
  t.logs.push({ at: Date.now(), level, text: String(text).slice(0, 2000) });
  if (t.logs.length > LOG_KEPT) t.logs.splice(0, t.logs.length - LOG_KEPT);
}

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const WATCH = `(() => {
  if (!window.__zenpieWatch) {
    const w = window.__zenpieWatch = { n: 0, at: 0 };
    new MutationObserver((r) => { w.n += r.length; w.at = Date.now(); })
      .observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
  }
  const w = window.__zenpieWatch;
  return [w.n, w.at ? Date.now() - w.at : 1e9];
})()`;

async function mainFrame(t) {
  if (t.mainFrame) return t.mainFrame;
  try {
    t.mainFrame = (await send(t.tabId, "Page.getFrameTree")).frameTree.frame.id;
  } catch {}
  return t.mainFrame;
}

const STALE_WORLD = /Cannot find context|context with specified id|Execution context was destroyed|Inspected target navigated/i;

export async function world(t, frame, sid) {
  if (!frame) frame = sid ? t.frameOf.get(sid)?.frame : await mainFrame(t);
  if (!frame) throw new Error("the page has no frame to read");
  const k = (sid || "") + "|" + frame;
  let ctx = t.worlds.get(k);
  if (!ctx) {
    ctx = (await send(t.tabId, "Page.createIsolatedWorld", { frameId: frame, worldName: "zenpie" }, sid))
      .executionContextId;
    t.worlds.set(k, ctx);
  }
  return ctx;
}

async function inWorld(t, where, fn) {
  for (let i = 0; ; i++) {
    let ctx;
    try {
      ctx = await world(t, where.frame, where.sid);
      return await fn(ctx);
    } catch (e) {
      if (i > 0 || !STALE_WORLD.test(String((e && e.message) || e))) throw e;
      if (where.frame) t.worlds.delete((where.sid || "") + "|" + where.frame);
      else {
        for (const [k, v] of t.worlds) {
          if (v === ctx) t.worlds.delete(k);
        }
      }
      if (!where.frame && !where.sid) t.mainFrame = null;
    }
  }
}

export async function read(t, expression, where = {}, timeoutMs = CDP_TIMEOUT_MS) {
  return inWorld(t, where, async (contextId) => {
    const r = await send(
      t.tabId,
      "Runtime.evaluate",
      { expression, contextId, returnByValue: true, awaitPromise: true },
      where.sid,
      timeoutMs,
    );
    if (r.exceptionDetails) {
      throw new Error((r.exceptionDetails.exception && r.exceptionDetails.exception.description) || r.exceptionDetails.text);
    }
    return r.result.value;
  });
}

export async function evaluate(t, expression, objectGroup, where = {}, timeoutMs = CDP_TIMEOUT_MS) {
  return inWorld(t, where, async (contextId) => {
    if (objectGroup) trackObjectGroup(t, objectGroup, where.sid);
    return (await send(t.tabId, "Runtime.evaluate", { expression, contextId, objectGroup }, where.sid, timeoutMs)).result;
  });
}

export async function resolve(t, backendNodeId, where = {}, objectGroup = "zenpie-act") {
  return inWorld(t, where, async (executionContextId) => {
    if (objectGroup) trackObjectGroup(t, objectGroup, where.sid);
    return (await send(t.tabId, "DOM.resolveNode", { backendNodeId, objectGroup, executionContextId }, where.sid)).object;
  });
}

function raceDialog(t, promise) {
  if (t.dialog || !t.attached) return Promise.resolve(null);
  let waiter = null;
  const dlg = new Promise((r) => {
    waiter = { onDialog: () => r(null), onDetach: () => r(null) };
    t.dialogWaiters.push(waiter);
  });
  promise.catch(() => {});
  return Promise.race([promise, dlg]).finally(() => {
    if (waiter) {
      const idx = t.dialogWaiters.indexOf(waiter);
      if (idx !== -1) t.dialogWaiters.splice(idx, 1);
    }
  });
}

export async function watch(t, frame, sid) {
  if (t.dialog || !t.attached) return null;
  try {
    const v = await raceDialog(t, read(t, WATCH, { frame, sid }, 2000));
    return Array.isArray(v) ? v : null;
  } catch {
    return null;
  }
}

export async function settle(t, bound = 2500, quiet = 400, frames = []) {
  if (t.dialog || !t.attached) return;
  const end = Date.now() + bound;
  await raceDialog(t, sleep(60));
  const watched = [{}, ...frames.filter((f) => f && (f.frame || f.sid))];
  while (Date.now() < end) {
    if (t.dialog || !t.attached) return;
    const now = Date.now();
    for (const [id, at] of t.inflight) {
      if (now - at > 10000) t.inflight.delete(id);
    }
    if (!t.loading && t.inflight.size === 0 && now - t.lastNet >= quiet) {
      const reads = await Promise.all(watched.map((f) => watch(t, f.frame, f.sid)));
      if (t.dialog || !t.attached) return;
      if (reads.every((r) => !r || r[1] >= quiet)) return;
    }
    await raceDialog(t, sleep(80));
  }
}

export async function waitLoad(t, bound = 30000) {
  if (t.dialog || !t.attached) return true;
  const end = Date.now() + bound;
  await raceDialog(t, sleep(100));
  while (Date.now() < end) {
    if (t.dialog || !t.attached) return true;
    if (!t.loading) {
      try {
        const v = await raceDialog(t, read(t, "document.readyState", {}, 3000));
        if (t.dialog || !t.attached) return true;
        if (v === "complete" || v === "interactive") return true;
      } catch {}
    }
    await raceDialog(t, sleep(150));
  }
  return false;
}
