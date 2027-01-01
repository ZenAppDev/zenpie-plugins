// 一个工作标签对应一条调试连接。请求、弹窗、子框架和断线通知都归到这条连接上。
const pages = new Map();
let connection;

export const fault = (code, message) => Object.assign(new Error(message), { code });
const interrupted = () => fault("OUTCOME_UNKNOWN", "连接已中断，请先确认页面上的操作结果。");

export function active() {
  if (!connection || connection.signal.aborted) throw interrupted();
  return connection.signal;
}

export function sleep(ms) {
  const signal = active();
  return new Promise((resolve, reject) => {
    const cancel = () => {
      clearTimeout(timer);
      reject(interrupted());
    };
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", cancel);
      resolve();
    }, ms);
    signal.addEventListener("abort", cancel, { once: true });
  });
}

export async function setActive(on) {
  if (on) {
    connection = new AbortController();
    return;
  }
  connection?.abort();
  await Promise.all([...pages.keys()].map((id) => forget(id, true)));
}

export async function forget(id, detach = false) {
  const page = pages.get(id);
  if (!page) return;
  pages.delete(id);
  clearTimeout(page.timer);
  page.interrupt(interrupted());
  if (detach) await chrome.debugger.detach({ tabId: id }).catch(() => {});
}

function remoteText(object) {
  if (object.type === "string") return object.value;
  return object.unserializableValue ?? object.description ?? String(object.value);
}

const frameOptions = {
  autoAttach: true,
  waitForDebuggerOnStart: false,
  flatten: true,
  filter: [{ type: "iframe" }],
};

class Page {
  frames = new Map();
  refusals = new Map();
  pending = new Set();
  logs = [];
  constructor(tabId) {
    this.tabId = tabId;
  }

  async attach() {
    const target = { tabId: this.tabId };
    try {
      await chrome.debugger.attach(target, "1.3");
    } catch (e) {
      throw fault("UNACTIONABLE", "无法调试该标签，请检查页面权限和开发者工具。" + e.message);
    }
    if (pages.get(this.tabId) !== this) {
      await chrome.debugger.detach(target).catch(() => {});
      throw interrupted();
    }
    await Promise.all([
      this.command("Page.enable"),
      this.command("Runtime.enable"),
      this.command("Network.enable"),
      this.command("Emulation.setFocusEmulationEnabled", { enabled: true }),
      this.command("Target.setAutoAttach", frameOptions),
    ]);
  }

  touch() {
    clearTimeout(this.timer);
    this.timer = setTimeout(() => {
      if (this.dialog || this.pending.size) this.touch();
      else forget(this.tabId, true);
    }, 120000);
  }

  dialogError() {
    const { type, message } = this.dialog;
    return fault("DIALOG_OPEN", type + " " + String(message).slice(0, 400) + "。请调用 dialog 应答。");
  }

  interrupt(error) {
    for (const reject of this.pending) reject(error);
    this.pending.clear();
  }

  async command(method, params = {}, sessionId) {
    active();
    if (pages.get(this.tabId) !== this) throw interrupted();
    if (this.dialog && method !== "Page.handleJavaScriptDialog") throw this.dialogError();
    this.touch();
    const target = { tabId: this.tabId };
    if (sessionId) target.sessionId = sessionId;
    // Chrome 在网页弹窗期间可能不返回 CDP 结果，必须让出会话给下一次 dialog 调用。
    let cancel, timer;
    const cutoff = new Promise((_, reject) => {
      cancel = reject;
      this.pending.add(reject);
      timer = setTimeout(
        () => reject(fault("OUTCOME_UNKNOWN", method + " 等待超过 15 秒，请检查页面后再操作。")),
        15000
      );
    });
    try {
      return await Promise.race([chrome.debugger.sendCommand(target, method, params), cutoff]);
    } finally {
      clearTimeout(timer);
      this.pending.delete(cancel);
    }
  }

