// 用户拖进同名标签组的页面仍然属于用户。只按扩展实际创建的标签编号判断归属。
import { active, fault, forget, sleep } from "./debugger.js";

export const sessions = new Map();
const owners = new Map();
const groups = new Map();
const copies = new Map();
export const said = new Map();

const loaded = chrome.storage.session.get("workspace").then(({ workspace }) => {
  if (!workspace) return;
  for (const [name, map] of Object.entries({ sessions, owners, groups, copies })) {
    for (const [key, value] of workspace[name] || []) map.set(key, value);
  }
});

export function loadSessions() {
  return loaded;
}

export async function forgetWorkspace() {
  await loaded;
  for (const map of [sessions, owners, groups, copies, said]) map.clear();
  await chrome.storage.session.remove("workspace");
}

export function saveSessions() {
  const workspace = {
    sessions: [...sessions],
    owners: [...owners],
    groups: [...groups],
    copies: [...copies],
  };
  return chrome.storage.session.set({ workspace });
}

chrome.tabs.onRemoved.addListener(async (id) => {
  forget(id);
  await loaded;
  let changed = owners.delete(id);
  for (const [session, tab] of sessions)
    if (tab === id) {
      sessions.delete(session);
      const remaining = [...owners].reverse().find(([, who]) => who === session);
      if (remaining) sessions.set(session, remaining[0]);
      else groups.delete(session);
      changed = true;
    }
  for (const [key, tab] of copies)
    if (id === tab || key.endsWith("/" + id)) {
      copies.delete(key);
      changed = true;
    }
  if (changed) await saveSessions();
});

export function ours(tab, session) {
  return owners.get(tab.id) === session;
}
export function heldByOther(session, id) {
  return owners.has(id) && owners.get(id) !== session;
}

export function tabArg(value) {
  if (value === undefined) return null;
  const m = /^t?(\d+)$/i.exec(String(value).trim());
  if (!m) throw fault("BAD_ARGS", "请使用 tabs 返回的标签编号，如 t123。");
  const id = Number(m[1]);
  if (id > 2147483647) throw fault("BAD_ARGS", "标签编号超出范围。");
  return id;
}

export function allowed(url) {
  if (url === "about:blank") return true;
  try {
    const u = new URL(url);
    return ["https:", "http:"].includes(u.protocol) && !u.username && !u.password;
  } catch {
    return false;
  }
}

export function withScheme(value) {
  const s = String(value).trim();
  const url = /^(?:https?:\/\/|about:blank$)/i.test(s)
    ? s
    : /^(?:localhost|127(?:\.\d{1,3}){3}|\[::1\])(?::\d+)?(?:\/|$)/i.test(s)
      ? "http://" + s
      : /^[a-z][a-z0-9+.-]*:(?!\d+(?:\/|$))/i.test(s)
        ? s
        : "https://" + s;
  if (!allowed(url)) throw fault("PAGE_BLOCKED", "仅允许打开 HTTP、HTTPS 网页和 about:blank。");
  return url;
}

export async function adopt(session, { id: tabId, windowId }) {
  active();
  if (heldByOther(session, tabId)) throw fault("UNACTIONABLE", "该标签正在由另一个会话使用。");
  sessions.set(session, tabId);
  owners.set(tabId, session);
  await saveSessions();
  try {
    const current = groups.get(session);
    if (current !== undefined) {
      const group = await chrome.tabGroups.get(current).catch(() => null);
      if (group?.windowId === windowId) {
        await chrome.tabs.group({ tabIds: [tabId], groupId: current });
        return;
      }
    }
    const titles = new Set((await chrome.tabGroups.query({ windowId })).map((g) => g.title));
    let title = "ZenPie";
    for (let i = 2; titles.has(title); i++) title = "ZenPie " + i;
    const id = await chrome.tabs.group({ tabIds: [tabId], createProperties: { windowId } });
    await chrome.tabGroups.update(id, { title, color: "blue" });
    groups.set(session, id);
    await saveSessions();
  } catch {
    // 浏览器不支持分组时，归属检查仍然生效。
  }
}

export async function open(session, url, front) {
  await loaded;
  if (!allowed(url)) throw fault("PAGE_BLOCKED", "此地址不能在自动化标签中打开。");
  const win = await chrome.windows.getLastFocused({ windowTypes: ["normal"] }).catch(() => null);
  active();
  const tab =
    win && !win.incognito
      ? await chrome.tabs.create({ url, active: !!front, windowId: win.id })
      : (await chrome.windows.create({ url, focused: !!front, incognito: false })).tabs[0];
  await adopt(session, tab);
  return tab;
}

export async function tabFor(session, args) {
  await loaded;
  const named = tabArg(args.tab);
  const id = named ?? sessions.get(session);
  const tab = id === undefined ? null : await chrome.tabs.get(id).catch(() => null);
  if (!tab && named !== null) throw fault("BAD_ARGS", "标签已关闭，请先调用 tabs。");
  if (!tab) return (await open(session, "about:blank", false)).id;
  const url = tab.pendingUrl || tab.url;
  if (tab.incognito || !allowed(url)) throw fault("PAGE_BLOCKED", "无法操作隐私窗口或受保护的页面。");
  if (ours(tab, session)) {
    sessions.set(session, id);
    await saveSessions();
    return id;
  }
  if (heldByOther(session, id)) throw fault("UNACTIONABLE", "该标签正在由另一个会话使用。");
  const key = session + "/" + id;
  const previous = copies.get(key);
  const existing =
    previous && owners.get(previous) === session && (await chrome.tabs.get(previous).catch(() => null));
  if (existing && !existing.incognito && allowed(existing.pendingUrl || existing.url)) {
    sessions.set(session, previous);
    await saveSessions();
    return previous;
  }
  const { id: copyId } = await open(session, url, false);
  copies.set(key, copyId);
  await saveSessions();
  for (const end = Date.now() + 20000; Date.now() < end; await sleep(150)) {
    const copy = await chrome.tabs.get(copyId);
    if (copy.status === "complete" && !copy.pendingUrl) {
      if (!allowed(copy.url)) throw fault("PAGE_BLOCKED", "无法操作重定向后的页面。");
      said.set(session, "已在后台标签 t" + copyId + " 打开 t" + id + " 的地址。后续操作只影响副本。");
      return copyId;
    }
  }
  throw fault("WAIT_TIMEOUT", "后台副本仍在加载，请稍后再查看页面。");
}
