---
name: create-zenpie-plugin
description: 在 zenpie-plugins 仓库中新建（或补齐）一个 ZenPie 插件的完整指引：选槽位与目录、用脚手架生成骨架、编写 plugin.toml / Cargo.toml / src/lib.rs / icon.svg / README.md、接入 workspace、实现 WIT 导出（含 ABI 1.0 / 1.1 与 zenpie-decl 1.1 的声明式界面）、补单测与真实 wasmi 端到端测试，并用 cargo xtask 跑通与 CI 相同的校验。用户提到「新建插件」「加一个 provider / agent / middleware / observer / tools / protocol / mcp / skills 插件」「create plugin」「scaffold plugin」或要修改 plugin.toml 清单时使用。
---

# 新建 ZenPie 插件

本仓库插件有两种形态：

1. **声明式共享运行时插件**（`provider` / `agent` 纯配置场景，复用 `runtimes/simple-provider` 或 `runtimes/profile-agent`）：目录含 4 个文件（`plugin.toml`、`assets/spec.json`、`icon.svg`、`README.md`），无 `Cargo.toml` 与 `src/`，无需修改根 `Cargo.toml`，`min_host_version` 须 `>= "0.2.4"`。参考：`providers/groq`、`providers/302ai`、`providers/voyage`、`agents/dsh`、`agents/codex`、`agents/crush`。
2. **独立 Rust crate 插件**（OAuth、自定义协议、额度查询、钥匙串、`middleware`、`observer`、`tools`、核心槽位）：编译为 Core Wasm（`wasm32-unknown-unknown`，由 `wasmi` 加载），需加入根 `Cargo.toml` 的 `[workspace] members`。参考：`agents/claude`、`agents/zed`、`agents/goose`。

宿主先用 `plugin.toml` 做 Stage 0 清单校验，再做 Stage 4 模块校验，然后才加载。`cargo xtask check` 复用的就是主仓 `zenpie-host` 的校验代码。规则分类见 [AGENTS.md](../../../AGENTS.md)。

参考资料（按需读取）：

- [references/manifest.md](references/manifest.md)：`plugin.toml` 里需要留意的地方。字段和校验原文在主仓 `crates/zenpie-host/src/manifest.rs`。
- [references/slots.md](references/slots.md)：每个槽位要导出的 WIT 函数、入参键名、返回形态与错误码。原文在主仓 `wit/zenpie-plugin.wit`。

## 第 1 步：确定槽位、目录与 id

先问清四件事：插件做什么、属于哪个槽位、要访问哪些外部主机、要不要存状态。问不清楚就先问用户，不要猜。

| 槽位 `slot` | 基数 | 目录 | id 约定 | 运行宿主 | 参考实现 |
| --- | --- | --- | --- | --- | --- |
| `router` | exclusive | `core/<name>/` | 如 `router-core` | zenpie | `core/router-core` |
| `protocol` | exclusive | `core/<name>/` | 如 `protocol-<name>` | zenpie | `core/protocol-bridge`（ABI `1.1`） |
| `mcp` | exclusive | `core/<name>/` | 如 `mcp-<name>` | zenpie | `core/mcp-hub`（`allow_local_http` + `mcp_stdio`） |
| `skills` | exclusive | `core/<name>/` | 如 `skills-<name>` | zenpie-agent | `core/skills-hub`（按需只读 `$ZENPIE_SKILLS/**`） |
| `provider` | multi | `providers/<name>/` | `provider-<name>` | zenpie | `providers/deepseek`（最小 API Key）、`providers/ollama`（私网/免密）、`providers/copilot`（OAuth 设备码）、`providers/kiro`（本机凭据导入）、`providers/glm`（多区域 + 额度） |
| `agent` | multi | `agents/<name>/` | `agent-<name>` | zenpie-agent | `agents/dsh`（最小）、`agents/kiro-crew`（多文件 jsonc）、`agents/zed`（钥匙串交付） |
| `middleware` | multi | `middleware/<name>/` | `middleware-<name>` | zenpie | `middleware/redact`（请求/SSE 流式改写 + `early_return`） |
| `observer` | multi | `observers/<name>/` | `observer-<name>` | zenpie | `observers/budget`（本地账本 + Webhook）、`observers/otel`（OTLP 批量导出）、`observers/usage` |
| `tools` | multi | `tools/<name>/` | `tools-<name>` | zenpie | `tools/web-search`（多源联网搜索）、`tools/media-gen`（经 `use_slots` 委托 `provider`）、`tools/git-sync`、`tools/model-catalog` |

