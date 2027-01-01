// 仅为主仓的隔离场景启动 debug 桌面程序。测试文件来自临时 HOME，未创建任何 Agent 调用密钥。
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { spawn } = require("node:child_process");
const { once } = require("node:events");
const { setTimeout: delay } = require("node:timers/promises");

// 这段函数会在真实 WebView 的 ZENPIE_VERIFY_SCRIPT 入口执行，无需启动开发服务器。
async function scenario({ resume, capture }) {
  const call = (cmd, args = {}) => window.__TAURI_INTERNALS__.invoke("dispatch", { cmd, args });
  const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const element = (name) => document.querySelector('[data-t="' + name + '"]');
  // 与主仓 gallery 一致。WebKit 会暂停后台窗口的过渡，截图前让样式停在已选状态。
  if (capture) {
    const still = document.createElement("style");
    still.textContent = "*, *::before, *::after { transition: none !important; animation: none !important; }";
    document.head.append(still);
    const settle = () => { still.disabled = !document.hidden; };
    document.addEventListener("visibilitychange", settle);
    settle();
  }
  let step = "initialize";
  const ready = async (name, enabled = true) => {
    step = name;
    for (let i = 0; i < 120; i++) {
      const item = element(name);
      if (item && Boolean(item.disabled) !== enabled) return item;
      await pause(75);
    }
    throw Error(name);
  };
  const click = async (name) => {
    (await ready(name)).click();
    await pause(100);
  };
  const state = () => call("assistants", { request: { action: "status" } });
  const keyPicker = () => document.querySelector('[data-t^="sessions-key-"]');
  const screenshot = async (name) => {
    if (!capture) return;
    if (element("assistant-code")) throw Error("pairing code visible");
    if (document.querySelectorAll('[data-t^="sessions-source-"][aria-checked="true"]').length !== 5)
      throw Error("missing source");
    await pause(350);
    await call("verify_capture_png", { name: name + ".png" });
  };
  let ok = false;
  try {
    await click("nav:ext");
    await click("view:assistants");
    if (!resume) {
      await ready("sessions-start", false);
      await click("browser-start");
      await ready("browser-stop");
      if (element("sessions-project") || element("sessions-choose")) throw Error("unexpected folder picker");
      if (keyPicker()) throw Error("unexpected key picker");
      await click("sessions-trust");
      await ready("sessions-start", false);
      await click("sessions-trust");
      for (const source of ["codex", "claude", "cursor", "opencode", "kimi"]) {
        await click("sessions-source-" + source);
      }
      await ready("sessions-start", false);
      await click("sessions-trust");
      await ready("sessions-start");
      await screenshot("ready");
      await click("sessions-start");
    }
    await ready("sessions-stop");
    const snapshot = await state();
    const { browser, sessions } = snapshot;
    step = "grants";
    if (
      !browser.running ||
      !sessions.running ||
      "project" in sessions ||
      sessions.sources.length !== 5 ||
      "keys" in snapshot ||
      "keys" in sessions ||
      element("sessions-source-kimi").getAttribute("aria-checked") !== "true" ||
      keyPicker() ||
      !element("sessions-restart").disabled ||
      element("assistant-code")
    )
      throw Error(step);
    if (!resume) {
      await screenshot("running");
      ok = true;
      return;
    }
    await click("sessions-source-kimi");
    await click("sessions-trust");
    await click("sessions-restart");
    await ready("sessions-stop");
    const next = await state();
    step = "restart";
    if (next.sessions.pid === sessions.pid || next.sessions.sources.includes("kimi")) throw Error(step);
    await click("sessions-stop");
    await ready("browser-stop");
    await click("browser-stop");
    await ready("browser-start");
    await click("view:all");
    await click("view:assistants");
    await ready("sessions-start", false);
    step = "reopen";
    ok =
      !element("sessions-project") &&
      !element("assistant-code") &&
      !keyPicker() &&
      element("sessions-source-codex").getAttribute("aria-checked") === "false";
  } finally {
    // 验证报告只保留步骤名与结果，禁止写入完整快照或配对码。
    await call("verify_write_json", { name: "result.json", data: { step, ok } });
    await call("verify_exit");
  }
}

async function verifyWindow(children, env, gateway, resume) {
  const dir = fs.mkdtempSync(path.join(env.HOME, "window-"));
  const script = path.join(dir, "driver.js");
  const dest = !resume && process.env.ZENPIE_TEST_CAPTURE_DIR;
  fs.writeFileSync(script, "(" + scenario.toString() + ")(" + JSON.stringify({ resume, capture: !!dest }) + ");");
  const child = spawn(process.env.ZENPIE_TEST_GUI, ["--gui"], {
    stdio: "ignore",
    env: {
      ...env,
      ZENPIE_GATEWAY_BIN: gateway,
      ZENPIE_NO_FOCUS: "1",
      ZENPIE_VERIFY_DIR: dir,
      ZENPIE_VERIFY_SCRIPT: script,
      ZENPIE_EXIT_AFTER_MS: "45000",
    },
  });
  children.push(child);
  await Promise.race([once(child, "close"), delay(50000, null, { ref: false })]);
  const file = path.join(dir, "result.json");
  assert.ok(fs.existsSync(file), "桌面端未返回结果，请检查是否使用 debug 版");
  const result = JSON.parse(fs.readFileSync(file, "utf8"));
  assert.ok(result.ok, "桌面联调失败于 " + result.step);
  if (dest) {
    for (const file of ["ready.png", "running.png"]) fs.copyFileSync(path.join(dir, file), path.join(dest, file));
  }
}

async function desktop(children, env, gateway) {
  await verifyWindow(children, env, gateway, false);
  // 保持网关运行，创建全新的桌面进程，检查授权来自网关而非页面缓存。
  await verifyWindow(children, env, gateway, true);
  console.log("已验证无调用密钥时仅选择来源和确认脚本即可启动，关窗重连、双助手启停和页面清理正常");
}

module.exports = { desktop };
