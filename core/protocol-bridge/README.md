# Protocol Bridge（`protocol-bridge`）

`protocol-bridge` 是 ZenPie 的独占协议转换插件，使用 `protocol` 槽位（`cardinality = "exclusive"`，ABI 1.1），以 eager 方式启用，运行在 `zenpie` 里。它把不同接口格式的请求改写成另一种格式的请求，再把上游回复改写回调用方使用的格式。这样客户端可以用自己习惯的接口格式调用只支持另一种格式的模型供应商，不必为此更换客户端。

## 支持的接口格式与控制操作

支持的端点与转换路径见 [`src/lib.rs`](src/lib.rs) 开头的注释，以及同文件里的 `ENDPOINTS_JSON`（包含 4 个可互转对话协议和 `embeddings` / `rerank` / `systemone` / `images` / `videos` 5 个直通端点）。插件通过 `protocol.capabilities` 向宿主声明端点表、鉴权头/查询键规则、错误样式、流式阶段与模型名遥测规则（`telemetry_specs.*.phase_rules` / `model_paths`，含 Gemini `modelVersion`、`model_version` 及 `/response/*` 信封路径）以及额度耗尽/联网搜索/推理参数识别标记（含 `reasoning` / `thinking` 预筛标记及 OpenAI Chat `thinking`、`enable_thinking`、`extra_body`、`google.thinking_config` 入站解析），宿主据此匹配请求并追踪实时阶段与上游实际服务模型。清单版本与权限见 [`plugin.toml`](plugin.toml)（当前版本 `0.0.11`）。

除常规请求与响应互转外，插件还提供入站特征、8 分区上下文构成与可选预览提取（`inspect-inbound`，支持 `include_context` / `include_preview`，采用分区软配额、最新轮次优先、溢出分配与折叠键对齐策略避免工具定义或早期轮次饿死最新轮次）、提示词提取（`extract-prompt-texts`）、同协议预处理（`prepare-same-protocol`）、联网搜索多轮仿真（`ws-*`，支持直接解析工具原始返回）以及模型列表格式化（`format-models-catalog`）。

## 转换时保留什么

请求转换覆盖文本正文、系统指令、多轮对话、图片输入、工具定义与工具调用结果、思考内容（含跨协议思维签名 `zp_sig:<proto>:<b64>` 在 Anthropic / OpenAI Chat / OpenAI Responses / Gemini 间的往返透传、非 Claude Anthropic 兼容端点无签名思考块保留、面向剥离扩展字段客户端的 `< 128 KiB` 有界工具回合思考缓存，以及原生上游防泄漏隔离）、结构化输出、用量统计和结束原因。转换统一经过一层中间表示：先把入站请求读成中间表示，再按目标格式写出。流式回复逐段转换，不必等整段回复结束。

有两种处理不可无损表达字段的策略。宽松模式下，插件保留请求的主要内容，并用 `warnings` 说明哪些字段被改动或丢弃。严格模式下，插件返回 `invalid-input` 和 HTTP 400，拒绝这一次请求（Anthropic 的缓存提示 `cache_control` 与 `service_tier` 仅记为信息性告警，不中断严格模式）。

上游返回非 2xx 错误时，插件把错误内容改写成入站格式的标准错误结构，所以客户端按自己所用格式的规则读错误即可。

## 限制

- 插件不联网，清单里的 `http_allow_hosts` 为空。所有上游请求仍由宿主发送给供应商插件，转换插件只处理请求和回复内容。
- 某种格式特有、另一种格式表达不了的字段，在严格模式下会让请求被拒绝；使用宽松模式时，这类字段可能被改动或丢弃，具体情况看回复里的 `warnings`。

界面上的状态页展示当前支持的格式、转换路径数量和网络权限状态，内容定义在 [`src/lib.rs`](src/lib.rs) 的 `DESCRIBE_JSON` 中。