然后做两件事：

- 目录要和主槽位对得上。放错目录时 `cargo xtask check` 会报「槽位应放在 xxx/ 下」。
- `id` 全局唯一：2–63 个字符，只能小写字母、数字和连字符，而且必须以字母或数字开头。`id` 和 crate 的 `package.name` 保持一致是约定，不是检查规则：`cargo xtask check` 不比对这两者，但 [test-support](../../../test-support) 的夹具会用 crate 名去找编译出的 wasm，名字对不上测试就找不到文件。

插件改名时在 `plugin.toml` 顶层写 `replaces = ["old-id"]`，宿主据此提示用户迁移。

## 第 2 步：创建文件

优先用脚手架生成骨架。第二个参数是完整插件 id，不是短名：

```bash
cargo xtask new provider provider-foo --declarative
cargo xtask new agent agent-foo --declarative
cargo xtask new provider provider-foo
```

`--declarative` 仅支持 `provider` 和 `agent` 槽位，生成 `plugin.toml`（`min_host_version = "0.2.4"`）、`assets/spec.json`、`icon.svg` 和 `README.md`，无需修改根 `Cargo.toml`。

不带 `--declarative` 时支持 `provider`、`agent`、`middleware`、`observer`、`tools`。`router`、`protocol`、`mcp`、`skills` 是独占槽位，照 `core/` 里的现役实现编写。独立 Rust crate 脚手架在 `<category>/<slug>/` 下生成 5 个文件：

- `plugin.toml`：清单，`version = "0.0.1"`、`min_host_version = "0.0.6"`、`decl_version = "1.0"`、`license = "MIT"`，`[capabilities]` 只预置 `storage = true`（observer / middleware / tools），provider 额外预置 `[limits] call_timeout_ms = 600000`。
- `Cargo.toml`：声明 `crate-type = ["cdylib", "rlib"]`，依赖 `serde_json` / `zenpie-decl` / `zenpie-plugin` / `zenpie-plugins-kit` 全走 workspace，`[lints] workspace = true`。
- `src/lib.rs`：纯函数逻辑、wasm32 导出包装、原生桩和单测；已按槽位导出该 world 的全部函数与 `ui-decl` 三件套，`describe` 用的是 `zenpie-decl` 的 `PluginUiDescribe`（含 `config_schema` / `actions` / `status`）。
- `icon.svg`：占位图标是深色圆角方块加首字母，不是 `currentColor`，后续要按插件形象替换。
- `README.md`：只有安装说明（`zenpie plugins install <id>`），后续要补成插件自己的说明。

脚手架不生成 `tests/` 目录。

脚手架的原文在 [`xtask/src/scaffold.rs`](../../../xtask/src/scaffold.rs) 的 `render_*` 函数里。手工起草时也照它写，它就是模板的出处。

两处脚手架不够用、需要手工补：

1. **tools**：骨架导出的是空实现（`discover-tools` 返回 `{"tools": []}`，另两个返回 unsupported），要按 `tools/web-search` 换成真实逻辑。
2. **provider**：骨架的 `list-providers` 只给了 `id`/`name`/`kind`/`protocols`/`auth`，缺 `default_base_url`、`brand_label`、`auth_methods` 和 `quota_supported`。要在骨架基础上补齐，最好改用 `zenpie_plugins_kit::provider::ProviderDescriptor`。

**agent** 骨架的 `Profile` 带 `progressive_skills: true` 与 `..Profile::DEFAULTS`。`progressive_skills` 声明该 Agent 是否支持按需技能的渐进式路由，每个 agent 插件都要显式写出；不支持时写 `false`（如 Pi），按需技能会按普通技能写入。

文件建好后，把新 crate 加进根 [`Cargo.toml`](../../../Cargo.toml) 的 `[workspace] members` 里，按分类就近插入，`xtask` 之前。新增依赖后 `Cargo.lock` 会变，要一并提交。

