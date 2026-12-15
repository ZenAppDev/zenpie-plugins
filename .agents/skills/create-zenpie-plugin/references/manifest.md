# plugin.toml 说明

字段有哪些、每个字段怎么校验，定义在主仓 `crates/zenpie-host/src/manifest.rs` 的 `Manifest::validate` 中。`cargo xtask check` 调用的是同一套代码。

## 本仓库额外要求：`license` 和 `repository`

这两条的检查分工如下（本仓库 `xtask/src/main.rs` 的 `check()` 和同文件里的 `REPOSITORY` 常量）：

- `check()` 强制 `license` 非空，清单里缺 `license` 字段或写为空都会报错。主仓的清单校验本身不强制这个字段，`license = "MIT"` 是本仓库插件的写法。
- `repository` 在主仓只校验 `https://` 前缀，填本仓地址 `https://github.com/ZenAppDev/zenpie-plugins` 是约定；打包时的下载地址由 `cargo xtask registry` 用 `REPOSITORY` 常量拼，不由清单里的 `repository` 字段决定。脚手架生成的 `render_manifest` 已经把这两项写好了。

## 命名习惯：`id` 和 crate 名

`id` 和 crate 的 `package.name` 保持一致是约定，`xtask check` 不比对这两个东西。但 [test-support](../../../../test-support) 的夹具靠 crate 名去找编译好的 wasm，名字对不上测试就找不到文件，所以仍然要保持一致。

## agent 模块命名

agent 插件的 `[[modules]]` 里，`name` 习惯写 agent 的 id，比如 dsh 插件写 `"dsh"`。其它槽位都写 `"default"`。host 读设置时用的就是模块名（`host::settings(module)`）。

## 槽位与基数

槽位一共有 9 个：`router`、`protocol`、`mcp`、`skills`、`provider`、`agent`、`middleware`、`observer`、`tools`。其中前四个是 exclusive，基数写 `"exclusive"`；后面五个是 multi，基数写 `"multi"`。基数映射在主仓 `crates/zenpie-host/src/slot.rs` 的 `Slot::cardinality` 里（`Slot::ALL` 只是这 9 个槽位的列表）。第一个 `[[modules]]` 是主槽位，决定目录分类，也是 `xtask check` 校验目录是否放错的依据。

## `[ui]`：只有独占槽位能进侧边栏

```toml
[ui]
nav_slot = "none"          # "capability" 或 "none"
layout = "form_settings"   # master_detail / grid_cards / form_settings / dashboard
label = "Foo"
icon = "icon.svg"
```

- `nav_slot = "capability"`（进「能力中心」侧边栏）要求**全部模块都是独占槽位**，并且必须写 `layout`。多例插件一律 `none`，聚合进固定工作区。
- `layout` 取值固定在主仓 `crates/zenpie-decl/src/layout.rs` 的 `PageLayout` 里，写别的值会落到 `Unknown`，旧版桌面端降级成整页升级提示。
- 本仓库插件目前只有 `core/mcp-hub` 与 `core/skills-hub` 用 `capability`。
- `icon` 只在 `nav_slot = "capability"` 时才是 Stage 0 的必需产物（`Manifest::entry_files`）。反过来，目录里有 `icon.svg` 但 `[ui]` 没写 `icon = "icon.svg"` 会被 `check_icon` 判为错误。

## `[capabilities]` 只写用到的键

只写真正用到的键，不用把九个键都写全，空的就不写。没声明的能力在运行时会被宿主拒绝，检查阶段不会拦。函数清单在主仓 `crates/zenpie-plugin/src/guest.rs` 的 `host` 模块中。

| 键 | 适用槽位 | 说明 |
| --- | --- | --- |
| `http_allow_hosts` | 全部 | 纯主机名，不能带 scheme、端口、路径或 `*`（主仓 `zenpie_x::is_valid_allow_host`）。用户按字段授权的主机（`FieldKind::AllowHosts`）不用预先列在这里。 |
| `allow_private_network` | 仅 provider | 放行内网与本机：RFC1918（`10/8`、`172.16/12`、`192.168/16`）、CGNAT/Tailscale（`100.64/10`）、IPv6 ULA（`fc00::/7`）与回环（`127/8`、`::1`），DNS 解析结果同样过滤。云元数据（`169.254/16`）、链路本地、多播与 `0.0.0.0` 仍然拒绝。见主仓 `crates/zenpie-core/src/net.rs` 的 `private_network_destination`。 |
| `allow_local_http` | 仅 mcp | 允许访问用户显式配置的回环 HTTP MCP 端点。 |
| `mcp_stdio` | 仅 mcp | 允许经宿主派生本机 stdio MCP 子进程。没声明时 Stage 4 就以 `AbiImportUnknown` 拦下 `mcp-stdio-call` 导入，这是少数在检查阶段就能发现的能力缺失。 |
| `use_slots` | 全部 | 允许 `bus_invoke` 的目标槽位。单模块插件不能把主槽位写进来（防自环，`Manifest::validate` 直接拒绝）；多模块插件暂不校验这一条。 |
| `storage` | 全部 | 用到 `storage_*` 才写 `true`。 |
| `agent_paths` | 仅 skills / agent | 只读探测路径白名单，必须以 `$HOME/`、`~/`、`$CONFIG_DIR/`、`$WORKSPACE/` 开头，禁止 `..`。skills 槽位额外允许 `$ZENPIE_SKILLS/`。 |
| `local_import_paths` | 仅 provider | 本机凭据导入的精确虚拟路径，前缀限 `$HOME/`、`~/`、`$CONFIG_DIR/`、`$DATA_DIR/`、`$APPDATA/`、`$LOCALAPPDATA/`，禁止 `..`、`*` 与 NUL；可含一个 `{field}` 占位符表示同目录伴随文件。运行时 descriptor 只能引用已确认清单里的路径，插件输出无法自行扩大它。见主仓 ADR-0027 与 `providers/kiro`。 |
| `probe_binaries` | 仅 skills / agent | 只写可执行文件名，不能带路径分隔符。 |

