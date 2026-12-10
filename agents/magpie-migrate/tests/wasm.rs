//! 真实 `plugin.wasm` 在宿主 wasmi 运行时里的端到端测试。
//!
//! 做法与 `providers/zenmux/tests/wasm.rs` 相同：测试运行时用 cargo 把本 crate 编译成
//! `wasm32-unknown-unknown`，放进 `zenpie-host` 的运行时，接上以临时目录为 `$HOME` 的真实本地探测。
//! 这里只验证 Wasm 胶水层：返回值信封、宿主探测读到的文件、日志，以及产出的 `SyncPlan` 能过宿主
//! 执行器的路径白名单复核。纯函数的单测在 `src/lib.rs`。
//!
//! 外层用 `cargo --config <文件>` 覆盖了本地 SDK 时，请设置 `ZENPIE_SDK_CONFIG=<同一个文件>`。

mod support;

use serde_json::{Value, json};
use support::{Fixture, desktop_input, manifest};
use zenpie_decl::{DeclNode, PageLayout, SyncOp, SyncPlan};
use zenpie_host::bus::{ErrorCode, PluginError};
use zenpie_host::wasm::FsLocalProbe;

/// 与 `plugin.toml` 的 `id` 一致。
const PLUGIN_ID: &str = "agent-magpie-migrate";
const GATEWAY: &str = ".zenpie/data/gateway.json";
/// 插件写 `gateway.json` 时用的虚拟路径。
const GATEWAY_VIRTUAL: &str = "~/.zenpie/data/gateway.json";
const MAGPIE_PROVIDERS: &str = include_str!("fixtures/magpie-providers.json");
const MAGPIE_LIBRARY: &str = include_str!("fixtures/magpie-library.json");
const ZENPIE_GATEWAY: &str = include_str!("fixtures/gateway.json");

/// 放好 magpie 的两份配置与一份现成的 `gateway.json`。
fn seed(fx: &Fixture) {
    fx.write(".config/magpie/providers.json", MAGPIE_PROVIDERS);
    fx.write(".config/magpie/library.json", MAGPIE_LIBRARY);
    fx.write(GATEWAY, ZENPIE_GATEWAY);
}

/// 调 `plan-sync`，并按宿主的方式把返回值解析成 `SyncPlan`。
async fn plan(fx: &Fixture) -> Result<SyncPlan, PluginError> {
    let value = fx.agent("plan-sync", desktop_input()).await?;
    serde_json::from_value(value).map_err(|e| PluginError::internal(e.to_string()))
}

async fn detect(fx: &Fixture) -> Value {
    fx.call("agent", "detect", json!({"agent-id": "magpie-migrate"}))
        .await
        .expect("detect")
}

fn set(root: &mut Value, keys: &[String], value: Option<Value>) {
    let (last, parents) = keys.split_last().expect("non-empty path");
    let mut node = root;
    for key in parents {
        node = node
            .as_object_mut()
            .expect("object")
            .entry(key.clone())
            .or_insert_with(|| json!({}));
    }
    let node = node.as_object_mut().expect("object");
    match value {
        None => {
            node.remove(last);
        }
        Some(value) => {
            node.insert(last.clone(), value);
        }
    }
}

fn instance<'a>(instances: &'a Value, id: &str) -> &'a Value {
    instances
        .as_array()
        .expect("Desktop 实例数组")
        .iter()
        .find(|value| value["id"] == id)
        .unwrap_or_else(|| panic!("缺少实例 {id}: {instances}"))
}

/// 宿主执行器落盘前的两步：计划的路径先过本插件清单的白名单，再把键设置作用到文件当前的内容上。
/// 返回 `None` 表示空计划（没有需要落盘的变化）。
fn applied(fx: &Fixture, plan: &SyncPlan) -> Option<Value> {
    let [
        SyncOp::EditStructured {
            path,
            format,
            edits,
        },
    ] = plan.operations.as_slice()
    else {
        assert!(plan.operations.is_empty(), "{:?}", plan.operations);
        return None;
    };
    assert_eq!(*format, zenpie_decl::StructuredFormat::Jsonc);
    assert_eq!(fx.writable(path), fx.real(path));
    let mut after = fx.json(GATEWAY);
    for edit in edits {
        set(&mut after, &edit.keys, edit.value.clone());
    }
    Some(after)
}

