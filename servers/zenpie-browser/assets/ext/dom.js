import { fault, send } from "./cdp.js";
import * as human from "./human.js";

const BUTTONS = { left: "left", right: "right", middle: "middle" };
const MODS = { Alt: 1, Control: 2, Ctrl: 2, Meta: 4, Command: 4, Cmd: 4, Shift: 8 };

export async function reveal(t, sid) {
  for (let n = 0; sid && n < 8; n++) {
    const f = t.frameOf.get(sid);
    if (!f) return;
    try {
      const { backendNodeId } = await send(t.tabId, "DOM.getFrameOwner", { frameId: f.frame }, f.parent);
      await send(t.tabId, "DOM.scrollIntoViewIfNeeded", { backendNodeId }, f.parent);
    } catch {}
    sid = f.parent;
  }
}

export async function offset(t, sid) {
  let x = 0;
  let y = 0;
  for (let n = 0; sid && n < 8; n++) {
    const f = t.frameOf.get(sid);
    if (!f) throw fault("STALE_REF", "the frame that element was in has gone");
    const { backendNodeId } = await send(t.tabId, "DOM.getFrameOwner", { frameId: f.frame }, f.parent);
    const { model } = await send(t.tabId, "DOM.getBoxModel", { backendNodeId }, f.parent);
    x += model.content[0];
    y += model.content[1];
    sid = f.parent;
  }
  return { x, y };
}

export async function point(t, el) {
  if (el.sid) await reveal(t, el.sid);
  await send(t.tabId, "DOM.scrollIntoViewIfNeeded", { backendNodeId: el.backend }, el.sid).catch(() => {});
  const off = await offset(t, el.sid);
  let quads;
  try {
    quads = (await send(t.tabId, "DOM.getContentQuads", { backendNodeId: el.backend }, el.sid)).quads;
  } catch {
    quads = [];
  }
  if (!quads.length) {
    throw fault("UNACTIONABLE", `${el.ref} (${el.role} "${el.name}") has no box on the page (hidden or collapsed): open what holds it first, or take a snapshot`);
  }
  const q = quads[0];
  const xs = [q[0], q[2], q[4], q[6]];
  const ys = [q[1], q[3], q[5], q[7]];
  const x0 = Math.min(...xs);
  const x1 = Math.max(...xs);
  const y0 = Math.min(...ys);
  const y1 = Math.max(...ys);
  const a = human.aim(x0, y0, x1, y1);
  const tries = [
    [(a.x - x0) / (x1 - x0 || 1), (a.y - y0) / (y1 - y0 || 1)],
    [0.5, 0.5],
    [0.3, 0.5],
    [0.7, 0.5],
    [0.5, 0.3],
    [0.5, 0.7],
    [0.2, 0.2],
    [0.8, 0.8],
  ];
  let cover = "";
  for (const [fx, fy] of tries) {
    const x = x0 + (x1 - x0) * fx;
    const y = y0 + (y1 - y0) * fy;
    const r = await send(
      t.tabId,
      "Runtime.callFunctionOn",
      {
        objectId: el.objectId,
        functionDeclaration: `function(x, y) {
        const doc = this.ownerDocument;
        if (!doc) return "";
        const e = doc.elementFromPoint(x, y);
        if (!e) return "outside";
        const hosts = new Set();
        let cur = this;
        while (cur) {
          hosts.add(cur);
          const root = cur.getRootNode ? cur.getRootNode() : null;
          if (root && root instanceof ShadowRoot && root.host) cur = root.host;
          else break;
        }
        if (e === this || this.contains(e) || hosts.has(e)) {
          let r = e;
          while (r && r !== this) {
            if (r.shadowRoot) {
              const d = r.shadowRoot.elementFromPoint(x, y);
              if (!d || d === r) break;
              r = d;
              if (r === this || this.contains(r)) return "";
            } else if (hosts.has(r)) {
              const myRoot = this.getRootNode ? this.getRootNode() : null;
              if (myRoot && typeof myRoot.elementFromPoint === "function") {
                const d = myRoot.elementFromPoint(x, y);
                if (!d || d === this || this.contains(d)) return "";
              }
              return "";
            } else {
              break;
            }
          }
          return "";
        }
        let r = e;
        while (r && r.shadowRoot && r !== this) {
          const d = r.shadowRoot.elementFromPoint(x, y);
          if (!d || d === r) break;
          r = d;
          if (r === this || this.contains(r) || hosts.has(r)) return "";
        }
        if (e.contains && e.contains(this) && getComputedStyle(e).pointerEvents !== "none" && e.tagName === "LABEL") return "";
        const s = (e.innerText || e.getAttribute("aria-label") || "").trim().replace(/\\s+/g, " ").slice(0, 60);
        return "<" + e.tagName.toLowerCase() + (e.id ? "#" + e.id : "") + (e.className && typeof e.className === "string" ? "." + e.className.trim().split(/\\s+/).slice(0, 2).join(".") : "") + ">" + (s ? " \\"" + s + "\\"" : "");
      }`,
        arguments: [{ value: x }, { value: y }],
        returnByValue: true,
      },
      el.sid,
    ).catch(() => ({ result: { value: "" } }));
    const v = r.result.value;
    if (!v) return { x: x + off.x, y: y + off.y };
    if (v !== "outside") cover = v;
  }
  if (cover) {
    throw fault("UNACTIONABLE", `${el.ref} (${el.role} "${el.name}") is covered by ${cover}: close or move what covers it (a dialog, a cookie banner, a menu) and try again`);
  }
  throw fault("UNACTIONABLE", `${el.ref} (${el.role} "${el.name}") is outside the window: scroll to it (browser_scroll) and try again`);
}

export async function mouse(t, x, y, opts = {}) {
  const modifiers = (opts.modifiers || []).reduce((a, m) => a | (MODS[m] || 0), 0);
  await human.click(t, x, y, { button: BUTTONS[opts.button] || "left", double: Boolean(opts.double), modifiers });
}

export async function call(t, el, fn, args = []) {
  const r = await send(
    t.tabId,
    "Runtime.callFunctionOn",
    {
      objectId: el.objectId,
      functionDeclaration: fn,
      arguments: args.map((value) => ({ value })),
      returnByValue: true,
      awaitPromise: true,
    },
    el.sid,
  );
  if (r.exceptionDetails) {
    throw new Error((r.exceptionDetails.exception && r.exceptionDetails.exception.description) || r.exceptionDetails.text);
  }
  return r.result.value;
}

export async function opensATab(t, el) {
  return await call(
    t,
    el,
    `function () {
    const a = this.closest && this.closest("a[href], area[href]");
    const to = a && (a.getAttribute("target") || (document.querySelector("base[target]") || {}).target || "").toLowerCase();
    return !!to && !["_self", "_parent", "_top"].includes(to) && !/^(javascript|mailto|tel):/i.test(a.getAttribute("href"));
  }`,
  ).catch(() => false);
}
