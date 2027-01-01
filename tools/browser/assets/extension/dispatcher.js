import { execute } from "./browser.js";
import { active } from "./debugger.js";
import { viewport } from "./capture.js";
import { clearHistory, describeChanges } from "./diff.js";
import { record, recording, remember, thumbnail, clearRecordings } from "./recording.js";
import { run, cancelScripts } from "./scripts.js";

const schema = fetch(chrome.runtime.getURL("schema.json")).then((r) => r.json());
const busy = new Set();
const fail = (message) => ({ isError: true, content: [{ type: "text", text: message }] });
const reads = new Set([
  "tabs",
  "browsers",
  "use_browser",
  "snapshot",
  "text",
  "console",
  "screenshot",
  "tab_close",
  "record_start",
  "record_stop",
]);
const blockedInRun = new Set(["browsers", "use_browser", "record_start", "record_stop", "run"]);

// run 的内部步骤不经过 Rust 桥接程序，必须在产生副作用之前独立校验。
const required = {
  tab_select: ["tab"],
  navigate: ["url"],
  click: ["ref"],
  hover: ["ref"],
  type: ["ref", "text"],
  press: ["key"],
  select: ["ref", "values"],
  drag: ["from", "to"],
  upload: ["ref", "paths"],
  evaluate: ["script"],
};

function valid(value, spec) {
  if (!spec || (spec.enum && !spec.enum.includes(value))) return false;
  if (spec.type === "array")
    return (
      Array.isArray(value) && value.length >= (spec.minItems || 0) && value.every((x) => valid(x, spec.items))
    );
  if (spec.type === "integer" && !Number.isInteger(value)) return false;
  if (spec.type && spec.type !== "integer" && typeof value !== spec.type) return false;
  if (typeof value === "number" && spec.type) {
    return (
      Number.isFinite(value) &&
      !(value < spec.minimum || value > spec.maximum || value <= spec.exclusiveMinimum)
    );
  }
  if (spec.maxLength !== undefined && [...value].length > spec.maxLength) return false;
  return true;
}

async function action(session, args, inner = false) {
  const { properties } = await schema;
  active();
  if (!args || typeof args !== "object" || !Object.hasOwn(args, "action"))
    return fail("BAD_ARGS: 缺少 action。");
  for (const [k, v] of Object.entries(args)) {
    if (!Object.hasOwn(properties, k) || !valid(v, properties[k])) return fail("BAD_ARGS: 参数无效 " + k);
  }
  const { action: name, screenshot, ...params } = args;
  delete params.session;
  if (inner && blockedInRun.has(name)) return fail("BAD_ARGS: 请在 run 之外调用 " + name);
  for (const key of required[name] || []) {
    if (!Object.hasOwn(args, key) || (key !== "text" && typeof args[key] === "string" && !args[key].trim()))
      return fail("BAD_ARGS: " + name + " 需要参数 " + key);
  }
  if (viewport(args) && name !== "screenshot" && !screenshot) return fail("BAD_ARGS: 需要 screenshot=true。");
  if ((args.width || 1) * (args.height || 1) * (args.scale || 1) ** 2 > 40000000)
    return fail("BAD_ARGS: 图片超过 4000 万像素，请缩小尺寸或倍率。");
  let result;
  if (name === "browsers" || name === "use_browser") {
    // 列表和选择结果由桥接程序提供，扩展只负责附图。
    result = { content: [] };
  } else if (name === "record_start" || name === "record_stop") {
    result = await record(session, args);
  } else if (name === "run") {
    result = await run(session, args, (step) => action(session, step, true));
  } else {
    result = await execute(session, name, params);
  }
  if (result.isError) return result;
  if (!inner && name !== "text" && name !== "evaluate" && name !== "console") {
    for (const part of result.content)
      if (part.type === "text") part.text = describeChanges(session, args, part.text);
  }
  const capture = name !== "run" && !reads.has(name) && recording(session);
  const preview = name !== "screenshot" && screenshot;
  if (preview || capture) {
    // 动作成功后附图失败不能把原动作变成一个可重试的错误。
    try {
      const shot = await execute(
        session,
        "screenshot",
        preview
          ? {
              tab: ["browsers", "use_browser", "tabs", "record_start", "record_stop"].includes(name)
                ? args.tab
                : undefined,
              width: args.width,
              height: args.height,
              scale: args.scale,
              mobile: args.mobile,
            }
          : {}
      );
      const image = shot.content.find((c) => c.type === "image");
      if (!image) throw new Error(shot.content[0]?.text || "未获得截图");
      if (capture) await remember(session, name, image.data);
      if (preview) result.content.push(await thumbnail(image.data));
    } catch (e) {
      result.content.push({ type: "text", text: "动作已完成，但附加截图失败。" + e.message });
    }
  }
  return result;
}

export async function dispatch(session, args) {
  if (busy.has(session)) return fail("BUSY: 上一个动作仍在执行。");
  busy.add(session);
  try {
    return await action(session, args);
  } catch (e) {
    return fail((e.code || "BROWSER_ERROR") + ": " + e.message);
  } finally {
    busy.delete(session);
  }
}

export function reset() {
  clearHistory();
  clearRecordings();
  cancelScripts();
}