#[tokio::test]
async fn list_agents_detect_and_describe_survive_the_abi_roundtrip() {
    let fx = Fixture::new();
    assert_eq!(
        fx.call("agent", "list-agents", json!({}))
            .await
            .expect("list-agents"),
        json!([{
            "id": "magpie-migrate",
            "label": "Import from magpie",
            "binary": "magpie",
            "scopes": ["global"],
            "skills": false,
        }])
    );

    let page = fx
        .call("ui-decl", "describe", json!({"module": "default"}))
        .await
        .expect("describe");
    let layout: PageLayout = serde_json::from_value(page["layout"].clone()).expect("模板");
    zenpie_decl::validate_layout(&layout).expect("桌面端认识这个模板");
    let nodes: Vec<DeclNode> =
        serde_json::from_value(page["nodes"].clone()).expect("节点类型都是桌面端认识的");
    assert_eq!(nodes.len(), 2);

    let none = detect(&fx).await;
    assert_eq!(none["agent"], "magpie-migrate");
    assert_eq!(none["installed"], false);
    assert_eq!(none["configs"], json!([]));
    seed(&fx);
    let found = detect(&fx).await;
    assert_eq!(found["installed"], true);
    assert_eq!(found["binary"], Value::Null);
    assert_eq!(
        found["configs"],
        json!([
            "$CONFIG_DIR/magpie/providers.json",
            "$CONFIG_DIR/magpie/library.json"
        ])
    );
}

/// `probe_binaries` 声明了 `magpie`：`PATH` 上有它就算已安装，哪怕还没生成配置。
#[cfg(unix)]
#[tokio::test]
async fn a_magpie_binary_on_the_path_counts_as_installed() {
    let fx = Fixture::load(".config", |home| {
        Some(Fixture::put_program(home, "bin/magpie").into_os_string())
    });
    let found = detect(&fx).await;
    assert_eq!(found["installed"], true);
    assert_eq!(found["configs"], json!([]));
    assert_eq!(found["binary"]["name"], "magpie");
    assert_eq!(
        found["binary"]["path"],
        fx.home.join("bin/magpie").display().to_string()
    );
}

/// 设了 `$XDG_CONFIG_HOME` 时 magpie 读它下面的目录：那里有的文件以它为准，缺的才回退到 `~/.config`。
#[tokio::test]
async fn the_config_dir_wins_over_home_for_files_it_has() {
    let fx = Fixture::with_config_dir_rel("xdg-config");
    fx.write(
        "xdg-config/magpie/providers.json",
        r#"{"providers": [{"id": "only-here", "name": "Only here", "key": "sk-test", "chat": "https://only-here.example/v1"}]}"#,
    );
    seed(&fx);
    assert_eq!(
        detect(&fx).await["configs"],
        json!([
            "$CONFIG_DIR/magpie/providers.json",
            "~/.config/magpie/library.json"
        ])
    );

    let after = applied(&fx, &plan(&fx).await.expect("plan-sync")).expect("有变化");
    let instances = &after["plugin_settings"]["provider-std"]["default"]["instances"];
    assert_eq!(
        instance(instances, "only-here"),
        &json!({"id": "only-here", "label": "only-here", "protocol": "openai", "base_url": "https://only-here.example"})
    );
    assert!(
        !instances
            .as_array()
            .expect("数组")
            .iter()
            .any(|value| value["id"] == "deepseek"),
        "{instances}"
    );
    // library.json 来自 ~/.config：MCP 照常导入
    assert_eq!(
        after["mcp"]["servers"].as_array().expect("servers").len(),
        3
    );
}

