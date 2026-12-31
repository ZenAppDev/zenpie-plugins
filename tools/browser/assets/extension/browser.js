import { snapshot } from "./accessibility.js";
import { capture } from "./capture.js";
import { active, connectPage, fault, sleep } from "./debugger.js";
import { evaluate, visibleText } from "./elements.js";
import { interact } from "./interact.js";
import {
  adopt,
  allowed,
  heldByOther,
  loadSessions,
  open,
  ours,
  said,
  sessions,
  tabArg,
  tabFor,
  withScheme,
} from "./sessions.js";

const result = (text) => ({ content: [{ type: "text", text }] });
const navigations = new Set(["navigate", "reload", "back", "forward"]);

async function list(session) {
  const current = sessions.get(session);
  const lines = ["标签列表（* 为当前标签）"];
  for (const tab of await chrome.tabs.query({})) {
    const url = tab.pendingUrl || tab.url;
    if (!allowed(url) || tab.incognito || heldByOther(session, tab.id)) continue;
    const mark = tab.id === current ? "*" : "-";
    lines.push(mark + " t" + tab.id + (ours(tab, session) ? " " : " [用户标签] ") + tab.title + " — " + url);
  }
  return result(lines.join("\n"));
}

async function close(session, { tab }) {
  const id = tabArg(tab) ?? sessions.get(session);
  if (!id || !ours({ id }, session)) throw fault("UNACTIONABLE", "只能关闭当前会话创建的标签。");
  active();
  await chrome.tabs.remove(id);
  return result("已关闭 t" + id + "。");
}

async function loaded(page) {
  const deadline = Date.now() + 20000;
  do {
    const tab = await chrome.tabs.get(page.tabId);
    if (tab.status === "complete" && !tab.pendingUrl) {
      if (!allowed(tab.url)) throw fault("PAGE_BLOCKED", "无法操作浏览器保护的页面。");
      const { frameTree } = await page.command("Page.getFrameTree");
      const status = page.refusals.get(frameTree.frame.loaderId);
      if (status) throw fault("SITE_REFUSED", "网站返回 HTTP " + status + "，请检查访问权限或稍后再试。");
      return;
    }
    await sleep(100);
  } while (Date.now() < deadline);
  throw fault("WAIT_TIMEOUT", "页面 20 秒内没有加载完成，请重新确认当前页面。");
}

async function navigate(page, name, url) {
  if (name === "navigate" || name === "tab_new") {
    const response = await page.command("Page.navigate", { url: withScheme(url) });
    if (response.errorText) throw fault("NAVIGATION_FAILED", "网页无法打开。" + response.errorText);
  } else if (name === "reload") {
    await page.command("Page.reload");
  } else {
    const { currentIndex, entries } = await page.command("Page.getNavigationHistory");
    const entry = entries[currentIndex + (name === "back" ? -1 : 1)];
    if (!entry || !allowed(entry.url)) throw fault("UNACTIONABLE", "该方向没有可访问的历史记录。");
    await page.command("Page.navigateToHistoryEntry", { entryId: entry.id });
  }
  await sleep(100);
  await loaded(page);
}

async function waitFor(page, { seconds, url, text, textGone, timeout = 10 }) {
  if (seconds === undefined && !url && !text && !textGone) throw fault("BAD_ARGS", "缺少等待条件。");
  const start = Date.now();
  if (seconds) await sleep(seconds * 1000);
  if (!url && !text && !textGone) return;
  const end = Math.min(start + 50000, Date.now() + timeout * 1000);
  for (;;) {
    const matchesUrl = !url || (await chrome.tabs.get(page.tabId)).url.includes(url);
    if (matchesUrl) {
      const content = text || textGone ? await visibleText(page, 1000000) : "";
      if ((!text || content.includes(text)) && (!textGone || !content.includes(textGone))) return;
    }
    if (end <= Date.now()) break;
    await sleep(Math.min(150, end - Date.now()));
  }
  throw fault("WAIT_TIMEOUT", "在指定时间内未满足全部等待条件。");
}

// 在后台触发新页面时，openerTabId 可能指向用户的前台标签。只采信本次操作的真实导航来源。
async function input(session, page, name, args) {
  let created;
  const notice = (event) => {
    if (event.sourceTabId === page.tabId && event.tabId !== page.tabId) created ??= event.tabId;
  };
  chrome.webNavigation.onCreatedNavigationTarget.addListener(notice);
  try {
    await interact(page, name, args);
    await sleep(130);
  } finally {
    chrome.webNavigation.onCreatedNavigationTarget.removeListener(notice);
  }
  if (created !== undefined) {
    const tab = await chrome.tabs.get(created).catch(() => null);
    if (tab && !tab.incognito && allowed(tab.pendingUrl || tab.url) && !heldByOther(session, tab.id)) {
      await adopt(session, tab);
      page = await connectPage(tab.id);
    }
  }
  await loaded(page);
  return page;
}

export async function execute(session, name, args) {
  await loadSessions();
  active();
  if (name === "tabs") return list(session);
  if (name === "tab_close") return close(session, args);
  if (name === "tab_new" || name === "navigate") {
    if (args.url !== undefined) withScheme(args.url);
  }
  const tabId =
    name === "tab_new" ? (await open(session, "about:blank", args.front)).id : await tabFor(session, args);
  const message = said.get(session);
  said.delete(session);
  let page = await connectPage(tabId);
  if (name === "dialog") return result(await page.answer(args));
  if (name === "console") return result(page.console(args));
  if (name === "evaluate") return result(await evaluate(page, args));
  if (name === "text") return result(await visibleText(page, args.maxChars));
  if (name === "screenshot") return { content: [await capture(page, args)] };
  if (navigations.has(name) || (name === "tab_new" && args.url !== undefined))
    await navigate(page, name, args.url);
  else if (name === "wait") await waitFor(page, args);
  else if (!["tab_new", "tab_select", "snapshot"].includes(name))
    page = await input(session, page, name, args);

  const body = await snapshot(page, name === "snapshot" ? args : {});
  return result(message ? message + "\n" + body : body);
}
