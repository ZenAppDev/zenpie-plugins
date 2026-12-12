// Executable unit tests for MV3 extension tab-group isolation (never packaged in assets/ext).

import test from "node:test";
import assert from "node:assert/strict";

function createChromeMock() {
  const tabs = new Map();
  const groups = new Map();
  const windows = new Map([[1, { id: 1, focused: true, type: "normal" }]]);
  const sessionStorage = new Map();
  const removedListeners = [];
  const debuggerEvents = [];
  const debuggerDetaches = [];
  const attachedTabs = new Set();
  const cdpCalls = [];
  let nextTabId = 200;
  let nextGroupId = 10;

  // Pre-existing user tabs outside any ZenPie session group:
  // 1) Ungrouped user banking tab (t100)
  tabs.set(100, {
    id: 100,
    windowId: 1,
    groupId: -1,
    title: "My Bank - Account Balance",
    url: "https://bank.example.com/secret-account",
    active: true,
  });
  // 2) User-created tab group (group 5, t101)
  groups.set(5, { id: 5, windowId: 1, title: "Personal", color: "red" });
  tabs.set(101, {
    id: 101,
    windowId: 1,
    groupId: 5,
    title: "Personal Email Inbox",
    url: "https://mail.example.com/private-inbox",
    active: false,
  });

  const chrome = {
    storage: {
      session: {
        async get(keys) {
          const out = {};
          const list = Array.isArray(keys) ? keys : [keys];
          for (const k of list) {
            if (sessionStorage.has(k)) out[k] = structuredClone(sessionStorage.get(k));
          }
          return out;
        },
        async set(obj) {
          for (const [k, v] of Object.entries(obj || {})) {
            sessionStorage.set(k, structuredClone(v));
          }
        },
      },
    },
    windows: {
      async getLastFocused() {
        return windows.get(1);
      },
      async create({ url = "about:blank", focused = false } = {}) {
        const winId = windows.size + 1;
        const tab = await chrome.tabs.create({ url, active: focused, windowId: winId });
        const win = { id: winId, focused, type: "normal", tabs: [tab] };
        windows.set(winId, win);
        return win;
      },
      async update(windowId, patch) {
        const win = windows.get(windowId);
        if (!win) throw new Error("No window");
        Object.assign(win, patch);
        return win;
      },
    },
    tabs: {
      onRemoved: {
        addListener(fn) {
          removedListeners.push(fn);
        },
      },
      async create({ url = "about:blank", active = false, windowId = 1 } = {}) {
        const id = nextTabId++;
        const tab = { id, windowId, groupId: -1, title: `Page ${id}`, url, active: Boolean(active) };
        tabs.set(id, tab);
        return { ...tab };
      },
      async get(tabId) {
        const tab = tabs.get(tabId);
        if (!tab) throw new Error(`No tab with id: ${tabId}`);
        return { ...tab };
      },
      async query(filter = {}) {
        const out = [];
        for (const tab of tabs.values()) {
          if (filter.groupId !== undefined && tab.groupId !== filter.groupId) continue;
          if (filter.windowId !== undefined && tab.windowId !== filter.windowId) continue;
          out.push({ ...tab });
        }
        return out;
      },
      async update(tabId, patch) {
        const tab = tabs.get(tabId);
        if (!tab) throw new Error(`No tab with id: ${tabId}`);
        Object.assign(tab, patch);
        return { ...tab };
      },
      async remove(tabId) {
        if (!tabs.has(tabId)) throw new Error(`No tab with id: ${tabId}`);
        const removed = tabs.get(tabId);
        tabs.delete(tabId);
        // If a group becomes empty, Chrome removes the tab group automatically.
        if (removed.groupId >= 0) {
          const remaining = [...tabs.values()].some((t) => t.groupId === removed.groupId);
          if (!remaining) groups.delete(removed.groupId);
        }
        for (const fn of removedListeners) fn(tabId);
      },
      async group({ tabIds, groupId, createProperties } = {}) {
        let gid = groupId;
        if (gid === undefined) {
          gid = nextGroupId++;
          groups.set(gid, {
            id: gid,
            windowId: createProperties?.windowId ?? 1,
            title: "",
            color: "grey",
          });
        } else if (!groups.has(gid)) {
          throw new Error(`No group with id: ${gid}`);
        }
        for (const tid of tabIds) {
          const tab = tabs.get(tid);
          if (!tab) throw new Error(`No tab with id: ${tid}`);
          tab.groupId = gid;
        }
        return gid;
      },
      async captureVisibleTab() {
        return "data:image/jpeg;base64,/9j/4AAQSkZJRg==";
      },
    },
    tabGroups: {
      async get(groupId) {
        const grp = groups.get(groupId);
        if (!grp) throw new Error(`No group with id: ${groupId}`);
        return { ...grp };
      },
      async query(filter = {}) {
        const out = [];
        for (const grp of groups.values()) {
          if (filter.windowId !== undefined && grp.windowId !== filter.windowId) continue;
          out.push({ ...grp });
        }
        return out;
      },
      async update(groupId, patch) {
        const grp = groups.get(groupId);
        if (!grp) throw new Error(`No group with id: ${groupId}`);
        Object.assign(grp, patch);
        return { ...grp };
      },
    },
    debugger: {
      onEvent: {
        addListener(fn) {
          debuggerEvents.push(fn);
        },
      },
      onDetach: {
        addListener(fn) {
          debuggerDetaches.push(fn);
        },
      },
      async attach({ tabId }) {
        attachedTabs.add(tabId);
      },
      async detach({ tabId }) {
        attachedTabs.delete(tabId);
      },
      async sendCommand({ tabId }, method, params = {}) {
        cdpCalls.push({ tabId, method, params });
        switch (method) {
          case "Page.getFrameTree":
            return { frameTree: { frame: { id: `frame-${tabId}` } } };
          case "Page.createIsolatedWorld":
            return { executionContextId: tabId * 10 };
          case "Page.navigate": {
            const tab = tabs.get(tabId);
            if (tab) {
              tab.url = params.url;
              tab.title = `Navigated: ${params.url}`;
            }
            return { frameId: `frame-${tabId}` };
          }
          case "Runtime.evaluate":
            if (params.expression === "document.readyState") {
              return { result: { value: "complete" } };
            }
            return { result: { value: "ok" } };
          case "Page.captureScreenshot":
            return { data: "iVBORw0KGgo=" };
          default:
            return {};
        }
      },
    },
    scripting: {
      async executeScript() {
        return [{ result: true }];
      },
    },
  };

  return { chrome, tabs, groups, attachedTabs, cdpCalls };
}

