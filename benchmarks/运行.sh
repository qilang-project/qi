#!/usr/bin/env bash
# 基准：qi（默认 -O basic 与 -O maximum）对 C(-O2)/Go/Rust(-O)/Java/Node/Python。
# 先构建并核对各语言输出一致，再计时；结果 JSON（秒）在 结果/。需要 hyperfine 2。
# 用法：[QI_BIN=…] [RUNS=5] ./运行.sh [fib sieve mandel str append hof map]
set -euo pipefail
cd "$(dirname "$0")"
QI="${QI_BIN:-../target/release/qi}"
if [ "$(uname)" = Darwin ]; then export SDKROOT="${SDKROOT:-$(xcrun --show-sdk-path)}"; fi
mkdir -p 产物 结果
pairs="斐波那契:fib:Fib 素数筛:sieve:Sieve 曼德博:mandel:Mandel 字符串:str:Str 字符串追加:append:Append 数组高阶:hof:Hof 哈希表:map:MapB"
only=" $* "
raw="$(mktemp -d)"
trap 'rm -rf "$raw"' EXIT
for p in $pairs; do
  q=${p%%:*}; rest=${p#*:}; e=${rest%%:*}; j=${rest#*:}
  if [ $# -gt 0 ] && [[ "$only" != *" $e "* ]]; then continue; fi
  "$QI" compile "$q.qi" -o "产物/qi_$e" >/dev/null
  "$QI" -O maximum compile "$q.qi" -o "产物/qiO3_$e" >/dev/null
  if [ -f "$e.c" ]; then clang -O2 "$e.c" -o "产物/c_$e"; fi
  go build -o "产物/go_$e" "$e.go"
  rustc -O -o "产物/rs_$e" "$e.rs" 2>/dev/null
  javac -d 产物 "$j.java"

  args=()
  want="$("产物/qi_$e")"
  add() { # $1=名字，其余=命令
    local name=$1 got; shift
    got="$("$@")"
    if [ "$got" != "$want" ]; then echo "$e: $name 输出 ${got}，qi 输出 ${want}" >&2; exit 1; fi
    if [ "$name" != python ]; then args+=(-n "$name" "$*"); fi
  }
  for b in qi qiO3 c go rs; do
    if [ "$b" = c ] && [ ! -f "$e.c" ]; then continue; fi
    add "$b" "产物/${b}_$e"
  done
  add java java -cp 产物 "$j"
  add node node "$e.js"
  add python python3 "$e.py"
  hyperfine -N --warmup 1 --runs "${RUNS:-5}" --export-json "$raw/$e" "${args[@]}" >/dev/null 2>&1
  hyperfine -N --runs 3 --export-json "$raw/${e}_py" -n python "python3 $e.py" >/dev/null 2>&1
  python3 -I - "$raw" "$e" <<'PY'
import json, statistics, sys

raw, e = sys.argv[1:]
line = []
for name in (e, e + "_py"):
    out = []
    for r in json.load(open(f"{raw}/{name}"))["results"]:
        times = [m["time_wall_clock"]["value"] for m in r["measurements"]]
        median = statistics.median(times)
        out.append({"command": r["name"], "median": median, "min": min(times), "max": max(times), "times": times})
        line.append(f"{r['name']} {median * 1000:.0f}")
    with open(f"结果/{name}.json", "w") as f:
        json.dump({"results": out}, f, indent=2)
        f.write("\n")
print(f"{e}: " + "  ".join(line) + " (ms)")
PY
done
