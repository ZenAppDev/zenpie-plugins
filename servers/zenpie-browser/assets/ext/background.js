import {
  attach,
  fault,
  hold,
  read,
  release,
  releaseObjectGroup,
  send,
  serializeTab,
  settle,
  sleep,
  state,
  waitLoad,
  watch,
  watchConsole,
} from "./cdp.js";
import { call, mouse, offset, opensATab, point, reveal } from "./dom.js";
import { startRelay } from "./relay.js";
import { find, take } from "./snapshot.js";
import { press as keyPress } from "./keys.js";
import * as human from "./human.js";
import { group, heldByOther, loadSessions, open, ours, said, saveSessions, sessions, tabArg, tabFor } from "./tabs.js";

const ACT_SNAPSHOT_MAX = 30000;
const EVAL_TIMEOUT_MS = 30000;
const TYPE_WAIT_MS = 40000;
const TYPING_WAIT_MS = 60000;

const text = (s) => ({ type: "text", text: s });
const fail = (s) => ({ content: [text(s)], isError: true });

const AFTER = {
  STALE_REF: "Take a snapshot and use a ref from it.",
  AMBIGUOUS: "Take a snapshot and pick one.",
  UNACTIONABLE: "The same call fails the same way until the page changes.",
  BAD_ARGS: "Fix the arguments; the call did nothing.",
  WAIT_TIMEOUT: "The page may still be working: wait again, or take a snapshot to see where it is.",
  SITE_REFUSED: "The site turned the browser away. Don't try again at once: tell the user, who may need to sign in or wait.",
  LOAD_FAILED: "The address didn't load: check it, or the user's connection.",
  PAGE_BLOCKED: "Nothing works in this tab until that changes: use another tab.",
  SCREENSHOT_FAILED: "Go on without the picture: take a snapshot to read the page.",
  OUTCOME_UNKNOWN: "It may or may not have happened: take a snapshot to see before doing it again, since a form or a purchase could go twice.",
};
const GONE = /Execution context was destroyed|Cannot find context|Inspected target navigated or closed|Target closed|No node with given id|Could not find node|Node with given id does not belong/i;

function failure(e) {
  const m = String((e && e.message) || e);
  const code = (e && e.code) || (GONE.test(m) ? "STALE_REF" : "");
  if (!code) return fail(m);
  const after = AFTER[code] || "";
  return fail(`${code}: ${m}${after && !m.includes(after) ? "\n" + after : ""}`);
}

async function run(m) {
  try {
    const tool = TOOLS[m.tool];
    if (!tool) {
      return fail(`ZenPie Browser extension has no tool ${m.tool}: update it (zenpie-browser refreshes it on connect; reload it in chrome://extensions)`);
    }
    const session = m.session || "default";
    said.delete(session);
    const r = await tool(session, m.args || {});
    const note = said.get(session);
    if (note) {
      said.delete(session);
      const first = r.content && r.content.find((c) => c.type === "text");
      if (first) first.text = note + "\n\n" + first.text;
      else (r.content = r.content || []).unshift(text(note));
    }
    return r;
  } catch (e) {
    return failure(e);
  }
}

function stopped(t) {
  if (!t.stoppedByUser) return;
  t.stoppedByUser = false;
  t.typingFailed = null;
  throw fault("USER_STOPPED", "the user stopped ZenPie Browser in this tab (Cancel on Chrome's bar): ask them before going on. The next call attaches to it again.");
}

async function withReady(session, args, fn) {
  const tabId = await tabFor(session, args);
  const t = state(tabId);
  return serializeTab(t, async () => {
    if (t.typing) {
      await Promise.race([t.typing, sleep(TYPING_WAIT_MS)]);
      if (t.typing) {
        throw fault("BUSY", `still typing in this tab, about ${Math.max(1, Math.ceil((t.typingEnds - Date.now()) / 1000))}s more: call again then`);
      }
    }
    stopped(t);
    if (t.typingFailed) {
      const why = t.typingFailed;
      t.typingFailed = null;
      throw fault("TYPING_FAILED", `the typing the last browser_type went on with stopped: ${why}. Take a snapshot to see what went in.`);
    }
    t.by = session;
    await attach(tabId);
    try {
      return await fn(t);
    } finally {
      releaseObjectGroup(t, "zenpie-act");
    }
  });
}

async function head(t) {
  const tab = await chrome.tabs.get(t.tabId).catch(() => null);
  return tab ? `Tab t${t.tabId}: ${tab.title || "(untitled)"} — ${tab.url}` : `Tab t${t.tabId}`;
}