#[tokio::test]
async fn plan_sync_adds_to_gateway_json_and_leaves_the_rest_alone() {
    let fx = Fixture::new();
    seed(&fx);
    let plan = plan(&fx).await.expect("plan-sync");
    assert_eq!(plan.agent, PLUGIN_ID);
    let after = applied(&fx, &plan).expect("有变化");

    // 供应商：内置的三个写明、新端点追加，与内置同端点的 openai / anthropic / google 不重复
    let instances = &after["plugin_settings"]["provider-std"]["default"]["instances"];
    assert_eq!(
        instance(instances, "deepseek"),
        &json!({"id": "deepseek", "label": "deepseek", "protocol": "openai", "base_url": "https://api.deepseek.com"})
    );
    assert_eq!(
        instance(instances, "deepseek-anthropic"),
        &json!({"id": "deepseek-anthropic", "label": "deepseek-anthropic", "protocol": "anthropic", "base_url": "https://api.deepseek.com/anthropic"})
    );
    assert_eq!(
        instance(instances, "gemini"),
        &json!({"id": "gemini", "label": "gemini", "protocol": "gemini", "base_url": "https://generativelanguage.googleapis.com/v1beta/openai"})
    );
    // 别的设置、密文和已启用的插件原样保留
    assert_eq!(
        after["plugin_settings"]["provider-std"]["default"]["notes"],
        "keep me"
    );
    assert_eq!(
        after["plugin_settings"]["router-core"]["default"]["strategy"],
        "failover"
    );
    assert_eq!(
        after["keypools"]["provider-std"]["openai"]["keys"][0]["secret"],
        "enc:v1:not-real"
    );
    assert_eq!(
        after["active_plugins"],
        json!([
            "protocol-hub",
            "router-core",
            "provider-std",
            "agent-claude",
            "agent-codex"
        ])
    );
    assert_eq!(
        after["granted_hosts"]["provider-std"],
        json!(["mcp.my-company.example", "api.deepseek.com"])
    );
    // MCP：已有的服务、分配与其他字段都在，新服务按宿主手动新增的形状追加
    assert_eq!(after["mcp"]["enabled"], true);
    assert_eq!(after["mcp"]["custom"], 7);
    let servers = after["mcp"]["servers"].as_array().expect("servers");
    assert_eq!(servers.len(), 3);
    assert_eq!(servers[0]["id"], "existing");
    assert_eq!(
        servers[1],
        json!({"id": "mcp-context7", "label": "Context7", "url": "https://mcp.context7.com/mcp", "source": {"kind": "manual"}})
    );
    let assignments = after["mcp"]["assignments"].as_array().expect("assignments");
    assert_eq!(assignments.len(), 3);
    assert_eq!(
        assignments[1],
        json!({"id": "mcp-context7", "label": "Context7", "enabled": true, "targets": {"mode": "specific", "agents": ["claude", "codex"]}, "load_mode": "dynamic"})
    );
    assert_eq!(
        after["granted_hosts"]["mcp-hub"],
        json!(["mcp.context7.com", "mcp.example.com"])
    );
    // 宿主管理 API 实际读写的 legacy 镜像与一等段一致，否则导入的服务在 MCP 页面改不动、还会被下一次新增清掉
    assert_eq!(
        after["plugin_settings"]["mcp-hub"]["default"]["servers"],
        after["mcp"]["servers"]
    );
    assert_eq!(
        after["plugin_settings"]["mcp-hub"]["default"]["assignments"],
        after["mcp"]["assignments"]
    );
    // 插件自己不写盘：文件原样
    assert_eq!(fx.read(GATEWAY).as_deref(), Some(ZENPIE_GATEWAY));

    // 没迁移的东西在宿主日志里说清楚
    let logs = fx.log_lines();
    for expected in [
        "1 个条目没有上游地址（订阅登录留下的模型勾选），不需要导入",
        "1 个供应商未导入（在 magpie 里已停用）：Spare relay",
        "1 个供应商端点未导入（地址非法、不是 http(s)、带用户名密码、查询参数、片段或本机回环地址，provider-std 无法安全导入）：ollama",
        "3 个供应商端点未导入（ZenPie 里已有指向同一端点的实例）：openai、anthropic、google",
        "供应商 OpenAI、Anthropic、Google Gemini、DeepSeek 的 API Key 或其它凭据没有迁移：导入后请在「模型与路由」里重新填写",
        "2 个 MCP 服务未导入（是 stdio 或 SSE 服务，ZenPie 只支持 Streamable HTTP）：filesystem、legacy",
        "1 个 MCP 服务未导入（是 magpie 自带的工具或由远程 magpie 转发）：magpie-browser",
        "3 个 MCP 服务未导入（已停用，或没有分给 ZenPie 有适配器的 Agent）：shared、off、goose only",
        "2 个 MCP 服务未导入（不是公网 HTTPS 地址）：intranet、plain",
        "MCP 服务 Design Docs 的鉴权头或 OAuth 登录没有迁移：导入后请在 MCP 页面重新填写",
        "magpie 自带的 MCP OAuth 登录（mcp-signins.json）没有迁移：导入后请在 MCP 页面逐个检查是否需要重新登录",
        "导入 2 个供应商端点、2 个 MCP 服务；确认后请重启 ZenPie",
    ] {
        assert!(
            logs.contains(&expected.to_string()),
            "缺少日志「{expected}」，实际：{logs:?}"
        );
    }
}

