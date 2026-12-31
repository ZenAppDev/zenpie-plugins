import { element, inspect, point, reveal } from "./elements.js";
import { fault, sleep } from "./debugger.js";
import { mask, press } from "./keyboard.js";
import { click, move, drag, type, wheel } from "./input.js";

const invalid = (message) => fault("UNACTIONABLE", message);

async function write(page, field, { text, clear = true, slowly, submit }) {
  if (slowly && [...text].length > 500) throw fault("BAD_ARGS", "逐字输入最多支持 500 个字符。");
  await reveal(page, field);
  const writable = await inspect(
    page,
    field,
    (el, clear) => {
      if (el.matches(":disabled,[readonly]")) return false;
      if (el.isContentEditable) {
        el.focus();
        const range = document.createRange();
        range.selectNodeContents(el);
        if (!clear) range.collapse(false);
        const selection = getSelection();
        selection.removeAllRanges();
        selection.addRange(range);
      } else if (
        el.matches("textarea,input") &&
        !["file", "checkbox", "radio", "hidden", "submit", "button"].includes(el.type)
      ) {
        el.focus();
        if (clear) el.select();
        else if (el.selectionEnd !== null) el.setSelectionRange(el.value.length, el.value.length);
      } else return false;
      return el.matches(":focus");
    },
    clear
  );
  if (!writable) throw invalid("目标不是可编辑的文本框。");
  if (text) await type(page, text, slowly);
  else if (clear) await press(page, "Backspace");
  if (submit) await press(page, "Enter");
}

async function select(page, field, values) {
  const error = await inspect(
    page,
    field,
    (el, values) => {
      if (!(el instanceof HTMLSelectElement) || el.disabled) return "目标不是可用的下拉选框。";
      if (!el.multiple && values.length !== 1) return "该选框只支持单选。";
      const choices = Array.from(el.options);
      const matches = values.map(
        (v) => choices.find((o) => o.value === v) || choices.find((o) => o.label === v)
      );
      if (matches.some((o) => !o || o.matches(":disabled"))) return "没有找到相应的可选项。";
      const selected = new Set(matches);
      for (const option of choices) option.selected = selected.has(option);
      el.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
    },
    values
  );
  if (error) throw invalid(error);
}

async function upload(page, { ref, paths }) {
  if (!(await chrome.storage.local.get("upload")).upload)
    throw invalid("上传已关闭，请先在扩展中允许上传本机文件。");
  if (paths.some((path) => !/^(?:\/|[a-z]:[\\/])/i.test(path) || path.includes("\0")))
    throw fault("BAD_ARGS", "必须提供本机文件的绝对路径。");
  const entry = element(page, ref);
  const input = await inspect(page, entry, (el) =>
    el.matches("input[type=file]:enabled") ? { multiple: el.multiple } : null
  );
  const target = entry.frame.sessionId;
  let backendNodeId = entry.backendNodeId;
  let multiple = input?.multiple;
  if (!input) {
    page.chooser = null;
    await page.command("Page.setInterceptFileChooserDialog", { enabled: true }, target);
    try {
      const { x, y } = await point(page, entry);
      await click(page, x, y, { button: "left", modifiers: 0 });
      for (let i = 0; !page.chooser && i < 20; i++) await sleep(50);
      if (!page.chooser?.backendNodeId || page.chooser.sessionId !== target)
        throw invalid("未打开文件选择器，请指定文件输入框。");
      backendNodeId = page.chooser.backendNodeId;
      multiple = page.chooser.mode === "selectMultiple";
    } finally {
      await page.command("Page.setInterceptFileChooserDialog", { enabled: false }, target).catch(() => {});
      page.chooser = null;
    }
  }
  if (!multiple && paths.length > 1) throw invalid("该选择器只允许上传一个文件。");
  if (!(await chrome.storage.local.get("upload")).upload) throw invalid("上传已关闭。");
  await page.command("DOM.setFileInputFiles", { backendNodeId, files: paths }, target);
}

async function scroll(page, { ref, direction, amount }) {
  const { cssVisualViewport: view } = await page.command("Page.getLayoutMetrics");
  let x = view.clientWidth / 2,
    y = view.clientHeight / 2;
  if (ref) {
    const target = element(page, ref);
    if (!direction && amount === undefined) return reveal(page, target);
    ({ x, y } = await point(page, target));
  }
  const horizontal = direction === "left" || direction === "right";
  const sign = direction === "left" || direction === "up" ? -1 : 1;
  const delta = sign * (amount ?? Math.round(0.8 * (horizontal ? view.clientWidth : view.clientHeight)));
  await wheel(page, x, y, horizontal ? delta : 0, horizontal ? 0 : delta);
}

export async function interact(page, name, args) {
  const target = () => element(page, args.ref);
  switch (name) {
    case "hover": {
      const { x, y } = await point(page, target());
      return move(page, x, y);
    }
    case "click": {
      const { x, y, blank } = await point(page, target());
      const button = args.button || "left";
      let modifiers = mask(args.modifiers);
      if (blank && !modifiers && button === "left") {
        const { os } = await chrome.runtime.getPlatformInfo();
        modifiers = mask([os === "mac" ? "Meta" : "Control"]);
      }
      return click(page, x, y, { button, double: args.double, modifiers });
    }
    case "drag": {
      const start = await point(page, element(page, args.from));
      const end = await point(page, element(page, args.to));
      return drag(page, { x: start.x, y: start.y }, { x: end.x, y: end.y });
    }
    case "press":
      if (args.ref) {
        await reveal(page, target());
        await inspect(page, target(), (el) => el.focus());
      }
      return press(page, args.key);
    case "type":
      return write(page, target(), args);
    case "select":
      return select(page, target(), args.values);
    case "upload":
      return upload(page, args);
    case "scroll":
      return scroll(page, args);
    default:
      throw fault("BAD_ARGS", "不支持的页面操作 " + name);
  }
}
