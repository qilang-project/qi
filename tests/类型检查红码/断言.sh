#!/usr/bin/env bash
# 类型检查·红码断言 —— 每个坏程序都必须被 QI_TYPECHECK=1 抓住，且报对类别。
# 诊断行的格式是 `警告：文件:行:列 文案`（strict 档是 `错误：`），类别靠文案里的
# 关键词认：类型不匹配 / 未定义的变量 / 参数数量不匹配 ……
#
# 用法：qi/tests/类型检查红码/断言.sh [qi二进制路径]
#   默认用 workspace 的 target/debug/qi。从 workspace 根或任意目录跑均可。
#
# 这是「宽容检查器」的校准合同：绿码扫描（qi/scripts/类型检查扫描.sh）打到
# 0 报错的同时，本套件必须全数抓住 —— 防止用「全部静默」作弊清零。
# 注意 macOS bash 3.2：shell 变量名一律 ASCII。
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"
QI="${1:-$ROOT/target/debug/qi}"
export QI_PACKAGES_PATH="$ROOT/qi_packages"
export QI_TYPECHECK=1

total=0
passed=0
failed=0

check_one() {
    # $1=文件名  $2=期望在 stderr 里出现的报错子串
    local f="$1" expect="$2"
    total=$((total+1))
    local out
    out=$("$QI" compile "$HERE/$f" -o /tmp/红码断言.ll 2>&1 | grep -E '^(错误|警告)：' || true)
    if [ -z "$out" ]; then
        echo "FAIL $f —— 未报任何类型检查错误（静默漏报）"
        failed=$((failed+1))
        return
    fi
    if ! printf '%s' "$out" | grep -qF "$expect"; then
        echo "FAIL $f —— 报了错但类别不对，期望含: $expect"
        printf '%s\n' "$out" | head -3 | sed 's/^/       /'
        failed=$((failed+1))
        return
    fi
    echo "PASS $f"
    passed=$((passed+1))
}

check_one 01_字符串赋整数变量.qi '类型不匹配'
check_one 02_整数赋数组变量.qi   '类型不匹配'
check_one 03_未定义变量.qi       '未定义的变量'
check_one 04_未定义函数.qi       "未定义的函数 '不存在的函数'"
check_one 05_实参个数错.qi       '参数数量不匹配'
check_one 06_实参类型错.qi       '类型不匹配'
check_one 07_返回类型错.qi       '类型不匹配'
check_one 08_结构体字段名错.qi   "没有字段 'z'"
check_one 09_赋值类型错.qi       '类型不匹配'
check_one 10_未定义结构体.qi     "未定义的结构体类型 '不存在的类型'"
# ── 对抗校验新增变体（2026-07：错配藏深处/边界元数/字面量变量中转/枚举载荷/方法元数）──
check_one 11_错配藏循环嵌套块.qi '类型不匹配'
check_one 12_错配藏匹配臂.qi     '类型不匹配'
check_one 13_常量声明错配.qi     '类型不匹配'
check_one 14_嵌套调用实参错.qi   '类型不匹配'
check_one 15_嵌套字面量字段名错.qi "没有字段 '不存在'"
check_one 16_默认参数缺必需.qi   '参数数量不匹配'
check_one 17_变参缺必需.qi       '参数数量不匹配'
check_one 18_多路径返回一条错.qi '类型不匹配'
check_one 19_局部函数体内错.qi   '类型不匹配'
check_one 20_默认参数多传.qi     '参数数量不匹配'
check_one 21_字段赋值类型错.qi   '类型不匹配'
check_one 22_数组元素赋值错.qi   '类型不匹配'
check_one 23_字面量变量中转.qi   '类型不匹配'
check_one 24_字面量变量返回错.qi '类型不匹配'
check_one 25_枚举载荷元数错.qi   '载荷元数不匹配'
check_one 26_方法元数错.qi       '参数数量不匹配'
check_one 27_跨文件错配.qi       '类型不匹配'
check_one 28_turbofish元数错.qi  '参数数量不匹配'
# ── 波2 召回提升（2026-07：载荷类型/常量重赋值/混族数组/模板洞/重载实参）──
check_one 29_枚举载荷类型错_裸构造.qi '类型不匹配'
check_one 30_枚举载荷类型错_限定构造.qi '类型不匹配'
check_one 31_常量重赋值.qi       '不能给常量'
check_one 32_结构体字段值类型错.qi '类型不匹配'
check_one 33_数组字面量混族.qi   '类型不匹配'
check_one 34_模板串洞未定义变量.qi '未定义的变量'
check_one 35_模板串洞未定义函数.qi "未定义的函数 '不存在的函数'"
check_one 36_重载多候选实参错.qi '类型不匹配'
# ── 2026-08：注册表 ptr 返回=字符串（闪购超卖假象的根因）──
check_one 37_模块字符串返回赋整数.qi '类型不匹配'
check_one 38_模块字符串返回传整数形参.qi '类型不匹配'
# ── 2026-08：数组元素门槛从「直接字面量」放宽到「字面量来源」──
check_one 39_数组元素字面量变量混族.qi '类型不匹配'
# ── 2026-08：注册表区分「真整数」与「句柄」，整数返回不再一律沉默 ──
check_one 40_时间整数返回赋字符串.qi '类型不匹配'
check_one 41_字符串下标返回赋字符串.qi '类型不匹配'
check_one 42_句柄返回赋字符串.qi '类型不匹配'
check_one 43_列表大小赋字符串.qi '类型不匹配'
# ── 2026-11：漏写返回（codegen 落底补 返回 0）/ 数值与字符串比较（LLVM 校验失败）──
check_one 44_漏写返回.qi         '走到结尾没有'
check_one 45_整数与字符串比较.qi '不能比较 整数 和 字符串'
# ── 2026-12：匹配用作值表达式时分支写了 返回 或未产出值（避免拖到 codegen 报 初值无值）──
check_one 46_匹配值表达式无产出值.qi '没有产出值'
# ── 2026-12：以前 qi check 放过、到 codegen 才报「代码生成错误」且没有行号 ──
check_one 47_数组方法不存在.qi   '数组 没有方法 `追加`'
check_one 48_数组长度加括号.qi   '是属性，不是方法'
check_one 49_字符串方法不存在.qi '字符串 没有方法 `大写化`'
check_one 50_结构体方法不存在.qi '结构体 `客人` 没有方法 `打招呼`'
check_one 51_匹配漏变体.qi       '缺少 [绿]'
check_one 52_匹配选项漏无.qi     '缺少 [没有]'
check_one 53_匹配变体不存在.qi   '没有变体 方'
# ── 标量当结构体（2026-12：注册中心登录页段错误）──
check_one 54_字符串当结构体传参.qi '这里要的是结构体'
check_one 55_字符串当结构体返回.qi '这里要的是结构体'
check_one 56_字符串当结构体声明与赋值.qi '这里要的是结构体'
check_one 57_字符串当结构体字段值.qi '这里要的是结构体'
check_one 58_字符串当结构体方法实参.qi '这里要的是结构体'
check_one 59_字符串当结构体赋值.qi '这里要的是结构体'
check_one 60_插值里实参类型错.qi '类型不匹配'

rm -f /tmp/红码断言.ll
echo ""
echo "红码断言: $passed/$total 通过, $failed 失败"
[ "$failed" -eq 0 ]