#[tokio::test]
async fn importing_again_changes_nothing() {
    let fx = Fixture::new();
    seed(&fx);
    let first = plan(&fx).await.expect("plan-sync");
    let once = applied(&fx, &first).expect("有变化");
    fx.write(GATEWAY, &serde_json::to_string_pretty(&once).expect("json"));

    let again = plan(&fx).await.expect("plan-sync");
    assert!(applied(&fx, &again).is_none(), "{:?}", again.operations);
    assert!(
        fx.log_lines()
            .iter()
            .any(|line| line == "magpie 里没有需要导入的新内容")
    );
}

#[tokio::test]
async fn unsafe_provider_entries_are_not_written_to_gateway_json() {
    let fx = Fixture::new();
    fx.write(
        ".config/magpie/providers.json",
        r#"{"providers": [
            {"id": "Team/Relay", "chat": "https://relay.example/v1"},
            {"id": "query", "chat": "https://query.example/v1?api_key=do-not-import"},
            {"id": "azure", "name": "Azure", "preset": "azure", "chat": "https://contoso.openai.azure.com/openai/v1"},
            {"id": "glm", "name": "GLM", "chat": "https://open.bigmodel.cn/api/paas/v4"},
            {"id": "ark", "name": "Ark", "chat": "https://ark.cn-beijing.volces.com/api/v3"}
        ]}"#,
    );
    fx.write(GATEWAY, ZENPIE_GATEWAY);

    let after = applied(&fx, &plan(&fx).await.expect("plan-sync")).expect("有效条目");
    let instances = &after["plugin_settings"]["provider-std"]["default"]["instances"];
    assert_eq!(instances.as_array().expect("数组").len(), 4);
    assert_eq!(instance(instances, "team-relay")["protocol"], "openai");
    assert!(
        !serde_json::to_string(&after)
            .expect("json")
            .contains("do-not-import")
    );
    let logs = fx.log_lines();
    assert!(logs.iter().any(|line| line.contains("query")));
    assert!(
        logs.iter()
            .any(|line| line.contains("Azure") && line.contains("api-key"))
    );
    assert!(
        logs.iter()
            .any(|line| line.contains("GLM") && line.contains("/v1"))
    );
    assert!(
        logs.iter()
            .any(|line| line.contains("Ark") && line.contains("/v1"))
    );
}

#[tokio::test]
async fn non_ascii_and_empty_mcp_names_use_host_metadata() {
    let fx = Fixture::new();
    fx.write(
        ".config/magpie/library.json",
        r#"{"mcp": [
            {"name": "飞书文档", "transport": "http", "url": "https://feishu.cn/mcp", "agents": ["claude"]},
            {"name": "", "transport": "http", "url": "https://a.example/mcp", "agents": ["claude"]}
        ]}"#,
    );
    fx.write(GATEWAY, ZENPIE_GATEWAY);

    let after = applied(&fx, &plan(&fx).await.expect("plan-sync")).expect("名称可回退");
    let servers = after["mcp"]["servers"].as_array().expect("servers");
    assert_eq!(servers.len(), 3);
    assert_eq!(servers[1]["id"], "mcp-feishu-cn");
    assert_eq!(servers[1]["label"], "飞书文档");
    assert_eq!(servers[2]["id"], "mcp-a-example");
    assert_eq!(servers[2]["label"], "a.example");
    assert_eq!(after["mcp"]["assignments"][2]["label"], "a.example");
    assert_eq!(
        after["granted_hosts"]["mcp-hub"],
        json!(["a.example", "feishu.cn"])
    );
}

