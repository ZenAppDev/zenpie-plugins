#!/bin/sh
# One-time magpie → ZenPie migration. Defaults to dry-run; pass --apply to write.
set -eu
umask 077

if ! command -v python3 >/dev/null 2>&1; then
  echo "错误：需要 python3（仅使用标准库，不需要 pip）" >&2
  exit 1
fi

exec python3 - "$@" <<'PY'
import argparse
import copy
import hashlib
import ipaddress
import json
import os
import re
import stat
import sys
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

VERSION = "0.1.0"
PROVIDER_STD = "provider-std"
BUILTIN_INSTANCES = [
    {"id": "openai", "label": "openai", "protocol": "openai", "base_url": "https://api.openai.com"},
    {"id": "anthropic", "label": "anthropic", "protocol": "anthropic", "base_url": "https://api.anthropic.com"},
    {"id": "gemini", "label": "gemini", "protocol": "gemini", "base_url": "https://generativelanguage.googleapis.com/v1beta/openai"},
]
BUILTIN_IDS = {item["id"] for item in BUILTIN_INSTANCES}
BUILTIN_HOSTS = {"api.openai.com", "api.anthropic.com", "generativelanguage.googleapis.com"}
KNOWN_AGENTS = {"claude", "codex", "dsh", "opencode", "pi", "zed"}
SECRETS = set()


class MigrationError(Exception):
    pass


def register_secret(value):
    if value:
        SECRETS.add(value)
    return value


def redact(text):
    for secret in sorted(SECRETS, key=len, reverse=True):
        text = text.replace(secret, "***")
    return text


def fail(message):
    raise MigrationError(redact(message))


def clean_label(value, fallback=""):
    value = re.sub(r"[\x00-\x1f\x7f\u200b-\u200f\u202a-\u202e\u2060-\u206f]", "", str(value or "")).strip()
    return value[:120] or fallback


def url_host(raw):
    try:
        host = urllib.parse.urlsplit(raw.strip()).hostname
        if not host:
            return None
        try:
            return host.encode("idna").decode("ascii").lower()
        except UnicodeError:
            return host.lower()
    except ValueError:
        return None


def canonical_url(raw):
    raw = raw.strip()
    try:
        parts = urllib.parse.urlsplit(raw)
        host = parts.hostname
        if not host:
            return raw.lower()
        try:
            host = host.encode("idna").decode("ascii").lower()
        except UnicodeError:
            host = host.lower()
        port = parts.port
        default = (parts.scheme.lower() == "https" and port == 443) or (parts.scheme.lower() == "http" and port == 80)
        netloc = f"[{host}]" if ":" in host else host
        if port and not default:
            netloc += f":{port}"
        return urllib.parse.urlunsplit((parts.scheme.lower(), netloc, parts.path.rstrip("/"), parts.query, ""))
    except ValueError:
        return raw.lower()


def has_userinfo(raw):
    try:
        parts = urllib.parse.urlsplit(raw.strip())
        return parts.username is not None or parts.password is not None
    except ValueError:
        return True


def is_loopback(host):
    if host == "localhost" or host.endswith(".localhost"):
        return True
    try:
        return ipaddress.ip_address(host).is_loopback or ipaddress.ip_address(host).is_unspecified
    except ValueError:
        return False


def provider_url_importable(raw):
    try:
        parts = urllib.parse.urlsplit(raw.strip())
        if parts.scheme not in {"http", "https"} or not parts.hostname:
            return False
        if parts.query or parts.fragment or has_userinfo(raw):
            return False
        return not is_loopback(url_host(raw))
    except ValueError:
        return False


def mcp_url_importable(raw):
    if len(raw) > 2048 or any(ch in raw for ch in "{}#"):
        return False
    try:
        parts = urllib.parse.urlsplit(raw.strip())
        if parts.scheme != "https" or not parts.hostname or has_userinfo(raw):
            return False
        host = url_host(raw)
        if is_loopback(host):
            return False
        try:
            return ipaddress.ip_address(host).is_global
        except ValueError:
            return True
    except ValueError:
        return False


def strip_suffix_ci(text, suffix):
    return text[:-len(suffix)] if text.lower().endswith(suffix.lower()) else None


