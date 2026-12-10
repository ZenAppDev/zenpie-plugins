#!/usr/bin/env python3
"""Integration tests for scripts/magpie-migrate.sh using a fake local admin API."""

import http.server
import json
import os
import pty
import re
import stat
import subprocess
import tempfile
import threading
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("magpie-migrate.sh")
ADMIN_KEY = "test-admin-secret"
PROTECTED_HEADERS = {
    "host",
    "content-type",
    "content-length",
    "accept",
    "connection",
    "transfer-encoding",
    "upgrade",
    "te",
    "trailer",
    "keep-alive",
    "proxy-connection",
    "proxy-authorization",
    "mcp-session-id",
    "mcp-protocol-version",
}

PROVIDERS = {
    "providers": [
        {"id": "openai", "name": "OpenAI", "key": "sk-openai-secret", "chat": "https://api.openai.com/v1"},
        {
            "id": "Team/Relay",
            "name": "Relay",
            "key": "sk-relay-secret",
            "keyWeight": 3,
            "chat": "https://relay.example/openai/v1",
            "anthropic": "https://relay.example",
            "gemini": "https://gemini-native.example/v1beta",
            "headers": {"X-Workspace": "team-a"},
            "keys": [
                {"name": "dup-main", "key": "sk-relay-secret", "weight": 3},
                {"name": "backup", "key": "sk-relay-backup", "weight": 2, "protocol": "chat"},
                {"name": "off", "key": "sk-relay-off", "off": True},
                {"name": "plan", "key": "sk-relay-plan", "plan": "coding"},
            ],
        },
        {"id": "keyless", "name": "Keyless", "chat": "https://keyless.example/v1"},
        {"id": "ipv6", "name": "IPv6", "key": "sk-ipv6-secret", "chat": "http://[fd00::1]:8080/v1"},
        {"id": "glm", "name": "GLM", "key": "sk-glm-secret", "chat": "https://open.bigmodel.cn/api/paas/v4"},
        {"id": "azure", "name": "Azure", "preset": "azure", "key": "sk-azure-secret", "chat": "https://contoso.openai.azure.com/openai/v1"},
        {"id": "query", "name": "Query", "key": "sk-query-secret", "chat": "https://query.example/v1?api_key=do-not-import"},
    ]
}
LIBRARY = {
    "mcp": [
        {
            "name": "Design Docs",
            "transport": "http",
            "url": "https://mcp.example.com/docs",
            "agents": ["claude"],
            "headers": {
                "Authorization": "Bearer mcp-base-secret",
                "Accept": "application/json",
            },
            "account": "work",
            "accounts": [
                {"id": "work", "name": "Work", "headers": {"authorization": "Bearer mcp-secret"}},
                {"id": "personal", "name": "Personal", "headers": {"Authorization": "Bearer mcp-personal-secret"}},
            ],
        },
        {
            "name": "Query Docs",
            "transport": "http",
            "url": "https://query.example/mcp/path-secret?token=query-secret",
            "agents": ["codex"],
        },
        {
            "name": "Env Header",
            "transport": "http",
            "url": "https://env.example/mcp",
            "agents": ["claude"],
            "headers": {"Authorization": "Bearer ${MCP_TOKEN}"},
        },
        {
            "name": "Existing",
            "transport": "http",
            "url": "https://existing.example/mcp",
            "agents": ["claude"],
            "headers": {"Authorization": "Bearer existing-secret"},
        },
        {"name": "SSE", "transport": "sse", "url": "https://sse.example/sse", "agents": ["claude"]},
        {"name": "Hidden", "transport": "http", "url": "https://hidden.example/mcp", "agents": ["claude"], "hidden": True},
        {"name": "No Agents", "transport": "http", "url": "https://unassigned.example/mcp", "agents": []},
        {"name": "Plain", "transport": "http", "url": "http://plain.example/mcp", "agents": ["claude"]},
        {"name": "Plugin", "transport": "http", "url": "https://plugin.example/mcp", "agents": ["claude"], "plugin": "magpie-browser"},
        {"name": "PlainNoAgents", "transport": "http", "url": "http://plain.example/mcp", "agents": []},
        {"name": "Bridge", "transport": "http", "url": "https://bridge.example/mcp", "agents": ["claude"], "bridge": "remote"},
    ]
}
ALL_SECRETS = [
    ADMIN_KEY,
    "sk-openai-secret",
    "sk-relay-secret",
    "sk-ipv6-secret",
    "sk-glm-secret",
    "sk-azure-secret",
    "sk-query-secret",
    "do-not-import",
    "mcp-base-secret",
    "mcp-secret",
    "mcp-personal-secret",
    "existing-secret",
    "sk-relay-backup",
    "sk-relay-off",
    "sk-relay-plan",
    "path-secret",
    "query-secret",
]


