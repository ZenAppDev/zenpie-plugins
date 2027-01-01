// 真实浏览器回归。只加载临时资料目录和临时密钥，不连接日常浏览器。
// 默认直接调用桥接程序。设置 ZENPIE_TEST_BIN 和 ZENPIE_TEST_PACKAGES 时改走隔离网关的 /mcp。
// 以下全局变量只用于 Playwright 在隔离的浏览器中执行的回调。
/* global ImageDecoder, document, chrome */
const { chromium } = require("playwright");
const { spawn } = require("node:child_process");
const { once } = require("node:events");
const { setTimeout: delay } = require("node:timers/promises");
const { createHash, randomBytes } = require("node:crypto");
const assert = require("node:assert/strict");
const path = require("node:path");
const fs = require("node:fs");
const os = require("node:os");
const http = require("node:http");

const bin = process.env.BROWSER_BRIDGE_BIN || path.resolve(__dirname, "../../../target/debug/zenpie-browser");
const extension = path.resolve(__dirname, "../assets/extension");
const actions = require("../assets/extension/schema.json").properties.action.enum;
const key = randomBytes(32).toString("hex");
const hash = (s) => createHash("sha256").update(s).digest("hex");
const dir = fs.mkdtempSync(path.join(os.tmpdir(), "zpb-test-"));
const file = path.join(dir, "example.txt");
const browsers = [];
const primary = process.env.BROWSER_TEST_EDGE ? "Edge" : "Chrome";
const covered = new Set();
let bridge, zen, port, url;
const page = fs.readFileSync(path.join(__dirname, "page.html"), "utf8");
let networkCalls = 0;
const site = http.createServer((req, res) => {
  if (req.url === "/isolation") networkCalls++;
  res.writeHead(req.url === "/denied" ? 403 : 200, { "Content-Type": "text/html; charset=utf-8" });
  if (req.url === "/frames") {
    return res.end(`<iframe src="/inside"></iframe><iframe src="http://localhost:${site.address().port}/remote"></iframe>
      <div id="shadow"></div>
      <script>
        const root = document.querySelector("#shadow").attachShadow({mode: "open"});
        root.innerHTML = '<button onclick="document.title=this.innerText">组件按钮</button>';
      </script>`);
  }
  if (req.url === "/inside" || req.url === "/remote") {
    return res.end(
      `<label>${req.url === "/inside" ? "同源" : "跨域"}姓名<input onclick="this.dataset.hit=1"></label>`
    );
  }
  res.end(page);
});

async function listen(server) {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return server.address().port;
}

async function start() {
  const probe = http.createServer();
  port = await listen(probe);
  await new Promise((resolve) => probe.close(resolve));
  url = "http://127.0.0.1:" + (await listen(site));
  fs.writeFileSync(file, "ZenPie test fixture");
  if (process.env.ZENPIE_TEST_MANAGED === "1") {
    assert.ok(process.env.ZENPIE_TEST_BIN);
    zen = await require("./gateway.cjs").start(key, port, dir, bin);
    return;
  }
  bridge = spawn(bin, ["--port", String(port)], {
    stdio: ["ignore", "ignore", "pipe"],
    env: { ...process.env, ZENPIE_BROWSER_KEY: key },
  });
  const [output] = await Promise.race([
    once(bridge.stderr, "data"),
    once(bridge, "exit").then(() => {
      throw new Error("桥接程序启动失败");
    }),
  ]);
  assert.match(String(output), new RegExp("127.0.0.1:" + port));
  if (process.env.ZENPIE_TEST_BIN) zen = await require("./gateway.cjs").start(key, port, dir);
}

