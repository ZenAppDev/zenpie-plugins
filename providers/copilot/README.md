# provider-copilot

订阅类模型供应商：GitHub Copilot（OAuth 设备码登录）。

1. 在插件设置中填写你的 GitHub OAuth App `client_id`（插件不内置任何第三方编辑器的 client id）；
2. 在「模型与路由」点击登录：插件返回验证地址与用户码，浏览器完成授权；
3. 宿主把换到的 GitHub token 以 `enc:v1:` 加密存进本插件的 KeyPool（池名 `copilot`）；
4. 每次请求及实时模型列表刷新（`provider.models` → `GET {copilot_base}/models`，自动过滤 embedding 模型）时换取短期 Copilot token 并缓存；上游返回 `401` 时自动刷新重试一次。

设置（模块 `default`）：`client_id`（必填）、`github_base`、`api_base`、`copilot_base`（默认官方地址，可指向自建网关）。支持 `zenpie-decl 1.1` `config_schema`、`StatusView` 与 `test_connection` 动作。