async function page(t, max = ACT_SNAPSHOT_MAX, opts = {}) {
  const s = await take(t, { maxChars: max, ...opts });
  return `${await head(t)}\n${s.count} refs\n\n${s.text || "(the page shows nothing)"}`;
}

function notices(t) {
  const out = [];
  if (t.answered) {
    out.push(`A ${t.answered.type} dialog ("${t.answered.message}") was ${t.answered.accept ? "accepted" : "dismissed"} as asked.`);
    t.answered = null;
  }
  if (t.dialog) {
    out.push(`A ${t.dialog.type} dialog is open: "${t.dialog.message}". Answer it with browser_dialog before anything else.`);
  }
  return out;
}

const dialogOpen = (t) => fail("DIALOG_OPEN: " + notices(t).join("\n"));

const PRESSES = new Set(["button", "link", "clickable", "menuitem", "tab", "treeitem", "PopUpButton", "DisclosureTriangle"]);

async function look(t, el) {
  const tab = await chrome.tabs.get(t.tabId).catch(() => null);
  const scroll = await read(t, "scrollX + ',' + scrollY").catch(() => null);
  const doc = [await watch(t)];
  if (el && (el.sid || el.frame)) doc.push(await watch(t, el.frame, el.sid));
  return { url: tab && tab.url, scroll, reqs: t.reqs, doc: doc.map((d) => (d ? d[0] : null)) };
}

async function act(t, what, fn, el = null, press = false) {
  if (t.dialog) return dialogOpen(t);
  const all = await chrome.tabs.query({});
  const before = new Set(all.map((x) => x.id));
  const mine = all.find((x) => x.id === t.tabId);
  const shown = mine && all.find((x) => x.active && x.windowId === mine.windowId);
  const behind = shown && shown.id !== t.tabId ? shown : null;
  const was = press ? await look(t, el) : null;
  const focused = await chrome.windows.getLastFocused({ windowTypes: ["normal"] }).catch(() => null);

  await human.pace(t);
  if (t.dialog) return dialogOpen(t);
  t.sentInput = false;
  let opened = null;
  const onCreated = (tab) => {
    if (before.has(tab.id) || tab.openerTabId !== t.tabId) return;
    if (!opened) opened = tab;
    if (behind) {
      chrome.tabs.update(behind.id, { active: true }).catch(() => {});
    }
    if (focused && tab.windowId !== focused.id && focused.focused) {
      chrome.windows.update(focused.id, { focused: true }).catch(() => {});
    }
  };
  chrome.tabs.onCreated.addListener(onCreated);

  let saidOut;
  try {
    const signal = { aborted: false };
    t.inputSignal = signal;
    let waiter = null;
    const dialogRace = new Promise((resolve, reject) => {
      if (t.dialog) {
        signal.aborted = true;
        resolve("");
        return;
      }
      waiter = {
        onDialog: () => {
          signal.aborted = true;
          resolve("");
        },
        onDetach: () => {
          signal.aborted = true;
          reject(
            t.stoppedByUser
              ? fault(
                  "USER_STOPPED",
                  "the user stopped ZenPie Browser in this tab (Cancel on Chrome's bar): ask them before going on. The next call attaches to it again.",
                )
              : fault("PAGE_BLOCKED", "debugger detached during action"),
          );
        },
      };
      t.dialogWaiters.push(waiter);
    });
    try {
      const p = fn();
      p.catch(() => {});
      dialogRace.catch(() => {});
      saidOut = await Promise.race([p, dialogRace]);
    } catch (e) {
      if (t.sentInput && !e.code) {
        throw fault("OUTCOME_UNKNOWN", `${what.replace(/\.$/, "")} was under way when the page changed (${String((e && e.message) || e).slice(0, 200)})`);
      }
      throw e;
    } finally {
      if (!t.typing) signal.aborted = true;
      if (t.inputSignal === signal) t.inputSignal = null;
      if (waiter) {
        const idx = t.dialogWaiters.indexOf(waiter);
        if (idx !== -1) t.dialogWaiters.splice(idx, 1);
      }
      human.done(t);
    }

    if (!t.dialog) await settle(t, 2500, 400, el ? [el] : []);
  } finally {
    chrome.tabs.onCreated.removeListener(onCreated);
  }

  const out = [];
  if (saidOut) out.push(saidOut);
  else out.push(what);
  out.push(...notices(t));
  if (t.dialog) return { content: [text(out.join("\n"))] };

  if (opened && opened.openerTabId === t.tabId) {
    if (behind) await chrome.tabs.update(behind.id, { active: true }).catch(() => {});
    if (t.by) await group(t.by, opened.id, opened.windowId).catch(() => {});
    if (t.by) {
      sessions.set(t.by, opened.id);
      saveSessions();
    }
    const nt = state(opened.id);
    nt.activeCalls++;
    try {
      await attach(opened.id);
      await waitLoad(nt, 15000);
      if (!nt.dialog) await settle(nt);
      out.push(`It opened a new tab, t${opened.id}; calls now go to it (browser_tabs select to go back).`);
      out.push(...notices(nt));
      if (!nt.dialog) out.push("", await page(nt));
      return { content: [text(out.join("\n"))] };
    } finally {
      nt.activeCalls--;
      if (nt.activeCalls === 0 && !nt.typing) release(nt.tabId);
    }
  }

  if (was && !opened && !t.answered) {
    const now = await look(t, el);
    const same =
      now.url === was.url &&
      now.scroll === was.scroll &&
      now.reqs === was.reqs &&
      now.doc.every((d, i) => d !== null && was.doc[i] !== null && d === was.doc[i]);
    if (same) {
      out.push(
        "NO_EFFECT: nothing on the page changed after it: no new content, no request, no new address. It may not have worked, or it acts out of sight (a copy to the clipboard). Check with a screenshot before trying again, and never press a send, buy or post button a second time to see.",
      );
    }
  }
  out.push("", await page(t));
  return { content: [text(out.join("\n"))] };
}

