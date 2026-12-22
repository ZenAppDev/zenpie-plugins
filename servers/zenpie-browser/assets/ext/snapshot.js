import { evaluate, fault, read, releaseObjectGroup, resolve, send } from "./cdp.js";

const INTERACTIVE = new Set([
  "button", "link", "textbox", "searchbox", "checkbox", "radio", "combobox",
  "listbox", "option", "menuitem", "menuitemcheckbox", "menuitemradio", "tab",
  "switch", "slider", "spinbutton", "treeitem", "textarea", "ComboBox",
  "PopUpButton", "MenuListPopup", "DisclosureTriangle", "columnheader",
]);
const TRANSPARENT = new Set([
  "generic", "none", "presentation", "GenericContainer", "Section", "LayoutTable",
  "LayoutTableRow", "LayoutTableCell", "Div", "Span", "Pre", "Abbr", "Ruby",
  "LabelText", "group", "Canvas", "superscript", "subscript", "emphasis", "strong",
  "paragraph", "Paragraph", "time", "mark", "code",
]);
const SKIP = new Set(["InlineTextBox", "LineBreak", "ListMarker"]);
const NAMED_MAX = 200;
const TEXT_MAX = 500;
const STATES = ["checked", "selected", "expanded", "pressed", "disabled", "required", "invalid", "focused", "readonly"];

const CLICKABLE = `(() => {
  const inter = 'a,button,input,select,textarea,summary,label,[role],[contenteditable=""],[contenteditable="true"]';
  const ignoreTag = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'META', 'LINK', 'HEAD', 'BR', 'HR', 'PATH', 'G', 'DEFS', 'USE']);
  const out = [];
  const pointerEls = new WeakSet();
  const MAX_SCAN = 2000;
  const MAX_OUT = 100;
  let scanned = 0;
  const stack = document.body ? [document.body] : [];
  while (stack.length && scanned < MAX_SCAN && out.length < MAX_OUT) {
    const root = stack.pop();
    const children = root.children;
    for (let i = children.length - 1; i >= 0; i--) {
      const el = children[i];
      if (!ignoreTag.has(el.tagName)) stack.push(el);
    }
    if (root.shadowRoot) stack.push(root.shadowRoot);
    if (root === document.body || !(root instanceof Element)) continue;
    scanned++;
    if (root.closest(inter)) continue;
    const cs = getComputedStyle(root);
    const isPointer = cs.cursor === 'pointer';
    if (isPointer) pointerEls.add(root);
    if (!isPointer && !root.hasAttribute('onclick')) continue;
    const p = root.parentElement;
    if (p && p !== document.body && (pointerEls.has(p) || getComputedStyle(p).cursor === 'pointer')) continue;
    const r = root.getBoundingClientRect();
    if (r.width < 4 || r.height < 4 || cs.visibility === 'hidden') continue;
    out.push(root);
  }
  return out;
})()`;

async function clickables(t) {
  const tabId = t.tabId;
  const ids = new Set();
  try {
    const r = await evaluate(t, CLICKABLE, "zenpie-snap");
    if (!r || !r.objectId) return ids;
    const props = await send(tabId, "Runtime.getProperties", { objectId: r.objectId, ownProperties: true });
    await Promise.all(
      props.result
        .filter((p) => /^\d+$/.test(p.name) && p.value && p.value.objectId)
        .map(async (p) => {
          try {
            const d = await send(tabId, "DOM.describeNode", { objectId: p.value.objectId });
            ids.add(d.node.backendNodeId);
          } catch {}
        }),
    );
  } catch {} finally {
    releaseObjectGroup(t, "zenpie-snap");
  }
  return ids;
}

async function frames(t) {
  const out = new Map();
  const done = new Set();
  let left = 30;
  const readFrames = async (sid, depth) => {
    if (depth > 4) return;
    let tree;
    try {
      tree = (await send(t.tabId, "Page.getFrameTree", {}, sid)).frameTree;
    } catch {
      return;
    }
    const kids = [];
    (function walkTree(f) {
      for (const c of f.childFrames || []) {
        kids.push(c.frame);
        walkTree(c);
      }
    })(tree);
    for (const [, v] of t.frameOf) {
      if ((v.parent || undefined) === sid && !kids.some((k) => k.id === v.frame)) kids.push({ id: v.frame });
    }
    await Promise.all(
      kids.map(async (f) => {
        if (done.has(f.id)) return;
        let owner;
        try {
          owner = (await send(t.tabId, "DOM.getFrameOwner", { frameId: f.id }, sid)).backendNodeId;
        } catch {
          return;
        }
        if (done.has(f.id) || left <= 0) return;
        done.add(f.id);
        left--;
        const key = (sid || "") + ":" + owner;
        const own = t.children.get(f.id);
        try {
          if (own) {
            const { nodes } = await send(t.tabId, "Accessibility.getFullAXTree", {}, own);
            out.set(key, { nodes, sid: own, frame: f.id });
            await readFrames(own, depth + 1);
          } else {
            const { nodes } = await send(t.tabId, "Accessibility.getFullAXTree", { frameId: f.id }, sid);
            out.set(key, { nodes, sid, frame: f.id });
          }
        } catch {
          out.set(key, null);
        }
      }),
    );
  };
  await readFrames(undefined, 0);
  return out;
}

