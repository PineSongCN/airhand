#!/usr/bin/env bash
# 创建 Airhand 本地自签名代码签名证书（一次性）。
# 用途：让 macOS TCC 授权（屏幕录制/麦克风/辅助功能等）跨重编译持久。
# 原理：ad-hoc 签名的 designated requirement 钉在二进制 cdhash 上，每次重编译都变，
#       macOS 视为新 app，授权全部失效；自签名证书把 requirement 钉在
#       identifier + certificate leaf 上，跨构建恒定。
# 注意：自签名不解决 Gatekeeper 拦截（首次打开需右键 → 打开，或
#       xattr -dr com.apple.quarantine），只解决授权持久。
set -euo pipefail

CERT_NAME="Airhand Local Signing"

if security find-identity -v -p codesigning 2>/dev/null | grep -q "$CERT_NAME"; then
  echo "[SKIP] 证书 '$CERT_NAME' 已存在，无需重复创建。"
  exit 0
fi

echo "[INFO] 创建自签名代码签名证书: $CERT_NAME"
TMP_CFG="$(mktemp)"
TMP_KEY="$(mktemp)"
TMP_CRT="$(mktemp)"
trap 'rm -f "$TMP_CFG" "$TMP_KEY" "$TMP_CRT"' EXIT

cat > "$TMP_CFG" <<EOF
[ req ]
distinguished_name = req_dn
[ req_dn ]
CN = $CERT_NAME
[ extensions ]
keyUsage = digitalSignature
extendedKeyUsage = codeSigning
EOF

if ! openssl req -x509 -newkey rsa:2048 \
  -keyout "$TMP_KEY" -out "$TMP_CRT" \
  -days 3650 -nodes \
  -config "$TMP_CFG" -extensions extensions \
  -subj "/CN=$CERT_NAME" 2>/dev/null; then
  echo "[ERROR] openssl 生成自签名证书失败" >&2
  exit 1
fi

# 验证生成的文件非空且有效
if [[ ! -s "$TMP_KEY" || ! -s "$TMP_CRT" ]]; then
  echo "[ERROR] openssl 输出的密钥或证书文件为空" >&2
  exit 1
fi
if ! openssl x509 -in "$TMP_CRT" -noout 2>/dev/null; then
  echo "[ERROR] 生成的证书文件格式无效" >&2
  exit 1
fi

# 导入登录钥匙串并授予 codesign 使用权。
security import "$TMP_CRT" -k ~/Library/Keychains/login.keychain-db -T /usr/bin/codesign 2>/dev/null
security import "$TMP_KEY" -k ~/Library/Keychains/login.keychain-db -T /usr/bin/codesign 2>/dev/null
# 信任该证书用于代码签名（首次可能弹钥匙串确认框，点"始终信任"）。
security add-trusted-cert -d -r trustRoot -k ~/Library/Keychains/login.keychain-db "$TMP_CRT" 2>/dev/null

if security find-identity -v -p codesigning 2>/dev/null | grep -q "$CERT_NAME"; then
  echo "[OK] 证书创建并信任: $CERT_NAME"
  echo "[INFO] 重新运行 build-mac-arm64.sh 即用证书签名。"
else
  echo "[WARN] 证书已导入但未在 codesigning 列表中找到，请在钥匙串访问里确认信任设置。" >&2
  exit 1
fi