// 这里用 HTTP 客户端模拟宿主，普通网页请求会被桥接程序拒绝。
function post(args, extraHeaders) {
  const headers = {
    "Content-Type": "application/json",
    Authorization: "Bearer " + hash("zenpie-browser/http/v1/" + key),
    ...extraHeaders,
  };
  const body = JSON.stringify({ session: hash(args.session || "default"), args });
  return new Promise((resolve, reject) => {
    const req = http.request(
      { host: "127.0.0.1", port, path: "/v1/browser", method: "POST", headers },
      (res) => {
        let text = "";
        res.on("data", (chunk) => (text += chunk));
        res.on("end", () => resolve({ status: res.statusCode, text }));
      }
    );
    req.on("error", reject);
    req.end(body);
  });
}

async function call(action, args = {}, error) {
  const r = zen ? await zen.call(action, args) : JSON.parse((await post({ action, ...args })).text);
  const text = r.content
    .filter((p) => p.type === "text")
    .map((p) => p.text)
    .join("\n");
  if (error) {
    assert.equal(r.isError, true, action + " 应被拒绝 " + text.slice(0, 150));
    assert.match(text, error);
  } else {
    assert.ok(!r.isError, action + " " + text.slice(0, 500));
    covered.add(action);
  }
  return { text, image: r.content.find((p) => p.type === "image") };
}

async function ui(label, product = primary) {
  // 在一次性测试资料中通过管道加载扩展。正式版浏览器可能忽略 --load-extension。
  const executablePath =
    product === "Edge" ? process.env.BROWSER_TEST_EDGE : process.env.BROWSER_TEST_EXECUTABLE;
  const ctx = await chromium.launchPersistentContext(path.join(dir, label), {
    headless: true,
    channel: "chromium",
    executablePath,
    viewport: { width: 1180, height: 790 },
    ignoreDefaultArgs: ["--disable-extensions"],
    args: [
      "--enable-unsafe-extension-debugging",
      "--no-first-run",
      "--disable-background-networking",
      "--use-mock-keychain",
    ],
  });
  browsers.push(ctx);
  const cdp = await ctx.browser().newBrowserCDPSession();
  const { id: extensionId } = await cdp.send("Extensions.loadUnpacked", { path: extension });
  await cdp.detach();
  const root = "chrome-extension://" + extensionId + "/";
  const predicate = (worker) => worker.url() === root + "background.js";
  const sw =
    ctx.serviceWorkers().find(predicate) ||
    (await ctx.waitForEvent("serviceworker", { predicate, timeout: 10000 }));
  const popup = await ctx.newPage();
  await popup.goto(root + "popup.html");
  const state = (name) => popup.locator('#connection[data-state="' + name + '"]').waitFor({ timeout: 9000 });
  const pair = async (secret) => {
    await popup.locator("#pairing").evaluate((e) => (e.open = true));
    await popup.locator("#key").fill(secret);
    await popup.locator("#port").fill(String(port));
    await popup.locator("#save").click();
  };
  await state("unpaired");
  if (label === "first") {
    await pair("0".repeat(64));
    await state("rejected");
  }
  await pair(key);
  await state("ready");
  const status = await popup.locator("#state").innerText();
  const id = status.match(/b\d+/)[0];
  assert.ok(status.endsWith(" · " + product), "浏览器识别错误，扩展显示 " + status);
  assert.ok((await call("browsers")).text.includes(id + " " + product + " ·"), "桥接程序的浏览器名称不匹配");
  console.log(product, ctx.browser().version(), id, "配对成功");
  return { ctx, popup, sw, id, state };
}

