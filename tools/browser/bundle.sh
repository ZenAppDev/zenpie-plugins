#!/usr/bin/env bash
# 在当前平台生成包含 Wasm、本机桥接程序和浏览器扩展的离线包。不会安装或启用任何插件。
set -euo pipefail
cd "$(dirname "$0")/../.."
root="$PWD"
export COPYFILE_DISABLE=1
case "$(uname -s)" in
  Darwin) system=macos ;;
  Linux) system=linux ;;
  *) echo "请在 macOS 或 Linux 上构建此压缩包。" >&2; exit 1 ;;
esac
name="ZenPie-Browser-$system-$(uname -m)"
out="${ZENPIE_BROWSER_OUT:-$root/dist}"
mkdir -p "$out"
out="$(cd "$out" && pwd)"
tmp=$(mktemp -d "$out/.browser.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
target="$tmp/$name"
mkdir -p "$target/plugin" "$tmp/archives"

cargo xtask build --only tools-browser
cargo xtask check --only tools-browser
cargo xtask pack --only tools-browser --out "$tmp/archives"
cargo build --locked --release -p zenpie-browser
cp "$tmp/archives"/tools-browser-*.zenpie-plugin* "$target/"
tar -xzf "$target"/tools-browser-*.zenpie-plugin -C "$target/plugin"
cp "$root"/tools/browser/{LICENSE,setup.cjs} "$target/"
sed -e 's#(plugin.toml)#(plugin/plugin.toml)#g' "$root/tools/browser/README.md" > "$target/README.md"
# 浏览器可能把元数据写回解压目录。单独提供一份扩展，保证 ZenPie 校验的插件文件不变。
cp -R "$target/plugin/assets/extension" "$target/extension"
cp "${CARGO_TARGET_DIR:-target}/release/zenpie-browser" "$target/"
if [[ "$system" == macos ]]; then
  cat > "$target/Start.command" <<'SH'
#!/bin/bash
set -e
cd "$(dirname "$0")"
exec ./zenpie-browser "$@"
SH
  cat > "$target/Install.command" <<'SH'
#!/bin/bash
set -eu
cd "$(dirname "$0")"
echo "ZenPie Browser · 本机安装"
echo "需要 ZenPie 本机网关 0.2.4 或更新版本，安装前请核对版本。"
if ! command -v node >/dev/null || ! node -e 'process.exit(Number(process.versions.node.split(".")[0]) >= 22 ? 0 : 1)'; then
  echo "安装助手需要 Node.js 22 或更新版本，手动安装方法见 README.md。"
  exit 1
fi
shasum -a 256 -c SHA256SUMS >/dev/null
echo "校验通过。将安装 tools-browser 和本机桥接程序。只需安装桥接程序时请使用 Install-Bridge.command。"
read -r -p "按回车开始，或按 Ctrl+C 取消。" _
node setup.cjs install
echo "网关重启后，请确认 mcp-hub 已启用，再回到这里继续。"
echo "获授权的 Agent 可以操作浏览器中已登录的网页。"
read -r -p "请输入可信的 Agent ID（例如 codex），留空只安装不授权。 " agent
if [[ -z "$agent" ]]; then
  echo "已保留原授权设置。需要配对和授权时，请重新运行 Install.command，或按 README.md 手动配置。"
  exit 0
fi
echo "管理密钥仅用于本次本机配置。请勿在这里填入浏览器配对码。"
read -rs -p "ZenPie 管理密钥（输入隐藏） " secret
echo
ZENPIE_ADMIN_KEY="$secret" node setup.cjs configure --enable --agent "$agent" "$@"
unset secret
echo "下一步请双击 Start.command，在 Chrome 打开 chrome://extensions，或在 Edge 打开 edge://extensions。开启开发者模式，加载本目录的 extension 文件夹。"
echo "请在扩展内粘贴以下配对码，勿分享或截屏。"
./zenpie-browser --pair
SH
  cat > "$target/Install-Bridge.command" <<'SH'
#!/bin/bash
set -eu
cd "$(dirname "$0")"
shasum -a 256 -c SHA256SUMS >/dev/null
echo "仅安装本机桥接程序，保留现有插件和授权设置。"
read -r -p "按回车开始，或按 Ctrl+C 取消。" _
node setup.cjs install-bridge
SH
  chmod +x "$target/Start.command" "$target/Install.command" "$target/Install-Bridge.command"
fi
(
  cd "$target"
  find . -type f ! -name SHA256SUMS -print | LC_ALL=C sort | while IFS= read -r item; do
    shasum -a 256 "$item"
  done > SHA256SUMS
  shasum -a 256 -c SHA256SUMS >/dev/null
  cd "$tmp"
  zip -q -X -r "$name.zip" "$name"
  shasum -a 256 "$name.zip" > "$name.zip.sha256"
)
if [[ -e "$out/$name" ]]; then
  # 保留之前的解压目录以便核对。
  backup="$out/$name.previous-$(date +%Y%m%d-%H%M%S)"
  mv "$out/$name" "$backup"
  echo "之前的目录保存在 $backup"
fi
mv "$target" "$tmp/$name.zip" "$tmp/$name.zip.sha256" "$out/"
echo "构建完成 $out/$name.zip"