## 第 3 步：实现

参考 `providers/deepseek/src/lib.rs`、`observers/budget/src/lib.rs`、`core/router-core/src/lib.rs` 的结构。每个插件都按这个顺序写：

1. 先写纯函数层。所有业务逻辑写成接收 `&Value`（设置、入参）、返回 `Value` 或 `Result` 的普通函数，这样原生目标上就能单测，不需要宿主。
2. 再写导出声明。
   - ABI `1.0` 插件用 `zenpie_plugin::abi_section!("<world>")`、`zenpie_plugin::export!(iface, func, handler)` 和 `zenpie_plugin::guest::host`。除 `protocol` 外的槽位都用这一代：`provider`、`router`、`mcp`、`skills`、`agent`、`middleware`、`observer`、`tools`。
   - ABI `1.1` 插件（`protocol` 槽位必须用）用 `zenpie_plugin::abi_section_1_1!("<world>")`、`zenpie_plugin::export_1_1!(iface, func, handler)` 和 `zenpie_plugin::guest::v1_1::host`。不要用 Cargo feature 切换版本。
   - `world` 名是槽位接口名加 `-plugin` 后缀：`provider-plugin`、`router-plugin`、`protocol-plugin`、`mcp-hub-plugin`、`skills-hub-plugin`、`agent-plugin`、`middleware-plugin`、`observer-plugin`、`tools-plugin`。每个 world 里有哪些函数见 [references/slots.md](references/slots.md)。
   - 这个 world 的每个函数都要写一行导出。暂时不支持的函数就返回 `result(Err(PluginError::unsupported("原因")))`，不要省略导出，否则 Stage 4 会报缺导出。
   - `provider` 和 `agent` 两个槽位不要手写这套，用 kit 的宏：`zenpie_plugins_kit::export_provider_plugin!`（按鉴权形态选 arm，见 [references/slots.md](references/slots.md)）与 `zenpie_plugins_kit::agent_plugin!`。两个宏都生成全部导出和 wasm32/原生两端桩；`agent_plugin!` 还会额外生成 `agent_paths` 覆盖自检单测。其余槽位照脚手架的形式手写。
   - 如果插件声明了 `[ui]` 或 `decl_version`，还要额外导出 `ui-decl` 的 `describe`、`render-view`、`invoke-action` 三件套。
3. 声明式界面写在 `ui-decl#describe` 里。返回 `zenpie_decl::PluginUiDescribe`，建议给 `config_schema`、`status`（`StatusView`）和 `actions`（比如 `test_connection`）。构造时一律写 `..Default::default()`：`zenpie-decl` 的 `1.x` 只追加带 `#[serde(default)]` 的字段，这样上游加字段不会让你的插件编不过。用 `zenpie-decl` 的类型就要把它放进 `[dependencies]`，脚手架的 `render_cargo_toml` 已经这么放了。`fields` 里用 `FieldKind::Secret { pool }` 存密钥（宿主 KeyPool 加密），用 `FieldKind::AllowHosts` 让用户按需授权额外主机（走宿主 `granted-hosts`，不需要写进 `http_allow_hosts`）。
4. 写 wasm32 包装。`#[cfg(target_arch = "wasm32")]` 下的 handler 通过宿主能力读设置、存数据、调用 HTTP 或拿 Key，拿到结果后转给纯函数。
5. 写原生桩。`#[cfg(not(target_arch = "wasm32"))]` 下同名 handler 直接返回 `None`，保证 `cargo test` 能在原生目标上编译。
6. 写单测。用 `#[cfg(test)] mod tests` 覆盖纯函数层。需要验证宿主能力交互时，在 `tests/wasm.rs` 里复用 `zenpie_plugins_test_support::define_fixture!()`。不要新建 `tests/support/mod.rs`。

`tests/wasm.rs` 的现成捷径（都定义在 [test-support/src/lib.rs](../../../test-support/src/lib.rs)）：

- `assert_agent_stage4_contract!(fx, "agent-id", "agent-plugin-id")`：断言 ABI、`list-agents`、`ui-decl#describe`、`plan-sync` 与 `plan-unsync`。另有 `define_agent_fixture!` 等价于 `define_fixture!`。

handler 的写法有几条固定约定：

