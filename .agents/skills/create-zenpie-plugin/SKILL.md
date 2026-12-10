---
name: create-zenpie-plugin
description: 在 zenpie-plugins 仓库中新建（或补齐）一个 ZenPie 插件的完整指引：选槽位与目录、编写 plugin.toml / Cargo.toml / src/lib.rs / icon.svg / README.md、接入 workspace、实现 WIT 导出（含 ABI 1.0 / 1.1）、单测，并用 cargo xtask 跑通与 CI 相同的校验。用户提到「新建插件」「加一个 provider / agent / middleware / observer / protocol 插件」「create plugin」「scaffold plugin」或要修改 plugin.toml 清单时使用。
---

# 新建 ZenPie 插件

本仓库每个插件 = 一个分类目录下的独立 crate，编译为 Core Wasm（`wasm32-unknown-unknown` + `wasmi`），
由宿主按 `plugin.toml` 做 Stage 0 清单校验、Stage 4 模块校验后加载。规则全部来自主仓 `zenpie-host`，
`cargo xtask check` 复用同一套代码，**本地 xtask 通过 ≈ CI 通过**。

参考资料（按需读取）：

- [references/manifest.md](references/manifest.md)：`plugin.toml` 全字段与校验规则
- [references/slots.md](references/slots.md)：8 类槽位各自要导出的 WIT 函数、入参键名、可用宿主能力
- [references/templates.md](references/templates.md)：可直接复制的文件模板
- 权威来源（主仓 `../zenpie`，若存在）：`wit/zenpie-plugin.wit`、`crates/zenpie-host/src/manifest.rs`、
  `docs/specs/core-wasm-abi.md`、`docs/architecture/03-plugin-abi.md`

## 第 1 步：确定槽位、目录与 id

先向用户确认（不清楚就问）：插件做什么、属于哪个槽位、需要访问哪些外部主机、是否要持久化状态。

| 槽位 `slot` | 基数 | 目录 | id 约定 | 运行宿主 | 参考实现 |
| --- | --- | --- | --- | --- | --- |
| `router` | exclusive | `core/<name>/` | 如 `router-core` | zenpied | `core/router-core` |
| `protocol` | exclusive | `core/<name>/` | 如 `protocol-<name>` | zenpied | `core/protocol-bridge`（ABI `1.1`） |
| `mcp` | exclusive | `core/<name>/` | 如 `mcp-<name>` | zenpied | `core/mcp-hub`（官方独立 Wasm 插件；宿主保留兼容回退） |
| `skills` | exclusive | `core/<name>/` | 如 `skills-<name>` | zenpie-agent | `core/skills-hub`（官方独立 Wasm 插件，按需只读 `$ZENPIE_SKILLS/**`） |
| `provider` | multi | `providers/<name>/` | `provider-<name>` | zenpied | `providers/std`（API Key）、`providers/copilot`（OAuth 设备码）、`providers/glm`（多区域 + 额度） |
| `agent` | multi | `agents/<name>/` | `agent-<name>` | zenpie-agent | `agents/dsh`（最小）、`agents/claude` |
| `middleware` | multi | `middleware/<name>/` | `middleware-<name>` | zenpied | `middleware/redact`（请求/SSE 流式改写 + `early_return`） |
| `observer` | multi | `observers/<name>/` | `observer-<name>` | zenpied | 暂无 |

- 目录必须与主槽位匹配，否则 `cargo xtask check` 报「槽位应放在 xxx/ 下」。
- `id` 全局唯一：2–63 字符，只能小写字母、数字、连字符，字母或数字开头；与 crate 的 `package.name` 保持一致。
- `observers/` 目前只有占位的 `.keep`，放入第一个插件后可以删掉它（`.gitignore` 与 `xtask` 都已覆盖）。

## 第 2 步：创建文件

```text
<category>/<name>/
├── plugin.toml   # Stage 0 清单（零代码执行解析）
├── Cargo.toml    # crate-type = ["cdylib", "rlib"]，依赖全走 workspace
├── src/lib.rs    # 纯函数逻辑 + wasm32 导出包装 + 原生桩 + 单测
├── icon.svg      # 单色几何图标，stroke="currentColor"，<= 32 KB
└── README.md     # 能力、配置示例、安全说明
```

用 [references/templates.md](references/templates.md) 的模板起步，再对照同槽位的参考实现调整。
`agent` 插件**不要手写导出**：声明一个 `zenpie_plugins_kit::agent::Profile` 再调用 `agent_plugin!`，
宏会生成全部导出以及「`agent_paths` 覆盖所有计划写入」的自检单测（见 `agents/dsh/src/lib.rs`）。

然后把新 crate 加入根 `Cargo.toml` 的 `[workspace] members`（`xtask` 之前，按分类就近插入）。
`Cargo.lock` 纳入版本控制，新增依赖后一并提交。

## 第 3 步：实现

