#!/usr/bin/env bash
# `qi run` / `qi check-run` 的标准流：输入要传给程序，输出要实时出来（不能等程序退出），
# 退出码照传，跑完不留可执行文件。
# 用法：断言.sh [qi二进制路径]；需要 QI_RUNTIME_LIB。
# 注意 macOS bash 3.2：shell 变量名一律 ASCII。
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
QI="${1:-$HERE/../../target/release/qi}"
case "$QI" in /*) ;; *) QI="$(cd "$(dirname "$QI")" && pwd)/$(basename "$QI")" ;; esac
[ -x "$QI" ] || { echo "找不到 qi：$QI" >&2; exit 1; }

TMP="$(mktemp -d)"
pid=""
trap '[ -n "$pid" ] && kill "$pid" 2>/dev/null; rm -rf "$TMP"' EXIT
cp "$HERE"/*.qi "$TMP/"
cd "$TMP" || exit 1

total=0; failed=0
check() { # $1=名字 $2=期望 $3=实际
    total=$((total+1))
    if [ "$2" = "$3" ]; then echo "PASS $1"; else
        echo "FAIL $1：期望「$2」，实际「$3」"; failed=$((failed+1)); fi
}

for cmd in run check-run; do
    rm -f in out err; mkfifo in
    "$QI" "$cmd" 回声.qi <in >out 2>err &
    pid=$!
    exec 3>in   # 写端一直开着，程序会停在读取行上
    live=否
    for _ in $(seq 1 300); do
        if grep -q 准备好了 out; then
            # 程序得还停在等输入那里：已经退出的话，输出是退出后才吐出来的
            sleep 0.5; kill -0 "$pid" 2>/dev/null && live=是
            break
        fi
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.1
    done
    check "$cmd 输出实时出来" 是 "$live"
    trap '' PIPE   # 程序没在读输入时，别让 SIGPIPE 把本脚本静默杀掉
    echo 你好 >&3 2>/dev/null; exec 3>&-
    trap - PIPE
    wait "$pid"; code=$?; pid=""
    check "$cmd 标准输入" "读到=你好" "$(grep 读到 out)"
    check "$cmd 错误流" "错误流" "$(grep 错误流 err)"
    check "$cmd 退出码" 3 "$code"
    rm -f in out err
    check "$cmd 不留文件" "回声.qi" "$(ls | tr '\n' ' ' | sed 's/ $//')"
done

echo "运行: $((total-failed))/$total 通过"
[ "$failed" -eq 0 ]
