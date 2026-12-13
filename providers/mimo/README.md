# `provider-mimo`（小米 MiMo）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)）。它接的是小米 MiMo：Token Plan 在中国、新加坡、阿姆斯特丹三个区域各有一个渠道，另有按量付费渠道，四个渠道各自一个 KeyPool。

## 怎么拿 Key

在 [Xiaomi MiMo 开放平台控制台](https://platform.xiaomimimo.com) 创建 Key，然后放进对应渠道的 KeyPool。两种 Key 的前缀不一样，放错池会在发出请求前被直接拒绝：

- Token Plan 渠道的 Key 以 `tp-` 或 `ttp-` 开头；
- 按量付费渠道的 Key 以 `sk-` 开头。

## 用量信息

Token Plan 能看到套餐额度窗口的用量，按量付费能看到账户余额；设置页还能按日期查看每日用量和账单汇总。

## 限制与原因

- 请求里写的输出长度超过模型真实上限时，插件会把它裁到上限，免得上游因为参数超限直接拒绝。
- Chat 协议的 `reasoning_effort` 会被转成 MiMo 自己的 `thinking.type` 开关，因为 MiMo 接口只认后者。具体规则定义在 [src/routing.rs](src/routing.rs)。
- 四个渠道的清单、上游主机和模型目录定义在 [src/lib.rs](src/lib.rs)，额度与余额的解析在 [src/quota.rs](src/quota.rs)。
