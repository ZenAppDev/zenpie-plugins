---
name: create-zenpie-plugin
description: 在 zenpie-plugins 仓库中新建（或补齐）一个 ZenPie 插件的完整指引：选槽位与目录、编写 plugin.toml / Cargo.toml / src/lib.rs / icon.svg / README.md、接入 workspace、实现 WIT 导出（含 ABI 1.0 / 1.1 与 zenpie-decl 1.1）、单测，并用 cargo xtask 跑通与 CI 相同的校验。用户提到「新建插件」「加一个 provider / agent / middleware / observer / tools / protocol 插件」「create plugin」「scaffold plugin」或要修改 plugin.toml 清单时使用。
---

# 新建 ZenPie 插件

本仓库每个插件 = 一个分类目录下的独立 crate，编译为 Core Wasm（`wasm32-unknown-unknown` + `wasmi`），
由宿主按 `plugin.toml` 做 Stage 0 清单校验、Stage 4 模块校验后加载。规则全部来自主仓 `zenpie-host`，
`cargo xtask check` 复用同一套代码，**本地 xtask 通过 ≈ CI 通过**。

参考资料（按需读取）：

- [references/manifest.md](references/manifest.md)：`plugin.toml` 全字段与校验规则
- [references/slots.md](references/slots.md)：各槽位要导出的 WIT 函数、入参键名、可用宿主能力
- 权威来源（主仓 `../zenpie`，若存在）：`wit/zenpie-plugin.wit`、`crates/zenpie-host/src/manifest.rs`、
  `docs/architecture/03-plugin-abi.md`

## 第 1 步：确定槽位、目录与 id

先向用户确认（不清楚就问）：插件做什么、属于哪个槽位、需要访问哪些外部主机、是否要持久化状态。

| 槽位 `slot` | 基数 | 目录 | id 约定 | 运行宿主 | 参考实现 |
| --- | --- | --- | --- | --- | --- |
| `router` | exclusive | `core/<name>/` | 如 `router-core` | zenpie | `core/router-core` |
| `protocol` | exclusive | `core/<name>/` | 如 `protocol-<name>` | zenpie | `core/protocol-bridge`（ABI `1.1`） |
| `mcp` | exclusive | `core/<name>/` | 如 `mcp-<name>` | zenpie | `core/mcp-hub`（官方独立 Wasm 插件；宿主保留兼容回退） |
| `skills` | exclusive | `core/<name>/` | 如 `skills-<name>` | zenpie-agent | `core/skills-hub`（官方独立 Wasm 插件，按需只读 `$ZENPIE_SKILLS/**`） |
| `provider` | multi | `providers/<name>/` | `provider-<name>` | zenpie | `providers/deepseek`（最小 API Key）、`providers/ollama`（私网/免密）、`providers/copilot`（OAuth 设备码）、`providers/glm`（多区域 + 额度） |
| `agent` | multi | `agents/<name>/` | `agent-<name>` | zenpie-agent | `agents/dsh`（最小）、`agents/claude` |
| `middleware` | multi | `middleware/<name>/` | `middleware-<name>` | zenpie | `middleware/redact`（请求/SSE 流式改写 + `early_return`） |
| `observer` | multi | `observers/<name>/` | `observer-<name>` | zenpie | `observers/budget`（本地账本 + Webhook）、`observers/otel`（OTLP 批量导出） |
| `tools` | multi | `tools/<name>/` | `tools-<name>` | zenpie | 独立工具插件目录（联网搜索、媒体生成、远程同步、模型目录等，可反射为 MCP 工具或仅提供 `ui-decl` 动作） |

- 目录必须与主槽位匹配，否则 `cargo xtask check` 报「槽位应放在 xxx/ 下」。
- `id` 全局唯一：2–63 字符，只能小写字母、数字、连字符，字母或数字开头；与 crate 的 `package.name` 保持一致。

## 第 2 步：创建文件

优先使用内置脚手架生成标准目录与骨架：

```bash
cargo xtask new <provider|agent|middleware|observer|tools> <name>
```