const clip = (s, n) => (s.length > n ? s.slice(0, n - 1) + "…" : s);
const val = (v) => (v && v.value !== undefined && v.value !== null ? String(v.value) : "");
const q = (s) => JSON.stringify(s);
const nodeKeyOf = (sid, frame, backend) => (sid || "") + "|" + (frame || "") + "|" + backend;

export async function take(t, opts = {}) {
  const tabId = t.tabId;
  const [{ nodes }, clickable, inner, info] = await Promise.all([
    send(tabId, "Accessibility.getFullAXTree"),
    clickables(t),
    frames(t),
    read(t, "[location.href, document.title]").catch(() => ["", ""]),
  ]);
  const [url, title] = info;
  const doc = url.split("#")[0];
  if (doc !== t.doc) {
    t.doc = doc;
    t.keys = new Map();
    t.refs = new Map();
    t.next = 1;
  }
  const isSubtree = Boolean(opts.ref);
  const existingByNode = new Map();
  if (isSubtree) {
    for (const [existingRef, entry] of t.refs) {
      const nk = nodeKeyOf(entry.sid, entry.frame, entry.backend);
      if (!existingByNode.has(nk)) existingByNode.set(nk, existingRef);
    }
  }
  const refs = new Map();
  const seen = new Map();
  const lines = [];
  let interactive = 0;

  const index = (list) => {
    const m = new Map();
    for (const n of list) m.set(n.nodeId, n);
    return m;
  };

  let sid;
  let frame;
  const refFor = (role, name, backend) => {
    if (isSubtree) {
      const nk = nodeKeyOf(sid, frame, backend);
      const matched = existingByNode.get(nk);
      let ref = matched && !refs.has(matched) ? matched : "";
      let key = ref ? (t.refs.get(ref)?.key || "") : "";
      if (!ref) {
        ref = "e" + t.next++;
      }
      refs.set(ref, { backend, role, name, key, ...(sid ? { sid } : {}), ...(frame ? { frame } : {}) });
      return ref;
    }
    const k = role + "|" + name;
    const nth = seen.get(k) || 0;
    seen.set(k, nth + 1);
    const key = k + "|" + nth;
    let ref = t.keys.get(key);
    if (!ref || refs.has(ref)) {
      ref = "e" + t.next++;
      t.keys.set(key, ref);
    }
    refs.set(ref, { backend, role, name, key, ...(sid ? { sid } : {}), ...(frame ? { frame } : {}) });
    return ref;
  };

  const textOf = (byId, n, depth = 0) => {
    if (!n || depth > 12) return "";
    const r = val(n.role);
    if (r === "StaticText") return val(n.name);
    let s = "";
    for (const c of n.childIds || []) {
      const x = textOf(byId, byId.get(c), depth + 1);
      if (x) s += (s ? " " : "") + x;
      if (s.length > NAMED_MAX) break;
    }
    return s;
  };

  const walk = (byId, n, depth, named) => {
    if (!n || depth > 60) return;
    const role = val(n.role);
    const children = () => {
      for (const c of n.childIds || []) walk(byId, byId.get(c), depth, named);
    };
    if (SKIP.has(role)) return;
    if (n.ignored) {
      for (const c of n.childIds || []) walk(byId, byId.get(c), depth, named);
      return;
    }
    const name = clip(val(n.name).replace(/\s+/g, " ").trim(), NAMED_MAX);
    if (role === "StaticText") {
      const text = name;
      if (!text || (named && named.includes(text))) return;
      if (!opts.interactive) lines.push("  ".repeat(depth) + "- text: " + clip(text, TEXT_MAX));
      return;
    }
    if (role === "RootWebArea" || role === "WebArea") {
      for (const c of n.childIds || []) walk(byId, byId.get(c), depth, named);
      return;
    }
    const backend = n.backendDOMNodeId;
    const isClick = backend && !sid && !frame && clickable.has(backend);
    const at = (sid || "") + ":" + backend;
    const props = {};
    for (const p of n.properties || []) props[p.name] = p.value && p.value.value;
    const acts = INTERACTIVE.has(role) || isClick || (props.focusable && props.editable);
    if (TRANSPARENT.has(role) && !name && !acts) {
      if (backend && inner.has(at)) return inFrame(at, depth);
      return children();
    }
    if (role === "Iframe" || role === "iframe") {
      lines.push("  ".repeat(depth) + "- iframe" + (name ? " " + q(name) : ""));
      if (backend && inner.has(at)) inFrame(at, depth + 1);
      return;
    }
    const shown = isClick && TRANSPARENT.has(role) ? "clickable" : role;
    let label = name;
    if (isClick && !label) label = clip(textOf(byId, n).replace(/\s+/g, " ").trim(), NAMED_MAX);
    let line = "- " + shown + (label ? " " + q(label) : "");
    const states = [];
    for (const s of STATES) {
      const v = props[s];
      if (v === true || v === "true" || (s === "checked" && v === "mixed")) {
        states.push(s === "checked" && v === "mixed" ? "checked=mixed" : s);
      }
    }
    if (props.level && role === "heading") states.unshift("level=" + props.level);
    if (states.length) line += " [" + states.join(", ") + "]";
    if (acts && backend && !props.disabled) {
      line += " [ref=" + refFor(shown, label, backend) + "]";
      interactive++;
    } else if ((role === "image" || role === "img") && backend) {
      line += " [ref=" + refFor(role, label, backend) + "]";
    }
    const v = val(n.value);
    if (v && v !== name) line += ": " + q(clip(v.replace(/\s+/g, " "), TEXT_MAX));
    if (!opts.interactive || line.includes("[ref=") || role === "heading") {
      lines.push("  ".repeat(depth) + line);
    }
    const under = label ? (named ? named + "\n" + label : label) : named;
    for (const c of n.childIds || []) walk(byId, byId.get(c), opts.interactive ? depth : depth + 1, under);
  };

  const inFrame = (at, depth) => {
    const f = inner.get(at);
    if (!f) {
      lines.push("  ".repeat(depth) + "- (a frame this browser doesn't let ZenPie Browser read: use a screenshot, or open its address in a tab)");
      return;
    }
    const was = [sid, frame];
    [sid, frame] = [f.sid, f.frame];
    try {
      const byId = index(f.nodes);
      walk(byId, f.nodes.find((n) => !n.parentId) || f.nodes[0], depth, "");
    } finally {
      [sid, frame] = was;
    }
  };

  let list = nodes;
  let root = nodes.find((n) => !n.parentId) || nodes[0];
  if (isSubtree) {
    const m = /^(?:ref=)?(e\d+)$/i.exec(String(opts.ref).trim());
    const targetRef = m ? m[1].toLowerCase() : String(opts.ref);
    const r = t.refs.get(targetRef);
    if (!r) throw fault("STALE_REF", `ref ${opts.ref} isn't on the page now: take a snapshot without ref`);
    if (r.sid || r.frame) {
      const f = [...inner.values()].find((x) => x && x.sid === r.sid && x.frame === r.frame);
      if (!f) throw fault("STALE_REF", `ref ${opts.ref} isn't on the page now: take a snapshot without ref`);
      list = f.nodes;
      [sid, frame] = [f.sid, f.frame];
    }
    const n = list.find((x) => x.backendDOMNodeId === r.backend);
    if (!n) throw fault("STALE_REF", `ref ${opts.ref} isn't on the page now: take a snapshot without ref`);
    root = n;
  }
  walk(index(list), root, 0, "");
  [sid, frame] = [undefined, undefined];
  if (isSubtree) {
    for (const [k, v] of refs) t.refs.set(k, v);
  } else {
    t.refs = refs;
  }

  const max = opts.maxChars || 40000;
  const full = lines.join("\n");
  let body = full;
  let cut = "";
  if (body.length > max) {
    const at = body.lastIndexOf("\n", max);
    body = body.slice(0, at > 0 ? at : max);
    cut = `\n… (cut at ${max} characters of ${full.length}: pass interactive: true for only what can be acted on, or ref to read one part)`;
  }
  return { url, title, text: body + cut, count: refs.size, interactive };
}