固定代码结构（参考 `providers/std/src/lib.rs`、`core/router-core/src/lib.rs`）：

1. **纯函数层**：所有业务逻辑写成接收 `&Value`（设置、入参）返回 `Value` / `Result` 的普通函数，原生目标可单测。
2. **导出声明**：
   - ABI `1.0` 插件（`provider` / `router` / `mcp` / `skills` / `agent` / `middleware` / `observer` 默认）：使用 `zenpie_plugin::abi_section!("<world>")`、
     `zenpie_plugin::export!(iface, func, handler)` 与 `zenpie_plugin::guest::host`。
   - ABI `1.1` 插件（`protocol` 槽位必须使用）：使用 `zenpie_plugin::abi_section_1_1!("<world>")`、
     `zenpie_plugin::export_1_1!(iface, func, handler)` 与 `zenpie_plugin::guest::v1_1::host`（不要通过 Cargo feature 切换版本，避免 workspace 混编触发特性统一）。
   - 为该 world 接口的**每个函数**和 `ui-decl` 的 `describe` / `render-view` / `invoke-action` 各写一行导出。
   - `<world>` 取 `<槽位接口>-plugin`：`provider-plugin`、`router-plugin`、`protocol-plugin`、`mcp-hub-plugin`、`skills-hub-plugin`、
     `agent-plugin`、`middleware-plugin`、`observer-plugin`（每个接口的函数清单见 [references/slots.md](references/slots.md)）。
   - 不支持的函数返回 `result(Err(PluginError::unsupported("原因")))`，不要省略导出。
3. **wasm32 包装**：`#[cfg(target_arch = "wasm32")]` 下的 handler 读宿主能力（设置、存储、HTTP、KeyPool），调用纯函数。
4. **原生桩**：`#[cfg(not(target_arch = "wasm32"))]` 下同名 handler 直接返回 `None`，保证 `cargo test` 能编译。
5. **单测**：`#[cfg(test)] mod tests` 覆盖纯函数层。

handler 约定：

- 签名 `fn(args: serde_json::Value) -> Option<serde_json::Value>`。
- `args` 是一个 JSON 对象，键为 WIT 参数名（**kebab-case**），如 `args["provider-id"]`、`args["route-ctx"]`、`args["input"]`；
  `json-bytes` 参数是内联 JSON，`list<u8>`（如 header value）是 Base64。
- 有返回值（`result<..>`）的函数返回 `zenpie_plugin::result(Ok(v) / Err(e))`；WIT 无返回值的函数（`on-outcome`）或已通过 `host::early_return(...)` 提前返回的流式管道函数返回 `None`。
- 设置用 `host::settings("<[[modules]].name>", None)` 或 kit 的 `wasm::settings(module)` 读取。
- HTTP 一律走 `host::http_send`（或 kit 的 `wasm::http` / `wasm::http_json`），header 用 `kit::header()` 编码；
  大请求/响应体保持 body 句柄直通，不要读进 Wasm 内存。
- 用到 `storage_*` 必须在清单里 `storage = true`；用到 `bus_invoke(slot, ..)` 必须把该槽位写进 `use_slots`；
  访问的每个主机必须写进 `http_allow_hosts`（用户自定义 base_url 由宿主运行期授权）。

**约束**分三类，注意第二类**校验全绿也拦不住**：

*会被工具拦截*（clippy / build / `xtask check` 报错）：

- `unsafe_code = "forbid"`；crate 写 `[lints] workspace = true`。
- **零 C 依赖**：禁止 `ring`、`openssl-sys`、`aws-lc-sys`、`*-sys` 等需要 `cc`/`cmake` 的 crate；TLS/代理/打码由宿主 `http-send` 提供。
- **无 WASI / wasm-bindgen**：Stage 4 只允许对应 ABI 代的 `zenpie:plugin/*` 与 `zenpie:abi@1.0` / `zenpie:abi@1.1` 导入，出现 `env`、`wasi_snapshot_preview1`、
  `__wbindgen_placeholder__` 即报 `abi_import_unknown`。因此不要引入带 `js` / `wasmbind` 特性的 `getrandom`、`chrono` 等。

*能编译通过、运行时才出错*（只能靠自觉和代码审阅）：

- `std::fs` / `std::net` / `std::thread` 在 `wasm32-unknown-unknown` 上能编译，但调用只返回错误；
  `std::time::SystemTime::now()` 会直接 panic。文件、网络、休眠一律改用宿主能力（`host::http_send`、`host::sleep_ms` 等）。
- 清单里漏声明的能力（`storage`、`use_slots`、`http_allow_hosts`）在运行时才被宿主拒绝，校验阶段发现不了。

*仓库约定*（不影响校验，审阅时会看）：

- 优先复用 `kit/`（Base64、header 编解码、`key_outcome`、`retry_after_ms`、`join_url`、`wasm::*` 便捷封装、`agent` 计划生成）；
  多个插件都需要的新工具加到 `kit/` 并补单测，而不是复制粘贴。
