#!/usr/bin/env bash
# 选 Xcode：优先 $XCODE_VERSION 指定的那个，镜像里没装就挑装着的那些里版本最新的。
#
# macOS 的 job 用 GA 标签 macos-26，不用公共预览标签 xcode-27：预览池容量小，rc.11 / rc.12 /
# rc.13 连着三轮排队 15 分钟没抢到 runner、一步没跑就被取消（annotation 原文
# "The job was not acquired by Runner of type hosted even after multiple attempts"），
# macOS 产物就这么连着缺了三个 dmg。GA 镜像里装的是 26.x，未必有 $XCODE_VERSION 指的那个版本，
# 所以要有回退——用旧一点的 SDK 编出来的 dmg 照样能装能测，排不到 runner 是什么都编不出来。
set -euo pipefail

want="/Applications/Xcode_${XCODE_VERSION:-}.app"
if [ -n "${XCODE_VERSION:-}" ] && [ -d "$want" ]; then
  sudo xcode-select -s "$want"
else
  shopt -s nullglob
  apps=(/Applications/Xcode_*.app)
  if [ "${#apps[@]}" -eq 0 ]; then
    echo "::error::this runner has no Xcode installed"
    exit 1
  fi
  # 按版本号逐段数值比：BSD 的 sort 没有 -V
  newest=$(
    printf '%s\n' "${apps[@]}" |
      sed 's|.*/Xcode_||; s|\.app$||' |
      sort -t. -k1,1n -k2,2n -k3,3n |
      tail -1
  )
  echo "Xcode_${XCODE_VERSION:-?}.app is not on this image; falling back to Xcode ${newest}.app"
  sudo xcode-select -s "/Applications/Xcode_${newest}.app"
fi

xcodebuild -version