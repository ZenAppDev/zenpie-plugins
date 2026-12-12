// Isolated per-session Chrome tab groups and all 27 ZenPie browser command handlers.

import {
  attachTab,
  detachTab,
  execScripting,
  fault,
  forgetTab,
  releaseAllTabs,
  sendCdp,
  settleTab,
  sleep,
  waitPageLoad,
} from "./cdp.js";
import { dispatchKeyChord, modifierBitmask } from "./keys.js";
import { resolveRefBox, resolveRefObject, takeSnapshot } from "./snapshot.js";

const GROUP_COLORS = ["blue", "cyan", "green", "purple", "orange", "pink", "grey"];
const sessions = new Map(); // session -> active tabId
const sessionGroups = new Map(); // session -> tabGroupId
const recordingSessions = new Set();
let sessionsLoaded = false;

async function ensureSessionsLoaded() {
  if (sessionsLoaded) return;
  sessionsLoaded = true;
  try {
    const data = await chrome.storage.session.get(["zp_sessions", "zp_groups"]);
    for (const [k, v] of Object.entries(data.zp_sessions || {})) sessions.set(k, Number(v));
    for (const [k, v] of Object.entries(data.zp_groups || {})) sessionGroups.set(k, Number(v));
  } catch {}
}

function persistSessions() {
  chrome.storage.session
    .set({
      zp_sessions: Object.fromEntries(sessions),
      zp_groups: Object.fromEntries(sessionGroups),
    })
    .catch(() => {});
}

chrome.tabs.onRemoved.addListener((tabId) => {
  forgetTab(tabId);
  for (const [k, v] of sessions) {
    if (v === tabId) sessions.delete(k);
  }
  persistSessions();
});

function parseTabId(raw) {
  if (raw === undefined || raw === null || raw === "") return null;
  const m = /^t?(\d+)$/i.exec(String(raw).trim());
  if (!m) throw fault("BAD_ARGS", `Invalid tab_id "${raw}". Expected t123 or integer.`);
  return Number(m[1]);
}

async function requireOwnedTab(session, tabId) {
  const myGroupId = sessionGroups.get(session);
  if (myGroupId === undefined || myGroupId < 0) {
    throw fault(
      "TAB_FORBIDDEN",
      `Tab t${tabId} is outside this session's ZenPie tab group. Create a tab with new_tab first.`
    );
  }
  const tab = await chrome.tabs.get(tabId).catch(() => null);
  if (!tab) {
    throw fault("TAB_NOT_FOUND", `Tab t${tabId} does not exist.`);
  }
  if (tab.groupId !== myGroupId) {
    throw fault(
      "TAB_FORBIDDEN",
      `Tab t${tabId} does not belong to this session's ZenPie tab group.`
    );
  }
  return tab;
}

async function assignToSessionGroup(session, tabId, windowId) {
  const existingGroupId = sessionGroups.get(session);
  if (existingGroupId !== undefined && existingGroupId >= 0) {
    const grp = await chrome.tabGroups.get(existingGroupId).catch(() => null);
    if (grp && grp.windowId === windowId) {
      await chrome.tabs.group({ tabIds: [tabId], groupId: grp.id });
      return grp.id;
    }
  }
  const windowGroups = await chrome.tabGroups.query({ windowId }).catch(() => []);
  const existingTitles = new Set(windowGroups.map((g) => g.title || ""));
  let title = "ZenPie";
  let colorIndex = 0;
  for (let n = 1; n <= 64; n++) {
    const candidate = n === 1 ? "ZenPie" : `ZenPie ${n}`;
    if (!existingTitles.has(candidate)) {
      title = candidate;
      colorIndex = n - 1;
      break;
    }
  }
  const gid = await chrome.tabs.group({ tabIds: [tabId], createProperties: { windowId } });
  if (gid === undefined || gid < 0) {
    throw fault("TAB_GROUP_FAILED", "Failed to assign tab to an isolated ZenPie tab group.");
  }
  const color = GROUP_COLORS[colorIndex % GROUP_COLORS.length];
  await chrome.tabGroups.update(gid, { title, color }).catch(() => {});
  sessionGroups.set(session, gid);
  persistSessions();
  return gid;
}