  log(kind, message, error = false) {
    this.logs.push({ kind, message: String(message).slice(0, 1600), error });
    if (this.logs.length > 300) this.logs.shift();
  }

  console({ level = "all", limit = 50 }) {
    const rows = this.logs.filter(
      (l) => level === "all" || (level === "errors" ? l.error : l.kind === "network")
    );
    return (
      rows
        .slice(-limit)
        .map((l) => "[" + l.kind + "] " + l.message)
        .join("\n") || "暂无匹配日志。"
    );
  }

  async answer({ accept = true, promptText }) {
    const choice = { accept };
    if (promptText !== undefined) choice.promptText = promptText;
    if (!this.dialog) {
      this.nextDialog = choice;
      return "已设置下一次弹窗的应答。";
    }
    await this.command("Page.handleJavaScriptDialog", choice, this.dialog.sessionId);
    this.dialog = null;
    return accept ? "已确认弹窗。" : "已取消弹窗。";
  }

  async receive(sessionId, event, detail) {
    switch (event) {
      case "Page.frameNavigated":
        if (!sessionId && !detail.frame.parentId) {
          this.elements?.clear();
          this.index?.clear();
        }
        break;
      case "Target.attachedToTarget": {
        if (detail.targetInfo.type !== "iframe") break;
        const child = detail.sessionId;
        this.frames.set(child, { parent: sessionId, root: detail.targetInfo.targetId });
        await Promise.all([
          this.command("Target.setAutoAttach", frameOptions, child),
          this.command("Runtime.enable", {}, child),
          this.command("Page.enable", {}, child),
        ]);
        break;
      }
      case "Target.detachedFromTarget":
        this.frames.delete(detail.sessionId);
        break;
      case "Runtime.consoleAPICalled":
        this.log(
          detail.type,
          detail.args.map(remoteText).join(" "),
          ["assert", "error"].includes(detail.type)
        );
        break;
      case "Runtime.exceptionThrown": {
        const exception = detail.exceptionDetails;
        this.log("error", exception.exception?.description || exception.text, true);
        break;
      }
      case "Network.responseReceived": {
        const { status, url } = detail.response;
        this.log("network", status + " " + url, status >= 400);
        if (detail.type === "Document" && [401, 403, 429].includes(status)) {
          this.refusals.set(detail.loaderId, status);
          if (this.refusals.size > 20) this.refusals.delete(this.refusals.keys().next().value);
        }
        break;
      }
      case "Network.loadingFailed":
        this.log("network", detail.type + " " + detail.errorText, true);
        break;
      case "Page.javascriptDialogOpening":
        this.dialog = { ...detail, sessionId };
        if (this.nextDialog) {
          const choice = this.nextDialog;
          this.nextDialog = null;
          await this.answer(choice);
        } else this.interrupt(this.dialogError());
        break;
      case "Page.javascriptDialogClosed":
        this.dialog = null;
        break;
      case "Page.fileChooserOpened":
        this.chooser = { ...detail, sessionId };
        break;
      case "Page.screencastFrame":
        await this.command("Page.screencastFrameAck", { sessionId: detail.sessionId }, sessionId);
        break;
    }
  }
}

chrome.debugger.onEvent.addListener((target, event, detail) => {
  const page = pages.get(target.tabId);
  if (page) page.receive(target.sessionId, event, detail).catch((e) => page.log("error", e.message, true));
});
chrome.debugger.onDetach.addListener(({ tabId }, reason) => {
  if (!pages.has(tabId)) return;
  forget(tabId);
  if (reason === "canceled_by_user") chrome.storage.local.set({ paused: true });
});

export async function connectPage(tabId) {
  active();
  let page = pages.get(tabId);
  if (!page) {
    page = new Page(tabId);
    pages.set(tabId, page);
    page.ready = page.attach().catch(async (e) => {
      if (page === pages.get(tabId)) await forget(tabId, true);
      throw e;
    });
  }
  await page.ready;
  page.touch();
  return page;
}
