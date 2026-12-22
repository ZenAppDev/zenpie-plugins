# 模型路由 · 自动组合（`router-auto`）

> 版本：`0.0.3` · 最低宿主版本：`0.0.6`

`router-auto` 是 ZenPie 的独占路由插件（`router` 槽位，`cardinality = "exclusive"`，eager 启用），**与 `router-core` 二选一启用**。选路、协议分层、分配策略、熔断与连续会话保持完整复用 `router-shared` 的实现（本插件自行导出 ABI 符号），额外提供一件事：

**把多个供应商提供的同一个模型自动组合成一条路由**，模型名为 `auto/<model>`，无需手工建组。

## 使用方式

```json
{
  "auto_groups": {
    "enabled": true,
    "sources": [
      {"plugin": "provider-zenmux", "provider": "zenmux-builder", "pool": "zenmux-builder"},
      {"plugin": "provider-volcengine", "provider": "volcengine", "pool": "volcengine"}
    ],
    "strategy": "failover",
    "min_providers": 2,
    "include_single": false,
    "refresh_secs": 300,
    "same_as": {"glm-5-3-flash": "glm-5.3-flash"},
    "disabled": ["auto/不想组合的模型"]
  }
}
```

配置写入插件自身设置（宿主注入 `routes` / `aliases` / `default_route` 时会原样保留 `auto_groups`）：

```sh
curl -X PUT http://127.0.0.1:<port>/api/v1/plugins/router-auto/settings/default \
  -H 'content-type: application/json' -d '{"auto_groups": {"enabled": true, "sources": [...]}}'
```

- 客户端请求 `model: "auto/glm-5.3-flash"` 即命中派生组；别名与 `default_route` 指向 `auto/…` 同样生效。裸模型名与 `{provider}/{model}` 直连语义不变，**不抢裸名**。
- **来源需要手工登记**：宿主没有「枚举已安装 provider 插件」的接口，`plugin` / `provider` / `pool` 要与各 provider 插件的实际声明一致；候选顺序即 `sources` 顺序。
- `min_providers` 按不同 `plugin/provider` 计数：同一供应商的多个 KeyPool 会并入候选，但不构成「多供应商」；`include_single = true` 时单供应商模型也成组。
- 默认**只做完全同 ID 组合**，异名拼写（如 `glm-5-3-flash` 与 `glm-5.3-flash`）需在 `same_as` 中显式归并，避免把不同模型并成一组；上游请求仍使用各供应商自己的原始模型 ID。组名使用归并后的规范 ID，请求 `auto/<别名>` 不会自动命中规范组——需要时用 `aliases` 把别名指向 `auto/<规范 ID>`。
- 派生组只在运行时合并进路由配置，**不落盘**；同名用户路由或别名优先（此时不派生、不拉目录）。从 `sources` 移除供应商后，其缓存与派生候选一并清除。
- 派生组带 `auto_discovered = true`，沿用 `router-core` 的协议分层排序、连续失败降级与熔断；熔断计数按 `plugin/provider/model` 记录，`on-outcome` 无需目录即可正确计数。
- 派生组出现在 `list-models`（即 `/v1/models` 与 AI 工具同步）和本插件设置页的路由表中；桌面端「路由与转发」页读的是持久化配置，看不到派生组。

## 目录缓存与刷新

- 目录由插件通过 `bus-invoke("provider:<plugin>", "models")` 拉取，缓存于宿主易失键 `mem.auto.catalog.v1`（重启后重新拉取），只有缓存过期才请求上游。
- 带时间戳的入口（选路、设置页描述）按 `refresh_secs` 刷新；`list-models` 等无时间戳入口只在无缓存时拉取，可传 `refresh = true` 强制刷新。
- 任一来源失败只记录错误并**保留旧缓存**（stale-if-error），不影响其它来源；失败同样按 TTL 节流。宿主在选路后还会过滤已卸载或停用插件的候选。

## 与宿主目录管线的差异（限制）

- bus 路径**不做 OAuth 刷新、不注入代理上下文**：OAuth 类供应商（Copilot、Antigravity 等）token 过期时目录可能拉取失败。推荐用于 API Key 类供应商。
- 目标 provider 插件必须已激活，否则该来源返回 `PluginNotActive`。
- 协议由插件侧归一化：模型条目 `protocols` → 来源 `protocols` → 缺省 `openai_chat`；不含宿主 `normalize_provider_models` 的限额、定价、推理档位等富化字段。
- 需要宿主支持 `bus-invoke` 的 `provider:<plugin>` 定向调用；插件清单已声明 `use_slots = ["provider"]`。

### 与宿主路由管线的差异（已知限制，需宿主支持才能消除）

- **宿主侧的「禁用路由」开关对派生组不可见**：宿主注入运行时配置前会过滤 `enabled = false` 的整条路由，插件无法区分「从未创建过同名路由」与「同名路由已被禁用」。因此若你创建过 `auto/x` 同名用户路由又在宿主侧禁用，派生组会重新出现。禁用派生组请使用 `auto_groups.disabled`，或删除该同名用户路由。
- **派生组候选全部不可用时可能回退默认模型**：派生组命中但候选因协议不匹配或供应商停用而为空时，宿主按「未知模型」处理，可能继续走 `default_route`；持久化路由组在这种情况下会直接失败。需要严格失败语义时，请把该组保存为普通用户路由。
- **目录缓存是整体读改写，非原子**：并发 `select` / `describe` 同时刷新时可能重复请求上游，或让后写者覆盖先写者的部分来源结果（TTL 后自愈）。

## 路由规则

与 `router-core` 一致：路线查找顺序为精确路线名 → 别名 → `{provider_id}/{model_id}` → `default_route`；支持 `failover` / `round_robin` / `random`、跨协议两档回退、Peer 候选、可选决策后端、滑动会话亲和与 `p50/p90` 动态超时。详见 [`../router-core/README.md`](../router-core/README.md)。
