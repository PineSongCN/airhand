#!/usr/bin/env bash
# 在本机 Apple Silicon 上打包 Airhand 的 macOS arm64 DMG。
# 用法：./build-mac-arm64.sh
# 可用 AIRHAND_SERVER / AIRHAND_SERVER_FP 覆盖默认的服务器地址与证书指纹。
# 更新源默认 PineSongCN/airhand（v2 分支的自动开发版发布在它的 Releases），可用 AIRHAND_UPDATE_REPO 覆盖。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT"

export AIRHAND_SERVER="${AIRHAND_SERVER:-rd.aie.10000.wiki:4433}"
export AIRHAND_UPDATE_REPO="${AIRHAND_UPDATE_REPO:-PineSongCN/airhand}"
export PATH="$HOME/.local/bin:$PATH"

for cmd in node npm npx python3 rustup rustc cargo git curl hdiutil productbuild; do
  command -v "$cmd" >/dev/null 2>&1 || { echo "[ERROR] 缺少命令: $cmd" >&2; exit 1; }
done

# 自签名证书签名：让 TCC 授权（屏幕录制/麦克风/辅助功能等）跨重编译持久。
# ad-hoc 签名（codesign -s -）的 designated requirement 钉在二进制 cdhash 上，
# 每次重编译哈希都变，macOS 视为新 app，授权全部失效。
# 自签名证书把 requirement 钉在 identifier + certificate leaf 上，跨构建恒定。
# 注意：tauri.macos.conf.json 的 signingIdentity 已硬编码为证书名；
#       若本机无此证书，Tauri 可能报错或回退 ad-hoc（取决于版本）。
CERT_NAME="Airhand Local Signing"
if security find-identity -v -p codesigning 2>/dev/null | grep -q "$CERT_NAME"; then
  echo "[INFO] 使用自签名证书签名: ${CERT_NAME}（TCC 授权可持久）"
else
  echo "[WARN] 未找到证书 '${CERT_NAME}'；tauri.macos.conf.json 指向该证书，构建可能失败或回退 ad-hoc"
  echo "[WARN] 建议先运行: scripts/macos-selfsign-cert.sh"
  echo "[WARN] 如需强制 ad-hoc 签名，请手动将 signingIdentity 改回 '-'"
fi

# Rust 需要 1.85+（项目使用 edition 2024）。
rust_minor="$(rustc -V | awk '{print $2}' | cut -d. -f2)"
if (( rust_minor < 85 )); then
  echo "[INFO] Rust 版本偏低，升级 stable"
  rustup update stable
fi

# Homebrew 在受限环境里可能装不了，优先用 pip 的用户目录。
if ! command -v cmake >/dev/null 2>&1 || ! command -v ninja >/dev/null 2>&1; then
  echo "[INFO] 安装 cmake / ninja 到用户目录"
  python3 -m pip install --user cmake ninja
fi

# Cargo 会改写 Cargo.lock，构建结束后还原（如果用户本来就有改动则不动）。
lock_clean=1
git diff --quiet -- client/src-tauri/Cargo.lock || lock_clean=0
tmp_dirs=()
cleanup() {
  if (( lock_clean )); then
    git restore -- client/src-tauri/Cargo.lock 2>/dev/null || true
  else
    echo "[WARN] client/src-tauri/Cargo.lock 原本就有改动，未自动还原" >&2
  fi
  for dir in "${tmp_dirs[@]}"; do
    rm -rf "$dir"
  done
}
trap cleanup EXIT

echo "[INFO] 安装前端依赖"
npm ci --no-audit --no-fund --prefix client