def valid_allow_host(host):
    if not host or len(host) > 253:
        return False
    if "://" in host or "/" in host or ":" in host or "*" in host:
        return False
    return all(
        label
        and len(label) <= 63
        and all(ch.isascii() and (ch.isalnum() or ch == "-") for ch in label)
        and not label.startswith("-")
        and not label.endswith("-")
        for label in host.split(".")
    )


class FakeState:
    def __init__(self, settings=None, version="1.0.4"):
        self.settings = settings if settings is not None else {"notes": "keep me"}
        self.version = version
        self.provider_state = "active"
        self.hosts = ["existing.example"]
        self.keypools = []
        self.mcp_servers = [{"id": "existing", "url": "https://existing.example/mcp"}]
        self.writes = []
        self.refresh = None
        self.mcp_plugin_active = True
        self.mcp_plugin_id = "mcp-hub"
        self.conflict_mcp_label = None
        self.refresh_response = {
            "providers": [
                {"plugin_id": "provider-std", "provider_id": "openai", "status": "ok", "models": [{"id": "gpt-1"}, {"id": "gpt-2"}]},
                {"plugin_id": "provider-std", "provider_id": "team-relay", "status": "ok", "models": []},
                {"plugin_id": "provider-std", "provider_id": "team-relay-anthropic", "status": "ok", "models": [{"id": "claude-1"}]},
                {"plugin_id": "provider-std", "provider_id": "team-relay-gemini", "status": "ok", "models": [{"id": "gemini-2.5-pro"}]},
                {"plugin_id": "provider-std", "provider_id": "untouched-custom", "status": "ok", "models": []},
            ],
            "routes_added": [],
        }

    def add_key(self, pool, key):
        target = next((item for item in self.keypools if item["pool"] == pool), None)
        if target is None:
            target = {"plugin": "provider-std", "pool": pool, "keys": []}
            self.keypools.append(target)
        target["keys"].append({**key, "id": len(target["keys"]) + 1})


class Handler(http.server.BaseHTTPRequestHandler):
    state = None

    def log_message(self, *_args):
        pass

    def body(self):
        length = int(self.headers.get("Content-Length", "0"))
        return json.loads(self.rfile.read(length)) if length else None

    def reply(self, value, code=200):
        data = json.dumps(value).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        state = self.state
        plugins = [
            {
                "id": "provider-std",
                "version": state.version,
                "enabled": True,
                "state": state.provider_state,
                "slots": [{"slot": "provider", "cardinality": "multi"}],
            },
        ]
        if state.mcp_plugin_active:
            plugins.append({
                "id": state.mcp_plugin_id,
                "version": "1.2.0",
                "enabled": True,
                "state": "active",
                "slots": [{"slot": "mcp", "cardinality": "exclusive"}],
            })
        routes = {
            "/api/v1/status": lambda: {},
            "/api/v1/plugins": lambda: plugins,
            "/api/v1/plugins/provider-std/settings/default": lambda: state.settings,
            "/api/v1/plugins/provider-std/granted-hosts": lambda: state.hosts,
            "/api/v1/keypools": lambda: state.keypools,
            "/api/v1/mcp/servers": lambda: state.mcp_servers,
        }
        if self.path not in routes:
            self.reply({"message": f"not found: {self.path}"}, code=404)
            return
        self.reply(routes[self.path]())

    def do_PUT(self):
        body = self.body()
        self.state.writes.append(("PUT", self.path, body))
        if self.path == "/api/v1/plugins/provider-std/settings/default":
            self.state.settings = body
            self.reply({"ok": True, "revision": 2})
        elif self.path == "/api/v1/plugins/provider-std/granted-hosts":
            hosts = [str(h).strip().lower() for h in body.get("hosts", [])]
            bad = next((h for h in hosts if not valid_allow_host(h)), None)
            if bad is not None:
                self.reply({"message": f"主机名 {bad} 不合法"}, code=400)
                return
            self.state.hosts = sorted(set(hosts))
            self.reply({"ok": True, "hosts": self.state.hosts})
        else:
            self.reply({"message": "not found"}, code=404)

    def do_POST(self):
        body = self.body()
        self.state.writes.append(("POST", self.path, body))
        match = re.fullmatch(r"/api/v1/keypools/provider-std/([^/]+)/keys", self.path)
        if match:
            self.state.add_key(match.group(1), body)
            self.reply({"id": 1})
        elif self.path == "/api/v1/mcp/servers":
            if not self.state.mcp_plugin_active:
                self.reply({"message": "当前没有激活的 MCP 总控插件"}, code=400)
                return
            if self.state.conflict_mcp_label and body.get("label") == self.state.conflict_mcp_label:
                self.reply({"message": f"MCP 服务已存在：{body.get('url')}"}, code=409)
                return
            seen_headers = set()
            for header in body.get("auth_headers", []):
                name = str(header.get("name", "")).strip().lower()
                if not name or name in PROTECTED_HEADERS:
                    self.reply({"message": f"请求头名称 `{name}` 不合法或属于受保护的传输头"}, code=400)
                    return
                if name in seen_headers:
                    self.reply({"message": f"请求头 `{name}` 重复声明"}, code=400)
                    return
                seen_headers.add(name)
            record = {
                "id": f"mcp-{len(self.state.mcp_servers) + 1}",
                "plugin_id": body.get("plugin_id") or self.state.mcp_plugin_id,
                **body,
            }
            self.state.mcp_servers.append(record)
            self.reply(record)
        elif self.path == "/api/v1/providers/models/refresh":
            self.state.refresh = body
            self.reply(self.state.refresh_response)
        else:
            self.reply({"message": "not found"}, code=404)


class MigrationTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.home = self.root / "home"
        self.config = self.root / "config"
        self.magpie = self.config / "magpie"
        self.magpie.mkdir(parents=True)
        self.home.mkdir()
        (self.magpie / "providers.json").write_text(json.dumps(PROVIDERS))
        (self.magpie / "library.json").write_text(json.dumps(LIBRARY))
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        Handler.state = self.state = FakeState()
        thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        thread.start()
        self.env = {
            **os.environ,
            "HOME": str(self.home),
            "MAGPIE_CONFIG_DIR": str(self.magpie),
            "ZENPIE_ADMIN_URL": f"http://127.0.0.1:{self.server.server_port}",
            "ZENPIE_ADMIN_KEY": ADMIN_KEY,
            "ZENPIE_HOME": str(self.root / "zenpie"),
        }

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.temp.cleanup()

    def run_script(self, *args, env=None):
        return subprocess.run(
            ["sh", str(SCRIPT), *args],
            text=True,
            capture_output=True,
            env=env or self.env,
            timeout=20,
            start_new_session=True,
        )

    def run_script_tty(self, *args):
        pid, fd = pty.fork()
        if pid == 0:
            try:
                os.execvpe("sh", ["sh", str(SCRIPT), *args], self.env)
            except Exception:
                os._exit(127)
        output = b""
        responded = False
        while True:
            try:
                chunk = os.read(fd, 4096)
            except OSError:
                break
            if not chunk:
                break
            output += chunk
            if not responded and b"[y/N]" in output:
                os.write(fd, b"y\n")
                responded = True
        _, status = os.waitpid(pid, 0)
        return status >> 8, output.decode(errors="replace")

    def assert_no_secrets(self, result):
        output = result.stdout + result.stderr
        for secret in ALL_SECRETS:
            self.assertNotIn(secret, output)

    def test_dry_run_makes_no_writes_and_apply_is_idempotent(self):
        dry = self.run_script("--dry-run")
        self.assertEqual(dry.returncode, 0, dry.stderr)
        # openai (1) + team-relay (2, deduped!) + team-relay-anthropic (1) + team-relay-gemini (1) = 5
        self.assertIn('"provider_instances_to_add": 3', dry.stdout)
        self.assertIn('"provider_keys_to_add": 5', dry.stdout)
        self.assertIn('"mcp_servers_to_add": 2', dry.stdout)
        self.assertEqual(self.state.writes, [])
        self.assert_no_secrets(dry)
        self.assertIn('"id": "team-relay"', dry.stdout)
        self.assertIn('"base_url": "https://relay.example/openai"', dry.stdout)
        self.assertIn('"id": "team-relay-gemini"', dry.stdout)
        self.assertIn('"base_url": "https://gemini-native.example"', dry.stdout)
        self.assertIn('"pool": "team-relay"', dry.stdout)
        self.assertIn('"url": "https://mcp.example.com/docs"', dry.stdout)
        self.assertIn('"url": "https://query.example/mcp/***?token=***"', dry.stdout)
        self.assertIn('"agents": [', dry.stdout)
        self.assertIn('"codex"', dry.stdout)
        self.assertIn("已忽略受保护或非法请求头：Accept", dry.stdout)
        self.assertIn("配有自定义请求头", dry.stdout)
        self.assertIn("没有可迁移的启用 API Key", dry.stdout)
        self.assertIn("IPv6 字面量", dry.stdout)
        self.assertIn("URL 带查询参数并原样迁移", dry.stdout)
        for reason in [
            "仅支持 Streamable HTTP",
            "已停用",
            "没有分配给 ZenPie 支持的 Agent",
            "不是公网 HTTPS 或地址非法",
            "magpie 自带或 bridge 服务",
            "ZenPie 已有同一地址",
            "请求头含 ${ENV} 环境变量占位符",
        ]:
            self.assertIn(reason, dry.stdout)
        self.assertEqual(dry.stdout.count("SSE"), 1)
        self.assertEqual(dry.stdout.count("PlainNoAgents"), 2)

        applied = self.run_script("--apply", "--yes")
        self.assertEqual(applied.returncode, 0, applied.stderr)
        self.assert_no_secrets(applied)
        self.assertIn('"model_count": 0', applied.stdout)
        self.assertIn("team-relay 刷新出 0 个模型", applied.stdout)
        self.assertNotIn("untouched-custom 刷新出 0 个模型", applied.stdout)

        # Verify provider-std canonical object-map schema
        instances = self.state.settings["instances"]
        self.assertIsInstance(instances, dict)
        self.assertEqual(
            set(instances),
            {"openai", "anthropic", "gemini", "team-relay", "team-relay-anthropic", "team-relay-gemini"},
        )
        self.assertEqual(instances["team-relay"]["kind"], "openai")
        self.assertEqual(instances["team-relay"]["base_url"], "https://relay.example/openai")
        self.assertEqual(instances["team-relay-anthropic"]["kind"], "anthropic")
        self.assertEqual(instances["team-relay-gemini"]["kind"], "gemini")
        self.assertEqual(instances["team-relay-gemini"]["base_url"], "https://gemini-native.example")
        self.assertEqual(self.state.settings["notes"], "keep me")
        self.assertIn("relay.example", self.state.hosts)
        self.assertIn("gemini-native.example", self.state.hosts)
        self.assertEqual(self.state.refresh, {"plugin_id": "provider-std", "sync_routes": False})
        self.assertNotIn("do-not-import", json.dumps(self.state.settings))

        pools = {item["pool"]: item["keys"] for item in self.state.keypools}
        self.assertEqual(set(pools), {"openai", "team-relay", "team-relay-anthropic", "team-relay-gemini"})
        self.assertEqual(pools["team-relay"][0]["secret"], "sk-relay-secret")
        self.assertEqual(pools["team-relay"][0]["weight"], 3)
        self.assertEqual(len(pools["team-relay"]), 2)
        self.assertEqual(pools["team-relay"][1]["secret"], "sk-relay-backup")
        self.assertEqual(pools["team-relay"][1]["weight"], 2)
        self.assertEqual(len(pools["team-relay-anthropic"]), 1)
        self.assertEqual(len(pools["team-relay-gemini"]), 1)
        self.assertNotIn("sk-relay-off", json.dumps(self.state.keypools))
        self.assertNotIn("sk-relay-plan", json.dumps(self.state.keypools))

        added_mcp = next(item for item in self.state.mcp_servers if item["url"] == "https://mcp.example.com/docs")
        self.assertEqual(added_mcp["url"], "https://mcp.example.com/docs")
        # Active account ("work") header overrides base header, and protected Accept header was dropped
        self.assertEqual(len(added_mcp["auth_headers"]), 1)
        self.assertEqual(added_mcp["auth_headers"][0]["name"], "authorization")
        self.assertEqual(added_mcp["auth_headers"][0]["secret"], "Bearer mcp-secret")
        self.assertFalse(added_mcp["auth_headers"][0]["bearer"])
        self.assertEqual(added_mcp["plugin_id"], "mcp-hub")

        before = list(self.state.writes)
        again = self.run_script("--apply", "--yes")
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertEqual(self.state.writes, before, "重复执行不应新增配置、Key 或 MCP")
        self.assert_no_secrets(again)

    def test_existing_object_fields_preserved_legacy_array_migrated_and_key_file_works(self):
        self.state.settings = {
            "instances": {
                "custom": {
                    "kind": "openai",
                    "base_url": "https://custom.example",
                    "label": "Corp GW",
                    "protocol": "openai",
                    "note": "keep",
                }
            }
        }
        (self.magpie / "providers.json").write_text(json.dumps({"providers": [PROVIDERS["providers"][1]]}))
        key_file = self.root / "zenpie" / "data" / "desktop-admin.key"
        key_file.parent.mkdir(parents=True)
        key_file.write_text(json.dumps({"id": "k1", "secret": ADMIN_KEY}))
        key_file.chmod(stat.S_IRUSR | stat.S_IWUSR)
        env = {key: value for key, value in self.env.items() if key != "ZENPIE_ADMIN_KEY"}
        result = self.run_script("--apply", "--yes", env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        instances = self.state.settings["instances"]
        self.assertIsInstance(instances, dict)
        custom = instances["custom"]
        self.assertEqual(custom["label"], "Corp GW")
        self.assertEqual(custom["kind"], "openai")
        self.assertEqual(custom["protocol"], "openai")
        self.assertEqual(custom["note"], "keep")
        self.assertIn("team-relay", instances)
        self.assertEqual(
            {item["pool"] for item in self.state.keypools},
            {"team-relay", "team-relay-anthropic", "team-relay-gemini"},
        )

        # Legacy array format from older Desktop builds is migrated into object map
        self.state.settings = {
            "instances": [
                {"id": "legacy", "label": "Legacy GW", "protocol": "anthropic", "base_url": "https://legacy.example"}
            ]
        }
        self.state.keypools = []
        legacy_result = self.run_script("--apply", "--yes", env=env)
        self.assertEqual(legacy_result.returncode, 0, legacy_result.stderr)
        migrated = self.state.settings["instances"]
        self.assertIsInstance(migrated, dict)
        self.assertIn("openai", migrated)
        self.assertEqual(migrated["legacy"]["kind"], "anthropic")
        self.assertEqual(migrated["legacy"]["label"], "Legacy GW")

    def test_inactive_mcp_plugin_skips_only_mcp_and_keeps_provider_plan(self):
        self.state.mcp_plugin_active = False
        result = self.run_script("--dry-run")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("未检测到已激活的 MCP 总控插件", result.stdout)
        self.assertIn("供应商继续迁移", result.stdout)
        self.assertIn('"provider_instances_to_add": 3', result.stdout)
        self.assertIn('"mcp_servers_to_add": 0', result.stdout)
        self.assertEqual(self.state.writes, [])

        applied = self.run_script("--apply", "--yes")
        self.assertEqual(applied.returncode, 0, applied.stderr)
        self.assertFalse(any(path == "/api/v1/mcp/servers" for _, path, _ in self.state.writes))

    def test_skip_mcp_option(self):
        result = self.run_script("--dry-run", "--skip-mcp")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("--skip-mcp 跳过", result.stdout)
        self.assertIn('"mcp_servers_to_add": 0', result.stdout)
        self.assertEqual(self.state.writes, [])
        for reason in [
            "仅支持 Streamable HTTP",
            "已停用",
            "没有分配给 ZenPie 支持的 Agent",
            "不是公网 HTTPS 或地址非法",
            "magpie 自带或 bridge 服务",
            "请求头含 ${ENV} 环境变量占位符",
        ]:
            self.assertIn(reason, result.stdout)
        self.assertEqual(result.stdout.count("PlainNoAgents"), 2)

    def test_interrupted_run_resumes_keys_and_missing_granted_hosts(self):
        self.state.settings = {
            "instances": {
                "openai": {"kind": "openai", "label": "openai", "base_url": "https://api.openai.com"},
                "anthropic": {"kind": "anthropic", "label": "anthropic", "base_url": "https://api.anthropic.com"},
                "gemini": {"kind": "gemini", "label": "gemini", "base_url": "https://generativelanguage.googleapis.com/v1beta/openai"},
                "team-relay": {"kind": "openai", "label": "team-relay", "base_url": "https://relay.example/openai"},
                "team-relay-anthropic": {"kind": "anthropic", "label": "team-relay-anthropic", "base_url": "https://relay.example"},
                "team-relay-gemini": {"kind": "gemini", "label": "team-relay-gemini", "base_url": "https://gemini-native.example"},
            }
        }
        # Simulate relay.example already granted, but gemini-native.example missed before crash
        self.state.hosts = ["existing.example", "relay.example"]
        dry = self.run_script("--dry-run")
        self.assertEqual(dry.returncode, 0, dry.stderr)
        self.assertIn('"provider_instances_to_add": 0', dry.stdout)
        self.assertIn('"provider_keys_to_add": 5', dry.stdout)
        self.assertIn('"hosts_to_add": [\n    "gemini-native.example"\n  ]', dry.stdout)
        self.assertNotIn("自定义端点已存在", dry.stdout)

        applied = self.run_script("--apply", "--yes")
        self.assertEqual(applied.returncode, 0, applied.stderr)
        self.assertIn("gemini-native.example", self.state.hosts)
        pools = {item["pool"]: item["keys"] for item in self.state.keypools}
        self.assertEqual(set(pools), {"openai", "team-relay", "team-relay-anthropic", "team-relay-gemini"})
        self.assertEqual(sum(len(keys) for keys in pools.values()), 5)

    def test_user_owned_endpoint_with_different_id_does_not_get_keys(self):
        self.state.settings = {
            "instances": {
                "user-relay": {"kind": "openai", "label": "Mine", "base_url": "https://relay.example/openai"},
            }
        }
        dry = self.run_script("--dry-run")
        self.assertEqual(dry.returncode, 0, dry.stderr)
        self.assertIn("自定义端点已存在且 ID 不同", dry.stdout)
        self.assertIn('"provider_keys_to_add": 3', dry.stdout)
        self.assertNotIn('"pool": "user-relay"', dry.stdout)

    def test_mcp_error_is_isolated_and_url_redacted(self):
        self.state.conflict_mcp_label = "Query Docs"
        applied = self.run_script("--apply", "--yes")
        self.assertEqual(applied.returncode, 0, applied.stderr)
        self.assert_no_secrets(applied)
        parsed = json.loads(applied.stdout)
        self.assertEqual(parsed["mcp_servers_added"], 1)
        self.assertEqual(len(parsed["mcp_errors"]), 1)
        self.assertIn("https://query.example/mcp/***?token=***", parsed["mcp_errors"][0]["error"])
        self.assertEqual(self.state.refresh, {"plugin_id": "provider-std", "sync_routes": False})

    def test_magpie_config_dir_accepts_direct_and_parent_and_does_not_fallback(self):
        # Parent layout (backwards compatibility)
        env_parent = {**self.env, "MAGPIE_CONFIG_DIR": str(self.config)}
        res_parent = self.run_script("--dry-run", env=env_parent)
        self.assertEqual(res_parent.returncode, 0, res_parent.stderr)

        # Explicit empty MAGPIE_CONFIG_DIR must fail instead of reading ~/.config/magpie
        home_magpie = self.home / ".config" / "magpie"
        home_magpie.mkdir(parents=True)
        (home_magpie / "providers.json").write_text(json.dumps(PROVIDERS))
        empty_dir = self.root / "empty-magpie"
        empty_dir.mkdir()
        env_empty = {**self.env, "MAGPIE_CONFIG_DIR": str(empty_dir)}
        res_empty = self.run_script("--dry-run", env=env_empty)
        self.assertNotEqual(res_empty.returncode, 0)
        self.assertIn("未找到 magpie", res_empty.stderr)

    def test_interactive_confirmation_uses_dev_tty(self):
        returncode, output = self.run_script_tty("--apply")
        self.assertEqual(returncode, 0, output)
        self.assertIn("[y/N]", output)
        self.assertIn("将新建 3 个实例", output)
        self.assertEqual(
            {item["pool"] for item in self.state.keypools},
            {"openai", "team-relay", "team-relay-anthropic", "team-relay-gemini"},
        )

    def test_preflight_refusals_and_version_prog(self):
        ver = self.run_script("--version")
        self.assertEqual(ver.returncode, 0, ver.stderr)
        self.assertIn("magpie-migrate ", ver.stdout)

        self.state.version = "1.0.0"
        old = self.run_script("--dry-run")
        self.assertNotEqual(old.returncode, 0)
        self.assertIn("provider-std 1.0.1", old.stderr)
        self.assertEqual(self.state.writes, [])

        self.state.version = "1.0.4"
        self.state.provider_state = "pending_confirmation"
        pending = self.run_script("--dry-run")
        self.assertNotEqual(pending.returncode, 0)
        self.assertIn("权限确认", pending.stderr)
        self.assertEqual(self.state.writes, [])

        self.state.provider_state = "active"
        no_yes = self.run_script("--apply")
        self.assertNotEqual(no_yes.returncode, 0)
        self.assertIn("--yes", no_yes.stderr)
        self.assertEqual(self.state.writes, [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
