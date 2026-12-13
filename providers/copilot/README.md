# `provider-copilot`（GitHub Copilot）

这是 ZenPie 的模型供应商插件（`slot = "provider"`，`activation = "lazy"`，见 [plugin.toml](plugin.toml)）。它接的是 GitHub Copilot，用你的 GitHub 账号登录后复用 Copilot 订阅里的模型。

## 怎么登录

必须先有自己的 GitHub OAuth App。插件没有内置任何现成的 `client_id`，因为那是别人的应用、不能拿来登录你的账号。

1. 在插件设置里填上你自己 OAuth App 的 `client_id`。
2. 在「模型供应商」里点登录，浏览器打开验证页面，用你的 GitHub 账号确认授权。

登录凭据由宿主加密存进 KeyPool。三个接口地址（`github_base`、`api_base`、`copilot_base`）默认是 GitHub 官方地址，可以改成你自己的网关。请求时插件用登录凭据换短期 Copilot 令牌，遇到 `401` 会刷新一次再重试。

## 用量信息

这个插件不提供 Copilot 用量查询。

## 限制与原因

- 没填 `client_id` 就无法发起登录。
- 网关路径和上游地址的对应关系定义在 [src/lib.rs](src/lib.rs)。
