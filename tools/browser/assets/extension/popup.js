const $ = (id) => document.getElementById(id);
const local = chrome.storage.local;
const labels = {
  unpaired: ["等待配对", "在下方填入本机桥接程序的配对码。"],
  offline: ["桥接程序未连接", "请启动 zenpie-browser 并检查端口。扩展会自动重连。"],
  paused: ["已暂停", "已断开调试连接。恢复后，Agent 才能继续操作。"],
  invalid: ["端口无效", "请检查下方的端口。"],
  rejected: ["配对失败", "请确认两端的配对码一致，然后重新连接。"],
  ready: ["已连接", "已授权的 Agent 可在新标签中使用你的登录状态。原标签会保留。"],
};

async function show() {
  const [{ key, paused, upload }, { status }] = await Promise.all([
    local.get(["key", "paused", "upload"]),
    chrome.storage.session.get("status"),
  ]);
  const state = paused ? "paused" : !key ? "unpaired" : status?.state || "offline";
  const [label, hint] = labels[state] || labels.offline;
  $("state").textContent =
    state === "ready" ? [label, status.id, status.name].filter(Boolean).join(" · ") : label;
  $("hint").textContent = hint;
  $("connection").dataset.state = state;
  $("toggle").hidden = !key;
  $("toggle").textContent = paused ? "恢复" : state === "ready" ? "暂停" : "重连";
  $("key").placeholder = key ? "已保存，留空则保留" : "粘贴 64 位配对码";
  $("forget").hidden = !key;
  $("upload").checked = !!upload;
  $("upload").disabled = !key;
}

$("version").textContent = "v" + chrome.runtime.getManifest().version;
local.get(["port", "key"]).then(({ port, key }) => {
  $("port").value = port || 3697;
  $("pairing").open = !key;
});
$("settings").addEventListener("submit", async (e) => {
  e.preventDefault();
  const before = await local.get(["key", "port", "paused"]);
  const key = $("key").value.trim() || before.key;
  $("error").hidden = !!key && /^[a-f0-9]{64}$/i.test(key);
  if (!$("error").hidden) {
    $("error").textContent = "请输入完整的 64 位十六进制配对码。";
    $("key").focus();
    return;
  }
  const port = Number($("port").value);
  const changed = before.key && before.key !== key;
  const reset = changed ? { upload: false, profile: null } : {};
  await local.set({ key, port, paused: false, ...reset });
  $("key").value = "";
  $("pairing").open = false;
  if (before.key === key && before.port === port && !before.paused) {
    await chrome.runtime.sendMessage({ type: "reconnect" });
  }
});
$("toggle").onclick = async () => {
  const { state } = $("connection").dataset;
  if (state === "ready" || state === "paused") await local.set({ paused: state !== "paused" });
  else await chrome.runtime.sendMessage({ type: "reconnect" });
};
$("forget").onclick = async () => {
  await local.remove(["key", "profile", "upload", "paused"]);
  $("key").value = "";
  $("pairing").open = true;
};
$("upload").onchange = () => local.set({ upload: $("upload").checked });
chrome.storage.onChanged.addListener((changes, area) => {
  if ((area === "session" && changes.status) || area === "local") show();
});
show();
