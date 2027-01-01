import { fault } from "./debugger.js";

// 编号只绑定文档里的这个节点。同名按钮、列表重排或切换标签都不能让旧编号指向另一个节点。
let serial = 0;
const stale = () => fault("STALE_REF", "元素已变化或不属于当前页面，请重新读取 snapshot。");

export function identify(page, frame, backendNodeId) {
  page.index ??= new Map();
  page.elements ??= new Map();
  const key = [frame.id, frame.loaderId, backendNodeId].join("/");
  if (page.index.has(key)) return page.index.get(key);
  const ref = "e" + ++serial;
  page.index.set(key, ref);
  page.elements.set(ref, { frame, backendNodeId });
  if (page.index.size > 12000) {
    const oldest = page.index.keys().next().value;
    page.elements.delete(page.index.get(oldest));
    page.index.delete(oldest);
  }
  return ref;
}

export function element(page, ref) {
  const entry = page.elements?.get(ref);
  if (!entry) throw stale();
  return entry;
}

function valueOf({ exceptionDetails, result }) {
  if (exceptionDetails)
    throw fault(
      "SCRIPT_ERROR",
      (exceptionDetails.exception?.description || exceptionDetails.text).slice(0, 1600)
    );
  return result.value ?? result.unserializableValue ?? null;
}

// 内部 DOM 操作在独立的脚本环境里执行，只有显式 evaluate 使用网页上下文。
async function onNode(page, entry, declaration, params, isolated) {
  const { backendNodeId, frame } = entry;
  const command = (name, options) => page.command(name, options, frame.sessionId);
  let objectId;
  try {
    const location = { backendNodeId };
    if (isolated) {
      const world = await command("Page.createIsolatedWorld", { frameId: frame.id, worldName: "ZenPie" });
      location.executionContextId = world.executionContextId;
    }
    const { object } = await command("DOM.resolveNode", location);
    objectId = object.objectId;
    if (!objectId) throw stale();
    const present = await command("Runtime.callFunctionOn", {
      objectId,
      functionDeclaration: "function () { return this.isConnected }",
      returnByValue: true,
    });
    if (!present.result.value) throw stale();
  } catch (e) {
    if (objectId) await command("Runtime.releaseObject", { objectId }).catch(() => {});
    if (e.code) throw e;
    throw stale();
  }
  try {
    return valueOf(
      await command("Runtime.callFunctionOn", {
        objectId,
        functionDeclaration: declaration,
        arguments: params.map((value) => ({ value })),
        awaitPromise: true,
        returnByValue: true,
        userGesture: true,
      })
    );
  } finally {
    await command("Runtime.releaseObject", { objectId }).catch(() => {});
  }
}

export function inspect(page, entry, fn, ...params) {
  return onNode(page, entry, "function (...args) { return (" + fn + ")(this, ...args) }", params, true);
}

export async function evaluate(page, { script, ref }) {
  const source = script.trim().replace(/;+\s*$/, "");
  if (ref) {
    const fn = "function () { return (v => typeof v === 'function' ? v(this) : v)(\n" + source + "\n) }";
    return JSON.stringify(await onNode(page, element(page, ref), fn, [], false));
  }
  // 保留语句序列的最后一个值。只执行一次输入，返回函数时再调用它。
  const expression = /^(?:async\s+)?function\b|^\{/.test(source) ? "(" + source + "\n)" : source;
  const remote = await page.command("Runtime.evaluate", {
    expression,
    awaitPromise: true,
    userGesture: true,
  });
  const { objectId, type } = remote.result;
  if (!objectId || remote.exceptionDetails) return JSON.stringify(valueOf(remote));
  try {
    const answer = await page.command("Runtime.callFunctionOn", {
      objectId,
      functionDeclaration:
        type === "function" ? "function () { return this() }" : "function () { return this }",
      returnByValue: true,
      awaitPromise: true,
      userGesture: true,
    });
    return JSON.stringify(valueOf(answer));
  } finally {
    await page.command("Runtime.releaseObject", { objectId }).catch(() => {});
  }
}

export async function visibleText(page, maxChars = 30000) {
  const { frameTree } = await page.command("Page.getFrameTree");
  const { executionContextId } = await page.command("Page.createIsolatedWorld", {
    frameId: frameTree.frame.id,
    worldName: "ZenPie",
  });
  const text = valueOf(
    await page.command("Runtime.evaluate", {
      contextId: executionContextId,
      expression:
        "(document.body || document.documentElement)?.innerText?.slice(0," + (maxChars + 1) + ") || ''",
      returnByValue: true,
    })
  );
  return text.length > maxChars ? text.slice(0, maxChars) + "\n（已截断）" : text;
}

export async function reveal(page, entry) {
  const { backendNodeId, frame } = entry;
  await inspect(page, entry, (el) => el.isConnected);
  try {
    await page.command("DOM.scrollIntoViewIfNeeded", { backendNodeId }, frame.sessionId);
  } catch (e) {
    if (e.code) throw e;
    throw fault("UNACTIONABLE", "元素不可见，请检查是否折叠或被隐藏。");
  }
}

// 同进程子文档的坐标已经相对当前调试目标。跨进程子文档需逐级加上嵌入它的内容区域偏移。
export async function box(page, entry) {
  const { backendNodeId, frame } = entry;
  let target = frame.sessionId;
  const model = await page.command("DOM.getBoxModel", { backendNodeId }, target);
  const quad = model.model.border;
  let x = Math.min(quad[0], quad[2], quad[4], quad[6]);
  let y = Math.min(quad[1], quad[3], quad[5], quad[7]);
  const width = Math.max(quad[0], quad[2], quad[4], quad[6]) - x;
  const height = Math.max(quad[1], quad[3], quad[5], quad[7]) - y;
  while (target) {
    const embedded = page.frames.get(target);
    if (!embedded) throw stale();
    target = embedded.parent;
    const owner = await page.command("DOM.getFrameOwner", { frameId: embedded.root }, target);
    const outer = await page.command("DOM.getBoxModel", { backendNodeId: owner.backendNodeId }, target);
    x += outer.model.content[0];
    y += outer.model.content[1];
  }
  if (width < 1 || height < 1) throw fault("UNACTIONABLE", "目标没有可操作的显示区域。");
  return { x, y, width, height };
}

export async function point(page, entry) {
  await reveal(page, entry);
  const hit = await inspect(page, entry, (el) => {
    const rect = el.getBoundingClientRect();
    const x = (Math.max(rect.left, 0) + Math.min(rect.right, innerWidth)) / 2;
    const y = (Math.max(rect.top, 0) + Math.min(rect.bottom, innerHeight)) / 2;
    const node = el.getRootNode().elementFromPoint(x, y);
    if (!node || !el.contains(node) || el.matches(":disabled,[aria-disabled=true]")) return null;
    return { dx: x - rect.left, dy: y - rect.top, blank: el.closest("a[href]")?.target === "_blank" };
  });
  if (!hit) throw fault("UNACTIONABLE", "目标已被遮挡、禁用或在可见区域之外。");
  const bounds = await box(page, entry);
  return { x: bounds.x + hit.dx, y: bounds.y + hit.dy, blank: hit.blank };
}
