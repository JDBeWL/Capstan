#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

version=$(sed -n 's/^gpui = .*package = "gpui-pre", version = "=\([0-9][0-9.]*\)".*/\1/p' Cargo.toml)
if [[ -z "${version}" ]]; then
  echo "无法从 Cargo.toml 读出 gpui-pre 的钉版本" >&2
  exit 1
fi

patch_file="vendor/gpui-pre-windows.patch"
dest="vendor/gpui-pre-windows"
crate_name="gpui-pre-windows-${version}"
archive="target/${crate_name}.crate"
stamp="${version} $(git hash-object --no-filters "${patch_file}")"

mkdir -p target
staging="target/.gpui-pre-windows-bootstrap"
if ! mkdir "${staging}"; then
  echo "无法创建 ${staging}。如上次运行意外中断，请确认没有其他初始化进程后移除此目录。" >&2
  exit 1
fi
trap 'rm -rf -- "${staging}"' EXIT
trap 'exit 1' HUP INT TERM

if [[ -f "${dest}/Cargo.toml" && -f "${dest}/.capstan-patch" ]] &&
    [[ "$(cat "${dest}/.capstan-patch")" == "${stamp}" ]]; then
  echo "已就绪：${dest}（${version}）"
  exit 0
fi

if ! tar -tzf "${archive}" >/dev/null 2>&1; then
  curl --fail --silent --show-error --location --retry 3 --retry-delay 5 \
    -o "${staging}/${crate_name}.crate" \
    "https://static.crates.io/crates/gpui-pre-windows/${crate_name}.crate"
  mv -f "${staging}/${crate_name}.crate" "${archive}"
fi

tar -xzf "${archive}" -C "${staging}"
patched="${staging}/${crate_name}"
# 从仓库根目录应用补丁，Git 才能正确定位暂存目录内的文件。
git apply -p1 --directory="${patched}" --whitespace=nowarn "${patch_file}"
printf '%s\n' "${stamp}" > "${patched}/.capstan-patch"

if [[ -e "${dest}" ]]; then
  mv "${dest}" "${staging}/previous"
fi
if ! mv "${patched}" "${dest}"; then
  if [[ -e "${staging}/previous" ]]; then
    mv "${staging}/previous" "${dest}"
  fi
  exit 1
fi

echo "已生成：${dest}（${version}，补丁已应用）"