async function decode(p, format, text) {
  const link = text.match(/http:\/\/127\.0\.0\.1:\d+\/recordings\/[a-f0-9]+\.(gif|mp4)/)?.[0];
  assert.ok(link?.endsWith("." + format), text);
  const r = await fetch(link);
  assert.equal(r.status, 200);
  assert.equal(r.headers.get("cache-control"), "no-store");
  const data = Buffer.from(await r.arrayBuffer()).toString("base64");
  const info = await p.evaluate(
    async ({ format, data }) => {
      const bytes = Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
      if (format === "gif") {
        const d = new ImageDecoder({ data: bytes, type: "image/gif" });
        await d.tracks.ready;
        const { image } = await d.decode({ frameIndex: 1 });
        return [image.displayWidth, image.displayHeight, d.tracks.selectedTrack.frameCount];
      }
      const v = document.createElement("video");
      v.muted = true;
      await new Promise((resolve, reject) => {
        const t = setTimeout(() => reject(new Error("MP4 解码超时")), 5000);
        v.onloadeddata = () => {
          v.currentTime = 1.5;
        };
        v.onseeked = () => {
          clearTimeout(t);
          resolve();
        };
        v.onerror = () => reject(new Error(v.error.message));
        v.src = URL.createObjectURL(new Blob([bytes], { type: "video/mp4" }));
      });
      URL.revokeObjectURL(v.src);
      return [v.videoWidth, v.videoHeight, v.duration];
    },
    { format, data }
  );
  assert.ok(info[0] > 0 && info[1] > 0 && info[2] >= 2, JSON.stringify(info));
  console.log(format, "已解码", info);
}

function ref(snapshot, name) {
  const line = snapshot.split("\n").find((s) => s.includes(name) && s.includes("[ref="));
  assert.ok(line, "快照中没有 " + name + "\n" + snapshot.slice(0, 1200));
  return line.match(/\[ref=(e\d+)\]/)[1];
}
const evaluate = async (script, args) => JSON.parse((await call("evaluate", { script, ...args })).text);
const tabId = (text) => text.match(/Tab (t\d+)/)[1];

async function switchBrowsers(edge) {
  const chrome = await ui("companion", "Chrome");
  const separate = { session: "another-agent-task" };
  await call("use_browser", { browser: "Chrome", ...separate });
  await call("tab_new", { url: url + "/parallel", ...separate });
  await call("use_browser", { browser: "Chrome" });
  await call("tab_new", { url: url + "/chrome" });
  assert.equal(await evaluate("location.pathname"), "/chrome");
  await call("use_browser", { browser: "Microsoft Edge" });
  assert.equal(await evaluate("location.pathname"), "/second");
  assert.equal(await evaluate("location.pathname", separate), "/parallel");
  await edge.popup.locator("#toggle").click();
  await edge.state("paused");
  await call("tabs", {}, /已断开/);
  assert.equal(await evaluate("location.pathname", separate), "/parallel");
  await edge.popup.locator("#toggle").click();
  await edge.state("ready");
  assert.equal(await evaluate("location.pathname"), "/second");
  await call("tab_close", separate);
  await call("use_browser", { browser: "chrome" });
  assert.equal(await evaluate("location.pathname"), "/chrome");
  await call("tab_close");
  await call("use_browser", { browser: "Edge" });
  await chrome.ctx.close();
  browsers.pop();
  console.log("Edge 与 Chrome 同时在线、会话隔离和重连路由通过");
}

