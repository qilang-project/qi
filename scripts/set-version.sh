#!/usr/bin/env bash
# 把 tag 写进所有版本清单。仓库里固定是 0.0.0-dev，发布时由 release.yml 调用。
#   scripts/set-version.sh 2026.07.29-2
# Cargo 不许前导零，写成 2026.7.29-2；npm 写成 2026.729.2。
set -euo pipefail
cd "$(dirname "$0")/.."

tag="${1:-}"
if ! [[ "$tag" =~ ^(20[0-9]{2})\.(0?[1-9]|1[0-2])\.(0?[1-9]|[12][0-9]|3[01])-([1-9][0-9]*)$ ]]; then
  echo "版本号格式不对：'$tag'（要 YYYY.MM.DD-N，如 2026.07.29-2）" >&2
  exit 1
fi
y="${BASH_REMATCH[1]}" m="$((10#${BASH_REMATCH[2]}))" d="$((10#${BASH_REMATCH[3]}))" n="${BASH_REMATCH[4]}"
cargo_v="$y.$m.$d-$n"
npm_v="$y.$m$(printf '%02d' "$d").$n"

# replace <文件> <期望次数> <sed 表达式> <改完应出现的文本>
replace() {
  sed -i.bak -E "$3" "$1" && rm -f "$1.bak"
  local got
  got="$(grep -cF "$4" "$1" || true)"
  [ "$got" = "$2" ] || { echo "$1：应有 $2 处 $4，实际 $got 处" >&2; exit 1; }
}

for f in Cargo.toml qi-gui/Cargo.toml qi-lsp/Cargo.toml qi-tools/Cargo.toml \
         qi-runtime/Cargo.toml qi-runtime/wasm/Cargo.toml; do
  replace "$f" 1 "s/^version = \"[^\"]*\"/version = \"$cargo_v\"/" "version = \"$cargo_v\""
done
replace qi-vscode/package.json 1 "s/^(  \"version\": )\"[^\"]*\"/\1\"$npm_v\"/" "\"version\": \"$npm_v\""
replace qi-tree-sitter/package.json 1 "s/^(  \"version\": )\"[^\"]*\"/\1\"$npm_v\"/" "\"version\": \"$npm_v\""
# 顶层和 packages[""] 各一处，都在前 12 行；后面是第三方依赖的版本，不能动
replace qi-vscode/package-lock.json 2 "1,12s/^( +\"version\": )\"[^\"]*\"/\1\"$npm_v\"/" "\"version\": \"$npm_v\""
echo "版本号：${cargo_v}（npm ${npm_v}）"
