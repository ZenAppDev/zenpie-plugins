# `provider-glm`（智谱 GLM / Z.ai）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)）。它接的是智谱的两家官方服务：国内 BigModel（`open.bigmodel.cn`）和国际 Z.ai（`api.z.ai`）。每家都有 Coding Plan 套餐和按量付费两种，四个渠道各自一个 KeyPool，互不串账。渠道清单定义在 [src/lib.rs](src/lib.rs)。

## 怎么拿 Key 或登录

**API Key**：在控制台创建后放进对应渠道的 KeyPool。

- 国内 BigModel：<https://open.bigmodel.cn/usercenter/proj-mgmt/apikeys>
- 国际 Z.ai：<https://z.ai/manage-apikey/apikey-list>

**ZCode 浏览器 OAuth**（只有 Coding Plan 渠道支持）：在浏览器登录页完成登录（国内是 `bigmodel.cn`，国际是 `chat.z.ai`），插件按返回的间隔轮询登录结果，成功后把凭据存进对应 KeyPool。

模块设置 `default` 里有两个开关：`region` 选 `both`（默认，两家都启用）、`cn`（只用国内）或 `global`（只用国际）；`default_plan` 选 `coding`（默认）或 `payg`，决定逻辑别名 `glm` 指向哪种计费。国内的凭据放进国际池、或反过来，都会在发请求前被拒绝并标记失效，所以不要混放。

```json
{
  "routes": [
    {"name": "glm-cn", "strategy": "failover", "candidates": [
      {"plugin": "provider-glm", "provider": "glm-bigmodel-coding", "model": "glm-5.2", "protocol": "openai"},
      {"plugin": "provider-glm", "provider": "glm-bigmodel-coding", "model": "glm-5.2", "protocol": "anthropic"}
    ]}
  ],
  "aliases": {"glm-5.2": "glm-cn"}
}
```

路由的字段定义在 [../../core/router-core/src/routing.rs](../../core/router-core/src/routing.rs)。

## 用量信息

Coding Plan 能看到 5 小时、7 天和「MCP · 本月」这几个窗口的用量；按量付费能看到账户余额，国内显示人民币、国际显示美元。

## 限制与原因

- 按量付费渠道不支持 `/v1/responses` 入口，只有 Coding Plan 渠道支持。
- 智谱有时会在 HTTP `200` 的响应里带业务拒绝信息。插件会把这种拒绝还原成真实状态码再回报，所以你看到的失败原因不会被 `200` 掩盖。流式响应不做这层检查，原样返回。
- 浏览器登录时，BigModel 如果拒绝导出项目密钥（`403 CopyRefused`），插件会自动改用 ZCode 的短期项目令牌；令牌失效或业务码 `1000` 时会自动重签一次。
- 智谱业务错误码决定 Key 怎么处理，定义在 [src/routing.rs](src/routing.rs) 的 `key_outcome`：`1000..=1005` 和 `1220` 表示凭据无效，立即摘除；`1113` 表示余额或资源包不足，进入冷却并换下一把 Key；`1302..=1399` 表示瞬时限流，只记录、不摘 Key。
- 四个渠道各自的网关路径和上游地址定义在 [src/routing.rs](src/routing.rs)。
