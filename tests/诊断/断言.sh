#!/bin/bash
# 诊断工具验收：内存剖析的字节数、CPU 时间的归属、时间线记录、/debug/qi 曲线。
#
# 用法: QI_RUNTIME_LIB=/path/to/libqi_runtime.a bash tests/诊断/断言.sh <qi 可执行文件路径>

set -u

QI_BIN="${1:-}"
if [ -z "$QI_BIN" ] || [ ! -x "$QI_BIN" ]; then
  echo "用法: bash $0 <qi 可执行文件路径>"
  exit 2
fi
case "$QI_BIN" in /*) ;; *) QI_BIN="$PWD/$QI_BIN" ;; esac
PYTHON="$(command -v python3 || command -v python)"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "$WORK_DIR"' EXIT
cp "$SCRIPT_DIR/负载.qi" "$WORK_DIR/load.qi"
cd "$WORK_DIR" || exit 2

PASS=0
FAIL=0
# $1=描述 $2=Python 条件；JSON 文件在 $3，条件里叫 d
check() {
  if "$PYTHON" -I -c "
import json, sys
d = json.load(open(sys.argv[1], encoding='utf-8'))
sys.exit(0 if ($2) else 1)" "$3" 2>check.err; then
    PASS=$((PASS + 1))
  else
    FAIL=$((FAIL + 1))
    echo "  [FAIL] $1"
    cat check.err
    head -c 1500 "$3"
    echo
  fi
}

# ---- 内存：峰值要装得下真实数据，又不能离谱地多 --------------------------
QI_MEM_PROF=1 "$QI_BIN" compile load.qi -o load_mem >compile.log 2>&1 || { cat compile.log; exit 1; }
QI_MEM_PROF=1 ./load_mem >mem.log 2>&1
"$PYTHON" -I -c "
import json
rows = {}
for line in open('mem.log', encoding='utf-8'):
    cells = line.split()
    if len(cells) == 6 and all(c.isdigit() for c in cells[1:]):
        rows[cells[0]] = [int(c) for c in cells[1:]]
json.dump(rows, open('mem.json', 'w'))"
check "字符串峰值约 1MB" "1_000_000 <= d['字符串'][4] <= 1_300_000" mem.json
check "字典按实际大小列出" "1_600_000 <= d['字典'][4] <= 8_000_000" mem.json
check "退出时字节归零" "all(r[0] == 0 and r[1] == 0 for r in d.values())" mem.json

# ---- qi trace：摘要与时间线 ----------------------------------------------
"$QI_BIN" trace load.qi --json -o load.json --间隔 5 >summary.json 2>trace.err || cat trace.err
FN="{f['name']: f for f in d['functions']}"
check "摘要有 CPU 和内存" "d['cpu_percent']['peak'] > 0 and d['memory_mb']['peak'] > 1" summary.json
# 抛出后 捕获 里做了四倍的活：它不能算到已经结束的 会抛 头上
check "捕获块的时间不算给抛出者" "$FN['会抛']['total_ms'] < $FN['接住']['total_ms'] * 0.5" summary.json
check "函数时间没有超过总时长" "$FN['入口']['total_ms'] <= d['seconds'] * 1000 + 1" summary.json
check "时间线有计数曲线" "{'CPU', '内存', '堆', '协程', '线程'} <= {e['name'] for e in d['traceEvents'] if e['ph'] == 'C'}" load.json
check "第一个 CPU 读数不离谱" "all(e['args']['%'] < 100 * 1000 for e in d['traceEvents'] if e['name'] == 'CPU') and [e['args']['%'] for e in d['traceEvents'] if e['name'] == 'CPU'][0] == 0" load.json
check "调用在时间线上互相嵌套" "(lambda s: s['入口'][0] <= s['接住'][0] <= s['会抛'][0] and s['会抛'][1] <= s['接住'][1] <= s['入口'][1])({e['name']: (e['ts'], e['ts'] + e['dur']) for e in d['traceEvents'] if e['ph'] == 'X'})" load.json

# ---- 被 --超时 中断时，已完成的调用仍在摘要里 ------------------------------
cat >forever.qi <<'QI'
包 主程序
函数 忙(次: 整数): 整数 {
    变量 和 = 0
    变量 i = 0
    只要 i < 次 { 和 = 和 + i * i % 7; i = i + 1 }
    返回 和
}
函数 入口() {
    循环 { 如果 忙(20000000) < 0 { 打印行("负") } }
}
QI
"$QI_BIN" trace forever.qi --json -o forever.json --超时 2 >forever_summary.json 2>trace.err || cat trace.err
check "中断后仍有函数时间" "$FN['忙']['calls'] >= 1" forever_summary.json

# ---- 没有剖析插桩的普通程序也能录 ----------------------------------------
"$QI_BIN" compile load.qi -o load_plain >compile.log 2>&1
QI_TRACE=plain.json ./load_plain >/dev/null 2>&1
check "普通构建只录曲线" "{e['ph'] for e in d['traceEvents']} == {'M', 'C'}" plain.json

# ---- /debug/qi/history ----------------------------------------------------
cat >serve.qi <<'QI'
包 主程序
导入 标准库.时间
函数 入口() { 时间.睡眠毫秒(20000) }
QI
"$QI_BIN" compile serve.qi -o serve >compile.log 2>&1
QI_DEBUG_ADDR=127.0.0.1:0 ./serve >serve.log 2>&1 &
SERVER=$!
"$PYTHON" -I - <<'PY'
import re, time, urllib.request
for _ in range(100):
    m = re.search(r"http://[\d.:]+/debug/qi", open("serve.log", encoding="utf-8").read())
    if m:
        break
    time.sleep(0.1)
time.sleep(2.2)
page = urllib.request.urlopen(m.group(0), timeout=5).read().decode()
assert "/debug/qi/" in page and "color-scheme: light" in page
open("history.json", "wb").write(urllib.request.urlopen(m.group(0) + "/history", timeout=5).read())
PY
kill "$SERVER" 2>/dev/null
wait "$SERVER" 2>/dev/null
check "曲线持续增长且各列等长" "len(d['at_ms']) >= 3 and len({len(v) for v in d.values()}) == 1 and d['rss_bytes'][-1] > 0" history.json

echo "诊断: $PASS/$((PASS + FAIL)) 通过"
[ "$FAIL" -eq 0 ]
