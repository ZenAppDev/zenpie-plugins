# ZenPie Browser

让获得授权的 Agent 通过一个 MCP 工具 `browser` 使用本机 Chrome 或 Microsoft Edge。两个浏览器共用同一套扩展和本机桥接程序。扩展在独立标签组里操作网页，默认留在后台。选中用户自己的标签时，会在新标签里打开相同地址。登录状态通常可用，原标签未提交的内容、滚动位置和页面内存不会复制过去。

## 先了解连接方式

`Agent → ZenPie /mcp → tools-browser（Wasm） → 本机桥接程序 → 浏览器扩展 → 网页`

- `tools-browser` 0.0.2 可与其他 `tools` 槽位插件同时运行，按需加载。清单 [plugin.toml](plugin.toml) 声明 ABI 1.1、最低宿主 0.2.4，只允许通过宿主 HTTP 访问 `127.0.0.1`。托管模式需要同时支持「本机助手」的网关和桌面端，以及支持托管的新版桥接程序。
- `zenpie-browser` 是随包提供的本机可执行文件。Wasm 客体不能自行监听端口，由它在 `127.0.0.1:3697` 接受调用并转发到配对扩展。正常运行只需保持这个进程和浏览器开启，无需 Node.js 或远程调试端口。
- 扩展使用 Manifest V3 和 [Chromium 的调试子会话](https://developer.chrome.com/docs/extensions/reference/api/debugger#work-with-frames) 处理跨进程 iframe。请使用 Chrome 125+ 或基于 Chromium 125 及以上版本的桌面版 Microsoft Edge。扩展主动连接本机，使用 `debugger` 读取无障碍树、运行页面脚本和发送输入，用 `tabs`、`tabGroups` 和 `webNavigation` 管理标签及识别新页面来源。`storage` 和 `alarms` 用于配对和重连，`offscreen` 用于脚本沙箱和录像编码。没有申请全站内容脚本权限。

## 使用桌面端的本机助手

1. 下载当前平台对应的配套包并核对 `SHA256SUMS`。如果已安装 `tools-browser`，在解压目录执行 `node setup.cjs install-bridge`，macOS 也可双击 `Install-Bridge.command`。首次同时安装插件和桥接程序时，执行 `node setup.cjs install` 并重启网关。
2. 确认 `mcp-hub` 和 `tools-browser` 均已启用。进入「工具 → 本机助手」，启动浏览器桥接程序。网关只启动 `$ZENPIE_HOME/bin/zenpie-browser-bridge`（Windows 带 `.exe` 后缀）。安装脚本拒绝覆盖不同版本，升级前请先停止并移走旧程序。
3. 点击「查看配对码」。在 Chrome 的 `chrome://extensions` 或 Edge 的 `edge://extensions` 中开启开发者模式，加载包顶层的 `extension/`。将配对码和页面显示的端口填入扩展。配对码 30 秒后自动隐藏，按 Escape 可提前隐藏。
4. 在工具列表中只向可信的 Agent 分配 `browser`。网关负责管理进程，停止或重启会断开扩展并清空桥接程序的内存状态。网关退出时桥接程序自动停止，下次需要手动启动。

托管模式复用插件密钥池中的唯一有效配对码，空池会在监听成功后自动初始化。托管时无需运行 `Start.command` 或 `setup.cjs configure`。终端模式的配对文件可能与托管配置不同，请使用当前启动方式显示的配对码。端口已占用时，本机助手不会接管或终止其他进程。

## macOS 手动启动

请先核对实际运行的**本机网关**版本。0.1.1 网关使用旧的插件接口，需要先升级。桌面应用显示的版本号可能与独立网关不同。

1. 将本地包解压到固定目录，双击 `Install.command`。它需要 Node.js 22 或更新版本。按提示重启 ZenPie 网关，确保 `mcp-hub` 已启用。
2. 回到安装窗口，填入要授权的 Agent ID 和本机 ZenPie 管理密钥。安装助手会显示一条单独的浏览器配对码。暂时不想授权可以留空 Agent ID。
3. 双击 `Start.command`，保持窗口开启。在 Chrome 打开 `chrome://extensions`，或在 Edge 打开 `edge://extensions`。开启开发者模式，加载包顶层的 `extension/`，在扩展弹窗粘贴配对码。看到“已连接”后，让获授权的 Agent 调用 `browser` 的 `browsers` 动作。

日后只需启动桥接程序和浏览器。管理密钥和浏览器配对码用途不同，浏览器扩展只使用配对码。

## 本地安装与手动配置

使用当前平台的 `ZenPie-Browser-*.zip`。解压到固定目录，浏览器加载后需保留该目录。以下命令在解压后的目录执行。可先运行 `shasum -a 256 -c SHA256SUMS` 核对文件。

1. 确认 ZenPie 中已安装并启用 `mcp-hub`。在网关所在的本机执行 `node setup.cjs install`，然后重启 ZenPie 网关。安装助手需要 Node.js 22 或更新版本，会复制并核验 `plugin/` 到 `$ZENPIE_HOME/data/plugins/tools-browser`，并安装本机桥接程序。默认根目录为 `~/.zenpie`。遇到不同的旧版本会停止，不覆盖文件。也可以手动复制插件目录并直接运行包内程序。
2. 双击 macOS 包的 `Start.command`，或在终端执行 `./zenpie-browser`。首次启动在终端显示 64 位配对码，以后用 `./zenpie-browser --pair` 查看。保持桥接进程运行。
3. 在 Chrome 打开 `chrome://extensions`，或在 Edge 打开 `edge://extensions`。开启“开发者模式”，选择“加载已解压的扩展程序”（[Edge 安装说明](https://learn.microsoft.com/zh-cn/microsoft-edge/extensions/getting-started/extension-sideloading)），选中包顶层的 `extension/`。打开 ZenPie Browser 弹窗，粘贴配对码，点“保存并连接”，确认显示“已连接”。不要加载 `plugin/assets` 里的副本，以免浏览器写入文件改变已核验的插件摘要。
4. 将同一配对码保存到 ZenPie 的 `tools-browser` 密钥池 `browser`，再只向可信 Agent 分配 `browser`。当前版若没有通用工具插件的密钥编辑入口，可使用下方配置助手。**浏览器只需要配对码，切勿将 ZenPie 管理密钥粘贴到扩展或发送给 Agent。**

### 用配置助手启用并分配

从本机 ZenPie 获取有管理权限的密钥。以下示例针对 macOS 的 zsh 或 bash，输入时隐藏密钥。只在自己确认的本机网关运行，默认管理端口为 3626。

```sh
(
  printf 'ZenPie 管理密钥（输入隐藏） '
  read -rs ZENPIE_ADMIN_KEY
  printf '\n'
  export ZENPIE_ADMIN_KEY
  node setup.cjs configure --enable --agent codex
)
```

助手连接本机管理 API，核对已加载插件与包内摘要，读取本机桥接程序的配对码并写入宿主密钥池。管理密钥仅用于本次配置。`--enable` 允许确认并启用当前包，`--agent codex` 只在已有配置上增加指定 Agent。可换成其他实际 Agent ID，省略 `--agent` 则保留原分配。它不会安装其他插件、自动创建 API 密钥、修改 Agent 的配置文件或覆盖手动录入的密钥。已有全局或停用的分配需要在 ZenPie 中手动核对。

如果使用非默认端口，启动桥接程序与配置助手时都加 `--port 4700`，并在扩展中填入相同值。`--admin-port` 仅指 ZenPie 管理端口。网关部署在远程机器或单独的容器中时，回环地址通常不指向浏览器所在的电脑。请将插件、网关与桥接程序部署在同一台机器的同一网络环境中。

### 验证与切换浏览器

在已接入 ZenPie MCP 的 Agent 中调用以下参数，或请它“用 browser 列出当前配对的浏览器”。列出的名称和编号与扩展弹窗一致，如 `b1 Chrome` 和 `b2 Edge`。星号标出当前会话所选的浏览器。

```json
{"action":"browsers"}
```

要同时使用 Chrome 和 Edge，请在两边分别加载同一个 `extension/` 目录，填入同一配对码和端口。桥接程序只需启动一次。以下调用先选择 Edge 并列出标签，再切回 Chrome。

```jsonl
{"action":"use_browser","browser":"Edge"}
{"action":"tabs"}
{"action":"use_browser","browser":"Chrome"}
```

`Microsoft Edge` 和 `Edge` 都可以使用。若同时连接多个 Edge 资料，请用 `browsers` 返回的编号选择，例如 `{"action":"use_browser","browser":"b2"}`。切换只影响当前会话。选中的浏览器断开后，操作会停止，直到它恢复连接或你主动切换。重连后编号可能改变。

## 操作

| 用途 | action 与参数 |
| --- | --- |
| 选择浏览器 | `browsers`、`use_browser(browser)`。同名浏览器按 `b1` 这样的编号选择。 |
| 标签 | `tabs`、`tab_new(url?, front?)`、`tab_select(tab)`、`tab_close(tab?)`。使用 `t123` 这样的编号。仅用户要求时设置 `front: true`。 |
| 导航 | `navigate(url)`、`back`、`forward`、`reload` |
| 阅读 | `snapshot(interactive?, ref?, maxChars?)`、`text(maxChars?)`、`console(level?, limit?)` |
| 输入 | `click(ref, double?, button?, modifiers?)`、`type(ref, text, clear?, submit?, slowly?)`、`press(key, ref?)`、`hover(ref)`、`select(ref, values)` |
| 移动及文件 | `scroll(direction?, amount?, ref?)`、`drag(from, to)`、`upload(ref, paths)`。文件路径必须是本机绝对路径。 |
| 等待与弹窗 | `wait(text?, textGone?, url?, seconds?, timeout?)`、`dialog(accept?, promptText?)`。无弹窗时预设下一次应答。 |
| 截图 | `screenshot(ref?, fullPage?, png?, width?, height?, scale?, mobile?)`。默认 JPEG，尺寸只对当前截图生效。 |
| 录制 | `record_start`、`record_stop(format?)`。可导出 `mp4` 或 `gif`。 |
| 脚本 | `evaluate(script, ref?)` 在页面中执行表达式或函数。`run(code, args?)` 在无扩展 API 的独立沙箱中串行调用浏览器动作。 |

`tab` 可指定目标标签。可以用 `screenshot: true` 请求一张操作后的缩略图。完整参数见 `assets/extension/schema.json`。元素编号来自最近一次快照，例如 `e12`。页面变化用 `+`、`-`、`~` 表示增删改，随时可重新调用 `snapshot` 请求完整页面。

以下是依次发送给 `browser` 的示例。把示例中的网址、字段与按钮换成实际页面内容。

```jsonl
{"action":"tab_new","url":"https://example.com"}
{"action":"snapshot","interactive":true}
{"action":"screenshot","width":390,"height":844,"mobile":true,"png":true}
{"action":"tab_close"}
```

`run` 的 `code` 是异步函数体，`args` 可传任意 JSON 值。`browser.find` 支持字符串或正则表达式。每步成功返回文字，失败抛出异常。脚本返回值和 `console.log` 会出现在工具结果里。

```js
const [field] = await browser.find("搜索")
if (!field) return "没有找到搜索框"
await browser.type({ ref: field.ref, text: args.query, submit: true })
return await browser.text({ maxChars: 2000 })
```

## 权限和限制

- 只向可信的 Agent 开放。`tabs` 可读取普通网页的标题和地址。独立标签与用户共用网站登录状态，网页中的发帖、支付、删除、文件上传等行为仍可能改变真实数据。截图、日志、页面文字和脚本返回值会传给调用工具的 Agent。需要强隔离时请使用独立的浏览器资料目录。
- 只有扩展为本会话创建的标签才能被关闭。按密钥 ID、Agent 和宿主提供的会话标识区分调用方。同一密钥下的同一 Agent 并行任务请在每次调用中使用不同的 `session` 名称。该名称用于分组，不是访问凭证。只支持 HTTP、HTTPS 和 `about:blank`，不控制隐私窗口或浏览器内部页面。
- 上传默认关闭。打开“允许上传本机文件”后，获授权的 Agent 可以在网页中选择本机文件，请用完关闭。页面脚本 `evaluate` 使用网页本身的权限。`run` 的沙箱不能直接联网，调用的浏览器步骤仍可通过网页访问网络。单次脚本最多 60 步、45 秒，不支持在脚本里嵌套 `run`、切换浏览器或管理录制。
- 网关工具请求有时间预算，单次 `wait` 最多 50 秒。请求最大 512 KiB，响应最大 6 MiB。截图的宽高参数为 1 至 7680 CSS 像素、倍率不超过 4，单图最多 4000 万像素。大页面可用 `ref` 局部截图。
- 录像是页面操作后的逐帧记录，没有声音。最多同时录制 4 个会话，每个会话最多 300 帧或约 12 MiB 编码帧数据。画面可能包含敏感信息。导出后由桥接程序内存保存，单个文件上限 16 MiB，合计 64 MiB，最多 16 个，最长 30 分钟。拥有临时链接的本机进程可读取，程序退出后链接失效。缺少 H.264 编码支持时可重试 `record_stop` 并指定 `gif`。
- 终端启动时，默认配对码位于 `~/.config/zenpie-browser/pairing-key`，Unix 文件权限为 `0600`。可在专用环境使用 `ZENPIE_BROWSER_KEY` 指定 64 位十六进制配对码。托管时，网关通过子进程管道发送配对码。扩展保存在浏览器的本地存储，插件通过宿主密钥池获取。HTTP 只携带派生凭证，WebSocket 要求固定扩展来源和双向随机挑战验证。请勿分享配对码或上传密钥文件。

## 排查与停用

| 现象 | 处理方式 |
| --- | --- |
| 工具列表没有 `browser` | 确认插件和 `mcp-hub` 已启用，API 密钥绑定的 Agent 与工具分配一致，重新连接 MCP 客户端。 |
| `BROWSER_OFFLINE` 或配对失败 | 核对桥接进程、三处端口和配对码。不同浏览器可使用同一配对码。扩展会自动重连，也可点击“重连”。 |
| `STALE_REF` 或 `UNACTIONABLE` | 刷新快照，核对元素编号、遮挡、文件上传开关和标签归属。 |
| `BUSY` 或 `OUTCOME_UNKNOWN` | 等待上一动作结束，再读取页面确认效果。请勿直接重复提交、付款等操作。 |

临时停止可在扩展中点击“暂停”，或在浏览器调试提示条上取消。取消配对会清除扩展保存的配对码和标签归属，不关闭现有页面。要移除插件，先撤销工具分配、移除密钥池中相应配对码、停用插件，停止桥接程序并移除扩展。轮换配对码时先停止桥接程序，移走旧配对文件，重启后在两端重新配对。

## 从源码构建与测试

在 `zenpie-plugins` 仓库根目录执行。需要带 `wasm32-unknown-unknown` 目标的 Rust stable、Bash、tar、zip 和 shasum。

```sh
bash tools/browser/bundle.sh
cargo test --locked -p tools-browser -p zenpie-browser
node --test tools/browser/tests/*.test.cjs
```

生成的 `dist/ZenPie-Browser-<平台>-<架构>/` 包含桥接程序、插件包、解压版插件、独立扩展、安装助手和校验文件。若只构建插件，运行 `cargo xtask build --only tools-browser`。原生桥接程序单独使用 `cargo build --locked -p zenpie-browser` 构建。

浏览器回归使用 Node.js 22+、Playwright 和临时浏览器资料目录，只访问本机测试页。将 Playwright 放在仓库外即可运行。

```sh
QA="$(mktemp -d)"
npm install --prefix "$QA" playwright
PLAYWRIGHT_BROWSERS_PATH="$QA/browsers" "$QA/node_modules/.bin/playwright" install chromium --no-shell
cargo build --locked -p zenpie-browser
PLAYWRIGHT_BROWSERS_PATH="$QA/browsers" NODE_PATH="$QA/node_modules" node tools/browser/tests/e2e.cjs
```

设置 `BROWSER_TEST_EDGE` 为本机 Edge 可执行文件路径，会在 Edge 中运行全部 28 个动作，并启动 Chrome 验证跨浏览器切换和断线后的会话归属。以下为 macOS 示例，沿用上面的临时目录。

```sh
BROWSER_TEST_EDGE="/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge" \
  PLAYWRIGHT_BROWSERS_PATH="$QA/browsers" NODE_PATH="$QA/node_modules" node tools/browser/tests/e2e.cjs
```

测试使用支持 `Extensions.loadUnpacked` 的新版浏览器，扩展调试仅用于 Playwright 管道连接的一次性资料目录。日常使用无需调试启动参数。设置 `BROWSER_TEST_LONG=1` 还会验证脚本超时和长等待。`BROWSER_TEST_EXECUTABLE` 可指定 Chrome 可执行文件，`BROWSER_BRIDGE_BIN` 可指定桥接程序。

全链路回归还需在 ZenPie 主仓的 `tests/scenes/in-box.sh` 隔离环境中设置 `ZENPIE_TEST_BIN` 和 `ZENPIE_TEST_PACKAGES`，后者放入 `cargo xtask pack --only tools-browser,mcp-hub` 生成的两个插件包。该模式在 4625/4626 端口临时启动测试网关，并创建独立密钥和目录。Unix 下再设置 `ZENPIE_TEST_MANAGED=1` 可让测试网关托管桥接程序，验证复用已有配对码后运行全部动作。

## 许可

本插件和配套扩展使用项目的 [MIT 许可证](LICENSE)。