#[tokio::test]
async fn a_missing_gateway_config_is_refused_instead_of_invented() {
    let fx = Fixture::new();
    fx.write(".config/magpie/providers.json", MAGPIE_PROVIDERS);
    let error = plan(&fx).await.expect_err("没有 gateway.json");
    assert_eq!(error.code, ErrorCode::InvalidInput);
    assert!(
        error.message.contains("请先启动一次 ZenPie"),
        "{}",
        error.message
    );
    assert!(fx.read(GATEWAY).is_none(), "不能凭空造出一份 gateway.json");

    // 文件在、但不是 ZenPie 写的（或已损坏）：同样拒绝，不去替它补 schema_version
    fx.write(GATEWAY, "{\"active_plugins\": []}");
    let error = plan(&fx).await.expect_err("没有 schema_version");
    assert_eq!(error.code, ErrorCode::InvalidInput);
    assert_eq!(
        fx.read(GATEWAY).as_deref(),
        Some("{\"active_plugins\": []}")
    );
}

#[tokio::test]
async fn a_broken_magpie_file_is_reported_not_imported_as_empty() {
    let fx = Fixture::new();
    // 宿主读取超过上限的文件时会静默截断，截断的 JSON 就是这个样子
    fx.write(
        ".config/magpie/providers.json",
        r#"{"providers": [{"id": "openai", "chat": "https://api.openai.com/v1"#,
    );
    fx.write(GATEWAY, ZENPIE_GATEWAY);
    let error = plan(&fx).await.expect_err("截断的 JSON");
    assert_eq!(error.code, ErrorCode::InvalidInput);
    assert!(
        error.message.contains("providers.json 不是合法 JSON"),
        "{}",
        error.message
    );

    // 没有 library.json 不算错：只是没有 MCP 可导入，mcp 段与它的主机授权都不动
    fx.write(".config/magpie/providers.json", MAGPIE_PROVIDERS);
    let after = applied(&fx, &plan(&fx).await.expect("plan-sync")).expect("有变化");
    assert_eq!(after["mcp"], fx.json(GATEWAY)["mcp"]);
    assert!(after["granted_hosts"].get("mcp-hub").is_none());
    assert_eq!(
        after["granted_hosts"]["provider-std"],
        json!(["mcp.my-company.example", "api.deepseek.com"])
    );
}

#[tokio::test]
async fn unsync_points_at_the_sync_snapshot_instead_of_deleting() {
    let fx = Fixture::new();
    seed(&fx);
    let error = fx
        .agent("plan-unsync", json!({"scope": "global"}))
        .await
        .expect_err("导入的条目不单独解绑");
    assert_eq!(error.code, ErrorCode::Unsupported);
    assert!(error.message.contains("回滚"), "{}", error.message);
    assert_eq!(fx.read(GATEWAY).as_deref(), Some(ZENPIE_GATEWAY));
    let error = fx
        .call("ui-decl", "invoke-action", json!({"module": "default"}))
        .await
        .expect_err("没有界面动作");
    assert_eq!(error.code, ErrorCode::Unsupported);
}

/// 白名单之外的真实路径写不进去，哪怕虚拟路径长得像。
#[tokio::test]
async fn the_executor_whitelist_covers_gateway_json_and_nothing_else() {
    let fx = Fixture::new();
    fx.write(GATEWAY, ZENPIE_GATEWAY);
    let probe = FsLocalProbe::new(&fx.home);
    let caps = &manifest().capabilities;
    assert_eq!(
        probe
            .resolve_for_write(caps, GATEWAY_VIRTUAL)
            .expect("可写"),
        fx.real(GATEWAY_VIRTUAL)
    );
    for denied in [
        "~/.zenpie/data/trust-ledger.toml",
        "~/.zenpie/config/desktop.json",
        "~/Library/Application Support/ZenPie/gateway.json",
    ] {
        let error = probe
            .resolve_for_write(caps, denied)
            .expect_err("白名单外的路径");
        assert_eq!(error.code, ErrorCode::CapabilityDenied, "{denied}");
    }
}