允许访问哪些地址、路径前缀具体怎么匹配，由宿主服务代码在运行时判断，位置在主仓 `crates/zenpie-host/src/wasm/services/` 下。

## `[limits]` 与宿主默认预算

```toml
[limits]
call_timeout_ms = 600000
max_memory_mb = 64
idle_reclaim_secs = 300
```

三个键都必须大于 0。它们只是插件自报的期望，宿主在 Stage 4 用 `RuntimeConfig` 钳制（主仓 `crates/zenpie-host/src/wasm.rs`）：默认内存 64 MiB、硬上限 256 MiB，默认闲置回收 60 秒。

超时按槽位取默认值，声明值只会被收窄到该槽位的硬上限：

| 槽位 | 默认 | 硬上限 |
| --- | --- | --- |
| `provider` | 600 秒（等非流式推理出响应头的预算） | 600 秒 |
| `tools` | 60 秒 | 120 秒 |
| 其余 | 15 秒 | 120 秒 |

所以 provider 插件一般不需要写 `call_timeout_ms`；脚手架给 provider 预置的 `600000` 只是把默认值显式写出来。确实比默认更慢（如超长 OAuth 轮询）才需要调大，而且要先确认慢在哪一环。

## `decl_version` 与 `zenpie-decl 1.1`

`decl_version` 写 `"1.0"`，即使 `describe` 里返回了 `config_schema`、`actions`、`status` 也不改。宿主 `SUPPORTED_DECL_VERSIONS` 只接受 `"1.0"`；主仓 `zenpie-decl` 的 `DECL_SCHEMA_VERSION = "1.1"` 是**向后兼容的加法扩展**（`PluginUiDescribe` 新增可选字段），不是可以写进清单的版本号。写 `"1.1"` 会被 `Manifest::validate` 直接拒绝。

## 四个字段的校验位置

- `abi_version`：在 `manifest.rs` 的 `Manifest::validate` 里查，取值必须在支持列表内（当前 `["1.1", "1.0"]`）。哪个 world 能在哪个 ABI 代里运行，由主仓 `crates/zenpie-abi/src/core.rs` 的 `world_supported_in_generation` 判断，在 Stage 4 拦：目前只有 `protocol-plugin` 限定 `1.1`。
- `version`：发版时自己递增，`manifest.rs` 不校验它的格式。依赖新宿主能力时把 `min_host_version` 调高，并在提交说明里写原因。
- `kind`：由 TOML 解析时的 `PluginKind` 枚举拦，只接受 `"wasm"`、`"rust-dylib"` 或 `"declarative"` 这三个值。它没有默认值，必须显式写（脚手架写的是 `"wasm"`）。
- `min_host_version`：清单校验阶段不查。真正拦的时候在宿主启动与安装时：主仓 `crates/zenpie-host/src/gate.rs` 的 `decide()` 拿它与当前宿主版本比，过低返回 `HostTooOld`；`discovery/staging.rs` 的 `check_min_host_version` 在安装前再挡一次。所以你在本地跑 `cargo xtask check` 看不到 `min_host_version` 的问题，到用户机器上才会被拦。本仓库现有插件都用 `"0.0.6"`～`"0.0.8"`。

`abi_version` 和 `kind` 都必须显式写，没有默认值。选哪个 ABI 由槽位决定：`protocol` 用 `"1.1"`，其余槽位用 `"1.0"`。`kind` 在本仓写 `"wasm"`。

## 改名：`replaces`

插件改名（`id` 变化）时在顶层写 `replaces = ["old-id"]`，每个值都必须是合法 id 且不等于自己。`cargo xtask registry` 会把它写进 `registry.json`，宿主据此提示用户迁移；`cargo xtask verify-registry` 也靠它判断哪些旧条目可以保留。

## icon.svg 守门

`xtask check` 的 `check_icon` 校验四件事：不超过 32 KB、是 UTF-8、含 `<svg` 根元素、不含 `<script`、`javascript:`、`<foreignObject`、`onload=`、`onclick=`、`href="http`。脚手架生成的占位图标是深色圆角方块加首字母，不是 `currentColor`，交付前要换成插件自己的单色几何图形。
