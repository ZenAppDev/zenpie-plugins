// 这个页面由 manifest 标记为 sandbox，没有 chrome.* 权限。Worker 继承禁止联网的 CSP。
// 每次调用独立运行，移除 iframe 会一并终止 Worker，包括不让出执行权的同步循环。
function workerMain() {
  let seq = 0;
  const pending = new Map();
  const step = (args) =>
    new Promise((resolve, reject) => {
      pending.set(++seq, { resolve, reject });
      self.postMessage({ type: "step", args, seq });
    });

  const find = async (pattern, options = {}) => {
    const snapshot = await step({ ...options, action: "snapshot", interactive: true });
    const results = [];
    for (const line of snapshot.split("\n")) {
      const ref = line.match(/\[ref=(e\d+)\]/)?.[1];
      if (!ref) continue;
      if (pattern instanceof RegExp) pattern.lastIndex = 0;
      if (typeof pattern === "string" ? line.includes(pattern) : pattern.test(line)) {
        results.push({ ref, line: line.trim() });
      }
    }
    return results;
  };
  const browser = new Proxy(Object.create(null), {
    get(_, action) {
      if (action === "find") return find;
      if (typeof action !== "string" || action === "then" || action === "toJSON") return undefined;
      return (arg = {}) => step({ ...(typeof arg === "string" ? { ref: arg } : arg), action });
    },
  });
  let output = "";
  const show = (x) => (typeof x === "string" ? x : (JSON.stringify(x) ?? String(x)));
  const log = (...values) => {
    output = (output + values.map(show).join(" ") + "\n").slice(0, 30000);
  };
  let started = false;
  self.onmessage = async ({ data }) => {
    if (started) {
      const p = pending.get(data.seq);
      if (p) {
        pending.delete(data.seq);
        if (data.error) p.reject(new Error(data.error));
        else p.resolve(data.text);
      }
      return;
    }
    started = true;
    try {
      const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
      const execute = new AsyncFunction("browser", "args", "console", '"use strict";\n' + data.code);
      const value = await execute(browser, data.args, { log, warn: log, error: log, info: log });
      if (value !== undefined) log(value);
      self.postMessage({ type: "done", output: output.trimEnd() });
    } catch (e) {
      self.postMessage({ type: "done", error: String(e?.message || e).slice(0, 3000) });
    }
  };
}

window.addEventListener("message", function init(event) {
  if (event.source !== parent || !event.ports[0]) return;
  window.removeEventListener("message", init);
  const port = event.ports[0];
  const url = URL.createObjectURL(new Blob(["(", workerMain.toString(), ")()"], { type: "text/javascript" }));
  let worker;
  try {
    worker = new Worker(url);
    worker.onmessage = (e) => port.postMessage(e.data);
    worker.onerror = (e) => port.postMessage({ type: "done", error: e.message || "沙箱脚本失败。" });
    port.onmessage = (e) => worker.postMessage(e.data);
    worker.postMessage(event.data);
    window.addEventListener("pagehide", () => worker.terminate(), { once: true });
  } catch (e) {
    port.postMessage({ type: "done", error: e.message });
  } finally {
    URL.revokeObjectURL(url);
  }
});
