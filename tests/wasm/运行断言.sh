#!/usr/bin/env bash
# `qi --target wasm run` 验收：wasmtime 和 node 两种运行器，行为都要和编译出来的原生程序一样 ——
# 输出、退出码、环境变量、标准输入、当前目录读写，跑完不留文件。
# 机器上有哪个运行器就测哪个；一个都没有就 SKIP。
# 注意 macOS bash 3.2：shell 变量名一律 ASCII。
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
QI_DIR="$(cd "$HERE/../.." && pwd)"
QI="${1:-$QI_DIR/target/release/qi}"
RT="${QI_WASM_RUNTIME_LIB:-$QI_DIR/qi-runtime/wasm/target/wasm32-wasip1/release/libqi_runtime_wasm.a}"
export QI_WASM_RUNTIME_LIB="$RT"
unset QI_WASM_RUNNER

if ! rustup target list --installed 2>/dev/null | grep -q '^wasm32-wasip1$'; then echo "wasm run: 跳过（没有 wasm32-wasip1 目标）"; exit 0; fi
if [ ! -f "$RT" ]; then echo "wasm run: 跳过（没有 ${RT}）"; exit 0; fi
case "$QI" in /*) ;; *) QI="$(cd "$(dirname "$QI")" && pwd)/$(basename "$QI")" ;; esac

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
cp "$HERE"/run/*.qi "$TMP/"
cd "$TMP" || exit 1

total=0; failed=0
check() { # $1=名字 $2=期望退出码 $3=实际退出码 $4=输出里必须有的文字
    total=$((total+1))
    if [ "$2" = "$3" ] && grep -qF -- "$4" "$TMP/out"; then
        echo "PASS $1"
    else
        echo "FAIL $1（退出码 ${3}，期望 ${2}；输出要含「${4}」）"; sed 's/^/    /' "$TMP/out" | head -8
        failed=$((failed+1))
    fi
}

runners=""
for r in wasmtime node; do command -v "$r" >/dev/null 2>&1 && runners="$runners $r"; done
[ -n "$runners" ] || { echo "wasm run: 跳过（没有 wasmtime 也没有 node）"; exit 0; }

for r in $runners; do
    export QI_WASM_RUNNER="$r"
    QI_CASE_ENV=来自环境 "$QI" --target wasm run 环境与退出码.qi >"$TMP/out" 2>&1 </dev/null
    check "$r 环境变量与退出码" 7 $? "变量=来自环境"
    "$QI" --target wasm run 参数.qi 甲 --乙 "丙 丁" >"$TMP/out" 2>&1 </dev/null
    check "$r 命令行参数" 0 $? "参数=[甲][--乙][丙 丁]"
    printf '第一行\n' | "$QI" --target wasm run 标准输入.qi >"$TMP/out" 2>&1
    check "$r 标准输入" 0 $? "读到=第一行"
    "$QI" --target wasm run 读写文件.qi >"$TMP/out" 2>&1 </dev/null
    check "$r 当前目录读写" 0 $? "读回=你好"
    "$QI" --target wasm run 越界.qi >"$TMP/out" 2>&1 </dev/null
    check "$r 运行时错误" 1 $? "下标越界：下标 5，长度 3"
    "$QI" --target wasm run 联网.qi >"$TMP/out" 2>&1 </dev/null
    check "$r 联网程序说清楚要浏览器" 1 $? "要由浏览器 Worker 提供网络"
done

QI_WASM_RUNNER=python3 "$QI" --target wasm run 参数.qi >"$TMP/out" 2>&1
check "不认识的 QI_WASM_RUNNER" 1 $? "只认 wasmtime 或 node"

rm -f "$TMP/out"
total=$((total+1))
left="$(ls | grep -v '\.qi$' | tr '\n' ' ')"
if [ -z "$left" ]; then echo "PASS 不留中间文件"; else echo "FAIL 留下了文件：$left"; failed=$((failed+1)); fi

echo "wasm run: $((total-failed))/$total 通过"
[ "$failed" -eq 0 ]
