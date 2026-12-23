#!/usr/bin/env bash
# 跑所有无外部依赖的稳定示例做回归。CI 和本地 pre-push 都能用。
#
# 用法：
#   ./scripts/run_examples.sh                # 跑全部稳定示例
#   ./scripts/run_examples.sh --quick        # 只跑 basic + FFI 组（最快）
#   QI_BIN=./target/debug/qi ./scripts/run_examples.sh  # 用 debug build
#
# 跳过需要外部条件的示例：QI_LLM_KEY / 外部网络 / 常驻端口监听 / GUI 窗口。
set -euo pipefail

QI_BIN="${QI_BIN:-./target/release/qi}"
MODE="${1:-full}"

if [ ! -x "$QI_BIN" ]; then
    echo "找不到 qi 二进制：$QI_BIN" >&2
    echo "先 cargo build --release，或设 QI_BIN=./target/debug/qi" >&2
    exit 1
fi

QUICK_EXAMPLES=(
    "examples/basic/01_你好世界.qi"
    "examples/basic/02_流程控制.qi"
    "examples/basic/03_函数与闭包.qi"
    "examples/basic/04_字符串与格式.qi"
    "examples/basic/05_数组与字典.qi"
    "examples/basic/06_结构体与方法.qi"
    "examples/basic/07_枚举与模式匹配.qi"
    "examples/basic/08_特性与泛型.qi"
    "examples/basic/09_选项结果与异常.qi"
    "examples/basic/10_中文标点与优雅语法.qi"
    "examples/advanced/FFI与导出库/调用C库.qi"
    "examples/advanced/FFI与导出库/指针与结构体返回.qi"
    "examples/advanced/FFI与导出库/C回调函数.qi"
)
STDLIB_EXAMPLES=(
    "examples/stdlib/输入输出.qi"
    "examples/stdlib/路径与环境.qi"
    "examples/stdlib/字符串与正则.qi"
    "examples/stdlib/日期与定时.qi"
    "examples/stdlib/随机数与哈希表.qi"
    "examples/stdlib/JSON与数据格式.qi"
    "examples/stdlib/加密与压缩.qi"
    "examples/stdlib/配置与日志.qi"
    "examples/stdlib/向量与张量.qi"
    "examples/stdlib/数据库.qi"
    "examples/stdlib/进程与子进程.qi"
    "examples/stdlib/多段表单.qi"
    "examples/concurrency/01_协程与通道.qi"
    "examples/concurrency/02_选择与超时.qi"
    "examples/concurrency/03_同步与原子计数.qi"
    "examples/concurrency/04_异步与未来.qi"
)

if [ "$MODE" = "--quick" ] || [ "$MODE" = "-q" ]; then
    EXAMPLES=("${QUICK_EXAMPLES[@]}")
else
    EXAMPLES=("${QUICK_EXAMPLES[@]}" "${STDLIB_EXAMPLES[@]}")
fi

pass=0
fail=0
skipped=0
failed_files=()

for example in "${EXAMPLES[@]}"; do
    if [ ! -f "$example" ]; then
        skipped=$((skipped + 1))
        echo "  ⊘ $example (缺失)"
        continue
    fi
    if "$QI_BIN" run "$example" >/dev/null 2>&1; then
        pass=$((pass + 1))
        echo "  ✓ $example"
    else
        fail=$((fail + 1))
        failed_files+=("$example")
        echo "  ✗ $example"
    fi
done

echo
echo "  通过: $pass    失败: $fail    跳过: $skipped"
if [ $fail -gt 0 ]; then
    echo
    echo "失败详情："
    for f in "${failed_files[@]}"; do
        echo "  $QI_BIN run $f"
        "$QI_BIN" run "$f" 2>&1 | tail -40 | sed 's/^/    /'
    done
    exit 1
fi
