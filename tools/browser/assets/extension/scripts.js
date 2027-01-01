// 由后台服务逐个校验和调度脚本步骤。脚本本身运行在无扩展权限的沙箱里。
const jobs = new Map();
const page = chrome.runtime.getURL("offscreen.html");
let creating;

export async function offscreen(message) {
  if (
    !(await chrome.runtime.getContexts({ contextTypes: ["OFFSCREEN_DOCUMENT"], documentUrls: [page] })).length
  ) {
    creating ??= chrome.offscreen
      .createDocument({
        url: "offscreen.html",
        reasons: ["WORKERS", "BLOBS"],
        justification: "隔离执行 browser.run 的步骤并将用户请求的录像编码为本地文件。",
      })
      .finally(() => {
        creating = null;
      });
    await creating;
  }
  const response = await chrome.runtime.sendMessage({ ...message, destination: "offscreen" });
  if (!response || response.error) throw new Error(response?.error || "后台处理已中断。");
  return response;
}

const readOnly = new Set(["snapshot", "text", "tabs", "screenshot", "console", "wait"]);
const asText = (result) =>
  result.content
    .filter((c) => c.type === "text")
    .map((c) => c.text)
    .join("\n");

chrome.runtime.onMessage.addListener((msg, sender, reply) => {
  if (msg?.type !== "step" || sender.url !== page) return;
  const job = jobs.get(msg.id);
  if (!job || ++job.count > 60) {
    reply({ error: "脚本已结束或超过 60 步。" });
    return;
  }
  job.queue = job.queue
    .then(async () => {
      if (!jobs.has(msg.id)) throw new Error("脚本已停止。");
      const args = msg.args;
      if (!args || typeof args !== "object" || Array.isArray(args)) throw new Error("步骤参数应是对象。");
      if (args.tab === undefined && job.tab) args.tab = job.tab;
      if (args.session !== undefined) throw new Error("脚本步骤不能更改会话。");
      const r = await job.step(args);
      if (r.isError) throw new Error(asText(r));
      if (!readOnly.has(args.action)) job.acted = args.action !== "tab_close";
      reply({ text: asText(r) });
    })
    .catch((e) => reply({ error: e.message }));
  return true;
});

export async function run(session, args, step) {
  const id = crypto.randomUUID();
  const job = { queue: Promise.resolve(), tab: args.tab, count: 0, step };
  jobs.set(id, job);
  try {
    const r = await offscreen({ type: "run", id, code: args.code, args: args.args });
    await job.queue;
    const content = [{ type: "text", text: r.output || "脚本执行完成。" }];
    if (job.acted && jobs.has(id)) {
      const snapshot = await step({ action: "snapshot" });
      if (!snapshot.isError) content.push({ type: "text", text: "执行后的页面\n" + asText(snapshot) });
    }
    return { content, isError: false };
  } finally {
    jobs.delete(id);
  }
}

export function cancelScripts() {
  for (const id of jobs.keys())
    chrome.runtime.sendMessage({ destination: "offscreen", type: "cancel", id }).catch(() => {});
  jobs.clear();
}