- 注释、错误信息沿用仓库风格（中文）。

## 第 4 步：校验（与 CI `validate.yml` 同序）

**先确认工具链**：在仓库根目录运行 `rustc --version`，应输出 `rust-toolchain.toml` 固定的版本（当前 1.100.1）。
版本不对说明 PATH 里有别的 cargo / rustc 排在 rustup 前面（例如 Homebrew 安装的）。这类独立安装的工具链不认
`rust-toolchain.toml`，编译会报依赖要求更高 rustc 版本之类的错误。把 rustup 的目录放到 PATH 最前面即可：
`export PATH="$HOME/.cargo/bin:$PATH"`。

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo xtask build                  # 编译 Core Wasm → <dir>/plugin.wasm
cargo xtask check                  # Stage 0 清单 + Stage 4 wasmi + 图标守门 + id 去重 + 目录/槽位匹配
cargo xtask pack --out dist        # 确定性打包冒烟（可选：再打一次 dist2 对比 .sha256）
cargo xtask verify-registry        # registry.json 结构与清单一致性校验
```

`check` 输出 `ok    <id>  Stage 4 通过` 才算完成。打包产物 `dist/`、`plugin.wasm` 已被 gitignore，不要提交。

**联调本地 SDK**（插件依赖主仓尚未推送的改动时才需要）：与 CI（`validate.yml`）一样覆盖全部 6 个 crate，只覆盖
`zenpie-plugin` 会让 `xtask` 依赖的 `zenpie-host` 仍取 git 版本。把下面内容写到**仓库外**的文件（如 `/tmp/zenpie-local-sdk.toml`，
路径换成主仓的绝对路径），不要写进被跟踪的 `.cargo/config.toml`：

```toml
[patch."https://github.com/ZenAppDev/zenpie"]
zenpie-plugin = { path = "/abs/path/to/zenpie/crates/zenpie-plugin" }
zenpie-decl = { path = "/abs/path/to/zenpie/crates/zenpie-decl" }
zenpie-host = { path = "/abs/path/to/zenpie/crates/zenpie-host" }
zenpie-abi = { path = "/abs/path/to/zenpie/crates/zenpie-abi" }
zenpie-core = { path = "/abs/path/to/zenpie/crates/zenpie-core" }
zenpie-x = { path = "/abs/path/to/zenpie/crates/zenpie-x" }
```

```bash
C=/tmp/zenpie-local-sdk.toml
cargo --config $C test --workspace
cargo --config $C xtask build --config $C   # 前一个作用于 xtask 自身，后一个透传给它内部的 wasm 编译
cargo --config $C xtask check
```

覆盖会改写 `Cargo.lock` 里 SDK 的来源，这份改动**不要提交**。联调前先备份（`cp Cargo.lock /tmp/Cargo.lock.bak`），
结束后拷回；不要直接 `git checkout Cargo.lock`，否则新插件本应带上的 lock 变更也会一起丢掉。

## 第 5 步：收尾

- 同步更新根 [`README.md`](../../../README.md) 与 [`README-ZH.md`](../../../README-ZH.md) 两份文档的插件目录表与代码入口表（保持中英结构一致）；
  若发现表格已经漏了现有插件，告诉用户，不要默默补上。
- **不要手改 `registry.json`**：它由 Release 工作流生成。发布新版本需要提高 `plugin.toml` 的 `version`
  （依赖新宿主能力时同时设置 `min_host_version`）。
- **不要自行发布**：提交信息含 `[release]` 的提交一旦推到 `main`，就会创建公开的 GitHub Release，无法撤回。
  不要自己 push，也不要在提交信息里加 `[release]`；改完后告诉用户，由用户决定何时提交与发布。
- 修改已有插件时：扩大 `[capabilities]` 会让用户重新确认，务必在 README / 提交说明中写明原因。
- 提交信息沿用仓库风格：`feat(<id>): ✨ ...`、`fix(<id>): 🐛 ...`。

## 完成检查清单

- [ ] 目录与主槽位匹配，`id` = crate 名，未与现有插件重复
- [ ] `plugin.toml` 通过 [references/manifest.md](references/manifest.md) 的全部规则；能力声明最小化
- [ ] 导出了该 world 接口的全部函数 + `ui-decl` 三件套；原生桩齐全
- [ ] 纯函数层有单测；agent 插件的自检单测通过
- [ ] 已加入 workspace members；无 C / WASI / wasm-bindgen 依赖
- [ ] fmt / clippy / test / xtask build / check / pack / verify-registry 全部通过
- [ ] 插件 `README.md`、`icon.svg` 就绪；根 `README.md` 与 `README-ZH.md` 已同步更新；未改 `registry.json`
- [ ] 没有 push，没有加 `[release]`；联调用过本地 SDK 的话，`Cargo.lock` 已从备份还原