function need(args, ...names) {
  for (const n of names) {
    if (args[n] === undefined || args[n] === null || args[n] === "") throw fault("BAD_ARGS", `${n} is needed`);
  }
}

function withScheme(u) {
  u = String(u).trim();
  if (/^[a-z][a-z0-9+.-]*:/i.test(u)) return u;
  if (/^(localhost|127\.|\[::1\])/i.test(u)) return "http://" + u;
  return "https://" + u;
}

const TOOLS = {
  async browser_tabs(session, args) {
    await loadSessions();
    const action = args.action || "list";
    if (action === "new") {
      const tab = await open(session, args.url ? withScheme(args.url) : "about:blank", args.front === true);
      const t = state(tab.id);
      return serializeTab(t, async () => {
        await attach(tab.id);
        if (args.url) {
          await waitLoad(t);
          if (!t.dialog) await settle(t);
        }
        if (t.dialog) {
          return { content: [text([`Opened t${tab.id}; calls now go to it.`, ...notices(t)].join("\n"))] };
        }
        return { content: [text(`Opened t${tab.id}; calls now go to it.\n\n` + (args.url ? await page(t) : await head(t)))] };
      });
    }
    if (action === "select") {
      need(args, "tab");
      return withReady(session, { tab: args.tab }, async (t) => {
        if (t.dialog) {
          return { content: [text([`Calls now go to t${t.tabId}.`, ...notices(t)].join("\n"))] };
        }
        return { content: [text(`Calls now go to t${t.tabId}.\n\n` + (await page(t)))] };
      });
    }
    if (action === "close") {
      const id = args.tab ? tabArg(args.tab) : sessions.get(session);
      if (id === undefined || id === null) throw fault("BAD_ARGS", "tab is needed");
      const tab = await chrome.tabs.get(id).catch(() => {
        throw fault("BAD_ARGS", `there is no tab t${id} now`);
      });
      if (!(await ours(tab))) {
        throw fault("UNACTIONABLE", `t${id} is the user's own tab: agents close only their own (in a ZenPie group); ask the user to close it`);
      }
      await chrome.tabs.remove(id);
      return { content: [text(`Closed t${id}.`)] };
    }
    const all = await chrome.tabs.query({});
    const mine = sessions.get(session);
    const titles = new Map((await chrome.tabGroups.query({}).catch(() => [])).map((g) => [g.id, g.title]));
    const lines = all.map(
      (x) =>
        `${x.id === mine ? "*" : heldByOther(session, x.id) ? "~" : x.active ? "+" : " "} t${x.id}${titles.get(x.groupId) ? ` [${titles.get(x.groupId)}]` : ""} ${x.title ? JSON.stringify(x.title.slice(0, 100)) : ""} ${x.url ? x.url.slice(0, 200) : ""}`,
    );
    return {
      content: [
        text(`${all.length} tabs (* is the one calls go to, ~ one another agent works in: leave it to them, + a window's shown tab):\n` + lines.join("\n")),
      ],
    };
  },

  browser_navigate(session, args) {
    return withReady(session, args, async (t) => {
      if (t.dialog) return dialogOpen(t);
      const go = args.go || (["back", "forward", "reload"].includes(args.url) ? args.url : "");
      let saidMsg;
      if (go === "reload") {
        await send(t.tabId, "Page.reload", {});
        saidMsg = "Reloaded.";
      } else if (go === "back" || go === "forward") {
        const h = await send(t.tabId, "Page.getNavigationHistory");
        const e = h.entries[h.currentIndex + (go === "back" ? -1 : 1)];
        if (!e) throw fault("BAD_ARGS", `there is no page to go ${go} to`);
        await send(t.tabId, "Page.navigateToHistoryEntry", { entryId: e.id });
        saidMsg = `Went ${go} to ${e.url}.`;
      } else {
        need(args, "url");
        const url = withScheme(args.url);
        t.loading = true;
        t.docStatus = 0;
        const r = await send(t.tabId, "Page.navigate", { url });
        if (r.errorText) {
          t.loading = false;
          throw fault("LOAD_FAILED", `${url} didn't load: ${r.errorText}`);
        }
        saidMsg = `Opened ${url}.`;
      }
      const loaded = await waitLoad(t);
      if (!t.dialog) await settle(t);
      if (!loaded && !t.dialog) saidMsg += " (It is still loading after 30s.)";
      if (t.dialog) {
        return { content: [text([saidMsg, ...notices(t)].join("\n"))] };
      }
      const out = [saidMsg, ...notices(t), "", await page(t)].join("\n");
      if (go !== "back" && go !== "forward" && [401, 403, 429, 999].includes(t.docStatus)) {
        return fail(
          `SITE_REFUSED: the site answered ${t.docStatus} (${t.docStatus === 429 ? "too many requests" : t.docStatus === 401 ? "not signed in" : "refused"}).\n${AFTER.SITE_REFUSED}\n\n${out}`,
        );
      }
      return { content: [text(out)] };
    });
  },

  browser_snapshot(session, args) {
    return withReady(session, args, async (t) => {
      if (t.dialog) return dialogOpen(t);
      const s = await take(t, {
        interactive: Boolean(args.interactive),
        ref: args.ref,
        maxChars: Math.min(Number(args.maxChars) || 60000, 200000),
      });
      return { content: [text(`${await head(t)}\n${s.count} refs, ${s.interactive} to act on\n\n${s.text || "(the page shows nothing)"}`)] };
    });
  },

  browser_click(session, args) {
    need(args, "ref");
    return withReady(session, args, async (t) => {
      const el = await find(t, args.ref);
      let how = args;
      if (!args.button && !args.double && !(args.modifiers || []).length && (await opensATab(t, el)) && !(await chrome.tabs.get(t.tabId)).active) {
        how = { ...args, modifiers: [/Mac/.test(navigator.userAgent) ? "Meta" : "Control"] };
      }
      return act(
        t,
        `Clicked ${el.ref} (${el.role} "${el.name}").`,
        async () => {
          const p = await point(t, el);
          await mouse(t, p.x, p.y, how);
        },
        el,
        PRESSES.has(el.role) && !args.button && !args.double,
      );
    });
  },

  browser_hover(session, args) {
    need(args, "ref");
    return withReady(session, args, async (t) => {
      const el = await find(t, args.ref);
      return act(
        t,
        `Hovering over ${el.ref}.`,
        async () => {
          const p = await point(t, el);
          await human.move(t, p.x, p.y);
        },
        el,
      );
    });
  },

  browser_type(session, args) {
    need(args, "ref");
    if (typeof args.text !== "string") throw fault("BAD_ARGS", "text is needed");
    return withReady(session, args, async (t) => {
      const el = await find(t, args.ref);
      return act(
        t,
        `Typed into ${el.ref}${args.submit ? " and pressed Enter" : ""}.`,
        async () => {
          const p = await point(t, el).catch(() => null);
          if (p) await mouse(t, p.x, p.y);
          const kind = await call(
            t,
            el,
            `function(clear) {
          const e = this;
          const edit = (x) => x && (x.isContentEditable || /^(INPUT|TEXTAREA)$/.test(x.tagName));
          let to = edit(e) ? e : (e.querySelector && e.querySelector('input,textarea,[contenteditable=""],[contenteditable="true"]')) || e;
          if (document.activeElement !== to && !(to.contains && to.contains(document.activeElement))) to.focus();
          const a = document.activeElement;
          if (!edit(a) && !(a && a.isContentEditable)) return "";
          let empty;
          if (/^(INPUT|TEXTAREA)$/.test(a.tagName)) {
            empty = !a.value;
            if (clear) a.select(); else { try { const n = a.value.length; a.setSelectionRange(n, n); } catch {} }
          } else {
            empty = !a.textContent.replace(/[\u200b\ufeff\s]/g, "");
            const s = getSelection(), r = document.createRange();
            r.selectNodeContents(a);
            if (!clear) r.collapse(false);
            s.removeAllRanges(); s.addRange(r);
          }
          return (a.tagName === "INPUT" ? "line" : "lines") + (empty ? " empty" : "");
        }`,
            [args.clear !== false],
          );
          if (!kind) throw fault("UNACTIONABLE", `${el.ref} (${el.role} "${el.name}") doesn't take text: click the field itself`);
          if (args.clear !== false && !kind.endsWith("empty")) {
            await sleep(120 + Math.random() * 200);
            await keyPress(t, "Backspace");
            await sleep(150 + Math.random() * 250);
          }
          const progress = {};
          async function typeIn() {
            if (args.text) {
              await human.type(t, args.text, {
                progress,
                newline: kind.startsWith("line ") || kind === "line" ? "" : "Shift+Enter",
                press: (k) => keyPress(t, k),
              });
            }
            if (args.submit) {
              await sleep(250 + Math.random() * 450);
              await keyPress(t, "Enter");
            }
          }
          const job = (async () => {
            const keep = setInterval(() => hold(t.tabId), 10000);
            try {
              await typeIn();
            } finally {
              clearInterval(keep);
            }
          })();
          const finished = await Promise.race([job.then(() => true), sleep(TYPE_WAIT_MS).then(() => false)]);
          if (finished) return "";
          t.typing = job
            .then(
              () => {
                t.typingFailed = null;
              },
              (e) => {
                t.typingFailed = String((e && e.message) || e).slice(0, 200);
              },
            )
            .finally(() => {
              t.typing = null;
              human.done(t);
              if (t.activeCalls === 0) release(t.tabId);
            });
          t.typingEnds = Date.now() + human.typingTime([...args.text].slice(progress.done).join(""));
          return `Typing into ${el.ref}: ${progress.done} of ${progress.of} characters so far. The rest goes in at a person's pace, about ${Math.ceil((t.typingEnds - Date.now()) / 1000)}s more${args.submit ? ", then Enter" : ""}; the next call in this tab waits for it.`;
        },
        el,
      );
    });
  },

  browser_press(session, args) {
    need(args, "key");
    return withReady(session, args, async (t) => {
      let el = null;
      if (args.ref) el = await find(t, args.ref);
      return act(
        t,
        `Pressed ${args.key}.`,
        async () => {
          if (el) await call(t, el, "function(){ if (document.activeElement !== this && !this.contains(document.activeElement)) this.focus() }");
          await keyPress(t, args.key);
        },
        el,
      );
    });
  },

  browser_select(session, args) {
    need(args, "ref");
    const values = Array.isArray(args.values) ? args.values.map(String) : args.value !== undefined ? [String(args.value)] : [];
    if (!values.length) throw fault("BAD_ARGS", "values is needed");
    return withReady(session, args, async (t) => {
      const el = await find(t, args.ref);
      return act(
        t,
        `Chose ${values.map((v) => JSON.stringify(v)).join(", ")} in ${el.ref}.`,
        async () => {
          const why = await call(
            t,
            el,
            `function(values) {
          const s = this.tagName === "SELECT" ? this : this.querySelector && this.querySelector("select");
          if (!s) return "is not a native list: click it, then click the option in the snapshot";
          const opts = [...s.options], picked = [];
          for (const v of values) {
            const l = v.trim().toLowerCase();
            const o = opts.find((o) => o.value === v) || opts.find((o) => o.label.trim().toLowerCase() === l) || opts.find((o) => o.label.toLowerCase().includes(l));
            if (!o) return "has no option " + JSON.stringify(v) + "; it has: " + opts.map((o) => o.label.trim()).slice(0, 60).join(", ");
            picked.push(o);
          }
          if (!s.multiple && picked.length > 1) return "takes one value";
          for (const o of opts) o.selected = picked.includes(o);
          s.dispatchEvent(new Event("input", { bubbles: true }));
          s.dispatchEvent(new Event("change", { bubbles: true }));
          return "";
        }`,
            [values],
          );
          if (why) throw fault(/^takes one/.test(why) ? "BAD_ARGS" : "UNACTIONABLE", `${el.ref} (${el.role} "${el.name}") ${why}`);
        },
        el,
      );
    });
  },

  browser_scroll(session, args) {
    return withReady(session, args, async (t) => {
      const m = await send(t.tabId, "Page.getLayoutMetrics");
      const vw = m.cssVisualViewport || m.layoutViewport;
      let x = vw.clientWidth / 2;
      let y = vw.clientHeight / 2;
      if (args.ref) {
        const el = await find(t, args.ref);
        if (!args.direction) {
          return act(
            t,
            `Scrolled ${el.ref} into view.`,
            async () => {
              if (el.sid) await reveal(t, el.sid);
              await send(t.tabId, "DOM.scrollIntoViewIfNeeded", { backendNodeId: el.backend }, el.sid);
            },
            el,
          );
        }
        const off = await offset(t, el.sid);
        const q = (await send(t.tabId, "DOM.getContentQuads", { backendNodeId: el.backend }, el.sid).catch(() => ({ quads: [] }))).quads[0];
        if (q) {
          x = (q[0] + q[4]) / 2 + off.x;
          y = (q[1] + q[5]) / 2 + off.y;
        }
      }
      const dir = args.direction || "down";
      const amount = Number(args.amount) || Math.round((dir === "left" || dir === "right" ? vw.clientWidth : vw.clientHeight) * 0.8);
      const dx = dir === "left" ? -amount : dir === "right" ? amount : 0;
      const dy = dir === "up" ? -amount : dir === "down" ? amount : 0;
      return act(t, `Scrolled ${dir} ${amount}px.`, async () => {
        await human.wheel(t, x + (Math.random() - 0.5) * 60, y + (Math.random() - 0.5) * 60, dx, dy);
        await sleep(250);
        const [sx, sy, h, ih] = await read(t, "[scrollX, scrollY, document.documentElement.scrollHeight, innerHeight]");
        return `Scrolled ${dir} ${amount}px; the page is at ${Math.round(sy)} of ${Math.max(0, h - ih)}px down${sx ? `, ${Math.round(sx)}px across` : ""}.`;
      });
    });
  },

  browser_drag(session, args) {
    need(args, "from", "to");
    return withReady(session, args, async (t) => {
      const a = await find(t, args.from);
      const b = await find(t, args.to);
      return act(
        t,
        `Dragged ${a.ref} onto ${b.ref}.`,
        async () => {
          const p = await point(t, a);
          const q = await point(t, b);
          await human.drag(t, p, q);
        },
        a,
      );
    });
  },

  browser_upload(session, args) {
    need(args, "ref");
    const files = Array.isArray(args.paths) ? args.paths.map(String) : [];
    if (!files.length) throw fault("BAD_ARGS", "paths is needed: the files' full paths on this computer");
    return withReady(session, args, async (t) => {
      const el = await find(t, args.ref);
      return act(
        t,
        `Chose ${files.length} file${files.length > 1 ? "s" : ""} in ${el.ref}.`,
        async () => {
          const isInput = await call(t, el, 'function(){ return this.tagName === "INPUT" && this.type === "file" }');
          const setFiles = (backendNodeId, sid) =>
            send(t.tabId, "DOM.setFileInputFiles", { files, backendNodeId }, sid).catch((e) => {
              const m = String((e && e.message) || e);
              if (/not allowed|permission|denied/i.test(m)) {
                throw fault(
                  "UNACTIONABLE",
                  'Chrome didn\'t let ZenPie Browser choose files: turn on "Allow access to file URLs" for ZenPie Browser in chrome://extensions',
                );
              }
              throw e;
            });
          if (isInput) return void (await setFiles(el.backend, el.sid));
          const p = await point(t, el);
          await send(t.tabId, "Page.setInterceptFileChooserDialog", { enabled: true });
          if (el.sid) {
            await send(t.tabId, "Page.enable", {}, el.sid).catch(() => {});
            await send(t.tabId, "Page.setInterceptFileChooserDialog", { enabled: true }, el.sid).catch(() => {});
          }
          let chooserTimer = 0;
          try {
            const opened = new Promise((resolveChooser, rejectChooser) => {
              t.chooser = resolveChooser;
              t.chooserReject = rejectChooser;
              chooserTimer = setTimeout(
                () => rejectChooser(fault("UNACTIONABLE", `clicking ${el.ref} opened no file picker: use the file field's ref`)),
                5000,
              );
            });
            opened.catch(() => {});
            await mouse(t, p.x, p.y);
            const c = await opened;
            await setFiles(c.backendNodeId, c.sid || el.sid);
          } finally {
            clearTimeout(chooserTimer);
            t.chooser = null;
            t.chooserReject = null;
            await send(t.tabId, "Page.setInterceptFileChooserDialog", { enabled: false }, undefined, 2000).catch(() => {});
            if (el.sid) {
              await send(t.tabId, "Page.setInterceptFileChooserDialog", { enabled: false }, el.sid, 2000).catch(() => {});
            }
          }
        },
        el,
      );
    });
  },

  browser_wait(session, args) {
    return withReady(session, args, async (t) => {
      const bound = Math.min(Number(args.timeout) || 10, 60) * 1000;
      if (args.seconds) {
        await sleep(Math.min(Number(args.seconds), 60) * 1000);
        if (t.dialog) {
          return { content: [text([`Waited ${args.seconds}s.`, ...notices(t)].join("\n"))] };
        }
        return { content: [text([`Waited ${args.seconds}s.`, ...notices(t), "", await page(t)].join("\n"))] };
      }
      if (!args.text && !args.textGone && !args.url) throw fault("BAD_ARGS", "text, textGone, url or seconds is needed");
      const end = Date.now() + bound;
      for (;;) {
        if (t.dialog) return dialogOpen(t);
        const v = await read(t, "[location.href, document.body ? document.body.innerText : '']", {}, 3000).catch(() => null);
        if (t.dialog) return dialogOpen(t);
        if (v) {
          const [href, body] = v;
          const ok =
            (!args.text || body.includes(args.text)) &&
            (!args.textGone || !body.includes(args.textGone)) &&
            (!args.url || href.includes(args.url));
          if (ok) break;
        }
        if (Date.now() > end) {
          throw fault(
            "WAIT_TIMEOUT",
            `waited ${bound / 1000}s and the page still ${args.text ? `doesn't show "${args.text}"` : args.textGone ? `shows "${args.textGone}"` : `isn't at ${args.url}`}`,
          );
        }
        await sleep(250);
      }
      await settle(t);
      if (t.dialog) {
        return { content: [text(["Done waiting.", ...notices(t)].join("\n"))] };
      }
      return { content: [text(["Done waiting.", "", await page(t)].join("\n"))] };
    });
  },

  browser_screenshot(session, args) {
    return withReady(session, args, async (t) => {
      if (t.dialog) return dialogOpen(t);
      const params = { format: args.png ? "png" : "jpeg", ...(args.png ? {} : { quality: 80 }) };
      if (args.ref || args.fullPage) {
        const dpr = Math.min(2, Math.max(1, Number(await read(t, "window.devicePixelRatio || 1", {}, 2000).catch(() => 1)) || 1));
        if (args.ref) {
          const el = await find(t, args.ref);
          if (el.sid) await reveal(t, el.sid);
          await send(t.tabId, "DOM.scrollIntoViewIfNeeded", { backendNodeId: el.backend }, el.sid).catch(() => {});
          const off = await offset(t, el.sid);
          const { model } = await send(t.tabId, "DOM.getBoxModel", { backendNodeId: el.backend }, el.sid);
          const b = model.border;
          const xs = [b[0], b[2], b[4], b[6]].map((v) => v + off.x);
          const ys = [b[1], b[3], b[5], b[7]].map((v) => v + off.y);
          const lm = await send(t.tabId, "Page.getLayoutMetrics");
          const vv = lm.cssVisualViewport || { pageX: 0, pageY: 0 };
          const x = Math.max(0, Math.min(...xs) + vv.pageX);
          const y = Math.max(0, Math.min(...ys) + vv.pageY);
          const right = Math.max(...xs) + vv.pageX;
          const bottom = Math.max(...ys) + vv.pageY;
          params.clip = {
            x,
            y,
            width: Math.max(1, right - x),
            height: Math.max(1, bottom - y),
            scale: dpr,
          };
          params.captureBeyondViewport = true;
        } else {
          const lm = await send(t.tabId, "Page.getLayoutMetrics");
          const c = lm.cssContentSize || lm.contentSize || { width: 1, height: 1 };
          params.clip = {
            x: 0,
            y: 0,
            width: Math.max(1, Math.ceil(c.width || 0)),
            height: Math.min(Math.max(1, Math.ceil(c.height || 0)), Math.floor(12000 / dpr)),
            scale: dpr,
          };
          params.captureBeyondViewport = true;
        }
      }
      const r = await send(t.tabId, "Page.captureScreenshot", params, undefined, 20000).catch((e) => {
        if (e && e.code === "WAIT_TIMEOUT") return null;
        throw e;
      });
      if (!r) {
        throw fault(
          "SCREENSHOT_FAILED",
          "the tab, behind the one the user is looking at, wasn't drawn in 20s; it is left behind rather than brought in front of the user",
        );
      }
      return { content: [{ type: "image", data: r.data, mimeType: args.png ? "image/png" : "image/jpeg" }, text(await head(t))] };
    });
  },

  browser_evaluate(session, args) {
    need(args, "script");
    return withReady(session, args, async (t) => {
      if (t.dialog) return dialogOpen(t);
      const src = String(args.script).trim();
      const fn = /^(async\b\s*)?(function\b|\([^()]*\)\s*=>|[A-Za-z_$][\w$]*\s*=>)/.test(src);
      let r;
      if (args.ref) {
        const el = await find(t, args.ref);
        try {
          const o = await send(t.tabId, "DOM.resolveNode", { backendNodeId: el.backend, objectGroup: "zenpie-eval" }, el.sid);
          r = await send(
            t.tabId,
            "Runtime.callFunctionOn",
            {
              objectId: o.object.objectId,
              returnByValue: true,
              awaitPromise: true,
              functionDeclaration: fn ? `function() { return (${src})(this); }` : `function() { return (${src}); }`,
            },
            el.sid,
            EVAL_TIMEOUT_MS,
          );
        } finally {
          await send(t.tabId, "Runtime.releaseObjectGroup", { objectGroup: "zenpie-eval" }, el.sid, 2000).catch(() => {});
        }
      } else {
        r = await send(
          t.tabId,
          "Runtime.evaluate",
          {
            expression: fn ? `(${src})()` : src,
            returnByValue: true,
            awaitPromise: true,
            userGesture: true,
          },
          undefined,
          EVAL_TIMEOUT_MS,
        );
      }
      if (r.exceptionDetails) {
        const d = r.exceptionDetails;
        throw fault("SCRIPT_ERROR", "the script threw: " + ((d.exception && d.exception.description) || d.text));
      }
      let out = r.result.value === undefined ? r.result.description || r.result.type : JSON.stringify(r.result.value, null, 1);
      if (out && out.length > 20000) out = out.slice(0, 20000) + "\n… (cut at 20000 characters)";
      return { content: [text([out === undefined ? "undefined" : out, ...notices(t)].join("\n"))] };
    });
  },

  browser_text(session, args) {
    return withReady(session, args, async (t) => {
      if (t.dialog) return dialogOpen(t);
      const max = Math.min(Number(args.maxChars) || 40000, 200000);
      let s = String((await read(t, "document.body ? document.body.innerText : ''")) || "")
        .replace(/\n{3,}/g, "\n\n")
        .trim();
      if (s.length > max) s = s.slice(0, max) + `\n… (cut at ${max} characters of ${s.length})`;
      return { content: [text(`${await head(t)}\n\n${s || "(the page has no text)"}`)] };
    });
  },

  browser_console(session, args) {
    return withReady(session, args, async (t) => {
      if (await watchConsole(t)) {
        await sleep(300);
        if (!t.logs.some((l) => l.level !== "network")) {
          return {
            content: [
              text(
                "ZenPie Browser reads this tab's console from now on (it is off until asked for, since a site can tell it is read). What the page logs next shows here: do what logs it, then call console again." +
                  (t.logs.length
                    ? "\n\n" + t.logs.map((l) => `[${new Date(l.at).toISOString().slice(11, 19)}] ${l.level}: ${l.text}`).join("\n")
                    : ""),
              ),
            ],
          };
        }
      }
      const levels = args.level === "errors" ? ["error", "assert"] : args.level === "network" ? ["network"] : null;
      let logs = t.logs.filter((l) => !levels || levels.includes(l.level));
      const n = Math.min(Number(args.limit) || 50, 300);
      logs = logs.slice(-n);
      if (!logs.length) return { content: [text("Nothing logged since ZenPie Browser started watching this tab.")] };
      return { content: [text(logs.map((l) => `[${new Date(l.at).toISOString().slice(11, 19)}] ${l.level}: ${l.text}`).join("\n"))] };
    });
  },

  async browser_dialog(session, args) {
    const tabId = await tabFor(session, args);
    const t = state(tabId);
    t.activeCalls++;
    try {
      stopped(t);
      await attach(tabId);
      const accept = args.accept !== false;
      if (t.dialog) {
        const d = t.dialog;
        await send(tabId, "Page.handleJavaScriptDialog", {
          accept,
          ...(args.promptText !== undefined ? { promptText: String(args.promptText) } : {}),
        });
        t.dialog = null;
        await settle(t);
        if (t.dialog) {
          return {
            content: [text([`${accept ? "Accepted" : "Dismissed"} the ${d.type} dialog ("${d.message}").`, ...notices(t)].join("\n"))],
          };
        }
        return { content: [text(`${accept ? "Accepted" : "Dismissed"} the ${d.type} dialog ("${d.message}").\n\n` + (await page(t)))] };
      }
      t.answer = { accept, promptText: args.promptText !== undefined ? String(args.promptText) : undefined };
      return { content: [text(`No dialog is open. The next one in t${tabId} will be ${accept ? "accepted" : "dismissed"}.`)] };
    } finally {
      t.activeCalls--;
      if (t.activeCalls === 0 && !t.typing) release(tabId);
    }
  },
};

startRelay(run);