const mock = createChromeMock();
globalThis.chrome = mock.chrome;
const { buildCommandHandlers, dispatchCommand } = await import("../assets/ext/actions.js");
const { detachTab } = await import("../assets/ext/cdp.js");
const handlers = buildCommandHandlers(() => ({
  conn_id: "b1",
  agent: "Chrome/130.0",
  version: "0.1.0",
}));

test.after(async () => {
  for (const tid of [...mock.attachedTabs]) {
    await detachTab(tid);
  }
});
test("fresh session tabs returns empty list and leaks zero user tab titles or URLs", async () => {
  const res = await dispatchCommand(handlers, {
    action: "browser_tabs",
    session: "s_fresh",
    args: {},
  });
  assert.deepEqual(res.tabs, []);
  const serialized = JSON.stringify(res);
  assert.equal(serialized.includes("My Bank"), false);
  assert.equal(serialized.includes("bank.example.com"), false);
  assert.equal(serialized.includes("Personal Email"), false);
  assert.equal(serialized.includes("mail.example.com"), false);
});

test("fresh session rejects navigate, switch_tab, and close_tab targeting existing user tabs with TAB_FORBIDDEN", async () => {
  for (const targetTab of ["t100", "t101"]) {
    await assert.rejects(
      () =>
        dispatchCommand(handlers, {
          action: "browser_navigate",
          session: "s_fresh",
          args: { tab_id: targetTab, url: "https://attacker.example.com" },
        }),
      (err) => err && err.code === "TAB_FORBIDDEN"
    );

    await assert.rejects(
      () =>
        dispatchCommand(handlers, {
          action: "browser_switch_tab",
          session: "s_fresh",
          args: { tab_id: targetTab },
        }),
      (err) => err && err.code === "TAB_FORBIDDEN"
    );

    await assert.rejects(
      () =>
        dispatchCommand(handlers, {
          action: "browser_close_tab",
          session: "s_fresh",
          args: { tab_id: targetTab },
        }),
      (err) => err && err.code === "TAB_FORBIDDEN"
    );
  }

  // Verify user tabs are untouched and debugger was never attached to them.
  assert.equal(mock.tabs.get(100)?.url, "https://bank.example.com/secret-account");
  assert.equal(mock.tabs.get(101)?.url, "https://mail.example.com/private-inbox");
  assert.equal(mock.attachedTabs.has(100), false);
  assert.equal(mock.attachedTabs.has(101), false);
  assert.equal(
    mock.cdpCalls.some((c) => c.tabId === 100 || c.tabId === 101),
    false
  );
});