- 签名统一是 `fn(args: serde_json::Value) -> Option<serde_json::Value>`。
- `args` 是 JSON 对象，键用 WIT 参数名，写成 kebab-case，比如 `args["provider-id"]`、`args["route-ctx"]`、`args["input"]`。`json-bytes` 参数是内联的 JSON，`list<u8>` 参数（比如 header 的值）是 Base64。
- 有返回值的 WIT 函数（返回 `result<..>`）用 `zenpie_plugin::result(Ok(v) / Err(e))` 返回。WIT 没有返回值的函数（比如 `on-outcome`），或者已经用 `host::early_return(...)` 交过结果的流式管道函数，handler 返回 `None`。
- 错误码只能是 WIT `error-code` 的那 12 个 case 名。宿主用 `ErrorCode::from_wit` 解析，不认识的码降级成 `internal` 并记告警，所以不要自创码。清单见 [references/slots.md](references/slots.md) 末节。
- 读设置用 `host::settings("<模块名>", None)`，或者用 kit 的 `wasm::settings(module)`。模块名就是 `plugin.toml` 里 `[[modules]].name`。
- HTTP 一律走 `host::http_send`，或者 kit 的 `wasm::http` / `wasm::http_json`。header 用 `kit::header()` 编码。大请求和大响应的 body 保持句柄直通，不要读进 Wasm 内存。
- provider 插件不要自己读时钟：宿主对 provider 接口的每次调用都注入 `now-unix-secs`（并覆盖插件传的值），过期判断只读它，同时容忍旧宿主没有这个字段。
- 用到 `storage_*` 时清单里要写 `storage = true`。用到 `bus_invoke(slot, ..)` 时要把目标槽位写进 `use_slots`。每个要访问的主机都要写进 `http_allow_hosts`（用户经 `FieldKind::AllowHosts` 授权的主机不用预先写）。
- `[capabilities]` 只写真正用到的键。没声明的能力在运行时会被宿主拒绝，检查阶段不会提醒你补。空的键就不写，不需要把九个键写全。

哪些问题会被 clippy、lint-gate 和 `xtask check` 拦住，哪些要到运行时才出错，哪些只是仓库约定（比如优先复用 `kit/`），分类见 [AGENTS.md](../../../AGENTS.md)。

## 第 4 步：校验

先确认工具链。在仓库根目录跑 `rustc --version`，使用 `stable` 渠道与 `wasm32-unknown-unknown` 目标。版本不对，说明 PATH 里有别的 cargo 或 rustc 排在 rustup 前面，把 rustup 的目录挪到 PATH 最前面。

下面按 [.github/workflows/validate.yml](../../../.github/workflows/validate.yml) 里步骤的实际顺序跑，步骤名就写在每条命令前面：

```bash
# Rust lint gate & curated catalog validation
cargo xtask lint-gate
# Format
cargo fmt --all --check
# Lint
cargo clippy --workspace --all-targets -- -D warnings
# Unit tests
cargo test --workspace
# Build Core Wasm plugins
cargo xtask build
# Stage 0 manifests + Stage 4 wasmi validation + declarative specs + icons
cargo xtask check
# Deterministic pack (smoke)
cargo xtask pack --out dist
cargo xtask pack --out dist2
# Fetch v2 registry branch and verify
git fetch origin registry && mkdir -p /tmp/prev-registry && git archive origin/registry | tar -x -C /tmp/prev-registry
cargo xtask verify-registry --registry /tmp/prev-registry
```

`check` 对声明式插件额外校验：`assets/spec.json` JSON 合法性与 schema、禁止同时存在 `Cargo.toml` 和 `assets/spec.json`、`runtime` 与槽位匹配、`min_host_version >= "0.2.4"`、声明式 agent 的 `agent_paths` 覆盖自检，以及真实 `wasmi` `asset-read` 冒烟调用。

`check` 输出 `ok    <id>  Stage 4 通过` 才算完成。`dist/` 和各插件目录下的 `plugin.wasm` 都在 `.gitignore` 里，不要提交。两次 pack 之后可以比对 `dist/*.sha256` 和 `dist2/*.sha256`，应该完全一致；CI 里就是这么比的。