def std_endpoint(field, raw):
    base = raw.strip().rstrip("/")
    if not base:
        return None
    if field in {"chat", "responses"} and not (
        strip_suffix_ci(base, "/v1") is not None
        or strip_suffix_ci(base, "/v1beta/openai") is not None
    ):
        return None
    if field in {"chat", "responses"}:
        if base.lower().endswith("/v1beta/openai"):
            return "gemini", base
        return "openai", strip_suffix_ci(base, "/v1") or base
    if field == "anthropic":
        return "anthropic", strip_suffix_ci(base, "/v1/messages") or strip_suffix_ci(base, "/v1") or base
    root = strip_suffix_ci(base, "/v1beta/openai") or strip_suffix_ci(base, "/v1beta") or strip_suffix_ci(base, "/v1") or base
    return "gemini", root + "/v1beta/openai"


def slugify(raw):
    out = []
    pending = False
    for ch in str(raw).strip():
        low = ch.lower()
        if low.isascii() and low.isalnum():
            if pending and out:
                out.append("-")
            out.append(low)
            pending = False
        elif low == "_" and out and out[-1] not in {"-", "_"}:
            out.append("_")
            pending = False
        else:
            pending = True
    return "".join(out).strip("-_")


def provider_label(provider):
    return str(provider.get("name") or provider.get("id") or "provider")


def provider_instances(provider):
    raw_id = str(provider.get("id") or "").strip()
    if not raw_id:
        return []
    base_id = slugify(raw_id) or slugify(provider.get("name")) or "provider"
    suffixes = {"chat": "", "responses": "-responses", "anthropic": "-anthropic", "gemini": "-gemini"}
    out = []
    for field in ("chat", "responses", "anthropic", "gemini"):
        mapped = std_endpoint(field, str(provider.get(field) or ""))
        if not mapped:
            continue
        kind, base_url = mapped
        if any(item["kind"] == kind and item["base_url"] == base_url for item in out):
            continue
        out.append({
            "id": base_id if not out else base_id + suffixes[field],
            "kind": kind,
            "base_url": base_url,
            "source": provider,
        })
    return out


def unsupported_openai_paths(provider):
    return [name for name in ("chat", "responses") if str(provider.get(name) or "").strip() and std_endpoint(name, str(provider.get(name))) is None]


def azure_provider(provider):
    if provider.get("preset") == "azure":
        return True
    suffixes = (".openai.azure.com", ".cognitiveservices.azure.com", ".services.ai.azure.com")
    return any((url_host(str(provider.get(name) or "")) or "").endswith(suffixes) for name in ("chat", "responses"))


def map_providers(document, notes):
    out = []
    for provider in document.get("providers", []):
        if not isinstance(provider, dict):
            continue
        unsupported = unsupported_openai_paths(provider)
        instances = provider_instances(provider)
        if not instances and not unsupported:
            continue
        if provider.get("off") or provider.get("hidden"):
            continue
        if azure_provider(provider):
            notes.append(f"跳过 {provider_label(provider)}：Azure api-key 鉴权不受 provider-std 支持")
            continue
        for endpoint in unsupported:
            notes.append(f"跳过 {provider_label(provider)}（{endpoint}）：非 /v1 地址会多拼一个 /v1")
        bearer_only = str(provider.get("authHeader") or "").lower() == "bearer"
        for instance in instances:
            if bearer_only and instance["kind"] == "anthropic":
                notes.append(f"跳过 {instance['id']}：Bearer-only Anthropic 鉴权不受支持")
            elif provider_url_importable(instance["base_url"]):
                out.append(instance)
            else:
                notes.append(f"跳过 {instance['id']}：地址非法、含查询参数/片段或指向回环地址")
    return out


def protocol_kind(protocol):
    return {"chat": "openai", "responses": "openai", "anthropic": "anthropic", "gemini": "gemini"}.get(str(protocol or "").lower())


def key_entry(secret, label_base, weight):
    fingerprint = hashlib.sha256(secret.encode()).hexdigest()[:12]
    label = re.sub(r"\s+", " ", str(label_base or "magpie")).strip()[:80] or "magpie"
    try:
        weight = max(1, int(weight or 1))
    except (TypeError, ValueError):
        weight = 1
    return {
        "fingerprint": fingerprint,
        "label": f"magpie:{label}:{fingerprint}",
        "secret": register_secret(secret),
        "weight": weight,
        "priority": 0,
    }


