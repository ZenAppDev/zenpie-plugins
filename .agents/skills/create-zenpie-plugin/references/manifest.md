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

槽位一共有 9 个：`router`、`protocol`、`mcp`、`skills`、`provider`、`agent`、`middleware`、`observer`、`tools`。其中前四个是 exclusive，基数写 `"exclusive"`；后面五个是 multi，基数写 `"multi"`。基数映射在主仓 `crates/zenpie-host/src/slot.rs` 的 `Slot::cardinality` 里（`Slot::ALL` 只是这 9 个槽位的列表）。

## `[capabilities]` 只写用到的键

只写真正用到的键，不用把八个键都写全，空的就不写。没声明的能力在运行时会被宿主拒绝，检查阶段不会拦。用到 `storage_*` 就写 `storage = true`。用到跨插件调用就把目标槽位写进 `use_slots`。要访问的每个主机都写进 `http_allow_hosts`。函数清单在主仓 `crates/zenpie-plugin/src/guest.rs` 的 `host` 模块中。

`allow_private_network`、`allow_local_http`、`agent_paths`、`probe_binaries` 的形状由 `manifest.rs` 校验。允许访问哪些地址、路径前缀具体怎么匹配，由宿主服务代码在运行时判断，位置在主仓 `crates/zenpie-host/src/wasm/services/` 下。

## `[limits]` 里什么时候调 `call_timeout_ms`

默认超时定义在主仓 `crates/zenpie-host/src/manifest.rs` 的 `Limits` 默认实现和宿主调用处。流式推理耗时长、OAuth 轮询慢时，才把 `call_timeout_ms` 调大。脚手架给 provider 模板预置了一个较大的值，见 `xtask/src/scaffold.rs` 的 `render_manifest`。先确认慢在哪一环，再决定调大多少。

## 四个字段的校验位置

- `abi_version`：在 `manifest.rs` 的 `Manifest::validate` 里查，取值必须在支持列表内。哪个 world 能在哪个 ABI 代里运行，由主仓 `crates/zenpie-abi/src/core.rs` 的 `world_supported_in_generation` 判断，在 Stage 4 拦。比如 protocol 必须用 1.1，就是这么拦的，不是在清单校验里写的。
- `version`：发版时自己递增，`manifest.rs` 不校验它的格式。依赖新宿主能力时把 `min_host_version` 调高，并在提交说明里写原因。
- `kind`：由 TOML 解析时的 `PluginKind` 枚举拦，只接受 `"wasm"`、`"rust-dylib"` 或 `"declarative"` 这三个值。它没有默认值，必须显式写（脚手架写的是 `"wasm"`）。
- `min_host_version`：清单校验阶段不查。真正拦的时候在宿主启动时：主仓 `crates/zenpie-host/src/gate.rs` 的 `decide()` 会把它解析成版本号，和当前宿主版本比，过低就拒绝。所以你在本地跑 `cargo xtask check` 看不到 `min_host_version` 的问题，到用户机器上才会被拦。

`abi_version` 和 `kind` 都必须显式写，没有默认值。选哪个 ABI 由槽位决定：`protocol` 用 `"1.1"`，其余槽位用 `"1.0"`。`kind` 在本仓写 `"wasm"`。
