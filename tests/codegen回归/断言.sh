#!/usr/bin/env bash
# codegen 回归断言 —— 四个已修 codegen 真 bug 的行为契约：
#   ① 嵌套块同名变量遮蔽（01/02/03，02 额外查 QI_RC_REPORT 零泄漏）
#   ② 模块限定重名函数分发确定性（04 编译 5 次输出一致 + 07 错模块必须报错）
#   ③ 内建 长度 对 字符串/自己.字段 的分发（05）
#   ④ `x 作为 T` 类型转换表达式（06）
#   ⑤ 跨包同名函数：写了限定名就不该报歧义（08），不写仍要报（09）
#   ⑥ 导入不存在的标准库模块必须当场报错（10）——以前靠别名撞名能蒙混过关
#   ⑦ 选择性导入消歧要认「导入路径 ≠ 声明包名」（11，甲/乙.qi 声明 `包 乙;`），
#     不写选择性导入时歧义防线照旧（12）——以前只按全路径/首段对包名，末段缺失，
#     `导入 甲.乙::{X}` 写了也白写还照样报歧义，而报错建议的正是这个写法
#   ⑧ C 回调（22 + C回调/23~26）：顶层函数当裸函数指针传给 libc qsort 要真能排序，
#     闭包 / 元数不符 / 返回不符 / 签名含字符串这四种一律编译期拒绝 ——
#     放过去都是运行期随机段错误或静默读坏内存，比编译失败糟得多
#   ⑩ 协程 llvm.coro.end 签名跟着链接的 LLVM 走（32）：LLVM 21 返回 i1、
#     LLVM 22 返回 void，写死一边另一边就在模块校验期炸，且只有真协程程序才炸
#   ⑪ 写了包限定名的调用不被内建原语劫持（33）：用户包定义 长度 时，
#     `几何.长度(v)` 要调到用户那个（模长），裸 `长度(v)` 仍是内建（元素个数）。
#     旁边 数组长度 那条拦截一直带 module_qualifier 守卫，长度 这条漏了 ——
#     两个都返回数字，抢错了不报错也不崩，只是值悄悄变成元素个数
#   ⑫ 用户包与标准库模块**重名**时，别名调用要解析到标准库那个（34）：
#     qi-grpc 是 `包 gRPC;` + `导入 标准库.gRPC 作为 运行时`，两边都有
#     调用带元数据 / 开流。守卫只按「函数按包 有没有同名函数」让路的话，
#     标准库调用会被本包同名函数截走，报的是 LLVM「Incorrect number of
#     arguments」—— 跟重名八竿子打不着，极难往这儿想
#   ⑬ 同一接收器类型上同名方法按元数重载（35）：方法表键与 LLVM 符号都要带元数，
#     否则第二个同名方法盖掉第一个的签名，调短的那个报「缺少第 N 个形参」——
#     自由函数早就能按元数重载，方法不能是不一致
#   ⑭ 非入口模块里「本模块函数当函数值」不被同名导入包函数顶掉（36）：
#     函数值签名索引表原来按**裸名**建键、先登记的赢，而导入包先于本地模块登记。
#     本地 删一条(上下文) 传给 提交 时会按包里那个四参 删一条 的元数去 mangle，
#     报「trampoline 目标缺失: _Z_...#4」—— 跟撞名毫无字面联系。入口模块碰不到
#     （它先于包登记），所以只有拆了模块的多文件项目才中招
#   ⑮ 闭包捕获要穿过插值串、数组下标/字面量、结构体字面量、嵌套闭包（37）：
#     捕获分析只认 17 种节点，其余落兜底被吞，外层变量只在这些位置出现就漏捕，
#     报「未声明的变量」。插值串最要命 —— 字符串一律用模板串，写闭包必撞
#   ⑯ 插值洞里能直接写字符串字面量（38）：预处理链每个 pass 原来都「碰到 " 就读到
#     下一个 "」，洞里的 "1" 把外层串截断，报「插值未闭合」。还要保证洞里字面量的
#     全角冒号不被全角冒号那一 pass 改掉。洞里写 \" 以前静默输出空串，改为报错（39）
#   ⑰ 字符串插值降成一次 qi_string_format_parts（41）：数值洞直接格式化进结果、
#     N 段一次分配；输出与老 `+` 链逐字节一致，洞里新建的临时串要释放、变量不许
#     释放 —— 跑 QI_RC_REPORT=1 查零泄漏（顺带抓到 填充模板 结果每次漏一条串）
#   ⑱ 整数字面量 0x / 0b / 下划线分组（42），超出 64 位要报错（48）
#   ⑲ 可增长数组 数组<T>() + 添加 / 弹出（43）：整数/浮点/布尔/字符串/结构体元素、
#     结构体字段里的数组、共享时写时复制、遍历中修改遍历快照；QI_RC_REPORT 全 0。
#     元素类型放错（46）、接收者是临时值没法写回（47）必须编译期报错
#   ⑳ 新建 是上下文关键字（44）：函数名 / 方法名 / 变量名都能叫 新建
#   ㉑ 字符串.字节 / 清空字符串列表 / 清空浮点列表 / 进程.参数（45）
#   ㉒ 字符值在插值 / 打印 / `+` 拼接里按字符输出（49）：后端类型格里 字符 就是
#     i64 码点，`"${'中'}"` 以前输出 20013。旁表记字符槽，显示处查（char_display.rs）
#   ㉔ 运行期安全（60~64）：整数除零、数组越界（读/写/负下标/空数组）抛可捕获
#     异常而不是给垃圾或段错误；INT64_MIN / -1 回绕；嵌套数组 数组<数组<T>>
#     取元素不再让编译器 panic、链式下标读写可用；字符串不许下标；没人接时
#     qi run 报「程序崩溃」而不是「代码生成错误」
#   ㉓ 本地时区一族（50 + 本地时区/东八区）：本地时间() 以前就是 现在()，
#     时间.时(时间.本地时间()) 在北京 9 点给 1。50 只断言与时区无关的恒等式；
#     东八区的具体数字用 TZ=Asia/Shanghai 另跑（Windows 不认 TZ，跳过）
#   ⑨ 无限定内置原语给用户同名函数让路（28）：`完成` / `加锁` / `获取时间` /
#     `取消协程` 这些短裸名以前排在用户函数**之前**解析，用户定义了同名函数就
#     静默绑到运行时 FFI 上 —— 有类型标注报「聚合类型 vs 标量」（指错方向），
#     没标注直接段错误。撞名时元数不符也不许 panic，要报清楚（29）
#
# 用法：qi/tests/codegen回归/断言.sh [qi二进制路径]
#   默认用 workspace 的 target/debug/qi。
# 注意 macOS bash 3.2：shell 变量名一律 ASCII。
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"
QI="${1:-$ROOT/target/debug/qi}"
# 下面有检查要 cd 进用例目录再跑，相对路径（Windows CI 传 target/release/qi.exe）会失效
case "$QI" in /*) ;; *) QI="$(pwd)/$QI" ;; esac
export QI_PACKAGES_PATH="${QI_PACKAGES_PATH:-$ROOT/qi_packages}"

# 限时执行。**macOS 没有 GNU timeout** —— 那是 coreutils 带的，
# brew install coreutils 之后才有（还可能只叫 gtimeout）。CI 的 macos runner
# 上没有，于是每条用例都 rc=127「command not found」，整套 0/11 全红，
# 而报错长得像编译器坏了。我本地装了 coreutils 所以一直看不出来。
# 没有就退化成不限时跑：宁可挂住等 job 超时，也别假装是用例失败。
# 注意 macOS bash 3.2：函数名一律 ASCII。
if command -v timeout >/dev/null 2>&1; then
    run_limited() { timeout 120 "$@"; }
elif command -v gtimeout >/dev/null 2>&1; then
    run_limited() { gtimeout 120 "$@"; }
else
    run_limited() { "$@"; }
fi

total=0
passed=0
failed=0

# ── 正向用例：运行输出与 .期望 逐字节一致 ──
for f in "$HERE"/0[1-68]_*.qi "$HERE"/11_*.qi "$HERE"/22_*.qi "$HERE"/27_*.qi "$HERE"/28_*.qi "$HERE"/30_*.qi "$HERE"/31_*.qi "$HERE"/32_*.qi "$HERE"/33_*.qi "$HERE"/34_*.qi "$HERE"/35_*.qi "$HERE"/36_*.qi "$HERE"/37_*.qi "$HERE"/38_*.qi "$HERE"/41_*.qi "$HERE"/4[2-5]_*.qi "$HERE"/49_*.qi "$HERE"/50_*.qi "$HERE"/6[0-2]_*.qi "$HERE"/8[35689]_*.qi "$HERE"/9[0-9]_*.qi "$HERE"/10[0-9]_*.qi "$HERE"/11[0-9]_*.qi "$HERE"/12[3-9]_*.qi "$HERE"/13[0-9]_*.qi; do
    name=$(basename "$f")
    expect="${f%.qi}.期望"
    total=$((total+1))
    # 两边都 tr -d '\r' 再比。Windows 上 git 默认 core.autocrlf=true，
    # 检出到 runner 的 .期望 文件行尾是 CRLF，而程序输出是 LF ——
    # 于是每条正例都「值完全正确却报输出不符」，最难看的那种红。
    actual=$(run_limited "$QI" run "$f" 2>/dev/null | tr -d '\r')
    rc=$?
    if [ $rc -ne 0 ]; then
        echo "FAIL $name (运行失败 rc=$rc)"
        failed=$((failed+1))
        continue
    fi
    # 直接比字符串，不走 `diff <(...)`：进程替换在 git-bash(MSYS) 上不可靠，
    # 而且 $() 已经把两边的尾随换行都吃掉了，比出来的语义一样。
    expect_text=$(tr -d '\r' < "$expect")
    if [ "$actual" != "$expect_text" ]; then
        echo "FAIL $name (输出不符)"
        echo "  期望: $(tr '\n' ' ' < "$expect")"
        echo "  实际: $(printf '%s' "$actual" | tr '\n' ' ')"
        failed=$((failed+1))
        continue
    fi
    # 02：ARC 遮蔽变体 / 41：插值一次分配（洞里临时串的释放）——
    # QI_RC_REPORT=1 下活跃对象/字符串/闭包必须全 0
    if [ "$name" = "02_遮蔽_字符串ARC.qi" ] || [ "$name" = "41_插值一次分配.qi" ] \
        || [ "$name" = "43_可增长数组.qi" ] || [ "$name" = "45_标准库小缺口.qi" ] \
        || [ "$name" = "49_字符按字符显示.qi" ] || [ "$name" = "60_整数除零可捕获.qi" ] \
        || [ "$name" = "61_数组越界可捕获.qi" ] || [ "$name" = "62_嵌套数组.qi" ] \
        || [ "$name" = "92_链式下标赋值与匹配表达式.qi" ] || [ "$name" = "93_泛型字典.qi" ] \
        || [ "$name" = "94_函数值容器.qi" ] || [ "$name" = "95_JSON编解码糖.qi" ] \
        || [ "$name" = "96_工具注解与取消令牌.qi" ] || [ "$name" = "97_任意表达式直接调用.qi" ] \
        || [ "$name" = "98_延迟清理语句.qi" ] || [ "$name" = "99_传播与空合并运算.qi" ] \
        || [ "$name" = "100_轻量元组与解构遍历.qi" ] || [ "$name" = "101_结构体弱引用字段.qi" ] \
        || [ "$name" = "102_匹配区间或模式与数组切片.qi" ] || [ "$name" = "103_中文优雅语法.qi" ] \
        || [ "$name" = "104_中文插值符号.qi" ] || [ "$name" = "105_繁体中文语法.qi" ] \
        || [ "$name" = "106_纯英文语法.qi" ] || [ "$name" = "107_丢弃绑定与块闭包推导.qi" ] \
        || [ "$name" = "108_JSON字典编解码.qi" ] || [ "$name" = "110_数组高阶与现代文件.qi" ] \
        || [ "$name" = "111_包命名空间与限定类型.qi" ] \
        || [ "$name" = "123_容器类型实参各用各的.qi" ] || [ "$name" = "124_JSON布尔认数字.qi" ] \
        || [ "$name" = "125_泛型调用直接运算.qi" ] || [ "$name" = "126_匹配临时值提前离开.qi" ] \
        || [ "$name" = "127_字符串原地追加.qi" ] || [ "$name" = "128_数组高阶在长循环里.qi" ] \
        || [ "$name" = "129_字面量内联追加.qi" ] || [ "$name" = "130_布尔拼进字符串.qi" ]; then
        rc_line=$(QI_RC_REPORT=1 run_limited "$QI" run "$f" 2>&1 | grep '\[qi-rc\]')
        if ! echo "$rc_line" | grep -q '活跃对象=0 活跃字符串=0 活跃闭包=0'; then
            echo "FAIL $name (RC 泄漏: $rc_line)"
            failed=$((failed+1))
            continue
        fi
    fi
    echo "PASS $name"
    passed=$((passed+1))
done

# ── 并发（70~79）：先编译再直接跑二进制，限时 30 秒 ──
#   ㉔ 带缓冲通道写满后，goroutine / 入口 的发送要阻塞到对端腾位（70）：以前非协程
#     上下文调 try_send 不看返回值，写满后的值直接丢了，接收方永远等不到，整个程序挂住
#   ㉕ `<- ch` 与 选择 的 `情况 名 := <- ch:` 按通道元素类型推断（71）：创建表达式
#     里存的是 通道<T> 整体而不是 T，推不出来退回整数，字符串通道收到指针地址
# 挂住必须变成**失败**，不能把 CI 拖到 job 超时。不走 `qi run`：限时只杀得到
# 直接子进程，qi run 再起的那个程序会变孤儿、还攥着管道，$( ) 照样等下去。
# macOS 没有 timeout 时用 perl 的 alarm（exec 后计时器还在，到点 SIGALRM 杀掉程序）。
if command -v timeout >/dev/null 2>&1; then
    run_short() { timeout 30 "$@"; }
elif command -v gtimeout >/dev/null 2>&1; then
    run_short() { gtimeout 30 "$@"; }
elif command -v perl >/dev/null 2>&1; then
    run_short() { perl -e 'alarm shift; exec @ARGV or die "exec: $!"' 30 "$@"; }
else
    run_short() { "$@"; }
fi
for f in "$HERE"/7[0-9]_*.qi; do
    [ -f "$f" ] || continue
    name=$(basename "$f")
    expect="${f%.qi}.期望"
    total=$((total+1))
    bin="/tmp/codegen回归_并发.bin"
    rm -f "$bin" "$bin.exe"
    build_err=$(run_limited "$QI" compile "$f" -o "$bin" 2>&1)
    if [ $? -ne 0 ]; then
        echo "FAIL $name (编译失败: $(echo "$build_err" | head -3 | tr '\n' ' '))"
        failed=$((failed+1))
        continue
    fi
    [ -f "$bin" ] || bin="$bin.exe"
    actual=$(run_short "$bin" 2>/dev/null | tr -d '\r')
    rc=$?
    if [ $rc -ne 0 ]; then
        echo "FAIL $name (运行失败或超时 rc=$rc)"
        failed=$((failed+1))
        continue
    fi
    expect_text=$(tr -d '\r' < "$expect")
    if [ "$actual" != "$expect_text" ]; then
        echo "FAIL $name (输出不符)"
        echo "  期望: $(tr '\n' ' ' < "$expect")"
        echo "  实际: $(printf '%s' "$actual" | tr '\n' ' ')"
        failed=$((failed+1))
        continue
    fi
    if [ "$name" = "71_通道接收按元素类型.qi" ]; then
        rc_line=$(QI_RC_REPORT=1 run_short "$bin" 2>&1 | grep '\[qi-rc\]')
        if ! echo "$rc_line" | grep -q '活跃对象=0 活跃字符串=0 活跃闭包=0'; then
            echo "FAIL $name (RC 泄漏: $rc_line)"
            failed=$((failed+1))
            continue
        fi
    fi
    echo "PASS $name"
    passed=$((passed+1))
done
rm -f /tmp/codegen回归_并发.bin /tmp/codegen回归_并发.bin.exe

# ── 东八区：本地时区一族的具体数字（Windows 的 chrono 不读 TZ，跳过）──
case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*) echo "SKIP 本地时区/东八区 (Windows 不认 TZ)" ;;
    *)
        total=$((total+1))
        tz_actual=$(TZ=Asia/Shanghai run_limited "$QI" run "$HERE/本地时区/东八区.qi" 2>/dev/null | tr -d '\r')
        tz_expect=$(tr -d '\r' < "$HERE/本地时区/东八区.期望")
        if [ "$tz_actual" = "$tz_expect" ]; then
            echo "PASS 本地时区/东八区"
            passed=$((passed+1))
        else
            echo "FAIL 本地时区/东八区 (输出不符)"
            echo "  期望: $tz_expect"
            echo "  实际: $tz_actual"
            failed=$((failed+1))
        fi
        ;;
esac

# ── 编译确定性：同一源码编译 5 次，产物 md5 完全一致 ──
#   04：模块限定分发（最早的那条）
#   40：出口释放 RC 局部 / main 出口释放 RC 全局 / 协程 cleanup —— 三处原来都直接
#       iter() 一张 HashMap，release 顺序跟着随机哈希种子走，全仓 1528 个程序里
#       385 个连编两次产物不同
det_check() {
    total=$((total+1))
    det_src="$1"
    det_tag="$2"
    det_ok=1
    first_md5=""
    # **每次都编到同一个输出路径**。以前是 det_1..det_5 五个不同文件名 ——
    # 在 Windows 上这本身就会让产物不同：PE 的导出表里存着模块名（= 输出文件名），
    # 名字一换字节就变，跟 codegen 确不确定毫无关系。同名重编照样能测出真问题
    # （5 次编译跨越秒边界，时间戳类的不确定性一样会暴露）。
    out="/tmp/codegen回归_det.bin"
    det_why=""
    det_md5s=""
    for i in 1 2 3 4 5; do
        # 同时比 IR（QI_EMIT_LL）：二进制不同时，IR 能直接指出差在哪个函数。
        det_err=$(QI_EMIT_LL=/tmp/codegen回归_det.ll run_limited "$QI" compile "$det_src" -o "$out" 2>&1)
        if [ $? -ne 0 ]; then
            det_ok=0
            det_why="第 $i 次编译失败: $(echo "$det_err" | head -3 | tr '\n' ' ')"
            break
        fi
        m=$(md5 -q "$out" 2>/dev/null || md5sum "$out" | cut -d' ' -f1)
        m_ir=$(md5 -q /tmp/codegen回归_det.ll 2>/dev/null || md5sum /tmp/codegen回归_det.ll | cut -d' ' -f1)
        m="$m/$m_ir"
        det_md5s="$det_md5s $m"
        # 留一份副本：不一致时要拿它指出**差在第几个字节**，
        # 否则只知道「不一致」，得再烧一轮 CI 才知道是时间戳还是别的。
        cp "$out" "/tmp/codegen回归_det_副本$i.bin" 2>/dev/null
        if [ -z "$first_md5" ]; then first_md5="$m"
        # 只记**第一处**不一致：原来没有 break、每次覆盖，永远报「第 5 次」，
    # 看上去像前四次都一致、只是偶发 —— 实际是每次都不同。
    elif [ "$m" != "$first_md5" ] && [ $det_ok -eq 1 ]; then det_ok=0; det_why="第 $i 次与第 1 次不同"
        fi
    done
    if [ $det_ok -eq 1 ]; then
        echo "PASS ${det_tag}(编译5次产物一致)"
        passed=$((passed+1))
    else
        echo "FAIL ${det_tag}(编译5次产物不一致或编译失败: ${det_why})"
        echo "  各次 md5:${det_md5s}"
        if [ -f /tmp/codegen回归_det_副本1.bin ] && [ -f /tmp/codegen回归_det_副本2.bin ]; then
            echo "  头 20 处差异（字节偏移 十进制，1 起）:"
            cmp -l /tmp/codegen回归_det_副本1.bin /tmp/codegen回归_det_副本2.bin 2>&1 | head -20 | sed 's/^/    /'
        fi
        failed=$((failed+1))
    fi
    rm -f /tmp/codegen回归_det.bin /tmp/codegen回归_det.ll /tmp/codegen回归_det.lib /tmp/codegen回归_det.exp \
          /tmp/codegen回归_det_副本*.bin
}
det_check "$HERE/04_模块限定分发确定性.qi" "04"
det_check "$HERE/40_编译确定性_RC局部全局协程.qi" "40"
# 并行机器码生成（按函数切片、多线程、多个目标文件）也必须确定：分片数固定、
# 装箱平局按编号。小程序默认不切，这里强制切 4 份。
QI_CODEGEN_PARTITIONS=4 det_check "$HERE/40_编译确定性_RC局部全局协程.qi" "40并行codegen"

# ── 红码：必须报错的用例 ──
#
# 每个用例一行「文件名|错误里必须出现的关键词」。原来每一条都手抄一段十几行的
# if/else，加一条就复制粘贴一次 —— 而抄错了（比如忘改变量名）**不会报错，
# 只是那一条永远 PASS**。
# shell 标识符一律 ASCII。bash 的变量名**根本不接受非 ASCII** ——
# `红码用例=(` 报的是「未预期的记号 newline 附近有语法错误」，
# 一眼看不出是名字的问题。（部署脚本里踩过同一个坑。）
#
# 用位置参数而不是数组 + read：`set -u` 下 read 少读一个字段就报
# 「case_kw: 未绑定的变量」，跟用例本身毫无关系。
#
# ⚠ 变量后面紧跟全角标点要写 ${case_kw} —— `"…「$case_kw」…"` 里那个 」
# 会被 bash **吃进变量名**，报 "case_kw?: 未绑定的变量"（? 就是那半个字符），
# 一眼看不出是花括号的问题。部署脚本里的 `$one.qi` 是同一个坑。
set -- \
  "07_限定错模块_必须报错.qi::没有函数" \
  "10_导入不存在的标准库模块_必须报错.qi::标准库里没有模块" \
  "09_跨包同名_裸调用_必须报错.qi::歧义" \
  "12_跨包同名_无选择性导入_必须报错.qi::歧义" \
  "同文件重名/19_同文件重名_必须报错.qi::无法按元数区分" \
  "公开同名/20_公开同名_必须报错.qi::无法按元数区分" \
  "结构体喂标量/21_结构体喂给标量_必须报错.qi::把结构体传给了标量形参" \
  "C回调/23_C回调_闭包_必须报错.qi::不是无捕获顶层函数" \
  "C回调/24_C回调_元数不符_必须报错.qi::元数不符" \
  "C回调/25_C回调_返回不符_必须报错.qi::返回类型不符" \
  "C回调/26_C回调签名含字符串_必须报错.qi::不能出现在 C 回调签名里" \
  "29_内置元数不符_必须报错.qi::需要 2 个实参" \
  "39_插值洞里转义引号_必须报错.qi::字符串直接写引号、不用转义" \
  "46_添加元素类型不符_必须报错.qi::添加 的元素类型不对" \
  "47_添加接收者是临时值_必须报错.qi::接收者必须是变量或结构体字段" \
  "48_十六进制超出64位_必须报错.qi::超出 64 位" \
  "63_字符串下标_必须报错.qi::字符串不能用下标" \
  "80_漏写返回_必须报错.qi::走到结尾没有 \`返回\`" \
  "81_匹配臂漏返回_必须报错.qi::函数 \`名字\` 声明返回 字符串" \
  "82_方法漏返回_必须报错.qi::方法 \`首个大于\` 声明返回 整数" \
  "84_整数与字符串比较_必须报错.qi::不能比较 整数 和 字符串" \
  "87_字典长度加括号_必须报错.qi::是属性，不是方法" \
  "121_代码生成错误带位置_必须报错.qi::121_代码生成错误带位置_必须报错.qi:6:5 数组的 添加 要 1 个参数"

for one in "$@"; do
    case_file=${one%%::*}
    case_kw=${one##*::}
    total=$((total+1))
    if [ ! -f "$HERE/$case_file" ]; then
        echo "FAIL $case_file (用例文件不存在)"
        failed=$((failed+1))
        continue
    fi
    out=$(run_limited "$QI" compile "$HERE/$case_file" -o /tmp/codegen回归_红码.bin 2>&1)
    rc=$?
    rm -f /tmp/codegen回归_红码.bin
    if [ $rc -ne 0 ] && echo "$out" | grep -q "$case_kw"; then
        echo "PASS $case_file"
        passed=$((passed+1))
    else
        echo "FAIL $case_file (rc=$rc 期望含「${case_kw}」，实际: $(echo "$out" | head -1))"
        failed=$((failed+1))
    fi
done

# ── 运行期错误没人接（64）：进程以「未捕获的异常」中止，qi run 要说「程序崩溃」
#    而不是以前的「代码生成错误: 程序运行失败，退出码: None」。Windows 上 abort
#    是退出码 3 不是信号，只查消息本体。
total=$((total+1))
crash_out=$(run_limited "$QI" run "$HERE/64_未捕获越界_进程中止.qi" 2>&1)
crash_rc=$?
if [ $crash_rc -ne 0 ] && echo "$crash_out" | grep -q "未捕获的异常: 下标越界：下标 3，长度 3" \
    && ! echo "$crash_out" | grep -q "代码生成错误"; then
    echo "PASS 64_未捕获越界_进程中止.qi"
    passed=$((passed+1))
else
    echo "FAIL 64_未捕获越界_进程中止.qi (rc=$crash_rc 输出: $(echo "$crash_out" | tr '\n' ' '))"
    failed=$((failed+1))
fi

# ── 字典并发写没加锁（120）：必须报「致命错误」并中止，不能静默崩溃或丢数据。
#    加了锁的正确写法不许误报，见正向用例 112。
total=$((total+1))
race_out=$(run_limited "$QI" run "$HERE/120_字典并发写_进程中止.qi" 2>&1)
race_rc=$?
if [ $race_rc -ne 0 ] && echo "$race_out" | grep -q "致命错误: 多个任务同时修改同一个字典"; then
    echo "PASS 120_字典并发写_进程中止.qi"
    passed=$((passed+1))
else
    echo "FAIL 120_字典并发写_进程中止.qi (rc=$race_rc 输出: $(echo "$race_out" | head -3 | tr '\n' ' '))"
    failed=$((failed+1))
fi

# ── 类型错误的诊断格式（80 复用）：用户代码里的普通错误，不能顶着「代码生成错误」
# 的帽子、也不能劝人去开 issue —— 初学者会以为编译器坏了。行首是
# 「错误：文件:行:列」，误报逃生口只说一行。
total=$((total+1))
diag_out=$(cd "$HERE" && run_limited "$QI" compile 80_漏写返回_必须报错.qi -o /tmp/codegen回归_诊断.bin 2>&1)
rm -f /tmp/codegen回归_诊断.bin
diag_first=$(printf '%s\n' "$diag_out" | head -1)
if printf '%s' "$diag_out" | grep -qE '代码生成错误|开一个 issue|\[类型检查\]'; then
    echo "FAIL 类型错误诊断格式 (还带着内部错误的措辞: $(printf '%s' "$diag_out" | tr '\n' ' '))"
    failed=$((failed+1))
elif [ "$diag_first" != "错误：80_漏写返回_必须报错.qi:5:1 函数 \`绝对值\` 声明返回 整数，但有路径走到结尾没有 \`返回\`" ]; then
    echo "FAIL 类型错误诊断格式 (首行: $diag_first)"
    failed=$((failed+1))
elif [ "$(printf '%s\n' "$diag_out" | grep -c 'QI_TYPECHECK')" -ne 1 ]; then
    echo "FAIL 类型错误诊断格式 (误报逃生口应该只说一次)"
    failed=$((failed+1))
else
    echo "PASS 类型错误诊断格式"
    passed=$((passed+1))
fi

echo "codegen回归: $passed/$total 通过"
[ $failed -eq 0 ] || exit 1
