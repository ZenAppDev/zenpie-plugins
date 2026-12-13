# SiliconFlow (`provider-siliconflow`)

SiliconFlow 这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [`plugin.toml`](plugin.toml)）。它同时导出国内站和国际站两个渠道。

## 怎么拿 Key

国内站在 <https://cloud.siliconflow.cn> 创建 Key。国际站在 <https://cloud.siliconflow.com> 创建 Key。把 Key 放进对应站点的 KeyPool。Key 不能为空，也不能带空白或控制字符。

## 用量信息

能看到账户总余额，国内站显示人民币金额，国际站显示美元金额。如果上游已经下线余额接口，插件会提示你去控制台查看余额，而不会把推理 Key 标记为失效。

## 限制与原因

- 网关路径对应的上游地址见 [`src/lib.rs`](src/lib.rs) 的 `upstream_url`。