def provider_keys(provider, kind):
    out = []
    candidates = [({
        "key": provider.get("key"),
        "name": provider.get("keyName") or provider_label(provider),
        "protocol": provider.get("keyProtocol"),
        "weight": provider.get("keyWeight"),
        "plan": provider.get("keyPlan"),
    })]
    candidates.extend(provider.get("keys") or [])
    for item in candidates:
        if not isinstance(item, dict):
            continue
        secret = str(item.get("key") or "")
        if not secret or item.get("off") or item.get("offUntil") or item.get("plan"):
            continue
        protocol = protocol_kind(item.get("protocol"))
        if protocol and protocol != kind:
            continue
        out.append(key_entry(secret, item.get("name") or provider_label(provider), item.get("weight")))
    return out


def normalize_instances(settings):
    raw = settings.get("instances")
    if isinstance(raw, dict) and raw:
        out = []
        for id_, value in raw.items():
            value = value if isinstance(value, dict) else {}
            kind = value.get("kind") or value.get("protocol") or "openai"
            out.append({
                **value,
                "id": id_,
                "label": value.get("label") or id_,
                "protocol": kind,
                "base_url": value.get("base_url") or next(item["base_url"] for item in BUILTIN_INSTANCES if item["protocol"] == kind),
            })
        return out
    if isinstance(raw, list) and raw:
        out = []
        for value in raw:
            if not isinstance(value, dict) or not value.get("id"):
                continue
            kind = value.get("protocol") or value.get("kind") or "openai"
            out.append({
                **value,
                "protocol": kind,
                "base_url": value.get("base_url") or next(item["base_url"] for item in BUILTIN_INSTANCES if item["protocol"] == kind),
            })
        return out
    return copy.deepcopy(BUILTIN_INSTANCES)


def free_id(base, taken, max_len=None):
    if (max_len is None or len(base) <= max_len) and base not in taken:
        return base
    for number in range(2, 1000000):
        suffix = f"-{number}"
        candidate = base[:max_len - len(suffix)] + suffix if max_len else base + suffix
        if candidate not in taken:
            return candidate
    fail("无法分配唯一 ID")


def key_fingerprints(keypools):
    fingerprints = {}
    for pool in keypools:
        if pool.get("plugin") == PROVIDER_STD:
            fingerprints[pool.get("pool")] = {
                str(key.get("label", "")).rsplit(":", 1)[-1]
                for key in pool.get("keys", [])
                if ":" in str(key.get("label", ""))
            }
    return fingerprints

def redacted_url(url, redact_path=True):
    parts = urllib.parse.urlsplit(url)
    query = "&".join(f"{key}=***" for key, _ in urllib.parse.parse_qsl(parts.query, keep_blank_values=True))
    path = parts.path
    if redact_path:
        first = next((segment for segment in path.split("/") if segment), None)
        path = f"/{first}/***" if first else ""
    return urllib.parse.urlunsplit((parts.scheme, parts.netloc, path, query, ""))


def map_mcp(library, mcp_servers, notes):
    existing_urls = {canonical_url(item.get("url", "")) for item in mcp_servers}
    adds = []
    skipped = {}
    for server in library.get("mcp", []):
        name = clean_label(server.get("name") if isinstance(server, dict) else "", "未命名")

        def skip(reason):
            skipped.setdefault(reason, []).append(name)

        if not isinstance(server, dict):
            skip("配置不是对象")
            continue
        reasons = []
        if server.get("plugin") or server.get("bridge"):
            reasons.append("magpie 自带或 bridge 服务")
        if server.get("transport") != "http":
            reasons.append("仅支持 Streamable HTTP")
        if server.get("hidden"):
            reasons.append("已停用")
        url = str(server.get("url") or "").strip()
        if server.get("transport") == "http" and not mcp_url_importable(url):
            reasons.append("不是公网 HTTPS 或地址非法")
        agents = [agent for agent in sorted(KNOWN_AGENTS) if agent in (server.get("agents") or [])]
        if not agents:
            reasons.append("没有分配给 ZenPie 支持的 Agent")
        if canonical_url(url) in existing_urls:
            reasons.append("ZenPie 已有同一地址")
        if reasons:
            for reason in reasons:
                skip(reason)
            continue
        existing_urls.add(canonical_url(url))
        headers = []
        for header, value in (server.get("headers") or {}).items():
            value = str(value)
            if value:
                headers.append({"name": str(header), "bearer": False, "secret": register_secret(value), "label": f"magpie {header}"})
        adds.append({
            "plugin_id": "mcp-hub",
            "label": clean_label(server.get("name"), url_host(url) or "MCP server"),
            "url": url,
            "agents": agents,
            "auth_headers": headers,
        })
        if server.get("accounts"):
            notes.append(f"跳过 {name} 的额外 MCP 账号：仅迁移当前 headers")
        if "?" in url:
            notes.append(f"MCP 服务 {name} 的 URL 带查询参数并原样迁移；若含 Token，请导入后改用鉴权头")
    for reason, names in skipped.items():
        notes.append(f"跳过 {len(names)} 个 MCP 服务（{reason}）：{'、'.join(names)}")
    return adds


