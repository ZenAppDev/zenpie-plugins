# Open Design (`provider-opendesign`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)）。它接 Open Design Cloud（Design Plan）这一家服务。

## 怎么拿 Key 或登录

这个插件有两种登录方式。它们共用同一个 KeyPool，缺省池名定义在 [`src/lib.rs`](src/lib.rs) 的 `PROVIDER_ID`。

设备码登录：插件发起设备码登录，你在浏览器里打开返回的 `verification_uri`，核对 `user_code` 后批准。批准后，插件取回模型面的运行时 Key 和控制面的管理 Key，一起存进 KeyPool。流程在 [`src/auth.rs`](src/auth.rs)。

API Key：直接把 `sk-amr-` 开头的 Key 放进 KeyPool。控制面的 Key 以 `vela_ctrl_` 开头，它只用于额度查询，绝不能用于推理。把控制面的 Key 当推理 Key 用，插件会在发请求前拒绝它，并把它标记为失效。两种 Key 的前缀定义在 [`src/auth.rs`](src/auth.rs) 的 `RUNTIME_KEY_PREFIX` 和 `CONTROL_KEY_PREFIX`。

## 用量信息

只有设备码登录能查 Design Plan 额度：能看到 5 小时和 7 天额度窗口、钱包余额和可用重置卡数。用 API Key 时只能推理和列模型，查不到额度，因为控制面只认设备码登录取回的管理 Key。额度规则在 [`src/quota.rs`](src/quota.rs)。

## 限制与原因

- 网关路径对应的上游地址见 [`src/lib.rs`](src/lib.rs) 和 [`src/routing.rs`](src/routing.rs)。
- 设置里可以填 `device_host`、模型白名单 `models`，还可以覆盖控制面和模型面地址 `control_base` 和 `api_base`。覆盖地址时，它必须先在宿主的 `granted-hosts` 里授权。设置字段的定义见 [`src/lib.rs`](src/lib.rs) 的 `Settings`。