async function test() {
  await start();
  for (const [headers, status] of [
    [{ Authorization: "Bearer test" }, 401],
    [{ Origin: "https://example.test" }, 403],
    [{ Host: "example.test" }, 403],
    [{ "Sec-Fetch-Site": "same-origin" }, 403],
  ])
    assert.equal((await post({ action: "tabs" }, headers)).status, status);
  await call("browsers", {}, /OFFLINE/);
  const { popup, sw, ctx, state, id } = await ui("first");
  await call("use_browser", { browser: primary });
  assert.ok((await call("browsers")).text.includes("* " + id + " " + primary));
  await call("use_browser", { browser: id });
  await call("use_browser", { browser: "missing" }, /未找到/);
  console.log("配对和本机访问限制通过");

  const user = await ctx.newPage();
  await user.goto(url + "/user");
  await user.fill("#name", "原标签");
  const original = await sw.evaluate(async () => {
    const tab = (await chrome.tabs.query({})).find((t) => t.url.endsWith("/user"));
    const group = await chrome.tabs.group({ tabIds: [tab.id] });
    await chrome.tabGroups.update(group, { title: "ZenPie" });
    return "t" + tab.id;
  });
  const blocked = await user.evaluate(
    async (port) =>
      new Promise((resolve) => {
        const ws = new WebSocket("ws://127.0.0.1:" + port + "/v1/extension");
        ws.onopen = () => {
          ws.close();
          resolve(false);
        };
        ws.onerror = () => resolve(true);
      }),
    port
  );
  assert.equal(blocked, true, "网页不应被允许连接扩展通道");
  await call("tab_close", { tab: original }, /UNACTIONABLE/);
  const copy = tabId((await call("tab_select", { tab: original })).text);
  assert.notEqual(copy, original);
  await evaluate("document.querySelector('#name').value='副本'");
  assert.equal(await user.inputValue("#name"), "原标签");
  await call("tab_close", { tab: copy, session: "other" }, /UNACTIONABLE/);
  await call("tab_select", { tab: copy, session: "other" }, /UNACTIONABLE/);
  await call("tab_close", { tab: copy });
  for (const bad of [
    "chrome://settings",
    "edge://settings",
    "edge://extensions",
    "file:///tmp/test",
    "javascript:alert(1)",
    "data:text/html,x",
  ]) {
    await call("tab_new", { url: bad }, /PAGE_BLOCKED/);
  }
  const tab = tabId((await call("tab_new")).text);
  await call("navigate", { url: url + "/first" });
  await call("navigate", { url: url + "/second" });
  assert.match((await call("back")).text, /\/first/);
  assert.match((await call("forward")).text, /\/second/);
  await call("reload");
  assert.equal(await evaluate("location.pathname"), "/second");
  assert.match((await call("tabs")).text, new RegExp("\\* " + tab));
  console.log("用户原标签、会话归属和导航通过");

  for (const action of ["browsers", "use_browser"]) {
    const result = await call(action, { browser: id, screenshot: true, tab });
    assert.match(result.text, new RegExp(id));
    assert.equal(result.image.mimeType, "image/jpeg");
  }
  const snapshot = (await call("snapshot", { interactive: true })).text;
  const field = ref(snapshot, "姓名"),
    submit = ref(snapshot, "提交"),
    upload = ref(snapshot, "附件");
  await call("click", { ref: "e99999" }, /STALE_REF/);
  await call("type", { ref: field, text: "无效尺寸", width: 0, screenshot: true }, /BAD_ARGS/);
  assert.equal(await evaluate("el => el.value", { ref: field }), "");
  await call("record_start");
  const preview = await call("type", { ref: field, text: "张三", slowly: true, screenshot: true });
  assert.equal(preview.image.mimeType, "image/jpeg");
  await call("type", { ref: field, text: "!", clear: false });
  assert.equal(await evaluate("el => el.value", { ref: field }), "张三!");
  const movie = await call("record_stop", { screenshot: true });
  assert.ok(movie.image);
  await decode(user, "mp4", movie.text);
  await call("press", { ref: field, key: "Backspace" });
  assert.equal(await evaluate("el => el.value", { ref: field }), "张三");
  await call("select", { ref: ref(snapshot, "城市"), values: ["上海"] });
  assert.equal(await evaluate("document.querySelector('#city').value"), "sh");
  await call("hover", { ref: submit });
  assert.equal(await evaluate("window.hovered"), true);
  await call("click", { ref: submit });
  assert.match((await call("text")).text, /你好，张三/);
  assert.match((await call("snapshot", { ref: field })).text, /姓名/);
  await call("wait", { text: "你好", textGone: "尚未提交", url: "/second", timeout: 2 });
  await call("wait", { text: "不会出现", timeout: 0.2 }, /WAIT_TIMEOUT/);
  await call("wait", { seconds: 51 }, /BAD_ARGS/);
  await call("screenshot", { width: 7680, height: 7680 }, /BAD_ARGS/);
  await call("wait", {}, /BAD_ARGS/);
  await call("drag", { from: ref(snapshot, "起点"), to: ref(snapshot, "终点") });
  assert.equal(await evaluate("window.dragged"), true);
  await call("dialog", { accept: true, promptText: "对话测试" });
  await call("click", { ref: ref(snapshot, "询问") });
  assert.equal(await evaluate("window.answer"), "对话测试");
  // 由扩展应答，防止 Playwright 自动关闭未处理的原生弹窗。
  ctx.once("dialog", () => {});
  await call("evaluate", { script: "window.answer = prompt('手动应答')" }, /DIALOG_OPEN/);
  await call("dialog", { accept: false });
  assert.equal(await evaluate("window.answer"), null);
  await evaluate("console.error('QA log');true");
  assert.match((await call("console", { level: "errors" })).text, /QA log/);
  console.log("键鼠、拖动、表单、弹窗、控制台和等待通过");

  await call("upload", { ref: upload, paths: [file] }, /上传已关闭/);
  await popup.locator("#upload").check();
  await call("upload", { ref: upload, paths: ["not-absolute"] }, /BAD_ARGS/);
  await call("upload", { ref: upload, paths: [file] });
  assert.equal(
    await evaluate("async () => await document.querySelector('#file').files[0].text()"),
    "ZenPie test fixture"
  );
  await popup.locator("#upload").uncheck();
  console.log("文件上传开关和内容通过");

  await call("scroll", { amount: 450, direction: "down" });
  assert.ok((await evaluate("scrollY")) > 0);
  await call("scroll", { ref: field });
  const shot = (await call("screenshot", { width: 390, height: 844, mobile: true, png: true })).image;
  assert.equal(shot.mimeType, "image/png");
  const png = Buffer.from(shot.data, "base64");
  assert.deepEqual([png.readUInt32BE(16), png.readUInt32BE(20)], [390, 844]);
  assert.ok((await evaluate("innerWidth")) > 390);
  assert.ok((await call("screenshot", { ref: field })).image.data.length > 100);
  assert.ok((await call("screenshot", { fullPage: true })).image.data.length > 100);
  await call("run", { code: "await browser.navigate({})" }, /BAD_ARGS/);
  await call("run", { code: "await browser.type({ref:args})", args: field }, /BAD_ARGS/);
  assert.equal(await evaluate("el => el.value", { ref: field }), "张三");
  await call("run", { code: "await browser.run({code:'return 1'})" }, /BAD_ARGS/);
  await call(
    "run",
    { code: "await browser.upload({ref:args.ref,paths:[args.file]})", args: { ref: upload, file } },
    /上传已关闭/
  );
  assert.equal((await call("run", { code: "return typeof self.chrome?.runtime" })).text, "undefined");
  const network = await call("run", {
    code: "try { await fetch(args, {mode:'no-cors'}); return false } catch { return true }",
    args: url + "/isolation",
  });
  assert.equal(network.text, "true");
  assert.equal(networkCalls, 0);
  const data = { toString: null, valueOf: false, flag: "有效" };
  assert.equal((await call("run", { code: "return args.flag", args: data })).text, data.flag);
  await call("record_start");
  const script = await call("run", {
    code:
      "const [f] = await browser.find('姓名'); await browser.type({ref:f.ref,text:args}); " +
      "const [b] = await browser.find(/提交/); await browser.click(b.ref); return await browser.text()",
    args: "ZenPie",
  });
  assert.match(script.text, /你好，ZenPie/);
  await decode(user, "gif", (await call("record_stop", { format: "gif" })).text);
  console.log("截图、脚本沙箱和录制通过");

  if (process.env.BROWSER_TEST_LONG === "1") {
    await call("evaluate", { script: "new Promise(() => {})" }, /OUTCOME_UNKNOWN/);
    assert.equal(await evaluate("location.pathname"), "/second");
    await call("run", { code: "await new Promise(() => {})" }, /45 秒/);
    assert.equal(await evaluate("location.pathname"), "/second");
    const before = Date.now();
    await call("wait", { seconds: 50 });
    assert.ok(Date.now() - before >= 49900);
    console.log("页面脚本、沙箱超时恢复和 50 秒等待通过");
  }

  await call("tab_close", { tab: "" }, /BAD_ARGS/);
  const next = await call("click", { ref: ref(snapshot, "另开") });
  assert.match(next.text, /\/opened/);
  assert.notEqual(tabId(next.text), tab);
  assert.equal(await evaluate("location.pathname"), "/opened");
  await call("tab_close");
  assert.equal(await evaluate("location.pathname"), "/second");
  await call("tab_select", { tab });
  // 两个同名按钮互换位置，再用原编号点击，必须仍然命中原来的节点。
  await evaluate(`() => {
    for (const id of ["first", "second"]) {
      const button = document.createElement("button");
      button.id = id;
      button.textContent = "同名控件";
      button.onclick = () => window.chosen = id;
      document.body.prepend(button);
    }
  }`);
  const old = ref((await call("snapshot")).text, "同名控件");
  await evaluate("document.body.prepend(document.getElementById('first'))");
  await call("snapshot");
  await call("click", { ref: old });
  assert.equal(await evaluate("window.chosen"), "second");
  await evaluate("document.querySelector('#second').remove()");
  await call("click", { ref: old }, /STALE_REF/);
  await call("reload");
  await call("click", { ref: submit }, /STALE_REF/);
  console.log("同名控件重排、删除和重载后的引用校验通过");
  await call("tab_new", { url: url + "/frames" });
  const frames = (await call("snapshot")).text;
  for (const name of ["同源姓名", "跨域姓名"]) {
    const field = ref(frames, name);
    await call("click", { ref: field });
    assert.equal(await evaluate("el => el.dataset.hit", { ref: field }), "1");
    await call("type", { ref: field, text: name });
    assert.equal(await evaluate("el => el.value", { ref: field }), name);
  }
  await call("click", { ref: ref(frames, "组件按钮") });
  assert.equal(await evaluate("document.title"), "组件按钮");
  await call("navigate", { url: url + "/denied" }, /SITE_REFUSED/);
  await call("tab_close");
  console.log("同源与跨域 iframe、Shadow DOM 及网站拒绝访问的提示通过");
  const second = await ui("second");
  assert.notEqual(second.id, id);
  await call("use_browser", { browser: primary }, /同名/);
  assert.equal(await evaluate("location.pathname"), "/second");
  await call("use_browser", { browser: second.id });
  await call("tab_new", { url: url + "/other" });
  assert.equal(await evaluate("location.pathname"), "/other");
  await call("tab_close");
  await call("use_browser", { browser: id });
  await second.ctx.close();
  browsers.pop();
  if (primary === "Edge") await switchBrowsers({ popup, state });
  const waiting = call("wait", { seconds: 2 }, /OUTCOME_UNKNOWN/);
  await delay(250);
  await call("text", {}, /BUSY/);
  await popup.locator("#toggle").click();
  await state("paused");
  await waiting;
  await call("tabs", {}, /OFFLINE/);
  await popup.locator("#toggle").click();
  await state("ready");
  assert.equal(await evaluate("location.pathname"), "/second");
  await call("tab_close", { tab });
  assert.equal(await user.inputValue("#name"), "原标签");
  await popup.locator("#pairing").evaluate((e) => (e.open = true));
  await popup.locator("#forget").click();
  await state("unpaired");
  await call("browsers", {}, /OFFLINE/);
  assert.deepEqual([...covered].sort(), [...actions].sort());
  console.log("全部", covered.size, "项操作、切换浏览器、断开与恢复通过");
}

test()
  .catch((e) => {
    console.error(e);
    process.exitCode = 1;
  })
  .finally(async () => {
    for (const ctx of browsers) await ctx.close();
    if (zen) await zen.close();
    bridge?.kill();
    site.close();
    fs.rmSync(dir, { recursive: true, force: true });
  });
