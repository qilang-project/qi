#!/usr/bin/env bash
# 用刚编出来的 qi 跑依赖它的包自己的测试 —— 编译器一改就把下游弄坏的事，
# 要在合并之前知道，而不是等发了版本、用户的 CI 红了才知道。
#
# 用法：断言.sh <qi> [项目目录...]
#   不给目录时跑同级（../ 或 ../packages/）的 qi-web 和 qi-harness。
#   也可以给自己的项目：有 测试/ 或 tests/ 就跑测试，没有就只检查入口文件。
#
# 每个项目复制到临时目录里跑，不动原来的文件。
set -uo pipefail
QI="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
shift
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"

find_repo() {
    local d
    for d in "$ROOT/../$1" "$ROOT/../packages/$1"; do
        [ -d "$d" ] && (cd "$d" && pwd) && return
    done
}

if [ $# -eq 0 ]; then
    for name in qi-web qi-harness; do
        d="$(find_repo "$name")"
        if [ -n "$d" ]; then
            set -- "$@" "$d"
        elif [ -n "${QI_DOWNSTREAM_REQUIRE:-}" ]; then
            echo "FAIL 找不到 ${name}"
            exit 1
        else
            echo "SKIP ${name}（没有克隆在旁边）"
        fi
    done
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
{
    echo "[覆盖]"
    for pair in Web=qi-web Harness=qi-harness 测试=qi-test CLI=qi-cli KV=qi-kv Graph=qi-graph; do
        d="$(find_repo "${pair#*=}")"
        [ -n "$d" ] && echo "${pair%%=*} = \"$d\""
    done
} > "$TMP/qi工作区.toml"

fail=0
step() { # 名字 命令...
    local name="$1"
    shift
    if "$@" > "$TMP/log" 2>&1; then
        echo "PASS ${name}"
    else
        echo "FAIL ${name}"
        # 先列出失败的那几条，再给结尾 —— 几十个套件时结尾往往是通过的
        grep -E "^FAIL|✗|错误" "$TMP/log" | head -20
        tail -20 "$TMP/log"
        fail=1
    fi
}

for src in "$@"; do
    name="$(basename "$src")"
    cd "$TMP" || exit 1
    rm -rf "${TMP:?}/项目"
    mkdir "$TMP/项目"
    (cd "$src" && tar cf - --exclude .git --exclude node_modules --exclude target --exclude data .) | tar xf - -C "$TMP/项目"
    rm -f "$TMP/项目/qi工作区.toml"
    cd "$TMP/项目" || exit 1
    tested=0
    for dir in 测试 tests; do
        if [ -d "$dir" ]; then
            step "${name}: qi test $dir" "$QI" test "$dir"
            tested=1
        fi
    done
    if [ -f 测试/连接服务/断言.py ]; then
        step "${name}: 连接处理" python3 测试/连接服务/断言.py "$QI"
    fi
    if [ $tested = 0 ]; then
        entry="$(sed -n 's/^入口 *= *"\(.*\)"/\1/p' qi.toml 2>/dev/null | head -1)"
        if [ -n "$entry" ]; then
            step "${name}: qi check $entry" "$QI" check "$entry"
        else
            echo "FAIL ${name}: 没有测试，qi.toml 里也没有 入口"
            fail=1
        fi
    fi
done
exit $fail