def build_plan(api, settings, hosts, keypools, mcp_servers, providers, library, notes):
    merged = normalize_instances(settings)
    taken = {item["id"].lower() for item in merged}
    claimed = set()
    additions = []
    key_pools = []
    fingerprints = key_fingerprints(keypools)
    for target in map_providers(providers, notes):
        endpoint = (target["kind"], canonical_url(target["base_url"]))
        if endpoint in claimed:
            continue
        claimed.add(endpoint)
        existing = next((item for item in merged if item.get("protocol") == endpoint[0] and canonical_url(item.get("base_url", "")) == endpoint[1]), None)
        if existing:
            resumable = existing["id"] in BUILTIN_IDS or existing["id"] == target["id"] or existing.get("source", {}).get("kind") == "magpie-migration"
            if not resumable:
                notes.append(f"跳过 {target['id']}：自定义端点已存在且 ID 不同，不合并其密钥")
                continue
            pool_id = existing["id"]
        else:
            pool_id = free_id(target["id"], taken)
            taken.add(pool_id.lower())
            entry = {"id": pool_id, "label": pool_id, "protocol": target["kind"], "base_url": target["base_url"], "source": {"kind": "magpie-migration"}}
            merged.append(entry)
            additions.append(entry)
        keys = [key for key in provider_keys(target["source"], target["kind"]) if key["fingerprint"] not in fingerprints.get(pool_id, set())]
        if keys:
            key_pools.append({"pool": pool_id, "keys": keys})

    new_hosts = set()
    if additions:
        for item in additions:
            host = url_host(item["base_url"])
            if host and host not in BUILTIN_HOSTS:
                new_hosts.add(host)
        settings = {**settings, "instances": merged}
    else:
        settings = None

    mcp_adds = map_mcp(library, mcp_servers, notes)

    return {
        "settings": settings,
        "instance_additions": additions,
        "new_hosts": sorted(new_hosts),
        "key_pools": key_pools,
        "mcp_adds": mcp_adds,
    }


def plan_summary(plan, notes):
    return {
        "provider_instances_to_add": len(plan["instance_additions"]),
        "provider_instances": [
            {"id": item["id"], "protocol": item["protocol"], "base_url": item["base_url"]}
            for item in plan["instance_additions"]
        ],
        "provider_keys_to_add": sum(len(pool["keys"]) for pool in plan["key_pools"]),
        "key_pools": [
            {"pool": pool["pool"], "keys_to_add": len(pool["keys"])}
            for pool in plan["key_pools"]
        ],
        "mcp_servers_to_add": len(plan["mcp_adds"]),
        "mcp_servers": [
            {
                "label": item["label"],
                "url": redacted_url(item["url"]),
                "agents": item["agents"],
                "auth_headers_to_add": len(item["auth_headers"]),
            }
            for item in plan["mcp_adds"]
        ],
        "hosts_to_add": plan["new_hosts"],
        "notes": notes,
    }


