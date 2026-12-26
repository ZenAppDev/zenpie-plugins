# 模型路由（`router-core`）

> 版本：`0.0.11` · 最低宿主版本：`0.0.6`

`router-core` 是 ZenPie 的可选路由增强插件（`router` 槽位，`cardinality = "exclusive"`，eager 启用）。它负责为模型别名挑选候选线路、在候选异常时自动切换备用、维护连续对话保持与异常自动暂停。停用或卸载后，基础模型直连与 AI 工具同步不受影响，已保存的路由规则也会保留。

## 使用方式

启用插件后，在设置中配置 `routes`（模型路线）、`aliases`（模型别名）和 `default_route`（默认路线）。每条路线包含 `name`、`strategy` 与有序 `candidates` 列表：

```json
{
  "routes": [
    {
      "name": "code-model",
      "strategy": "failover",
      "candidates": [
        {"plugin": "provider-zenmux", "provider": "zenmux-builder", "model": "google/gemini-2.5-pro"},
        {"target": "peer", "peer_id": "corp-gpu", "model": "deepseek-r1-70b"}
      ]
    }
  ]
}
```

- **分配策略**：支持 `failover`（顺序故障转移）、`round_robin`（轮询分摊）和 `random`（基于游标的确定性混洗）。连续失败达到 `BREAKER_THRESHOLD` 次的候选会自动排到队尾，恢复成功后归位。
- **运行期状态**：轮询游标、失败计数、会话亲和与延迟熔断窗口全部保存在宿主易失内存键（`mem.router.state`、`mem.aff.*`、`mem.lat.*`）中，通过乐观 CAS 并发更新，不产生热路径磁盘写入。
- **智能选路（可选）**：按路线开启 `systemone` 或 `openai_chat` 决策后端，支持滑动会话亲和、`p50/p90` 动态超时与 30 秒冷却半开单探测熔断（实现已迁至共享库，详见 [`../router-shared/src/config.rs`](../router-shared/src/config.rs)、[`../router-shared/src/breaker.rs`](../router-shared/src/breaker.rs) 和 [`../router-shared/src/affinity.rs`](../router-shared/src/affinity.rs)）。

## 协议匹配规则

- 路线查找顺序：精确路线名 → 别名 → `{provider_id}/{model_id}` → `default_route`（实现见 [`../router-shared/src/routing.rs`](../router-shared/src/routing.rs)）。
- 对话协议（`openai_chat` / `openai_responses` / `anthropic` / `gemini`）中，手动配置的 `failover` 路线严格保持用户排列的主备顺序（允许跨协议转换的主节点不会被降档到同协议备节点之后）；自动发现合并路线或均衡策略优先同协议直通，再回退到 `translatable_protocols` 允许的异协议候选。
- 非对话透传协议（`embeddings` / `rerank` / `systemone` / `images` / `videos`）严格只匹配同协议候选，不走 `default_route`、不做跨协议转换，也不进入外部决策。

## 限制

- Peer 候选只转发一跳，对端收到 `X-Zenpie-Hops-Remaining: 0` 后不再继续转发。
- `allow_cross_zone_fallback` 默认关闭，防止本机或内网路线静默回退到外部节点。
- 清单默认不声明外网域名权限，使用外部决策后端时仍需宿主按域名授权。