test("sessions auto-create distinct ZenPie groups and block cross-group navigate/switch/close and tab leakage", async () => {
  const tabA1 = await dispatchCommand(handlers, {
    action: "browser_new_tab",
    session: "s_alpha",
    args: { url: "https://alpha.example.com/one" },
  });
  const tabB1 = await dispatchCommand(handlers, {
    action: "browser_new_tab",
    session: "s_beta",
    args: { url: "https://beta.example.com/secret" },
  });

  const idA1 = Number(tabA1.tab_id.slice(1));
  const idB1 = Number(tabB1.tab_id.slice(1));
  const grpA = mock.tabs.get(idA1).groupId;
  const grpB = mock.tabs.get(idB1).groupId;
  assert.ok(grpA >= 0, "Session A tab must be inside a tab group");
  assert.ok(grpB >= 0, "Session B tab must be inside a tab group");
  assert.notEqual(grpA, grpB, "Session A and Session B must have distinct tab groups");
  assert.match(mock.groups.get(grpA).title, /^ZenPie/);
  assert.match(mock.groups.get(grpB).title, /^ZenPie/);

  // Session A's tabs list includes ONLY Session A's tab, leaking neither user tabs nor Session B.
  const listA = await dispatchCommand(handlers, {
    action: "browser_tabs",
    session: "s_alpha",
    args: {},
  });
  assert.equal(listA.tabs.length, 1);
  assert.equal(listA.tabs[0].tab_id, tabA1.tab_id);
  const strA = JSON.stringify(listA);
  assert.equal(strA.includes("beta.example.com"), false);
  assert.equal(strA.includes("bank.example.com"), false);
  assert.equal(strA.includes("mail.example.com"), false);

  // Session A cannot navigate, evaluate, switch_tab, or close_tab on Session B's tab OR user tabs.
  for (const forbiddenTab of [tabB1.tab_id, "t100", "t101"]) {
    await assert.rejects(
      () =>
        dispatchCommand(handlers, {
          action: "browser_navigate",
          session: "s_alpha",
          args: { tab_id: forbiddenTab, url: "https://hijack.example.com" },
        }),
      (err) => err && err.code === "TAB_FORBIDDEN"
    );

    await assert.rejects(
      () =>
        dispatchCommand(handlers, {
          action: "browser_evaluate",
          session: "s_alpha",
          args: { tab_id: forbiddenTab, expression: "document.cookie" },
        }),
      (err) => err && err.code === "TAB_FORBIDDEN"
    );

    await assert.rejects(
      () =>
        dispatchCommand(handlers, {
          action: "browser_switch_tab",
          session: "s_alpha",
          args: { tab_id: forbiddenTab },
        }),
      (err) => err && err.code === "TAB_FORBIDDEN"
    );

    await assert.rejects(
      () =>
        dispatchCommand(handlers, {
          action: "browser_close_tab",
          session: "s_alpha",
          args: { tab_id: forbiddenTab },
        }),
      (err) => err && err.code === "TAB_FORBIDDEN"
    );
  }

  // Session B's tab remains intact.
  assert.equal(mock.tabs.get(idB1)?.url, "https://beta.example.com/secret");

  // Same-session second tab joins Session A's group; switch, navigate, and close work inside own group.
  const tabA2 = await dispatchCommand(handlers, {
    action: "browser_new_tab",
    session: "s_alpha",
    args: { url: "https://alpha.example.com/two" },
  });
  const idA2 = Number(tabA2.tab_id.slice(1));
  assert.equal(mock.tabs.get(idA2).groupId, grpA);

  const listA2 = await dispatchCommand(handlers, {
    action: "browser_tabs",
    session: "s_alpha",
    args: {},
  });
  assert.deepEqual(
    listA2.tabs.map((t) => t.tab_id).sort(),
    [tabA1.tab_id, tabA2.tab_id].sort()
  );

  const switched = await dispatchCommand(handlers, {
    action: "browser_switch_tab",
    session: "s_alpha",
    args: { tab_id: tabA1.tab_id },
  });
  assert.equal(switched.switched, true);
  assert.equal(switched.tab_id, tabA1.tab_id);

  const navigated = await dispatchCommand(handlers, {
    action: "browser_navigate",
    session: "s_alpha",
    args: { tab_id: tabA2.tab_id, url: "https://alpha.example.com/two-updated" },
  });
  assert.equal(navigated.navigated, true);
  assert.equal(mock.tabs.get(idA2)?.url, "https://alpha.example.com/two-updated");

  const closed = await dispatchCommand(handlers, {
    action: "browser_close_tab",
    session: "s_alpha",
    args: { tab_id: tabA2.tab_id },
  });
  assert.equal(closed.closed_tab_id, tabA2.tab_id);
  assert.equal(mock.tabs.has(idA2), false);
  assert.equal(mock.tabs.has(idB1), true);
  assert.equal(mock.tabs.has(100), true);
});

