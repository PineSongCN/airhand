#!/usr/bin/env bash
# 一键触发开发版打包（Dev release (v2) workflow，workflow_dispatch 手动触发）。
#
# 用法（仓库根目录，git-bash）：
#   ./trigger-dev-release.sh             在 v2 上触发一次开发版构建
#   ./trigger-dev-release.sh --ref 分支   指定分支（默认 v2）
#   ./trigger-dev-release.sh --watch     触发后盯着该 run 直到结束（需要 gh 已登录）
#
# 认证（二选一）：
#   1. gh 已登录：gh auth login（一次性，浏览器授权）；
#   2. 环境变量 GITHUB_TOKEN = 有 workflow 权限的 PAT（classic 勾 workflow，
#      或 fine-grained 给本仓库 Actions 读写）。
# 触发不需要仓库克隆/工作区干净：dispatch 针对 GitHub 上该分支的当前 HEAD。
set -euo pipefail

REPO="${GITHUB_REPO:-PineSongCN/airhand}"
WF="dev-release.yml"
REF="v2"
WATCH=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --ref) REF="${2:?--ref 需要分支名}"; shift 2 ;;
    --watch) WATCH=1; shift ;;
    *) echo "未知参数: $1（只支持 --ref / --watch）" >&2; exit 2 ;;
  esac
done

URL="https://github.com/$REPO/actions/workflows/$WF"

if command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1; then
  # gh 在本仓库目录会把默认仓库猜成 upstream（sqlpxc/airhand），所有 gh 命令必须显式 -R
  prev_id="$(gh run list -R "$REPO" --workflow "$WF" --branch "$REF" --limit 1 --json databaseId --jq '.[0].databaseId // 0')"
  gh api "repos/$REPO/actions/workflows/$WF/dispatches" -X POST -f "ref=$REF" > /dev/null
  echo "已触发：$REF 的 $WF（gh 认证）"
  echo "查看：$URL"
  if [ "$WATCH" -eq 1 ]; then
    # dispatch 是异步的：轮询等新 run 出现（databaseId 大于触发前的），否则可能误盯上一条 run
    run_id=""
    for _ in $(seq 1 10); do
      sleep 3
      run_id="$(gh run list -R "$REPO" --workflow "$WF" --branch "$REF" --limit 1 --json databaseId --jq '.[0].databaseId // empty')"
      [ -n "$run_id" ] && [ "$run_id" -gt "$prev_id" ] && break
      run_id=""
    done
    if [ -z "$run_id" ]; then
      echo "::30 秒内未出现新 run（触发前最新 databaseId=$prev_id）:: $URL" >&2
      exit 1
    fi
    gh run watch "$run_id" -R "$REPO" --exit-status || echo "::run 未全部成功:: $URL"
    echo "结果页：$URL"
  fi
  exit 0
fi

if [ -n "${GITHUB_TOKEN:-}" ]; then
  body_file="$(mktemp)"
  code="$(curl -sS -o "$body_file" -w '%{http_code}' -X POST \
    -H 'Accept: application/vnd.github+json' \
    -H "Authorization: Bearer $GITHUB_TOKEN" \
    "https://api.github.com/repos/$REPO/actions/workflows/$WF/dispatches" \
    -d "{\"ref\":\"$REF\"}")"
  rm -f "$body_file"
  # dispatch 成功是 204 无响应体；401/403=token 无效或权限不够，404=仓库/文件路径不对
  if [ "$code" != "204" ]; then
    echo "触发失败：HTTP $code（token 需要 workflow 权限；404 说明分支或 workflow 路径不对）" >&2
    exit 1
  fi
  echo "已触发：$REF 的 $WF（GITHUB_TOKEN 认证）"
  echo "查看：$URL"
  [ "$WATCH" -eq 1 ] && echo "--watch 需要 gh 已登录；请用浏览器或 gh run watch 跟踪"
  exit 0
fi

cat >&2 <<'EOF'
没有可用认证，无法触发 dispatch。二选一：
  1. gh auth login          （一次性浏览器授权，之后本脚本直接可用）
  2. export GITHUB_TOKEN=<有 workflow 权限的 PAT>
EOF
exit 1