生成的目录结构：

```text
<category>/<name>/
├── plugin.toml   # Stage 0 清单（零代码执行解析）
├── Cargo.toml    # crate-type = ["cdylib", "rlib"]，依赖与 lints 全走 workspace
├── src/lib.rs    # 纯函数逻辑 + wasm32 导出包装 + 原生桩 + 单测
├── tests/wasm.rs # 可选：复用 zenpie-plugins-test-support 的真实 wasmi 端到端测试
├── icon.svg      # 单色几何图标，stroke="currentColor"，<= 32 KB
└── README.md     # 能力、配置示例、安全说明
```

手工起草时以 `xtask/src/scaffold.rs` 的 `render_*` 为唯一模板源（`cargo xtask new` 即由它生成），再对照同槽位的参考实现调整。
`agent` 插件**不要手写导出**：声明一个 `zenpie_plugins_kit::agent::Profile` 再调用 `agent_plugin!`，
宏会生成全部导出以及「`agent_paths` 覆盖所有计划写入」的自检单测（见 `agents/dsh/src/lib.rs`）。

然后把新 crate 加入根 `Cargo.toml` 的 `[workspace] members`（`xtask` 之前，按分类就近插入）。
`Cargo.lock` 纳入版本控制，新增依赖后一并提交。

## 第 3 步：实现

固定代码结构（参考 `providers/deepseek/src/lib.rs`、`observers/budget/src/lib.rs`、`core/router-core/src/lib.rs`）：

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
3. **声明式界面（`zenpie-decl 1.1`）**：建议在 `ui-decl#describe` 中提供 `config_schema`、`status`（`StatusView`）与 `actions`（如 `test_connection`），并在 `[dev-dependencies]` 中引入 `zenpie-decl` 做单测校验，保持 Wasm 产物精简。
4. **wasm32 包装**：`#[cfg(target_arch = "wasm32")]` 下的 handler 读宿主能力（设置、存储、HTTP、KeyPool），调用纯函数。
5. **原生桩**：`#[cfg(not(target_arch = "wasm32"))]` 下同名 handler 直接返回 `None`，保证 `cargo test` 能编译。
6. **单测与真实 `wasmi` 测试**：`#[cfg(test)] mod tests` 覆盖纯函数层；需要验证宿主能力交互时，在 `tests/wasm.rs` 中复用 `zenpie_plugins_test_support::define_fixture!()`（切勿新建 `tests/support/mod.rs`）。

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

*会被工具拦截*（clippy / lint-gate / build / `xtask check` 报错）：

- `unsafe_code = "forbid"`、`dead_code = "deny"`、`clippy::mod_module_files = "deny"`；crate 必须写 `[lints] workspace = true`。
- `cargo xtask lint-gate`：禁止任何 `mod.rs`、禁止 `#[allow(...)]` / `#![allow(...)]` / `dead_code` 压制（参数过多请拆成具名参数结构体），单文件 ≤ **1100 行**。
- **零 C 依赖**：禁止 `ring`、`openssl-sys`、`aws-lc-sys`、`*-sys` 等需要 `cc`/`cmake` 的 crate；TLS/代理/打码由宿主 `http-send` 提供。
- **无 WASI / wasm-bindgen**：Stage 4 只允许对应 ABI 代的 `zenpie:plugin/*` 与 `zenpie:abi@1.0` / `@1.1` 导入，出现 `env`、`wasi_snapshot_preview1`、`__wbindgen_placeholder__` 即报 `abi_import_unknown`；因此不要引入带 `js` / `wasmbind` 特性的 `getrandom`、`chrono` 等。
- **Wasm 体积预算**：`cargo xtask check` 校验每个 `plugin.wasm` 不超过上限（Release 默认 `opt-level = "s"`）。

*能编译通过、运行时才出错*（校验全绿也拦不住）：`std::fs` / `std::net` / `std::thread` 与 `SystemTime::now()`、以及清单漏声明的能力，详见 [AGENTS.md 第 2 条](../../../AGENTS.md)。