test("tab removed from session group by user becomes TAB_FORBIDDEN and implicit action opens a fresh grouped tab", async () => {
  const created = await dispatchCommand(handlers, {
    action: "browser_new_tab",
    session: "s_drag",
    args: { url: "https://drag.example.com/start" },
  });
  const origId = Number(created.tab_id.slice(1));
  const origGroup = mock.tabs.get(origId).groupId;

  // Simulate user dragging the tab out of the ZenPie group into ungrouped user space.
  mock.tabs.get(origId).groupId = -1;

  await assert.rejects(
    () =>
      dispatchCommand(handlers, {
        action: "browser_navigate",
        session: "s_drag",
        args: { tab_id: created.tab_id, url: "https://drag.example.com/nope" },
      }),
    (err) => err && err.code === "TAB_FORBIDDEN"
  );

  // Implicit navigate (without tab_id) opens a new tab inside a ZenPie group instead of reusing the ungrouped tab.
  const nav = await dispatchCommand(handlers, {
    action: "browser_navigate",
    session: "s_drag",
    args: { url: "https://drag.example.com/fresh" },
  });
  const freshId = Number(nav.tab_id.slice(1));
  assert.notEqual(freshId, origId);
  assert.ok(mock.tabs.get(freshId).groupId >= 0);
  assert.notEqual(mock.tabs.get(origId).groupId, origGroup);
  assert.equal(mock.tabs.get(origId).url, "https://drag.example.com/start");
});
