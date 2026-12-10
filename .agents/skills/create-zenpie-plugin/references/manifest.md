# plugin.toml 字段参考

权威定义：主仓 `crates/zenpie-host/src/manifest.rs`（`Manifest::validate`）。`cargo xtask check` 调用的就是它。

## 顶层字段

| 字段 | 必填 | 取值 / 规则 |
| --- | --- | --- |
| `schema_version` | 是 | 固定 `1` |
| `id` | 是 | `^[a-z0-9][a-z0-9-]{1,62}$`（2–63 字符），全局唯一，与 crate 名一致 |
| `name` | 是 | 1–64 字符（展示名） |
| `version` | 是 | SemVer；发布新版本必须递增 |
| `abi_version` | 是 | `"1.0"`（默认，宿主 v0.3.0+，配 `abi_section!` / `export!`）或 `"1.1"`（`protocol` 槽位必须使用，宿主 v0.4.2+，配 `abi_section_1_1!` / `export_1_1!`） |
| `decl_version` | 否 | 固定 `"1.0"`（宿主 `SUPPORTED_DECL_VERSIONS` 当前仅接受 `"1.0"`；`zenpie-decl 1.1` 的配置/动作/状态 Schema 属于向后兼容的加法扩展）；有声明式 UI 时写上（本仓库插件都写） |
| `min_host_version` | 否 | `abi 1.0` 至少 `"0.3.0"`；中间件洋葱链 `"0.4.0"`；`protocol` 槽位 / `abi 1.1` `"0.4.2"`；`allow_private_network` `"0.4.3"`；`$ZENPIE_SKILLS/**` 虚拟只读根 `"0.4.6"`；依赖更新宿主行为时调高并加注释说明原因 |
| `kind` | 是 | `"wasm"`（默认推荐）/ `"rust-dylib"`（无头宿主默认禁用）/ `"declarative"`（无代码） |
| `activation` | 是 | `"eager"`（随宿主启动，只给总控类如 `router` / `protocol` / `mcp`）/ `"lazy"`（首次命中才实例化，其余一律用它） |
| `repository` | 是 | 必须 `https://` 开头；本仓库填 `https://github.com/ZenAppDev/zenpie-plugins` |
| `description` | 是 | 1–200 字符，英文一句话 |
| `license` | 否 | 如 `"MIT"` |
| `replaces` | 否 | 可选字符串数组，列出本插件取代/更名自的旧插件 ID（如 `["protocol-hub"]`）；每项须符合 `id` 规则且不能包含自身，非空时写入 `registry.json` 供插件中心提示一键迁移 |

## `[[modules]]`（至少一个）

```toml
[[modules]]
slot = "provider"        # router | protocol | mcp | skills | provider | agent | middleware | observer
name = "default"         # 模块名，同一插件内唯一；也是 host::settings(module) 的参数
cardinality = "multi"    # 必须等于槽位固有基数，否则 CardinalityMismatch
```

- `router` / `protocol` / `mcp` / `skills` → `"exclusive"`；`provider` / `agent` / `middleware` / `observer` → `"multi"`。
- 第一个模块的槽位是**主槽位**，决定目录分类。
- agent 插件的 `name` 习惯填 agent id（如 `"dsh"`），其它槽位填 `"default"`。

## `[ui]`（可选，但本仓库插件都写）

| 字段 | 规则 |
| --- | --- |
| `nav_slot` | `"capability"`（进左侧「能力中心」）或 `"none"`。**只有全部模块都是 exclusive 槽位才能用 `capability`**，多例插件一律 `none` |
| `layout` | `"master_detail"` / `"grid_cards"` / `"form_settings"` / `"dashboard"`；`nav_slot = "capability"` 时必填 |
| `label` | 界面展示名 |
| `icon` | 默认 `"icon.svg"` |

`ui-decl` 的 `describe` 返回值形如 `{"layout": "<同上>", "nodes": [...]}`，节点 `type` 取
`section` / `key_value` / `table` / `meter` / `chart` / `form` / `link`（主仓 `crates/zenpie-decl/src/node.rs`，上限 300 节点、深度 6）；同时支持 `zenpie-decl 1.1` 向后兼容的可选字段 `config_schema`、`actions`、`status_items`（`crates/zenpie-decl/src/schema.rs`）。

## `[capabilities]`（用户安装时逐项确认，按最小权限声明）

```toml
[capabilities]
http_allow_hosts = ["api.example.com"]  # 纯主机名：不能带 scheme、端口、路径、通配符 *
allow_private_network = false            # 仅纯 provider 插件可设 true：允许解析/访问内网地址
use_slots = []                          # 允许 bus_invoke 的槽位；不能包含自己所在的槽位
storage = false                         # 用到 storage_read/write/delete 才设 true
agent_paths = []                        # 仅 agent / skills 槽位可用
probe_binaries = []                     # 仅 agent / skills 槽位可用；只写可执行文件名，不含路径分隔符
```

- 六个键都要写出（即使为空），与现有插件保持一致，方便审阅。
- `allow_private_network = true` 会同时放行 IP 字面量和 DNS 解析到的 RFC1918 私网（10/8、172.16/12、192.168/16）与 IPv6 ULA（fc00::/7），并切换独立客户端；回环、链路本地、CGNAT 和云元数据地址继续拒绝。主机白名单与禁止自动重定向仍然生效。需要宿主 v0.4.3+，仅内部模型服务确有需要时声明。
- `agent_paths` 必须以 `$HOME/`、`~/`、`$CONFIG_DIR/`、`$WORKSPACE/` 或 `$ZENPIE_SKILLS/` 开头，禁止 `..`；可用 `/**` 通配子树。其中 `$ZENPIE_SKILLS/` **仅 `skills` 槽位可用**（`agent` 槽位声明会被 Stage 0 拒绝），且宿主对 `$ZENPIE_SKILLS/` 强制只读（需 `min_host_version = "0.4.6"`）。
  agent 插件的 `Profile` 里每个写入路径都必须被它覆盖（`agent_plugin!` 自带的单测会检查）。
- 能力扩大或包 SHA-256 变化都会触发用户重新确认。

## `[limits]`（可选）

```toml
[limits]
call_timeout_ms = 600000   # 长调用（如流式推理、OAuth 轮询）才需要调大；必须 > 0
max_memory_mb = 64         # 必须 > 0；宿主在 Stage 4 钳制
idle_reclaim_secs = 300
```

## icon.svg 守门（xtask `check_icon`）

- `<= 32 KB`、UTF-8、含 `<svg` 根元素。
- 禁止：`<script`、`javascript:`、`<foreignObject`、`onload=` / `onclick=` 等事件属性、`href="http...` 外链。
- 风格：`viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"`，
  几笔 `<path>` / `<circle>` 构成的单色几何图形。