*仓库约定*（不影响校验，审阅时会看）：优先复用 `kit/`（Base64、SHA-256、percent-encode、RFC 3339、header 编解码、`STRIPPED_HEADERS`、`key_outcome`、`retry_after_ms`、`join_url`、`wasm::*`、`agent` 计划生成），新工具加到 `kit/` 并补单测；注释与错误信息沿用中文（见 [AGENTS.md 第 7 条](../../../AGENTS.md)）。

## 第 4 步：校验（与 CI `validate.yml` 同序）

**先确认工具链**：在仓库根目录运行 `rustc --version`，应输出 `rust-toolchain.toml` 固定的版本（当前 1.100.1）。
版本不对说明 PATH 里有别的 cargo / rustc 排在 rustup 前面，把 rustup 的目录放到 PATH 最前面即可。

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo xtask lint-gate
cargo test --workspace
cargo xtask build                  # 编译 Core Wasm → <dir>/plugin.wasm
cargo xtask check                  # 清单 + ABI + 体积 + 图标 + id 去重 + 目录/槽位匹配
cargo xtask pack --out dist        # 确定性打包冒烟（可选：再打一次 dist2 对比 .sha256）
cargo xtask verify-registry        # registry.json 与清单一致性校验
```

`check` 输出 `ok    <id>  Stage 4 通过` 才算完成；`dist/` 与 `plugin.wasm` 已被 gitignore，不要提交。

**联调本地 SDK**（插件依赖主仓尚未推送的改动时才需要）：与 CI（`validate.yml`）一样覆盖全部 6 个 crate，把配置写到**仓库外**的临时文件，不要写进被跟踪的 `.cargo/config.toml`：

```toml
[patch."https://github.com/ZenAppDev/zenpie"]
zenpie-plugin = { path = "/abs/path/to/zenpie/crates/zenpie-plugin" }
zenpie-decl = { path = "/abs/path/to/zenpie/crates/zenpie-decl" }
zenpie-host = { path = "/abs/path/to/zenpie/crates/zenpie-host" }
zenpie-abi = { path = "/abs/path/to/zenpie/crates/zenpie-abi" }
zenpie-core = { path = "/abs/path/to/zenpie/crates/zenpie-core" }
zenpie-x = { path = "/abs/path/to/zenpie/crates/zenpie-x" }
```

覆盖会改写 `Cargo.lock` 里 SDK 的来源，这份改动**不要提交**。联调前先备份 `Cargo.lock`，结束后拷回。

## 第 5 步：收尾

- 同步更新根 [`README.md`](../../../README.md) 与 [`README-ZH.md`](../../../README-ZH.md) 的插件目录表（保持中英结构一致）；
  若发现表格已经漏了现有插件，告诉用户，不要默默补上。
- 发布相关的硬约定（不手改 `registry.json`、不加 `[release]`、不自行 push、递增 `version` / `min_host_version`、扩权须在 README 与提交说明写明原因、Conventional Commits）见 [AGENTS.md「检查覆盖不到的约定」](../../../AGENTS.md)。

## 完成检查清单

- [ ] 目录与主槽位匹配，`id` = crate 名且未重复；已加入 workspace members
- [ ] `plugin.toml` 过 [references/manifest.md](references/manifest.md) 全部规则，含 `license = "MIT"`，八个能力键都写且最小化
- [ ] 导出该 world 全部函数 + `ui-decl` 三件套；原生桩齐全；agent 插件用 `agent_plugin!` 且自检单测通过
- [ ] 无 `mod.rs`、无 `#[allow(...)]`、无 `dead_code` 压制；纯函数层有单测，有宿主交互时补 `tests/wasm.rs`
- [ ] 无 C / WASI / wasm-bindgen 依赖；fmt / clippy / lint-gate / test / build / check / pack / verify-registry 全绿
- [ ] 插件 `README.md` 与 `icon.svg` 就绪；根两份 README 已同步；未改 `registry.json`；没有 push 与 `[release]`；联调过本地 SDK 的话 `Cargo.lock` 已还原
