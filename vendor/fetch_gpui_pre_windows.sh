#!/usr/bin/env bash
# 按根 Cargo.toml 钉住的 gpui-pre 版本，拉取上游 gpui-pre-windows 并套上
# vendor/gpui-pre-windows.patch，生成 vendor/gpui-pre-windows/。
#
# 该目录不入库（见 .gitignore）：整份副本一万三千行，四处本地改动才是要维护的东西。
# 克隆后、以及 CI 构建前都要跑一次，否则 `[patch.crates-io]` 指向的路径不存在。
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

version=$(sed -n 's/.*package = "gpui-pre", version = "=\([0-9][0-9.]*\)".*/\1/p' Cargo.toml | head -1)
if [ -z "$version" ]; then
  echo "无法从 Cargo.toml 读出 gpui-pre 的钉版本" >&2
  exit 1
fi

patch_file="$root/vendor/gpui-pre-windows.patch"
dest="$root/vendor/gpui-pre-windows"
crate="$root/target/gpui-pre-windows-$version.crate"

if [ -d "$dest" ] && grep -qF 'PATCH by Capstan' "$dest/src/events.rs"; then
  echo "已就绪：vendor/gpui-pre-windows（$version）"
  exit 0
fi

if [ ! -f "$crate" ]; then
  mkdir -p "$root/target"
  curl -sSL --retry 3 --retry-delay 5 -o "$crate" \
    "https://static.crates.io/crates/gpui-pre-windows/gpui-pre-windows-$version.crate"
fi

rm -rf "$dest"
tar xzf "$crate" -C "$root/vendor"
mv "$root/vendor/gpui-pre-windows-$version" "$dest"

# 补丁按上游原样生成，正常路径下精确命中；`git apply` 在三个平台的 runner 上都有。
(cd "$dest" && git apply -p1 --whitespace=nowarn "$patch_file")

if grep -qF 'PATCH by Capstan' "$dest/src/events.rs"; then
  echo "已生成：vendor/gpui-pre-windows（$version，四处补丁已应用）"
else
  echo "补丁未生效：vendor/gpui-pre-windows.patch 与上游 $version 不匹配" >&2
  exit 1
fi
