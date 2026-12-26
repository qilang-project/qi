#!/usr/bin/env bash
# 基准：qi（默认 -O basic 与 -O maximum）对 C(-O2)/Go/Rust(-O)/Java/Node/Python。
# 先 ./运行.sh 构建 && 核对校验和，再计时；结果 JSON 在 结果/。
set -euo pipefail
cd "$(dirname "$0")"
QI="${QI_BIN:-../../target/release/qi}"
export SDKROOT="${SDKROOT:-/Library/Developer/CommandLineTools/SDKs/MacOSX26.sdk}"
mkdir -p 产物 结果
pairs="斐波那契:fib:Fib 素数筛:sieve:Sieve 曼德博:mandel:Mandel 字符串:str:Str 哈希表:map:MapB"
for p in $pairs; do
  q=${p%%:*}; rest=${p#*:}; e=${rest%%:*}; j=${rest#*:}
  "$QI" compile "$q.qi" -o "产物/qi_$e" >/dev/null
  "$QI" -O maximum compile "$q.qi" -o "产物/qiO3_$e" >/dev/null
  [ -f "$e.c" ] && clang -O2 "$e.c" -o "产物/c_$e"
  go build -o "产物/go_$e" "$e.go"
  rustc -O -o "产物/rs_$e" "$e.rs" 2>/dev/null
  javac -d 产物 "$j.java"
done
for p in $pairs; do
  rest=${p#*:}; e=${rest%%:*}; j=${rest#*:}
  args=()
  for b in qi qiO3 c go rs; do [ -x "产物/${b}_$e" ] && args+=(-n "$b" "产物/${b}_$e"); done
  args+=(-n java "java -cp 产物 $j" -n node "node $e.js")
  hyperfine -N --warmup 1 --runs "${RUNS:-5}" --export-json "结果/$e.json" "${args[@]}" >/dev/null
  hyperfine -N --runs 3 --export-json "结果/${e}_py.json" -n python "python3 $e.py" >/dev/null
  echo "$e 完成"
done
