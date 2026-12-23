#!/usr/bin/env bash
# wasm 大模型 E2E 对拍 —— 同一个 .qi 原生跑一遍（reqwest）、wasm 跑一遍（qi_host 宿主导入 →
# node 里的同步 XHR 替身 + WASI 环境变量），对着同一台本地模拟 OpenAI 服务器，stdout 逐字节一致。
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
QI_DIR="$(cd "$HERE/../.." && pwd)"
QI="${1:-$QI_DIR/target/release/qi}"
export QI_RUNTIME_LIB="${QI_RUNTIME_LIB:-$QI_DIR/qi-runtime/target/release/libqi_runtime.a}"
RT="${QI_WASM_RUNTIME_LIB:-$QI_DIR/qi-runtime/wasm/target/wasm32-wasip1/release/libqi_runtime_wasm.a}"
export QI_WASM_RUNTIME_LIB="$RT"
HOST="$QI_DIR/examples/wasm/试_llm.mjs"

if ! command -v node >/dev/null 2>&1; then echo "wasm 大模型: 跳过（没有 node）"; exit 0; fi
if ! command -v curl >/dev/null 2>&1; then echo "wasm 大模型: 跳过（没有 curl）"; exit 0; fi
if ! rustup target list --installed 2>/dev/null | grep -q '^wasm32-wasip1$'; then echo "wasm 大模型: 跳过（没有 wasm32-wasip1 目标）"; exit 0; fi
if [ ! -f "$RT" ]; then echo "wasm 大模型: 跳过（没有 ${RT}）"; exit 0; fi
case "$QI" in /*) ;; *) QI="$(cd "$(dirname "$QI")" && pwd)/$(basename "$QI")" ;; esac
[ -x "$QI" ] || { echo "找不到 qi：$QI" >&2; exit 1; }
export QI

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

total=0; failed=0
for f in "$HERE"/llm/*.qi; do
    [ -e "$f" ] || continue
    name="$(basename "$f")"
    total=$((total+1))
    if ! ( cd "$HERE/llm" && timeout 120 "$QI" --target wasm compile "$name" -o "$TMP/prog.wasm" ) > "$TMP/build.log" 2>&1; then
        echo "FAIL ${name}（wasm 编译/链接失败）"; grep -vE "^警告|归档:|workspace|同步本地" "$TMP/build.log" | tail -8 | sed 's/^/    /'; failed=$((failed+1)); continue
    fi
    if ! ( cd "$HERE/llm" && timeout 90 node "$HOST" "$name" ) > "$TMP/native" 2>"$TMP/native.err"; then
        echo "FAIL ${name}（原生跑失败）"; sed 's/^/    /' "$TMP/native.err" | tail -8; failed=$((failed+1)); continue
    fi
    if ! ( cd "$HERE/llm" && timeout 90 node "$HOST" "$TMP/prog.wasm" ) > "$TMP/wasm" 2>"$TMP/wasm.err"; then
        echo "FAIL ${name}（wasm 运行失败）"; sed 's/^/    /' "$TMP/wasm.err" | tail -8; failed=$((failed+1)); continue
    fi
    if cmp -s "$TMP/native" "$TMP/wasm"; then
        echo "PASS $name"
    else
        echo "FAIL ${name}（输出不一致）"
        diff "$TMP/native" "$TMP/wasm" | head -20 | sed 's/^/    /'
        failed=$((failed+1))
    fi
done
echo "wasm 大模型: $((total-failed))/$total 通过"
[ "$failed" -gt 0 ] && exit 1
exit 0
