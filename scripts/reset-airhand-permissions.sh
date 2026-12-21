#!/usr/bin/env bash
# 一键重置 Airhand 的 macOS 隐私授权（屏幕与系统录音 / 辅助功能）。
#
# 背景：Airhand 使用 ad-hoc 签名，每次重新构建后 cdhash 都会变化。
# macOS TCC 按 cdhash 绑定授权，导致「系统设置里开关是开的，但仍弹授权框」。
# 本脚本清除旧授权、退出并重启 App，重新触发授权，最后自动校验绑定哈希。
#
# 注意：macOS 不允许命令行静默授予 TCC 权限，弹窗里的「允许」必须手动点击。
# 用法：./scripts/reset-airhand-permissions.sh（仓库根执行）
set -euo pipefail

BUNDLE_ID="app.airhand.client"
APP_PATH="/Applications/Airhand.app"
TCC_DB="/Library/Application Support/com.apple.TCC/TCC.db"
MAX_WAIT=90

log() { printf '[%s] %s\n' "$1" "$2"; }

current_hash() {
  codesign -dvvv "$APP_PATH" 2>&1 | awk -F= '/^CDHash=/{print tolower($2); exit}'
}

# TCC 的 csreq 是 40 字节 requirement blob，最后 20 字节即绑定的 cdhash。
bound_hash() {
  sqlite3 "$TCC_DB" \
    "SELECT lower(hex(substr(csreq,21,20))) FROM access WHERE service='$1' AND client='$BUNDLE_ID' AND auth_value=2;" \
    2>/dev/null || true
}

[[ "$(uname -s)" == "Darwin" ]] || { log ERROR "仅支持 macOS"; exit 1; }
[[ -d "$APP_PATH" ]] || { log ERROR "未找到 $APP_PATH，请先安装 App"; exit 1; }
command -v tccutil >/dev/null 2>&1 || { log ERROR "tccutil 不可用"; exit 1; }
command -v sqlite3 >/dev/null 2>&1 || { log ERROR "sqlite3 不可用"; exit 1; }

CURRENT="$(current_hash)"
[[ -n "$CURRENT" ]] || { log ERROR "无法读取 $APP_PATH 的签名哈希"; exit 1; }
log INFO "当前 App cdhash: $CURRENT"

log INFO "退出 Airhand..."
osascript -e 'tell application "Airhand" to quit' >/dev/null 2>&1 || true
pkill -x airhand 2>/dev/null || true
sleep 1

log INFO "清除历史授权（屏幕与系统录音 / 辅助功能）..."
tccutil reset ScreenCapture "$BUNDLE_ID"
tccutil reset Accessibility "$BUNDLE_ID"

log INFO "重新启动 Airhand..."
open -a "$APP_PATH"

cat <<EOF

[ACTION] 请在弹出的系统对话框里点「允许」：
  · 屏幕与系统录音 → 允许
  · 辅助功能 → 若未自动弹出，请到 系统设置 → 隐私与安全性 → 辅助功能 手动打开
  正在等待授权生效（最长 ${MAX_WAIT} 秒）...

EOF

elapsed=0
screen=""
while (( elapsed < MAX_WAIT )); do
  screen="$(bound_hash kTCCServiceScreenCapture)"
  [[ "$screen" == "$CURRENT" ]] && break
  sleep 2
  elapsed=$((elapsed + 2))
done

if [[ "$screen" == "$CURRENT" ]]; then
  log OK "屏幕与系统录音授权已生效，签名绑定匹配"
else
  log WARN "屏幕与系统录音授权未生效（当前: ${screen:-无}），请确认是否点了「允许」"
fi

acc="$(bound_hash kTCCServiceAccessibility)"
if [[ "$acc" == "$CURRENT" ]]; then
  log OK "辅助功能授权已生效"
else
  log WARN "辅助功能授权未生效（当前: ${acc:-无}），请到系统设置手动打开"
fi

log INFO "如需手动核对：sqlite3 '$TCC_DB' \"SELECT service, lower(hex(substr(csreq,21,20))) FROM access WHERE client='$BUNDLE_ID';\""
