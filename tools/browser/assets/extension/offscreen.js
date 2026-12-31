import { encode } from "./video.js";

const jobs = new Map();

function run({ id, code, args }) {
  return new Promise((resolve, reject) => {
    const iframe = document.createElement("iframe");
    iframe.src = "sandbox.html";
    const channel = new MessageChannel();
    const port = channel.port1;
    const stop = (error, output) => {
      if (!jobs.delete(id)) return;
      clearTimeout(timer);
      port.close();
      iframe.remove();
      if (error) reject(new Error(error));
      else resolve({ output });
    };
    const timer = setTimeout(() => stop("脚本执行超过 45 秒。"), 45000);
    jobs.set(id, stop);
    let steps = 0;
    port.onmessage = async ({ data }) => {
      if (!jobs.has(id)) return;
      if (data.type === "done") return stop(data.error, String(data.output || "").slice(0, 30000));
      if (data.type !== "step" || ++steps > 60) return stop("脚本步骤无效或超过 60 步。");
      try {
        const result = await chrome.runtime.sendMessage({ type: "step", args: data.args, id });
        port.postMessage({ seq: data.seq, ...result });
      } catch (e) {
        stop(e.message);
      }
    };
    iframe.onload = () => iframe.contentWindow.postMessage({ code, args }, "*", [channel.port2]);
    iframe.onerror = () => stop("脚本沙箱加载失败。");
    document.body.append(iframe);
  });
}

chrome.runtime.onMessage.addListener((msg, sender, reply) => {
  if (msg?.destination !== "offscreen" || sender.id !== chrome.runtime.id) return;
  if (msg.type === "cancel") {
    jobs.get(msg.id)?.("浏览器连接已停止。");
    reply({ ok: true });
    return;
  }
  const task = msg.type === "run" ? run(msg) : msg.type === "encode" ? encode(msg) : null;
  if (!task) return;
  task.then(reply, (e) => reply({ error: e.message }));
  return true;
});