class AdminApi:
    def __init__(self, base, key, allow_remote=False):
        self.base = base.rstrip("/")
        self.key = register_secret(key)
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        parts = urllib.parse.urlsplit(self.base)
        if parts.scheme not in {"http", "https"} or not parts.hostname:
            fail("ZENPIE_ADMIN_URL 必须是 http(s) 地址")
        if not allow_remote and parts.hostname not in {"127.0.0.1", "::1", "localhost"}:
            fail("为保护密钥，默认只允许本机管理 API；远程场景请用 SSH 隧道，或显式传 --allow-remote-admin")

    def call(self, method, path, body=None):
        data = None if body is None else json.dumps(body, ensure_ascii=False).encode()
        request = urllib.request.Request(
            self.base + path,
            data=data,
            method=method,
            headers={"X-Zenpie-Admin-Key": self.key, "Content-Type": "application/json"},
        )
        try:
            with self.opener.open(request, timeout=60) as response:
                raw = response.read()
                return json.loads(raw) if raw else None
        except urllib.error.HTTPError as error:
            try:
                message = json.loads(error.read().decode()).get("message", "请求失败")
            except Exception:
                message = "请求失败"
            fail(f"{method} {path} 返回 HTTP {error.code}：{message}")
        except urllib.error.URLError as error:
            fail(f"无法连接 ZenPie 管理 API：{error.reason}")
        except json.JSONDecodeError:
            fail(f"{method} {path} 返回了非 JSON 内容")


def load_admin_key():
    key = os.environ.get("ZENPIE_ADMIN_KEY")
    if key:
        return register_secret(key)
    home = Path(os.environ.get("ZENPIE_HOME") or Path.home() / ".zenpie")
    path = home / "data" / "desktop-admin.key"
    if not path.is_file():
        fail("未找到管理凭据：请先启动一次 ZenPie Desktop，或设置 ZENPIE_ADMIN_KEY")
    if os.name == "posix" and path.stat().st_mode & 0o077:
        fail("desktop-admin.key 权限过宽，请先执行 chmod 600")
    try:
        return register_secret(json.loads(path.read_text())["secret"])
    except (OSError, ValueError, KeyError):
        fail("无法读取 desktop-admin.key，请改用 ZENPIE_ADMIN_KEY")


def load_magpie(name):
    home = Path.home()
    config = Path(os.environ.get("MAGPIE_CONFIG_DIR") or os.environ.get("XDG_CONFIG_HOME") or home / ".config")
    candidates = []
    for candidate in (config / "magpie" / name, home / ".config" / "magpie" / name):
        if candidate not in candidates:
            candidates.append(candidate)
    for path in candidates:
        if path.is_file():
            try:
                return json.loads(path.read_text(encoding="utf-8-sig"))
            except (OSError, ValueError):
                fail(f"无法解析 {path}")
    return None


def apply_plan(api, plan, refresh=True):
    if plan["settings"] is not None:
        api.call("PUT", f"/api/v1/plugins/{PROVIDER_STD}/settings/default", plan["settings"])
    if plan["new_hosts"]:
        hosts = set(api.call("GET", f"/api/v1/plugins/{PROVIDER_STD}/granted-hosts") or [])
        hosts.update(plan["new_hosts"])
        api.call("PUT", f"/api/v1/plugins/{PROVIDER_STD}/granted-hosts", {"hosts": sorted(hosts)})
    keys_added = 0
    for pool in plan["key_pools"]:
        for key in pool["keys"]:
            api.call("POST", f"/api/v1/keypools/{PROVIDER_STD}/{pool['pool']}/keys", {name: value for name, value in key.items() if name != "fingerprint"})
            keys_added += 1
    for server in plan["mcp_adds"]:
        api.call("POST", "/api/v1/mcp/servers", server)
    model_refresh = []
    if refresh and (plan["instance_additions"] or keys_added):
        response = api.call("POST", "/api/v1/providers/models/refresh", {"plugin_id": PROVIDER_STD, "sync_routes": False}) or {}
        for entry in response.get("providers", []):
            if entry.get("plugin_id") != PROVIDER_STD:
                continue
            item = {
                "provider_id": entry.get("provider_id"),
                "status": entry.get("status"),
                "model_count": len(entry.get("models", [])),
            }
            if entry.get("error"):
                item["error"] = redact(str(entry["error"]))
            model_refresh.append(item)
    return {
        "provider_instances_added": len(plan["instance_additions"]),
        "provider_keys_added": keys_added,
        "mcp_servers_added": len(plan["mcp_adds"]),
        "model_refresh": model_refresh,
        "warnings": [
            f"{item['provider_id']} 刷新出 0 个模型，请检查地址和密钥"
            for item in model_refresh
            if item["model_count"] == 0
        ],
    }


def version_tuple(value):
    return tuple(int(part) for part in re.findall(r"\d+", str(value))[:3])


