// Accessibility tree snapshot builder with stable eN refs and DOM box resolution.

import { evalInIsolatedWorld, execScripting, fault, getIsolatedWorld, sendCdp } from "./cdp.js";

const INTERACTIVE_ROLES = new Set([
  "button", "link", "textbox", "searchbox", "checkbox", "radio", "combobox",
  "listbox", "option", "menuitem", "menuitemcheckbox", "menuitemradio", "tab",
  "switch", "slider", "spinbutton", "treeitem", "textarea", "columnheader",
]);

const TRANSPARENT_ROLES = new Set([
  "generic", "none", "presentation", "GenericContainer", "Section",
  "LayoutTable", "LayoutTableRow", "LayoutTableCell", "Div", "Span",
  "Paragraph", "LabelText", "group", "InlineTextBox", "LineBreak", "ListMarker",
]);

const STATE_PROPS = [
  "checked", "selected", "expanded", "pressed", "disabled",
  "required", "invalid", "focused", "readonly",
];

function propVal(prop) {
  if (!prop || prop.value === undefined || prop.value === null) return "";
  return String(prop.value);
}

function clipText(str, maxLen) {
  const clean = String(str || "").replace(/\s+/g, " ").trim();
  return clean.length > maxLen ? clean.slice(0, maxLen - 1) + "…" : clean;
}

async function detectClickableNodeIds(st) {
  const ids = new Set();
  try {
    const selectors = await execScripting(st.tabId, () => {
      const nativeSel = 'a,button,input,select,textarea,summary,label,[role],[contenteditable=""],[contenteditable="true"]';
      const nodes = document.querySelectorAll("body *");
      const tagged = [];
      let idx = 0;
      for (let i = 0; i < nodes.length && tagged.length < 200; i++) {
        const el = nodes[i];
        if (el.closest(nativeSel)) continue;
        const cs = getComputedStyle(el);
        if (cs.cursor !== "pointer" && !el.hasAttribute("onclick")) continue;
        const rect = el.getBoundingClientRect();
        if (rect.width < 4 || rect.height < 4 || cs.visibility === "hidden") continue;
        const marker = `zp-clk-${idx++}`;
        el.setAttribute("data-zenpie-clk", marker);
        tagged.push(marker);
      }
      return tagged;
    });
    if (Array.isArray(selectors) && selectors.length > 0) {
      const doc = await sendCdp(st.tabId, "DOM.getDocument", { depth: 0 });
      for (const marker of selectors.slice(0, 120)) {
        try {
          const found = await sendCdp(st.tabId, "DOM.querySelector", {
            nodeId: doc.root.nodeId,
            selector: `[data-zenpie-clk="${marker}"]`,
          });
          if (found.nodeId) {
            const desc = await sendCdp(st.tabId, "DOM.describeNode", { nodeId: found.nodeId });
            if (desc?.node?.backendNodeId) ids.add(desc.node.backendNodeId);
          }
        } catch {}
      }
      await execScripting(st.tabId, () => {
        for (const el of document.querySelectorAll("[data-zenpie-clk]")) {
          el.removeAttribute("data-zenpie-clk");
        }
      }).catch(() => {});
    }
  } catch {}
  return ids;
}