`cargo xtask build` / `check` / `pack` 都支持 `--only id1,id2` 只处理指定插件，CI 对只改动少数插件的 PR 就是这么跑的；`cargo xtask affected` 用来算这份增量清单。

`lint-gate` 除了 Rust 代码卫生（禁 `mod.rs`、禁 `#[allow(...)]`、禁 `dead_code` 豁免）和单文件 1100 行上限，还校验 `catalogs/mcp-curated.json` 与 `catalogs/skills-curated.json` 这两个精选目录。

**联调本地 SDK**（插件依赖主仓还没推上去的改动时才需要）这样做：把下面这段写到仓库外的临时 TOML 文件里，不要写进被跟踪的 [.cargo/config.toml](../../../.cargo/config.toml)。

```toml
[patch."https://github.com/ZenAppDev/zenpie"]
zenpie-plugin = { path = "/abs/path/to/zenpie/crates/zenpie-plugin" }
zenpie-decl = { path = "/abs/path/to/zenpie/crates/zenpie-decl" }
zenpie-host = { path = "/abs/path/to/zenpie/crates/zenpie-host" }
zenpie-abi = { path = "/abs/path/to/zenpie/crates/zenpie-abi" }
zenpie-core = { path = "/abs/path/to/zenpie/crates/zenpie-core" }
zenpie-x = { path = "/abs/path/to/zenpie/crates/zenpie-x" }
```

跑测试时，在外层命令之外还要另设环境变量 `ZENPIE_SDK_CONFIG=<同一个文件>`。原因是 test-support 的夹具会自己再起一个 `cargo build` 去编译插件的 wasm（见 [test-support/src/lib.rs](../../../test-support/src/lib.rs)），外层命令的 `--config` 不会传进那个子进程。夹具只有看到 `ZENPIE_SDK_CONFIG` 才会带上同一份 patch，否则插件的 wasm 会按 git 上的 SDK 编译，联调测不到本地改动：

```bash
ZENPIE_SDK_CONFIG=/path/to/sdk-patch.toml cargo --config /path/to/sdk-patch.toml test --workspace
```

覆盖会改写 `Cargo.lock` 里 SDK 的来源，这种改动不要提交。联调前先备份 `Cargo.lock`，结束后拷回。

## 第 5 步：收尾

做完下面这些事，这个插件才算建好：

- [ ] 目录和主槽位匹配，`id` 全局唯一；独立 Rust crate 已加入根 `Cargo.toml` 的 `[workspace] members`，声明式插件不含 `Cargo.toml`/`src/` 且 `min_host_version >= "0.2.4"`
- [ ] `plugin.toml` 按 [references/manifest.md](references/manifest.md) 写完（含 `license = "MIT"`），`[capabilities]` 只写用到的键，`decl_version` 写 `"1.0"`
- [ ] 独立 Rust crate：该 world 的每个函数都导出了；声明了 `[ui]` 或 `decl_version` 的插件额外导出 `ui-decl` 三件套；原生桩齐全；`agent` 插件用了 `agent_plugin!` 且自检单测通过；`tools` 插件把三个脚手架空实现换成了真实逻辑；纯函数层有单测，宿主交互有 `tests/wasm.rs`
- [ ] 声明式插件：`assets/spec.json` 填写完整并通过 `cargo xtask check` 的 schema、`agent_paths` 自检和 `wasmi` `asset-read` 冒烟校验
- [ ] 第 4 步的命令按 `validate.yml` 顺序全跑完：lint-gate、fmt、clippy、test、build、check、pack 两次比对、verify-registry
- [ ] 根目录 [README.md](../../../README.md) 和 [README-ZH.md](../../../README-ZH.md) 的插件目录表已经同步，中英结构一致
- [ ] 插件自己的 `README.md` 和 `icon.svg` 已经按插件情况改过，不再是脚手架的占位内容
- [ ] 如果联调过本地 SDK，`Cargo.lock` 已经还原，不带本地 patch 的改动

发布相关的约定在 [AGENTS.md](../../../AGENTS.md)：`registry` 分支由 CI 维护，提交信息写清 scope，扩权需披露。合并到 `main` 后 CI 只会增量发布 `version` 已经递增的插件至批次 Release `r<N>`，并更新 `registry` 分支。
