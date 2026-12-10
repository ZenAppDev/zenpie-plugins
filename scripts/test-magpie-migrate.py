#!/usr/bin/env python3
"""Integration tests for scripts/magpie-migrate.sh using a fake local admin API."""

import http.server
import json
import os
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
            "chat": "https://relay.example/v1",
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
            "name": "Existing",
            "transport": "http",
            "url": "https://existing.example/mcp",
            "agents": ["claude"],
            "headers": {"Authorization": "Bearer existing-secret"},
        },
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
            self.reply({"providers": [], "routes_added": []})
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
        )

    def assert_no_secrets(self, result):
        output = result.stdout + result.stderr
        for secret in ALL_SECRETS:
            self.assertNotIn(secret, output)

    def test_dry_run_makes_no_writes_and_apply_is_idempotent(self):
        dry = self.run_script("--dry-run")
        self.assertEqual(dry.returncode, 0, dry.stderr)
        self.assertIn('"provider_keys_to_add": 4', dry.stdout)
        self.assertIn('"mcp_servers_to_add": 1', dry.stdout)
        self.assertEqual(self.state.writes, [])
        self.assert_no_secrets(dry)

        applied = self.run_script("--apply", "--yes")
        self.assertEqual(applied.returncode, 0, applied.stderr)
        self.assert_no_secrets(applied)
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
        added_mcp = self.state.mcp_servers[-1]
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

    def test_disabled_mcp_is_rejected_before_any_write(self):
        self.state.mcp_enabled = False
        result = self.run_script("--dry-run")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("内置 MCP 中枢未启用", result.stderr)
        self.assertEqual(self.state.writes, [])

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