export async function takeSnapshot(st, opts = {}) {
  const interactiveOnly = Boolean(opts.interactive);
  const maxChars = Math.max(500, Math.min(200000, Number(opts.max_chars || opts.maxChars || 30000)));
  const rootRef = opts.ref ? String(opts.ref).trim() : "";

  const [axRes, clickableIds, meta] = await Promise.all([
    sendCdp(st.tabId, "Accessibility.getFullAXTree"),
    detectClickableNodeIds(st),
    evalInIsolatedWorld(st, "[location.href, document.title]").catch(() => ["", ""]),
  ]);

  const nodes = axRes?.nodes || [];
  const [url, title] = Array.isArray(meta) ? meta : ["", ""];
  const docKey = String(url || "").split("#")[0];
  if (docKey !== st.docKey) {
    st.docKey = docKey;
    st.refKeys = new Map();
    st.nextRef = 1;
  }

  const byId = new Map();
  for (const n of nodes) byId.set(n.nodeId, n);

  let startNode = nodes[0] || null;
  if (rootRef) {
    const target = st.refs.get(rootRef);
    if (!target) {
      throw fault("STALE_REF", `Unknown ref "${rootRef}". Take a fresh snapshot first.`);
    }
    const found = nodes.find((n) => n.backendDOMNodeId === target.backendNodeId);
    if (found) startNode = found;
  }

  const refs = new Map();
  const seen = new Map();
  const lines = [];
  let charCount = 0;
  let truncated = false;

  function assignRef(role, name, backendNodeId) {
    const base = `${role}|${name}`;
    const nth = seen.get(base) || 0;
    seen.set(base, nth + 1);
    const key = `${base}|${nth}`;
    let ref = st.refKeys.get(key);
    if (!ref || refs.has(ref)) {
      ref = `e${st.nextRef++}`;
      st.refKeys.set(key, ref);
    }
    refs.set(ref, { backendNodeId, role, name });
    return ref;
  }

  function walk(node, depth) {
    if (!node || truncated) return;
    if (node.ignored) {
      for (const cid of node.childIds || []) walk(byId.get(cid), depth);
      return;
    }

    const rawRole = propVal(node.role) || "generic";
    const name = clipText(propVal(node.name), 180);
    const value = clipText(propVal(node.value), 180);
    const backendId = node.backendDOMNodeId;
    const isClickable = backendId && clickableIds.has(backendId);
    const isInteractive = INTERACTIVE_ROLES.has(rawRole) || isClickable;
    const role = isClickable && TRANSPARENT_ROLES.has(rawRole) ? "clickable" : rawRole;
    const isHeading = role === "heading";
    const isText = role === "StaticText";

    if (TRANSPARENT_ROLES.has(role) && !isInteractive) {
      for (const cid of node.childIds || []) walk(byId.get(cid), depth);
      return;
    }

    const include = interactiveOnly
      ? isInteractive || isHeading
      : isInteractive || isHeading || (isText && name.length > 0) || name.length > 0 || value.length > 0;

    if (include) {
      const states = [];
      for (const prop of node.properties || []) {
        if (STATE_PROPS.includes(prop.name) && prop.value && prop.value.value) {
          states.push(prop.value.value === true ? prop.name : `${prop.name}=${prop.value.value}`);
        }
      }
      let refTag = "";
      if (isInteractive && backendId) {
        const ref = assignRef(role, name, backendId);
        refTag = ` [ref=${ref}]`;
      }
      const indent = "  ".repeat(Math.min(depth, 16));
      let line = `${indent}- ${role}`;
      if (name) line += ` ${JSON.stringify(name)}`;
      if (value && value !== name) line += ` value=${JSON.stringify(value)}`;
      if (states.length > 0) line += ` (${states.join(", ")})`;
      line += refTag;

      if (charCount + line.length + 1 > maxChars) {
        truncated = true;
        return;
      }
      lines.push(line);
      charCount += line.length + 1;
    }

    for (const cid of node.childIds || []) {
      walk(byId.get(cid), include ? depth + 1 : depth);
    }
  }

  walk(startNode, 0);
  if (!rootRef) {
    st.refs = refs;
  } else {
    for (const [k, v] of refs) st.refs.set(k, v);
  }

  return {
    tab_id: `t${st.tabId}`,
    url,
    title,
    refs_count: refs.size,
    truncated,
    snapshot: lines.join("\n"),
  };
}

export function requireRef(st, ref) {
  const key = String(ref || "").trim();
  const info = st.refs.get(key);
  if (!info) {
    throw fault("STALE_REF", `Element ref "${key}" not found in current tab snapshot. Run snapshot first.`);
  }
  return info;
}

export async function resolveRefObject(st, ref) {
  const info = requireRef(st, ref);
  const contextId = await getIsolatedWorld(st);
  const resolved = await sendCdp(st.tabId, "DOM.resolveNode", {
    backendNodeId: info.backendNodeId,
    executionContextId: contextId,
  });
  if (!resolved?.object?.objectId) {
    throw fault("STALE_REF", `Element ${ref} is no longer attached to the DOM. Run snapshot again.`);
  }
  return { info, objectId: resolved.object.objectId };
}

export async function resolveRefBox(st, ref) {
  const info = requireRef(st, ref);
  await sendCdp(st.tabId, "DOM.scrollIntoViewIfNeeded", { backendNodeId: info.backendNodeId }).catch(() => {});
  try {
    const model = await sendCdp(st.tabId, "DOM.getBoxModel", { backendNodeId: info.backendNodeId });
    const q = model?.model?.border || model?.model?.content;
    if (Array.isArray(q) && q.length >= 8) {
      const xs = [q[0], q[2], q[4], q[6]];
      const ys = [q[1], q[3], q[5], q[7]];
      const x = Math.min(...xs);
      const y = Math.min(...ys);
      const width = Math.max(...xs) - x;
      const height = Math.max(...ys) - y;
      if (width > 0 && height > 0) {
        return { info, x, y, width, height, cx: x + width / 2, cy: y + height / 2 };
      }
    }
  } catch {}

  const { objectId } = await resolveRefObject(st, ref);
  const rectRes = await sendCdp(st.tabId, "Runtime.callFunctionOn", {
    objectId,
    functionDeclaration: `function() {
      this.scrollIntoView({ block: "center", inline: "center" });
      const r = this.getBoundingClientRect();
      return { x: r.left, y: r.top, width: r.width, height: r.height };
    }`,
    returnByValue: true,
  });
  const rect = rectRes?.result?.value;
  if (!rect || rect.width <= 0 || rect.height <= 0) {
    throw fault("UNACTIONABLE", `Element ${ref} has zero size or is hidden.`);
  }
  return {
    info,
    x: rect.x,
    y: rect.y,
    width: rect.width,
    height: rect.height,
    cx: rect.x + rect.width / 2,
    cy: rect.y + rect.height / 2,
  };
}
