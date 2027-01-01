import { fault } from "./debugger.js";
import { element, identify } from "./elements.js";

// 先分别读取各个文档。子框架独立失败时，仍然返回其余文档的内容。
async function documents(page) {
  const result = new Map();
  const remote = new Set([...page.frames.values()].map((f) => f.root));
  for (const sessionId of [undefined, ...page.frames.keys()]) {
    try {
      const { frameTree } = await page.command("Page.getFrameTree", {}, sessionId);
      const visit = ({ frame, childFrames }, root) => {
        if (!root && remote.has(frame.id)) return;
        const { id, loaderId, url } = frame;
        result.set(id, { id, loaderId, url, sessionId });
        for (const child of childFrames || []) visit(child, false);
      };
      visit(frameTree, true);
    } catch (e) {
      if (!sessionId || e.code) throw e;
    }
  }
  return [...result.values()];
}

const controls = new Set(
  (
    "button checkbox combobox link listbox menuitem menuitemcheckbox menuitemradio option radio " +
    "searchbox slider spinbutton switch tab textbox treeitem DisclosureTriangle ColorWell Date DateTime InputTime"
  ).split(" ")
);
const omit = new Set(["none", "generic", "RootWebArea", "InlineTextBox", "LineBreak", "LabelText"]);
const structure = new Set(["heading", "img", "table", "form", "article", "list", "dialog", "main", "region"]);
const clean = (s) =>
  String(s ?? "")
    .replace(/\s+/g, " ")
    .trim();

function describe(node, interactive) {
  if (node.ignored) return;
  const role = node.role?.value;
  if (!role || omit.has(role)) return;
  const props = Object.fromEntries((node.properties || []).map((p) => [p.name, p.value.value]));
  const control = controls.has(role) || props.focusable || props.editable;
  if (interactive && !control && role !== "heading") return;
  const name = clean(node.name?.value);
  if (role === "StaticText") return name ? { label: "text " + JSON.stringify(name) } : undefined;
  if (!control && !name && !structure.has(role)) return;
  const parts = [role];
  if (name) parts.push(JSON.stringify(name));
  const value = clean(node.value?.value);
  if (value && value !== name) parts.push("value=" + JSON.stringify(value));
  if (props.level) parts.push("level=" + props.level);
  if (role === "link" && props.url) parts.push(clean(props.url));
  for (const key of ["checked", "pressed", "expanded", "selected", "disabled", "readonly", "required"]) {
    if (props[key] !== undefined && (props[key] || ["checked", "expanded", "pressed"].includes(key)))
      parts.push(key + "=" + props[key]);
  }
  return { label: parts.join(" "), addressable: control || (structure.has(role) && !interactive), name };
}

function* rows(nodes, root, interactive) {
  const tree = new Map(nodes.map((node) => [node.nodeId, node]));
  const stack = [{ id: root.nodeId, indent: 0 }];
  while (stack.length) {
    const { id, indent, parentName } = stack.pop();
    const node = tree.get(id);
    if (!node) continue;
    const row = describe(node, interactive);
    const emit = row && !(node.role.value === "StaticText" && parentName === clean(node.name?.value));
    if (emit) yield { ...row, backend: node.backendDOMNodeId, indent };
    const children = node.childIds || [];
    for (let i = children.length - 1; i >= 0; i--)
      stack.push({ id: children[i], indent: indent + (emit ? 1 : 0), parentName: row?.name || parentName });
  }
}

export async function snapshot(page, { interactive, ref, maxChars = 24000 } = {}) {
  const frames = await documents(page);
  const focus = ref ? element(page, ref) : null;
  const lines = [];
  let count = 0,
    size = 0,
    skipped = 0,
    matched = false;
  outer: for (const frame of frames) {
    if (focus && (focus.frame.id !== frame.id || focus.frame.loaderId !== frame.loaderId)) continue;
    let nodes;
    try {
      ({ nodes } = await page.command("Accessibility.getFullAXTree", { frameId: frame.id }, frame.sessionId));
    } catch (e) {
      if (frame === frames[0] || e.code) throw e;
      skipped++;
      continue;
    }
    const root = focus ? nodes.find((n) => n.backendDOMNodeId === focus.backendNodeId) : nodes[0];
    if (!root) continue;
    matched = true;
    if (frame !== frames[0]) {
      const title = "- iframe " + clean(frame.url).slice(0, 300);
      lines.push(title);
      size += title.length + 1;
    }
    for (const row of rows(nodes, root, interactive)) {
      let line = "  ".repeat(Math.min(10, row.indent)) + "- " + row.label;
      if (row.addressable && row.backend) {
        const id = identify(page, frame, row.backend);
        line += " [ref=" + id + "]";
        count++;
      }
      lines.push(line);
      size += line.length + 1;
      if (size > maxChars) break outer;
    }
  }
  if (focus && !matched) throw fault("STALE_REF", "元素已不在当前文档中，请刷新快照。");
  const tab = await chrome.tabs.get(page.tabId);
  const title = clean(tab.title) || "无标题";
  const header = "Tab t" + tab.id + ": " + title + " — " + tab.url;
  const body = lines.join("\n") || "（没有匹配的页面内容）";
  const notes = skipped ? "，" + skipped + " 个框架暂不可读" : "";
  return (
    header +
    "\n" +
    count +
    " refs" +
    notes +
    "\n\n" +
    (body.length > maxChars ? body.slice(0, maxChars) + "\n（已截断）" : body)
  );
}
