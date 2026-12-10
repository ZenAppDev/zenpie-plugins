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
            "keys": [
                {"name": "backup", "key": "sk-relay-backup", "weight": 2, "protocol": "chat"},
                {"name": "off", "key": "sk-relay-off", "off": True},
                {"name": "plan", "key": "sk-relay-plan", "plan": "coding"},
            ],
        },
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
            "headers": {"Authorization": "Bearer mcp-secret"},
        },
        {
            "name": "Query Docs",
            "transport": "http",
            "url": "https://query.example/mcp/path-secret?token=query-secret",
            "agents": ["codex"],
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
    "sk-glm-secret",
    "sk-azure-secret",
    "sk-query-secret",
    "do-not-import",
    "mcp-secret",
    "existing-secret",
    "sk-relay-backup",
    "sk-relay-off",
    "sk-relay-plan",
    "path-secret",
    "query-secret",
]


class FakeState:
    def __init__(self, settings=None, version="1.0.2"):
        self.settings = settings if settings is not None else {"notes": "keep me"}
        self.version = version
        self.hosts = ["existing.example"]
        self.keypools = []
        self.mcp_servers = [{"id": "existing", "url": "https://existing.example/mcp"}]
        self.writes = []
        self.refresh = None
        self.mcp_enabled = True
        self.refresh_response = {
            "providers": [
                {"plugin_id": "provider-std", "provider_id": "openai", "status": "ok", "models": [{"id": "gpt-1"}, {"id": "gpt-2"}]},
                {"plugin_id": "provider-std", "provider_id": "team-relay", "status": "ok", "models": []},
                {"plugin_id": "provider-std", "provider_id": "team-relay-anthropic", "status": "ok", "models": [{"id": "claude-1"}]},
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

    def reply(self, value):
        data = json.dumps(value).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        state = self.state
        routes = {
            "/api/v1/status": lambda: {},
            "/api/v1/plugins": lambda: [
                {"id": "provider-std", "version": state.version, "enabled": True},
            ],
            "/api/v1/plugins/provider-std/settings/default": lambda: state.settings,
            "/api/v1/plugins/provider-std/granted-hosts": lambda: state.hosts,
            "/api/v1/keypools": lambda: state.keypools,
            "/api/v1/mcp/servers": lambda: state.mcp_servers,
            "/api/v1/mcp/config": lambda: {"enabled": state.mcp_enabled},
        }
        if self.path not in routes:
            self.send_error(404)
            return
        self.reply(routes[self.path]())

    def do_PUT(self):
        body = self.body()
        self.state.writes.append(("PUT", self.path, body))
        if self.path == "/api/v1/plugins/provider-std/settings/default":
            self.state.settings = body
            self.reply(body)
        elif self.path == "/api/v1/plugins/provider-std/granted-hosts":
            self.state.hosts = body["hosts"]
            self.reply({"hosts": self.state.hosts})
        else:
            self.send_error(404)

    def do_POST(self):
        body = self.body()
        self.state.writes.append(("POST", self.path, body))
        match = re.fullmatch(r"/api/v1/keypools/provider-std/([^/]+)/keys", self.path)
        if match:
            self.state.add_key(match.group(1), body)
            self.reply({"id": 1})
        elif self.path == "/api/v1/mcp/servers":
            record = {
                "id": f"mcp-{len(self.state.mcp_servers) + 1}",
                "plugin_id": "mcp-hub",
                **body,
            }
            self.state.mcp_servers.append(record)
            self.reply(record)
        elif self.path == "/api/v1/providers/models/refresh":
            self.state.refresh = body
            self.reply(self.state.refresh_response)
        else:
            self.send_error(404)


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
            "MAGPIE_CONFIG_DIR": str(self.config),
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
        self.assertIn('"provider_keys_to_add": 4', dry.stdout)
        self.assertIn('"mcp_servers_to_add": 2', dry.stdout)
        self.assertEqual(self.state.writes, [])
        self.assert_no_secrets(dry)
        self.assertIn('"id": "team-relay"', dry.stdout)
        self.assertIn('"base_url": "https://relay.example/openai"', dry.stdout)
        self.assertIn('"pool": "team-relay"', dry.stdout)
        self.assertIn('"url": "https://query.example/mcp/***?token=***"', dry.stdout)
        self.assertIn('"agents": [', dry.stdout)
        self.assertIn('"codex"', dry.stdout)
        self.assertIn("URL 带查询参数并原样迁移", dry.stdout)
        for reason in ["仅支持 Streamable HTTP", "已停用", "没有分配给 ZenPie 支持的 Agent", "不是公网 HTTPS 或地址非法", "magpie 自带或 bridge 服务", "ZenPie 已有同一地址"]:
            self.assertIn(reason, dry.stdout)
        self.assertEqual(dry.stdout.count("SSE"), 1)
        self.assertEqual(dry.stdout.count("PlainNoAgents"), 2)

        applied = self.run_script("--apply", "--yes")
        self.assertEqual(applied.returncode, 0, applied.stderr)
        self.assert_no_secrets(applied)
        self.assertIn('"model_count": 0', applied.stdout)
        self.assertIn("team-relay 刷新出 0 个模型", applied.stdout)
        instances = self.state.settings["instances"]
        ids = {item["id"] for item in instances}
        self.assertEqual(ids, {"openai", "anthropic", "gemini", "team-relay", "team-relay-anthropic"})
        self.assertEqual(self.state.settings["notes"], "keep me")
        self.assertIn("relay.example", self.state.hosts)
        self.assertEqual(self.state.refresh, {"plugin_id": "provider-std", "sync_routes": False})
        self.assertNotIn("do-not-import", json.dumps(self.state.settings))

        pools = {item["pool"]: item["keys"] for item in self.state.keypools}
        self.assertEqual(set(pools), {"openai", "team-relay", "team-relay-anthropic"})
        self.assertEqual(pools["team-relay"][0]["secret"], "sk-relay-secret")
        self.assertEqual(pools["team-relay"][0]["weight"], 3)
        self.assertEqual(len(pools["team-relay"]), 2)
        self.assertEqual(pools["team-relay"][1]["secret"], "sk-relay-backup")
        self.assertEqual(pools["team-relay"][1]["weight"], 2)
        self.assertEqual(len(pools["team-relay-anthropic"]), 1)
        self.assertNotIn("sk-relay-off", json.dumps(self.state.keypools))
        self.assertNotIn("sk-relay-plan", json.dumps(self.state.keypools))
        added_mcp = next(item for item in self.state.mcp_servers if item["url"] == "https://mcp.example.com/docs")
        self.assertEqual(added_mcp["url"], "https://mcp.example.com/docs")
        self.assertEqual(added_mcp["auth_headers"][0]["secret"], "Bearer mcp-secret")
        self.assertFalse(added_mcp["auth_headers"][0]["bearer"])
        self.assertEqual(added_mcp["plugin_id"], "mcp-hub")

        before = list(self.state.writes)
        again = self.run_script("--apply", "--yes")
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertEqual(self.state.writes, before, "重复执行不应新增配置、Key 或 MCP")
        self.assert_no_secrets(again)

    def test_legacy_object_fields_are_preserved_and_key_file_works(self):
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
        custom = next(item for item in instances if item["id"] == "custom")
        self.assertEqual(custom["label"], "Corp GW")
        self.assertEqual(custom["protocol"], "openai")
        self.assertEqual(custom["note"], "keep")
        self.assertTrue(any(item["id"] == "team-relay" for item in instances))
        self.assertEqual({item["pool"] for item in self.state.keypools}, {"team-relay", "team-relay-anthropic"})

    def test_disabled_mcp_skips_only_mcp_and_keeps_provider_plan(self):
        self.state.mcp_enabled = False
        result = self.run_script("--dry-run")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("供应商继续迁移", result.stdout)
        self.assertIn('"provider_instances_to_add": 2', result.stdout)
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
        for reason in ["仅支持 Streamable HTTP", "已停用", "没有分配给 ZenPie 支持的 Agent", "不是公网 HTTPS 或地址非法", "magpie 自带或 bridge 服务"]:
            self.assertIn(reason, result.stdout)
        self.assertEqual(result.stdout.count("PlainNoAgents"), 2)

    def test_interrupted_run_resumes_keys_for_matching_instance_ids(self):
        self.state.settings = {"instances": [
            {"id": "openai", "label": "openai", "protocol": "openai", "base_url": "https://api.openai.com"},
            {"id": "anthropic", "label": "anthropic", "protocol": "anthropic", "base_url": "https://api.anthropic.com"},
            {"id": "gemini", "label": "gemini", "protocol": "gemini", "base_url": "https://generativelanguage.googleapis.com/v1beta/openai"},
            {"id": "team-relay", "label": "team-relay", "protocol": "openai", "base_url": "https://relay.example/openai"},
            {"id": "team-relay-anthropic", "label": "team-relay-anthropic", "protocol": "anthropic", "base_url": "https://relay.example"},
        ]}
        dry = self.run_script("--dry-run")
        self.assertEqual(dry.returncode, 0, dry.stderr)
        self.assertIn('"provider_instances_to_add": 0', dry.stdout)
        self.assertIn('"provider_keys_to_add": 4', dry.stdout)
        self.assertNotIn("自定义端点已存在", dry.stdout)

        applied = self.run_script("--apply", "--yes")
        self.assertEqual(applied.returncode, 0, applied.stderr)
        pools = {item["pool"]: item["keys"] for item in self.state.keypools}
        self.assertEqual(set(pools), {"openai", "team-relay", "team-relay-anthropic"})
        self.assertEqual(sum(len(keys) for keys in pools.values()), 4)

    def test_user_owned_endpoint_with_different_id_does_not_get_keys(self):
        self.state.settings = {"instances": [
            {"id": "user-relay", "label": "Mine", "protocol": "openai", "base_url": "https://relay.example/openai"},
        ]}
        dry = self.run_script("--dry-run")
        self.assertEqual(dry.returncode, 0, dry.stderr)
        self.assertIn("自定义端点已存在且 ID 不同", dry.stdout)
        self.assertIn('"provider_keys_to_add": 2', dry.stdout)
        self.assertNotIn('"pool": "user-relay"', dry.stdout)

    def test_interactive_confirmation_uses_dev_tty(self):
        returncode, output = self.run_script_tty("--apply")
        self.assertEqual(returncode, 0, output)
        self.assertIn("[y/N]", output)
        self.assertIn("将新建 2 个实例", output)
        self.assertEqual({item["pool"] for item in self.state.keypools}, {"openai", "team-relay", "team-relay-anthropic"})

    def test_old_provider_std_and_non_tty_apply_are_refused(self):
        self.state.version = "1.0.1"
        old = self.run_script("--dry-run")
        self.assertNotEqual(old.returncode, 0)
        self.assertIn("provider-std 1.0.2", old.stderr)
        self.assertEqual(self.state.writes, [])

        self.state.version = "1.0.2"
        no_yes = self.run_script("--apply")
        self.assertNotEqual(no_yes.returncode, 0)
        self.assertIn("--yes", no_yes.stderr)
        self.assertEqual(self.state.writes, [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
