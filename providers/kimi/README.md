# `provider-kimi`（Moonshot Kimi）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)）。它接的是 Moonshot Kimi：Kimi Coding 套餐（国内 `api.kimi.com`、国际 `api.kimi.ai`）和按量付费（国内 `api.moonshot.cn`、国际 `api.moonshot.ai`）。四个渠道的清单定义在 [src/lib.rs](src/lib.rs)。

## 怎么拿 Key 或登录

- **Kimi Coding 渠道**支持两种方式：API Key，或者设备码登录。在浏览器打开登录页输入设备码确认后，插件会自动轮询换令牌，遇到 `401` 会用 `refresh_token` 刷新再重试一次。
- **按量付费渠道**只支持 API Key。

Key 在这些控制台里创建：Kimi Coding 在 <https://www.kimi.com/code>，按量付费国内在 <https://platform.moonshot.cn>、国际在 <https://platform.moonshot.ai>。

设备码登录要访问 `auth.kimi.com` / `auth.kimi.ai`，是为了让插件能发起登录并在令牌过期时刷新。登录状态存在插件存储里，保存的内容是设备标识、进行中的设备码会话和刷新后的短期令牌缓存；这些东西离开这台机器就没有意义，所以不放在 KeyPool 里。

## 用量信息

Kimi Coding 能看到 5 小时、7 天、月度这几个窗口的用量，还有 booster 钱包的余额；按量付费能看到账户余额（国内人民币、国际美元）。

## 限制与原因

- 网关路径、上游地址和用量窗口的解析定义在 [src/lib.rs](src/lib.rs) 与 [src/quota.rs](src/quota.rs)。