def main():
    parser = argparse.ArgumentParser(description="把 magpie 的供应商、API Key 和远程 MCP 迁移到本机 ZenPie")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--dry-run", action="store_true", help="只预览，不写入（默认）")
    mode.add_argument("--apply", action="store_true", help="执行迁移")
    parser.add_argument("--yes", action="store_true", help="跳过执行确认")
    parser.add_argument("--no-refresh", action="store_true", help="不刷新供应商模型列表")
    parser.add_argument("--skip-mcp", action="store_true", help="跳过全部 MCP 服务，仅迁移供应商")
    parser.add_argument("--allow-remote-admin", action="store_true", help="允许连接非回环管理地址（谨慎使用）")
    parser.add_argument("--version", action="version", version=f"%(prog)s {VERSION}")
    args = parser.parse_args()

    api = AdminApi(os.environ.get("ZENPIE_ADMIN_URL") or "http://127.0.0.1:3626", load_admin_key(), args.allow_remote_admin)
    api.call("GET", "/api/v1/status")
    plugins = api.call("GET", "/api/v1/plugins") or []
    provider_std = next((item for item in plugins if item.get("id") == PROVIDER_STD), None)
    if not provider_std:
        fail("未安装 provider-std")
    if version_tuple(provider_std.get("version")) < (1, 0, 2):
        fail("需要 provider-std 1.0.2 或更新版本")
    if not provider_std.get("enabled"):
        fail("provider-std 当前未启用，请先在 ZenPie 中启用")

    providers = load_magpie("providers.json")
    library = load_magpie("library.json")
    if providers is None and library is None:
        fail("未找到 magpie 的 providers.json 或 library.json")
    providers = providers or {}
    library = library or {}
    notes = []
    plan = build_plan(
        api,
        api.call("GET", f"/api/v1/plugins/{PROVIDER_STD}/settings/default") or {},
        api.call("GET", f"/api/v1/plugins/{PROVIDER_STD}/granted-hosts") or [],
        api.call("GET", "/api/v1/keypools") or [],
        [] if args.skip_mcp else (api.call("GET", "/api/v1/mcp/servers") or []),
        providers,
        library,
        notes,
    )
    if args.skip_mcp:
        if plan["mcp_adds"]:
            notes.append(f"已按 --skip-mcp 跳过 {len(plan['mcp_adds'])} 个 MCP 服务")
        plan["mcp_adds"] = []
    elif plan["mcp_adds"]:
        mcp_config = api.call("GET", "/api/v1/mcp/config") or {}
        external_mcp = any(
            item.get("state") == "active" and any(slot.get("slot") == "mcp" for slot in item.get("slots", []))
            for item in plugins
        )
        if external_mcp:
            notes.append(f"外部 MCP 总控正在接管，已跳过 {len(plan['mcp_adds'])} 个 MCP 服务；供应商继续迁移")
            plan["mcp_adds"] = []
        elif not mcp_config.get("enabled", True):
            notes.append(f"内置 MCP 中枢未启用，已跳过 {len(plan['mcp_adds'])} 个 MCP 服务；供应商继续迁移。可启用后重跑，或用 --skip-mcp 明确跳过")
            plan["mcp_adds"] = []
    summary = plan_summary(plan, notes)
    if not args.apply:
        print("Dry-run（未写入）。将执行：")
        print(json.dumps(summary, ensure_ascii=False, indent=2))
        print("确认无误后，加 --apply 执行；非交互场景还需 --yes。")
        return 0
    if not args.yes:
        prompt = (
            f"将新建 {summary['provider_instances_to_add']} 个实例、迁移 "
            f"{summary['provider_keys_to_add']} 个 API Key 和 {summary['mcp_servers_to_add']} 个 MCP 服务，确认？[y/N] "
        )
        try:
            with open("/dev/tty", "w") as tty:
                tty.write(prompt)
                tty.flush()
            with open("/dev/tty", "r") as tty:
                answer = tty.readline()
        except OSError:
            fail("非交互执行必须显式传 --yes")
        if answer.strip().lower() not in {"y", "yes"}:
            print("已取消")
            return 0
    result = apply_plan(api, plan, not args.no_refresh)
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0


try:
    sys.exit(main())
except MigrationError as error:
    print(f"错误：{redact(str(error))}", file=sys.stderr)
    sys.exit(1)
except KeyboardInterrupt:
    sys.exit(130)
except Exception as error:
    print(f"错误：迁移失败（{type(error).__name__}），未打印可能含密钥的详细信息", file=sys.stderr)
    sys.exit(1)
PY