export async function find(t, ref) {
  const m = /^(?:ref=)?(e\d+)$/i.exec(String(ref || "").trim());
  if (!m) throw fault("BAD_ARGS", `"${ref}" isn't a ref: refs look like e12, from the latest snapshot`);
  ref = m[1].toLowerCase();
  const r = t.refs.get(ref);
  if (!r) throw fault("STALE_REF", `ref ${ref} isn't in the latest snapshot of this tab: take a snapshot and use a ref from it`);
  try {
    const o = await resolve(t, r.backend, r);
    const c = await send(
      t.tabId,
      "Runtime.callFunctionOn",
      { objectId: o.objectId, functionDeclaration: "function(){return this.isConnected}", returnByValue: true },
      r.sid,
    );
    if (c.result.value) return { ...r, ref, objectId: o.objectId };
  } catch {}

  await take(t, { maxChars: 1 });
  const same = [...t.refs].filter(([, v]) => v.role === r.role && v.name === r.name);
  if (same.length === 1) {
    const [nref, v] = same[0];
    const o = await resolve(t, v.backend, v);
    return { ...v, ref: nref, objectId: o.objectId };
  }
  if (same.length > 1) {
    throw fault("AMBIGUOUS", `${ref} (${r.role} "${r.name}") was redrawn and ${same.length} elements now match it: take a snapshot and pick one`);
  }
  throw fault("STALE_REF", `${ref} (${r.role} "${r.name}") is no longer on the page: take a snapshot`);
}
