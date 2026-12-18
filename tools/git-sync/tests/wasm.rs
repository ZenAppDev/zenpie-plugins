//! `tools-git-sync` 真实 `wasmi` Stage 4 端到端测试。

use serde_json::json;
use zenpie_plugins_kit::b64_encode;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

fn sha(ch: char) -> String {
    ch.to_string().repeat(40)
}

#[tokio::test]
async fn stage4_github_sync_contract_private_check_empty_push_and_cache() {
    let fx = Fixture::with_settings(&[], json!({}));

    // 1. discover-tools 返回空数组，不污染 /mcp 工具目录
    let disc = fx
        .call("tools", "discover-tools", json!({"ctx": {}}))
        .await
        .expect("discover-tools");
    assert_eq!(disc["tools"], json!([]));

    // 2. ui-decl#describe 合法
    let desc = fx
        .call("ui-decl", "describe", json!({"module": "default"}))
        .await
        .expect("describe");
    assert_eq!(desc["layout"], "form_settings");
    assert_eq!(desc["actions"][0]["id"], "test_connection");

    // 3. sync-backend-info 动态能力探测
    let info = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"module": "default", "call": {"action": "sync-backend-info"}}),
        )
        .await
        .expect("backend info");
    assert_eq!(info["capability"], "remote-sync");
    assert_eq!(info["backend"], "github-api");
    assert_eq!(info["supports_owner_repo"], false);
    assert_eq!(info["target_label"], "GitHub 私有仓库");
    assert!(info.get("owner_label").is_none());

    // 4. 拒绝公开仓库
    fx.http.push(Reply::json(
        200,
        &json!({"private": false, "default_branch": "main", "permissions": {"push": true}}),
    ));
    let pub_err = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "module": "default",
                "call": {
                    "action": "sync-remote-check",
                    "target": "github.com/MCapricorns/public-repo",
                    "branch": "main",
                    "token": "ghp_test_token"
                }
            }),
        )
        .await
        .expect_err("public repo must be rejected");
    assert_eq!(pub_err.code, zenpie_host::bus::ErrorCode::CapabilityDenied);

    // 5. 空私有仓库初始化 + 原子提交推送（复用单次分支探测结果与未变更的 .gitignore Blob）
    let init_sha = sha('1');
    let gitignore_sha = tools_git_sync::git_blob_sha1(tools_git_sync::DEFAULT_GITIGNORE.as_bytes());
    let manifest_sha = sha('3');
    let tree_sha = sha('4');
    let commit_sha = sha('5');

    fx.http.push(Reply::json(
        200,
        &json!({"private": true, "default_branch": "main", "permissions": {"push": true}}),
    ));
    fx.http.push(Reply::json(
        409,
        &json!({"message": "Git Repository is empty."}),
    ));
    fx.http
        .push(Reply::json(201, &json!({"commit": {"sha": init_sha}})));
    fx.http.push(Reply::json(
        200,
        &json!({"truncated": false, "tree": [{"path": ".gitignore", "type": "blob", "sha": gitignore_sha}]}),
    ));
    fx.http
        .push(Reply::json(201, &json!({"sha": manifest_sha})));
    fx.http.push(Reply::json(201, &json!({"sha": tree_sha})));
    fx.http.push(Reply::json(201, &json!({"sha": commit_sha})));
    fx.http
        .push(Reply::json(200, &json!({"object": {"sha": commit_sha}})));

    let pushed = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "module": "default",
                "call": {
                    "action": "sync-remote-commit-push",
                    "target": "https://github.com/MCapricorns/config-zenpie.git",
                    "branch": "main",
                    "token": "ghp_test_token",
                    "files": {
                        "manifest.json": b64_encode(b"{\"schema_version\":1}\n")
                    },
                    "message": "sync: initial backup"
                }
            }),
        )
        .await
        .expect("push ok");
    assert_eq!(pushed["commit"], commit_sha);
    assert_eq!(pushed["non_fast_forward"], false);

    // 6. 离线 cache_only 读取远端树：零额外 HTTP 请求
    let sent_before = fx.http.sent().len();
    let cached = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "module": "default",
                "call": {
                    "action": "sync-remote-read-tree",
                    "commit": commit_sha,
                    "cache_only": true
                }
            }),
        )
        .await
        .expect("cache_only read");
    assert_eq!(cached["cached"], true);
    assert_eq!(
        cached["files"]["manifest.json"],
        b64_encode(b"{\"schema_version\":1}\n")
    );
    assert_eq!(fx.http.sent().len(), sent_before);

    // 7. sync-normalize-target 与 sync-plan-merge：纯哈希规划，零 HTTP 请求
    let norm = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "module": "default",
                "call": {
                    "action": "sync-normalize-target",
                    "target": "MCapricorns/config-zenpie",
                    "branch": "main"
                }
            }),
        )
        .await
        .expect("normalize target");
    assert_eq!(norm["slug"], "MCapricorns/config-zenpie");
    assert_eq!(
        norm["remote_url"],
        "https://github.com/MCapricorns/config-zenpie.git"
    );
    let bad_target = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "module": "default",
                "call": {"action": "sync-normalize-target", "target": "https://gitlab.com/a/b"}
            }),
        )
        .await
        .expect_err("non-github target must be rejected");
    assert_eq!(bad_target.code, zenpie_host::bus::ErrorCode::InvalidInput);

    let merged = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "module": "default",
                "call": {
                    "action": "sync-plan-merge",
                    "base_hashes": {"a.json": "h0", "b.json": "h0"},
                    "local_hashes": {"a.json": "h0", "b.json": "hl"},
                    "remote_hashes": {"a.json": "hr", "b.json": "hr"},
                    "local_updated_at": {"b.json": 100},
                    "remote_updated_at": {"b.json": 200},
                    "policy": "latest_wins"
                }
            }),
        )
        .await
        .expect("plan merge");
    assert_eq!(merged["remote_ahead"], json!(["a.json", "b.json"]));
    assert_eq!(merged["conflicts"], json!([]));
    assert_eq!(merged["auto_resolutions"]["b.json"], "accept_remote");
    assert_eq!(fx.http.sent().len(), sent_before);
}