async function openSessionTab(session, url = "about:blank", active = false) {
  const win = await chrome.windows.getLastFocused({ windowTypes: ["normal"] }).catch(() => null);
  let tab;
  if (win) {
    tab = await chrome.tabs.create({ url, active: Boolean(active), windowId: win.id });
  } else {
    const createdWin = await chrome.windows.create({ url, focused: Boolean(active) });
    tab = createdWin.tabs[0];
  }
  await assignToSessionGroup(session, tab.id, tab.windowId);
  sessions.set(session, tab.id);
  persistSessions();
  return tab;
}

async function resolveSessionTab(session, args = {}) {
  await ensureSessionsLoaded();
  const explicit = parseTabId(args.tab_id ?? args.tab);
  if (explicit !== null) {
    await requireOwnedTab(session, explicit);
    sessions.set(session, explicit);
    persistSessions();
    return explicit;
  }
  const myGroupId = sessionGroups.get(session);
  const current = sessions.get(session);
  if (current !== undefined && myGroupId !== undefined && myGroupId >= 0) {
    const tab = await chrome.tabs.get(current).catch(() => null);
    if (tab && tab.groupId === myGroupId) return current;
    sessions.delete(session);
    persistSessions();
  }
  const tab = await openSessionTab(session, "about:blank", false);
  return tab.id;
}

async function captureViewportFrame(tabId) {
  try {
    const res = await sendCdp(tabId, "Page.captureScreenshot", {
      format: "jpeg",
      quality: 72,
    });
    if (res?.data) return res.data;
  } catch {}
  try {
    const tab = await chrome.tabs.get(tabId);
    const dataUrl = await chrome.tabs.captureVisibleTab(tab.windowId, { format: "jpeg", quality: 72 });
    const comma = dataUrl.indexOf(",");
    return comma >= 0 ? dataUrl.slice(comma + 1) : dataUrl;
  } catch {
    return null;
  }
}

async function tabMeta(tabId) {
  const tab = await chrome.tabs.get(tabId).catch(() => null);
  return {
    tab_id: `t${tabId}`,
    url: tab?.url || "",
    title: tab?.title || "",
  };
}

async function clickAt(st, x, y, { button = "left", clickCount = 1, modifiers = [] } = {}) {
  const mask = modifierBitmask(modifiers);
  st.mouse = { x, y };
  await sendCdp(st.tabId, "Input.dispatchMouseEvent", {
    type: "mouseMoved",
    x,
    y,
    modifiers: mask,
  });
  for (let i = 1; i <= clickCount; i++) {
    await sendCdp(st.tabId, "Input.dispatchMouseEvent", {
      type: "mousePressed",
      x,
      y,
      button,
      clickCount: i,
      modifiers: mask,
    });
    await sendCdp(st.tabId, "Input.dispatchMouseEvent", {
      type: "mouseReleased",
      x,
      y,
      button,
      clickCount: i,
      modifiers: mask,
    });
  }
}

const MUTATING_COMMANDS = new Set([
  "browser_navigate", "browser_back", "browser_forward", "browser_reload",
  "browser_click", "browser_fill", "browser_type", "browser_press",
  "browser_hover", "browser_select", "browser_scroll", "browser_drag",
  "browser_evaluate", "browser_new_tab", "browser_switch_tab", "browser_resize",
]);