# GitHub 代理不通时，codeload 直连通常仍可用：把 airhand-dock v0.5.0
# 下载到本地，用临时 CARGO_HOME 里的 patch 替换 git 依赖，不改仓库文件。
# 版本必须与 client/src-tauri/Cargo.toml 里 airhand-dock 的 tag 保持一致。
DOCK_TAG="v0.5.0"
DOCK_DIR="${TMPDIR:-/tmp}/airhand-dock-${DOCK_TAG}"
if [[ ! -f "$DOCK_DIR/Cargo.toml" ]]; then
  echo "[INFO] 下载 airhand-dock ${DOCK_TAG} 源码"
  mkdir -p "$DOCK_DIR"
  curl --noproxy '*' -fsSL \
    "https://codeload.github.com/sqlpxc/airhand-dock/tar.gz/refs/tags/${DOCK_TAG}" \
    -o "$DOCK_DIR.tar.gz"
  tar -xzf "$DOCK_DIR.tar.gz" -C "$DOCK_DIR" --strip-components=1
fi

cargo_home="$(mktemp -d)"
tmp_dirs+=("$cargo_home")
mkdir -p "$cargo_home"
ln -sfn "${CARGO_HOME:-$HOME/.cargo}/registry" "$cargo_home/registry"
printf '[patch."https://github.com/sqlpxc/airhand-dock"]\nairhand-dock = { path = "%s/crates/airhand-dock" }\n' \
  "$DOCK_DIR" > "$cargo_home/config.toml"
export CARGO_HOME="$cargo_home"

VERSION="$(node -p 'require("./client/src-tauri/tauri.conf.json").version')"
DMG_DIR="client/src-tauri/target/aarch64-apple-darwin/release/bundle/dmg"
APP_DIR="client/src-tauri/target/aarch64-apple-darwin/release/bundle/macos"
DMG="$DMG_DIR/Airhand_${VERSION}_aarch64.dmg"

echo "[INFO] 构建 Tauri 应用（$VERSION, arm64）"
# 只让 Tauri 生成并签名 .app：它的 create-dmg 在本机要么 grep 正则报错，
# 要么 Finder AppleScript 超时（-1712），都只是 DMG 美化步骤，跳过即可。
rm -f "$DMG"
# 构建前清掉旧产物，防止编译失败时误用上次构建的 Airhand.app 打出假成功的 DMG。
rm -rf "$APP_DIR/Airhand.app"
set +e
( cd client && npx tauri build --bundles app --target aarch64-apple-darwin )
build_rc=$?
set -e

if (( build_rc != 0 )) || [[ ! -x "$APP_DIR/Airhand.app/Contents/MacOS/airhand" ]]; then
  echo "[ERROR] 编译失败（exit=${build_rc}），未生成 Airhand.app；不产出 DMG" >&2
  exit "${build_rc:-1}"
fi

# 先卸载可能残留的临时卷，避免反复运行后堆积。
for vol in /Volumes/dmg.*; do
  [[ -d "$vol" ]] && hdiutil detach "$vol" -force >/dev/null 2>&1 || true
done
src="$(mktemp -d)"
tmp_dirs+=("$src")
cp -a "$APP_DIR/Airhand.app" "$src/"
ln -s /Applications "$src/Applications"
echo "[INFO] 用 hdiutil 生成 DMG"
hdiutil create -srcfolder "$src" -volname Airhand -ov -format UDZO "$DMG"

# .pkg：productbuild 装出来的 app 不带 com.apple.quarantine（.pkg 本身不是从浏览器/AirDrop
# 下来的，写出去的文件没有隔离属性），用户双击安装即可用，不需要再跑 xattr。
# DMG 里的 app 是用户自己拖进"应用程序"的，下载来源的隔离属性会跟过去，才需要 xattr。
PKG="$DMG_DIR/Airhand_${VERSION}_aarch64.pkg"
rm -f "$PKG"
echo "[INFO] 用 productbuild 生成 .pkg"
productbuild --component "$APP_DIR/Airhand.app" --domain Library \
  --identifier app.airhand.client.pkg "$PKG"

mkdir -p dist
cp -f "$DMG" "dist/Airhand_${VERSION}_macos-arm64.dmg"
cp -f "$PKG" "dist/Airhand_${VERSION}_macos-arm64.pkg"
echo "[OK] 产物: $ROOT/dist/Airhand_${VERSION}_macos-arm64.dmg"
echo "[OK] 产物: $ROOT/dist/Airhand_${VERSION}_macos-arm64.pkg"
