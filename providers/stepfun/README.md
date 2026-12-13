# StepFun (`provider-stepfun`)

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)）。它接阶跃星辰 StepFun 一家服务，国内站和国际站都有 Step Plan 与按量付费渠道。

## 怎么拿 Key

在 StepFun 控制台拿到对应站点的 API Key，放进对应渠道的 KeyPool。Key 不能为空，也不能带空白或控制字符。渠道清单和各自的根地址见 [`src/lib.rs`](src/lib.rs)。

## 用量信息

Step Plan 能查到额度窗口和额度桶。按量付费能查到现金余额和赠金余额，国内站是人民币，国际站是美元。窗口规则在 [`src/quota.rs`](src/quota.rs)。

## 限制与原因

- 网关路径对应的上游地址和支持的接口见 [`src/lib.rs`](src/lib.rs) 和 [`src/routing.rs`](src/routing.rs)。
