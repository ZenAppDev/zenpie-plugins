import { fault, forget, sleep } from "./cdp.js";

export const sessions = new Map();
export const groups = new Map();
export const said = new Map();
const copies = new Map();
const sessionLocks = new Map();
let loadPromise = null;

export function loadSessions() {
  if (!loadPromise) {
    loadPromise = (async () => {
      try {
        const { sessions: s, groups: g } = await chrome.storage.session.get(["sessions", "groups"]);
        for (const [k, v] of Object.entries(s || {})) {
          if (!sessions.has(k)) sessions.set(k, v);
        }
        for (const [k, v] of Object.entries(g || {})) {
          if (!groups.has(k)) groups.set(k, v);
        }
      } catch {}
    })();
  }
  return loadPromise;
}

export function saveSessions() {
  chrome.storage.session
    .set({ sessions: Object.fromEntries(sessions), groups: Object.fromEntries(groups) })
    .catch(() => {});
}

export function heldByOther(session, tabId) {
  for (const [k, v] of sessions) {
    if (k !== session && v === tabId) return true;
  }
  return false;
}

chrome.tabs.onRemoved.addListener(async (tabId) => {
  forget(tabId);
  await loadSessions();
  let changed = false;
  for (const [k, v] of sessions) {
    if (v === tabId) {
      sessions.delete(k);
      changed = true;
    }
  }
  for (const [k, v] of copies) {
    const srcId = Number(k.slice(k.lastIndexOf("|") + 1));
    if (v === tabId || srcId === tabId) copies.delete(k);
  }
  if (changed) saveSessions();
});

export function tabArg(v) {
  if (v === undefined || v === null || v === "") return null;
  const m = /^t?(\d+)$/i.exec(String(v).trim());
  if (!m) throw fault("BAD_ARGS", `"${v}" isn't a tab: tabs look like t123, from browser_tabs`);
  return Number(m[1]);
}

export async function ours(tab) {
  for (const v of sessions.values()) {
    if (v === tab.id) return true;
  }
  if (tab.groupId === undefined || tab.groupId < 0) return false;
  const g = await chrome.tabGroups.get(tab.groupId).catch(() => null);
  return Boolean(g && /^ZenPie( \d+)?$/.test(g.title || ""));
}

function withSessionLock(session, fn) {
  const prev = sessionLocks.get(session) || Promise.resolve();
  let release;
  const gate = new Promise((r) => {
    release = r;
  });
  const tail = prev.then(() => gate);
  sessionLocks.set(session, tail);
  return prev.then(async () => {
    try {
      return await fn();
    } finally {
      release();
      if (sessionLocks.get(session) === tail) sessionLocks.delete(session);
    }
  });
}

export function tabFor(session, args) {
  return withSessionLock(session, async () => {
    await loadSessions();
    const named = tabArg(args.tab);
    if (named !== null) {
      const tab = await chrome.tabs.get(named).catch(() => {
        throw fault("BAD_ARGS", `there is no tab t${named} now: call browser_tabs for the open ones`);
      });
      if (!(await ours(tab))) {
        const key = session + "|" + named;
        const was = copies.get(key);
        if (was !== undefined && (await chrome.tabs.get(was).then(() => true, () => false))) {
          sessions.set(session, was);
          saveSessions();
          return was;
        }
        const url = tab.url || tab.pendingUrl || "about:blank";
        const copy = await open(session, url, false);
        copies.set(key, copy.id);
        for (let end = Date.now() + 20000; Date.now() < end; await sleep(150)) {
          const c = await chrome.tabs.get(copy.id).catch(() => null);
          if (!c || c.status === "complete") break;
        }
        said.set(
          session,
          `t${named} is the user's own tab, which agents leave to them: its page (${url.slice(0, 200)}) is opened in t${copy.id}, a tab of your own behind theirs, and calls go there.`,
        );
        return copy.id;
      }
      sessions.set(session, named);
      saveSessions();
      return named;
    }
    const had = sessions.get(session);
    if (had !== undefined) {
      const ok = await chrome.tabs.get(had).then(() => true, () => false);
      if (ok) return had;
    }
    return (await open(session, "about:blank", false)).id;
  });
}

export async function open(session, url, front) {
  let w = await chrome.windows.getLastFocused({ windowTypes: ["normal"] }).catch(() => null);
  let tab;
  if (w) tab = await chrome.tabs.create({ url, active: Boolean(front), windowId: w.id });
  else {
    w = await chrome.windows.create({ url, focused: Boolean(front) });
    tab = w.tabs[0];
  }
  await group(session, tab.id, tab.windowId);
  sessions.set(session, tab.id);
  saveSessions();
  return tab;
}

export async function group(session, tabId, windowId) {
  try {
    const had = groups.get(session);
    if (had !== undefined) {
      const g = await chrome.tabGroups.get(had).catch(() => null);
      if (g && g.windowId === windowId) return await chrome.tabs.group({ tabIds: [tabId], groupId: g.id });
    }
    const others = new Set([...groups].filter(([k]) => k !== session).map(([, v]) => v));
    const inWindow = await chrome.tabGroups.query({ windowId });
    for (let n = 1; ; n++) {
      const title = n === 1 ? "ZenPie" : `ZenPie ${n}`;
      const g = inWindow.find((x) => x.title === title);
      if (g && others.has(g.id)) continue;
      let id;
      if (g) id = await chrome.tabs.group({ tabIds: [tabId], groupId: g.id });
      else {
        id = await chrome.tabs.group({ tabIds: [tabId], createProperties: { windowId } });
        await chrome.tabGroups.update(id, { title, color: "grey" });
      }
      groups.set(session, id);
      saveSessions();
      return;
    }
  } catch {}
}