export function buildCommandHandlers(getConnInfo) {
  return {
    async browser_browsers(session) {
      await ensureSessionsLoaded();
      const myGroupId = sessionGroups.get(session);
      const tabs =
        myGroupId !== undefined && myGroupId >= 0
          ? (await chrome.tabs.query({ groupId: myGroupId })).filter((t) => t.groupId === myGroupId)
          : [];
      return {
        ...getConnInfo(),
        tabs_count: tabs.length,
      };
    },

    async browser_use_browser() {
      return { ok: true, ...getConnInfo() };
    },

    async browser_navigate(session, args) {
      const url = String(args.url || "").trim();
      if (!url) throw fault("BAD_ARGS", "url is required");
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      await sendCdp(tabId, "Page.navigate", { url });
      await waitPageLoad(st, 25000);
      await settleTab(st, 2000, 350);
      return { ...(await tabMeta(tabId)), navigated: true };
    },

    async browser_back(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      const hist = await sendCdp(tabId, "Page.getNavigationHistory");
      if (hist.currentIndex > 0) {
        await sendCdp(tabId, "Page.navigateToHistoryEntry", {
          entryId: hist.entries[hist.currentIndex - 1].id,
        });
        await waitPageLoad(st, 15000);
        await settleTab(st, 1500, 300);
      }
      return { ...(await tabMeta(tabId)), ok: true };
    },

    async browser_forward(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      const hist = await sendCdp(tabId, "Page.getNavigationHistory");
      if (hist.currentIndex + 1 < hist.entries.length) {
        await sendCdp(tabId, "Page.navigateToHistoryEntry", {
          entryId: hist.entries[hist.currentIndex + 1].id,
        });
        await waitPageLoad(st, 15000);
        await settleTab(st, 1500, 300);
      }
      return { ...(await tabMeta(tabId)), ok: true };
    },

    async browser_reload(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      await sendCdp(tabId, "Page.reload", { ignoreCache: Boolean(args.ignore_cache) });
      await waitPageLoad(st, 25000);
      await settleTab(st, 1500, 300);
      return { ...(await tabMeta(tabId)), reloaded: true };
    },

    async browser_snapshot(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      return takeSnapshot(st, args);
    },

    async browser_screenshot(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      const params = { format: "png" };
      if (args.ref) {
        const box = await resolveRefBox(st, args.ref);
        params.clip = { x: box.x, y: box.y, width: box.width, height: box.height, scale: 1 };
      } else if (args.full_page || args.fullPage) {
        const metrics = await sendCdp(tabId, "Page.getLayoutMetrics").catch(() => null);
        const content = metrics?.cssContentSize || metrics?.contentSize;
        if (content && content.width > 0 && content.height > 0) {
          params.clip = {
            x: 0,
            y: 0,
            width: Math.min(content.width, 4096),
            height: Math.min(content.height, 8192),
            scale: 1,
          };
          params.captureBeyondViewport = true;
        }
      }
      let b64 = null;
      let mime = "image/png";
      try {
        const shot = await sendCdp(tabId, "Page.captureScreenshot", params);
        b64 = shot?.data || null;
      } catch {
        const tab = await chrome.tabs.get(tabId);
        const dataUrl = await chrome.tabs.captureVisibleTab(tab.windowId, { format: "png" });
        b64 = dataUrl.slice(dataUrl.indexOf(",") + 1);
      }
      if (!b64) throw fault("SCREENSHOT_FAILED", "Failed to capture screenshot");
      return { ...(await tabMeta(tabId)), image_b64: b64, mime_type: mime };
    },

    async browser_click(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      let x;
      let y;
      if (args.ref) {
        const box = await resolveRefBox(st, args.ref);
        x = box.cx;
        y = box.cy;
      } else if (typeof args.x === "number" && typeof args.y === "number") {
        x = args.x;
        y = args.y;
      } else {
        throw fault("BAD_ARGS", "click requires ref or numeric x and y");
      }
      const clickCount = args.double ? 2 : Number(args.click_count || 1);
      await clickAt(st, x, y, {
        button: args.button || "left",
        clickCount: Math.max(1, Math.min(3, clickCount)),
        modifiers: args.modifiers || [],
      });
      await settleTab(st, 2000, 350);
      return { ...(await tabMeta(tabId)), clicked: { x: Math.round(x), y: Math.round(y), ref: args.ref || null } };
    },

    async browser_fill(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      const value = String(args.value ?? args.text ?? "");
      const { objectId } = await resolveRefObject(st, args.ref);
      await sendCdp(st.tabId, "Runtime.callFunctionOn", {
        objectId,
        arguments: [{ value }],
        functionDeclaration: `function(val) {
          this.scrollIntoView({ block: "center", inline: "center" });
          this.focus();
          if ("value" in this) {
            const proto = Object.getPrototypeOf(this);
            const desc = Object.getOwnPropertyDescriptor(proto, "value") || Object.getOwnPropertyDescriptor(this, "value");
            if (desc && desc.set) desc.set.call(this, val);
            else this.value = val;
          } else if (this.isContentEditable) {
            this.textContent = val;
          }
          this.dispatchEvent(new Event("input", { bubbles: true }));
          this.dispatchEvent(new Event("change", { bubbles: true }));
        }`,
      });
      await settleTab(st, 1200, 250);
      return { ...(await tabMeta(tabId)), filled: args.ref, length: value.length };
    },

    async browser_type(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      const text = String(args.text ?? "");
      if (args.ref) {
        const box = await resolveRefBox(st, args.ref);
        await clickAt(st, box.cx, box.cy);
      }
      if (args.clear) {
        const mod = navigator.platform.toLowerCase().includes("mac") ? "Meta" : "Control";
        await dispatchKeyChord(sendCdp, tabId, `${mod}+a`);
        await dispatchKeyChord(sendCdp, tabId, "Backspace");
      }
      if (args.slowly || Number(args.delay_ms || 0) > 0) {
        const delay = Math.max(10, Math.min(200, Number(args.delay_ms || 35)));
        for (const ch of text) {
          await sendCdp(tabId, "Input.insertText", { text: ch });
          await sleep(delay);
        }
      } else if (text.length > 0) {
        await sendCdp(tabId, "Input.insertText", { text });
      }
      if (args.submit) {
        await dispatchKeyChord(sendCdp, tabId, "Enter");
      }
      await settleTab(st, 1500, 300);
      return { ...(await tabMeta(tabId)), typed_chars: text.length, submitted: Boolean(args.submit) };
    },

    async browser_press(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      if (args.ref) {
        const box = await resolveRefBox(st, args.ref);
        await clickAt(st, box.cx, box.cy);
      }
      await dispatchKeyChord(sendCdp, tabId, args.key, args.modifiers || []);
      await settleTab(st, 1500, 300);
      return { ...(await tabMeta(tabId)), pressed: args.key };
    },

    async browser_hover(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      let x;
      let y;
      if (args.ref) {
        const box = await resolveRefBox(st, args.ref);
        x = box.cx;
        y = box.cy;
      } else if (typeof args.x === "number" && typeof args.y === "number") {
        x = args.x;
        y = args.y;
      } else {
        throw fault("BAD_ARGS", "hover requires ref or numeric x and y");
      }
      st.mouse = { x, y };
      await sendCdp(tabId, "Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
      await settleTab(st, 1000, 200);
      return { ...(await tabMeta(tabId)), hovered: { x: Math.round(x), y: Math.round(y) } };
    },

    async browser_select(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      const wanted = Array.isArray(args.values)
        ? args.values.map(String)
        : args.value !== undefined
          ? [String(args.value)]
          : [];
      const { objectId } = await resolveRefObject(st, args.ref);
      const res = await sendCdp(tabId, "Runtime.callFunctionOn", {
        objectId,
        arguments: [{ value: wanted }],
        returnByValue: true,
        functionDeclaration: `function(targets) {
          if (this.tagName !== "SELECT") throw new Error("Element is not a <select>");
          const set = new Set(targets);
          const chosen = [];
          for (const opt of this.options) {
            const match = set.has(opt.value) || set.has(opt.text.trim());
            opt.selected = match;
            if (match) chosen.push(opt.value);
          }
          this.dispatchEvent(new Event("input", { bubbles: true }));
          this.dispatchEvent(new Event("change", { bubbles: true }));
          return chosen;
        }`,
      });
      await settleTab(st, 1200, 250);
      return { ...(await tabMeta(tabId)), selected: res?.result?.value || [] };
    },

    async browser_scroll(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      if (args.ref && !args.direction) {
        await resolveRefBox(st, args.ref);
        return { ...(await tabMeta(tabId)), scrolled_into_view: args.ref };
      }
      const amount = Math.max(10, Math.min(10000, Number(args.amount || 500)));
      const dir = String(args.direction || "down");
      const dx = dir === "right" ? amount : dir === "left" ? -amount : Number(args.delta_x || 0);
      const dy = dir === "down" ? amount : dir === "up" ? -amount : Number(args.delta_y || 0);
      let x = st.mouse.x || 200;
      let y = st.mouse.y || 200;
      if (args.ref) {
        const box = await resolveRefBox(st, args.ref);
        x = box.cx;
        y = box.cy;
      }
      await sendCdp(tabId, "Input.dispatchMouseEvent", {
        type: "mouseWheel",
        x,
        y,
        deltaX: dx,
        deltaY: dy,
      });
      await settleTab(st, 1000, 200);
      return { ...(await tabMeta(tabId)), direction: dir, delta_x: dx, delta_y: dy };
    },

    async browser_drag(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      let fromX;
      let fromY;
      let toX;
      let toY;
      if (args.from && args.to) {
        const a = await resolveRefBox(st, args.from);
        const b = await resolveRefBox(st, args.to);
        fromX = a.cx;
        fromY = a.cy;
        toX = b.cx;
        toY = b.cy;
      } else if (
        typeof args.from_x === "number" &&
        typeof args.from_y === "number" &&
        typeof args.to_x === "number" &&
        typeof args.to_y === "number"
      ) {
        fromX = args.from_x;
        fromY = args.from_y;
        toX = args.to_x;
        toY = args.to_y;
      } else {
        throw fault("BAD_ARGS", "drag requires from/to refs or numeric coordinates");
      }
      await sendCdp(tabId, "Input.dispatchMouseEvent", { type: "mouseMoved", x: fromX, y: fromY });
      await sendCdp(tabId, "Input.dispatchMouseEvent", {
        type: "mousePressed",
        x: fromX,
        y: fromY,
        button: "left",
        clickCount: 1,
      });
      const steps = 8;
      for (let i = 1; i <= steps; i++) {
        const nx = fromX + ((toX - fromX) * i) / steps;
        const ny = fromY + ((toY - fromY) * i) / steps;
        await sendCdp(tabId, "Input.dispatchMouseEvent", {
          type: "mouseMoved",
          x: nx,
          y: ny,
          button: "left",
          buttons: 1,
        });
        await sleep(20);
      }
      await sendCdp(tabId, "Input.dispatchMouseEvent", {
        type: "mouseReleased",
        x: toX,
        y: toY,
        button: "left",
        clickCount: 1,
      });
      await settleTab(st, 1500, 300);
      return { ...(await tabMeta(tabId)), dragged: true };
    },

    async browser_evaluate(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const expr = String(args.expression || args.script || "").trim();
      if (!expr) throw fault("BAD_ARGS", "expression is required");
      const st = await attachTab(tabId);
      let value;
      if (args.ref) {
        const { objectId } = await resolveRefObject(st, args.ref);
        const fnDecl = expr.trim().startsWith("function") || expr.includes("=>")
          ? `function() { return (${expr})(this); }`
          : `function() { return (function(el) { return ${expr}; })(this); }`;
        const res = await sendCdp(tabId, "Runtime.callFunctionOn", {
          objectId,
          functionDeclaration: fnDecl,
          returnByValue: true,
          awaitPromise: true,
        });
        if (res.exceptionDetails) {
          throw fault("SCRIPT_ERROR", res.exceptionDetails.exception?.description || res.exceptionDetails.text || "Script error");
        }
        value = res.result ? res.result.value : null;
      } else {
        const res = await sendCdp(tabId, "Runtime.evaluate", {
          expression: expr,
          returnByValue: true,
          awaitPromise: true,
        });
        if (res.exceptionDetails) {
          throw fault("SCRIPT_ERROR", res.exceptionDetails.exception?.description || res.exceptionDetails.text || "Script error");
        }
        value = res.result ? res.result.value : null;
      }
      return { ...(await tabMeta(tabId)), value: value === undefined ? null : value };
    },

    async browser_wait(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      const timeoutMs = Math.max(100, Math.min(60000, Number(args.timeout_ms || (args.timeout ? Number(args.timeout) * 1000 : 10000))));
      if (args.seconds !== undefined || args.ms !== undefined) {
        const waitMs = Math.max(
          0,
          Math.min(60000, args.ms !== undefined ? Number(args.ms) : Number(args.seconds) * 1000)
        );
        await sleep(waitMs);
        return { ...(await tabMeta(tabId)), waited_ms: Math.round(waitMs) };
      }

      const deadline = Date.now() + timeoutMs;
      const wantText = args.text ? String(args.text) : "";
      const wantGone = args.text_gone || args.textGone ? String(args.text_gone || args.textGone) : "";
      const wantSelector = args.selector ? String(args.selector) : "";
      const wantUrl = args.url ? String(args.url) : "";
      const wantLoad = args.load_state ? String(args.load_state) : "";

      while (Date.now() < deadline) {
        let ok = true;
        if (wantUrl) {
          const tab = await chrome.tabs.get(tabId).catch(() => null);
          if (!tab || !(tab.url || "").includes(wantUrl)) ok = false;
        }
        if (ok && (wantText || wantGone || wantSelector || wantLoad)) {
          const check = await execScripting(
            tabId,
            (txt, gone, sel, load) => {
              const body = (document.body && document.body.innerText) || "";
              if (txt && !body.includes(txt)) return false;
              if (gone && body.includes(gone)) return false;
              if (sel && !document.querySelector(sel)) return false;
              if (load && document.readyState !== load && !(load === "interactive" && document.readyState === "complete")) {
                return false;
              }
              return true;
            },
            [wantText, wantGone, wantSelector, wantLoad]
          ).catch(() => false);
          if (!check) ok = false;
        }
        if (ok) return { ...(await tabMeta(tabId)), matched: true };
        await sleep(200);
      }
      throw fault("WAIT_TIMEOUT", `Condition not met within ${timeoutMs}ms`);
    },

    async browser_tabs(session) {
      await ensureSessionsLoaded();
      const myTabId = sessions.get(session);
      const myGroupId = sessionGroups.get(session);
      if (myGroupId === undefined || myGroupId < 0) {
        return { tabs: [] };
      }
      const grp = await chrome.tabGroups.get(myGroupId).catch(() => null);
      if (!grp) {
        sessionGroups.delete(session);
        sessions.delete(session);
        persistSessions();
        return { tabs: [] };
      }
      const groupTitle = grp.title || "";
      const scoped = await chrome.tabs.query({ groupId: myGroupId });
      const items = scoped
        .filter((tab) => tab.groupId === myGroupId)
        .map((tab) => ({
          tab_id: `t${tab.id}`,
          window_id: tab.windowId,
          title: tab.title || "",
          url: tab.url || tab.pendingUrl || "",
          active: Boolean(tab.active),
          selected_for_session: tab.id === myTabId,
          in_session_group: true,
          group: groupTitle,
        }));
      return { tabs: items };
    },

    async browser_new_tab(session, args) {
      await ensureSessionsLoaded();
      const url = String(args.url || "about:blank").trim() || "about:blank";
      const active = Boolean(args.active ?? args.front ?? false);
      const tab = await openSessionTab(session, url, active);
      if (url !== "about:blank") {
        const st = await attachTab(tab.id);
        await waitPageLoad(st, 20000);
        await settleTab(st, 1500, 300);
      }
      return { ...(await tabMeta(tab.id)), created: true };
    },

    async browser_switch_tab(session, args) {
      await ensureSessionsLoaded();
      const tabId = parseTabId(args.tab_id ?? args.tab);
      if (tabId === null) throw fault("BAD_ARGS", "tab_id is required");
      await requireOwnedTab(session, tabId);
      sessions.set(session, tabId);
      persistSessions();
      if (args.focus) {
        await chrome.tabs.update(tabId, { active: true }).catch(() => {});
      }
      return { ...(await tabMeta(tabId)), switched: true };
    },

    async browser_close_tab(session, args) {
      await ensureSessionsLoaded();
      const explicit = parseTabId(args.tab_id ?? args.tab);
      const tabId = explicit !== null ? explicit : sessions.get(session);
      if (tabId === undefined || tabId === null) {
        throw fault("BAD_ARGS", "No tab_id specified and session has no active tab.");
      }
      await requireOwnedTab(session, tabId);
      await detachTab(tabId);
      await chrome.tabs.remove(tabId);
      forgetTab(tabId);
      if (sessions.get(session) === tabId) sessions.delete(session);
      persistSessions();
      return { closed_tab_id: `t${tabId}` };
    },

    async browser_resize(session, args) {
      const width = Math.round(Number(args.width));
      const height = Math.round(Number(args.height));
      if (!Number.isFinite(width) || !Number.isFinite(height) || width < 200 || height < 200) {
        throw fault("BAD_ARGS", "width and height must be >= 200");
      }
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      const tab = await chrome.tabs.get(tabId);
      await chrome.windows.update(tab.windowId, { width, height }).catch(() => {});
      await sendCdp(tabId, "Emulation.setDeviceMetricsOverride", {
        width,
        height,
        deviceScaleFactor: 1,
        mobile: false,
      }).catch(() => {});
      await settleTab(st, 600, 150);
      return { ...(await tabMeta(tabId)), width, height };
    },

    async browser_console(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId, { enableConsole: true });
      const level = String(args.level || "all").toLowerCase();
      const limit = Math.max(1, Math.min(500, Number(args.limit || 100)));
      let entries = st.consoleLogs;
      if (level !== "all") {
        entries = entries.filter((e) => (level === "errors" ? e.level === "error" : e.level === level));
      }
      const sliced = entries.slice(-limit);
      if (args.clear) st.consoleLogs = [];
      return { ...(await tabMeta(tabId)), count: sliced.length, messages: sliced };
    },

    async browser_network(session, args) {
      const tabId = await resolveSessionTab(session, args);
      const st = await attachTab(tabId);
      const statusMin = args.status_min !== undefined ? Number(args.status_min) : null;
      const filter = String(args.url_contains || args.filter || "").toLowerCase();
      const failedOnly = Boolean(args.failed_only);
      const limit = Math.max(1, Math.min(500, Number(args.limit || 100)));
      let entries = st.networkLogs;
      if (statusMin !== null && Number.isFinite(statusMin)) {
        entries = entries.filter((e) => e.status !== null && e.status >= statusMin);
      }
      if (filter) {
        entries = entries.filter((e) => e.url.toLowerCase().includes(filter));
      }
      if (failedOnly) {
        entries = entries.filter((e) => e.failed || (e.status !== null && e.status >= 400));
      }
      const sliced = entries.slice(-limit);
      if (args.clear) {
        st.networkLogs = [];
        st.networkMap.clear();
      }
      return { ...(await tabMeta(tabId)), count: sliced.length, requests: sliced };
    },

    async browser_record_start(session, args) {
      await ensureSessionsLoaded();
      recordingSessions.add(session);
      const out = { recording: true };
      const myGroupId = sessionGroups.get(session);
      const current = sessions.get(session);
      if (current !== undefined && myGroupId !== undefined && myGroupId >= 0 && args.capture_initial !== false) {
        const tab = await chrome.tabs.get(current).catch(() => null);
        if (tab && tab.groupId === myGroupId) {
          await attachTab(current).catch(() => {});
          const frame = await captureViewportFrame(current);
          if (frame) out.recording_frame_b64 = frame;
        }
      }
      return out;
    },

    async browser_record_stop(session) {
      recordingSessions.delete(session);
      return { recording: false };
    },
  };
}

let activeCalls = 0;

export async function dispatchCommand(handlers, payload) {
  const action = String(payload?.action || payload?.tool || "").trim();
  const session = String(payload?.session || "default").trim() || "default";
  const args = payload?.args && typeof payload.args === "object" ? payload.args : {};
  const handler = handlers[action];
  if (!handler) {
    throw fault("UNSUPPORTED_ACTION", `Unknown browser extension command: ${action}`);
  }
  activeCalls++;
  try {
    const result = await handler(session, args);
    const wantsFrame = Boolean(args.capture_frame) || recordingSessions.has(session);
    if (wantsFrame && MUTATING_COMMANDS.has(action) && result && !result.recording_frame_b64) {
      const tabId = sessions.get(session);
      if (tabId !== undefined) {
        const frame = await captureViewportFrame(tabId);
        if (frame) result.recording_frame_b64 = frame;
      }
    }
    return result;
  } finally {
    if (--activeCalls === 0) releaseAllTabs();
  }
}
