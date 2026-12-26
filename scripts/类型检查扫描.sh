#!/usr/bin/env bash
# 语义类型检查器·全语料扫描 —— 量化假阳性版图，驱动补全收敛。
#
# 用法：qi/scripts/类型检查扫描.sh [qi二进制路径]
#   默认用 workspace 的 target/debug/qi。
# 输出：每文件的报错行数 + 按类别聚合统计 + 高频未定义名 Top20。
# 原始日志存 /tmp/类型检查扫描.log 供细看。
#
# 原则：语料全部是「已知能编译能跑」的绿码——检查器在其上报的每一条
# 都是假阳性。目标是把本脚本的总报错数打到 0，同时红码套件仍能抓住真错。
set -uo pipefail

# ROOT 默认是 workspace 根。给 qi 单独开的 worktree（~/qi-agents/<字母>/qi）里
# 只有编译器，qi-web / 项目 / aione-spike 都不在 —— 语料会缩到只剩示例，
# 扫出 0 条会给人一种「宽语料也干净」的错觉。这种时候显式指过去：
#   QI_SCAN_ROOT=~/Things/dev/lang/qilang qi/scripts/类型检查扫描.sh <qi二进制>
ROOT="${QI_SCAN_ROOT:-$(cd "$(dirname "$0")/../.." && pwd)}"
QI="${1:-$ROOT/target/debug/qi}"
# 真实项目在 qilang 旁边的 qilang-projects/
PROJECTS="${QI_SCAN_PROJECTS:-$ROOT/../qilang-projects}"

# 本次运行的临时目录：注册中心包 + 各文件的编译产物与输出
TMP=$(mktemp -d) || exit 1
trap 'rm -rf "$TMP"' EXIT
mkdir "$TMP/pkgs" "$TMP/out"

# 没有自己 qi_packages/ 的文件（qi 示例、部分包 examples）用注册中心的最新版，
# 装在临时目录里，不往任何仓库写东西。有 qi_packages/ 的项目用它自己锁定的版本
# （QI_PACKAGES_PATH 优先于 qi_packages/，混用会冒假警告，见下面的 unset）。
PKGS="Web Harness CLI Graph KV 测试 观测 组件 海龟 gRPC"
{
  printf '[包]\n名称 = "scan"\n版本 = "0.1.0"\n\n[依赖]\n'
  for n in $PKGS; do
    # LC_ALL=C：macOS 的 awk 按 locale 排序规则比较，不同的中文词会被当成相等，匹配到表头
    v=$("$QI" 包 搜索 "$n" 2>/dev/null | LC_ALL=C awk -v n="$n" '$1==n{print $2; exit}')
    [ -n "$v" ] || { echo "注册中心查不到包: $n" >&2; exit 1; }
    printf '%s = "%s"\n' "$n" "$v"
  done
} > "$TMP/pkgs/qi.toml" || exit 1
(cd "$TMP/pkgs" && "$QI" 包 安装 >/dev/null) || { echo "从注册中心安装包失败" >&2; exit 1; }
for n in $PKGS; do
  [ -d "$TMP/pkgs/qi_packages/$n" ] || { echo "包没装上: $n" >&2; exit 1; }
done
export QI_PACKAGES_PATH="$TMP/pkgs/qi_packages"
# 扫描只量假阳性，绝不能让 strict（现在的默认档）中止在第一个报错上
export QI_TYPECHECK=warn

LOG=/tmp/类型检查扫描.log
: > "$LOG"

# 语料：全部绿码（示例 + 各包 examples + 真实项目的全部入口）
#
# 2026-08-22 扩面：原来只有示例 + 三个包的 examples + 三个点名的项目文件，
# 覆盖不到 项目/ 底下真正在线上跑的那批（投资面板/小小英语/奇仓/学外语…）。
# 抬默认档位（QI_TYPECHECK 未设 = strict）之前用这份宽语料量过：
# 211 个示例入口 0 条，221 个项目入口 4 条且全是真错。语料窄 = 抬档没底气，
# 所以这里按「带 入口() 的文件」全收，而不是手点几个。
#
# 缺席的目录（独立 git 仓没 clone 全、worktree 里不存在）跳过，但要列出来，
# 免得语料悄悄缩水。
DIRS=(
  "$ROOT/packages/qi-web/examples" "$ROOT/packages/qi-harness/examples"
  "$ROOT/packages/qi-cli/examples" "$ROOT/packages/qi-registry"
  "$ROOT/qi-widgets" "$ROOT/qi-playground"
  "$PROJECTS" "$ROOT/aione/aione-spike"
)
MISSING=()
for d in "$ROOT/qi/examples" "${DIRS[@]}"; do
  [ -d "$d" ] || MISSING+=("$d")
done
FILES=$(
  find "$ROOT/qi/examples" -name '*.qi' 2>/dev/null
  for d in "${DIRS[@]}"; do
    grep -rl "函数 入口()" --include='*.qi' "$d" 2>/dev/null | grep -v qi_packages
  done
)

# 已知坏码：不是检查器误报，是文件本身就编不过，收进语料只会把基线搞脏。
# 每一条都要写清楚为什么，修好了就从这儿删掉。
is_excluded() {
  case "$1" in
    # 重构到一半：取课文/生成语言版/记课文 三处实参个数对不上，compile 本身就失败。
    # 这恰好是宽语料捞出来的**真错**，留个坑位提醒去修。
    */学外语/出一课.qi) return 0 ;;
    # 存量解析错误（意外的标记 `{`），与类型检查无关。
    */qi-todo-web/主程序.qi) return 0 ;;
  esac
  return 1
}

total=0; bad=0; skipped=0
LIST=()
while IFS= read -r f; do
  [ -f "$f" ] || continue
  if is_excluded "$f"; then skipped=$((skipped+1)); continue; fi
  LIST+=("$f")
done <<< "$FILES"
total=${#LIST[@]}

# 并行编译（QI_SCAN_JOBS 可调），每个文件单独的产物和输出，最后按语料顺序合并
export QI TMP
for i in "${!LIST[@]}"; do printf '%s\0%s\0' "$i" "${LIST[$i]}"; done |
  xargs -0 -n 2 -P "${QI_SCAN_JOBS:-8}" bash -c \
    'd=${1%/*}; while [ -n "$d" ]; do [ -d "$d/qi_packages" ] && { unset QI_PACKAGES_PATH; break; }; d=${d%/*}; done
     "$QI" compile "$1" -o "$TMP/out/$0.ll" 2>&1 | grep -E "^(错误|警告)：" > "$TMP/out/$0.log"; rm -f "$TMP/out/$0.ll"'
for i in "${!LIST[@]}"; do
  if [ -s "$TMP/out/$i.log" ]; then
    bad=$((bad+1))
    echo "### ${LIST[$i]}" >> "$LOG"
    cat "$TMP/out/$i.log" >> "$LOG"
  fi
done

echo "==================== 类型检查扫描结果 ===================="
echo "语料: $total 文件 | 有报错: $bad 文件 | 已知坏码跳过: $skipped"
for d in ${MISSING[@]+"${MISSING[@]}"}; do echo "缺席未扫: $d"; done
echo ""
echo "--- 按类别聚合 ---"
printf "未定义函数     : %s\n" "$(grep -o "未定义的函数 '[^']*'" "$LOG" | wc -l | tr -d ' ')"
printf "未定义变量     : %s\n" "$(grep -o '未定义的变量' "$LOG" | wc -l | tr -d ' ')"
printf "类型不匹配     : %s\n" "$(grep -o '类型不匹配' "$LOG" | wc -l | tr -d ' ')"
printf "参数数量不匹配 : %s\n" "$(grep -o '参数数量不匹配' "$LOG" | wc -l | tr -d ' ')"
printf "漏写返回       : %s\n" "$(grep -o '走到结尾没有' "$LOG" | wc -l | tr -d ' ')"
printf "比较两边类型不同: %s\n" "$(grep -o '不能比较' "$LOG" | wc -l | tr -d ' ')"
echo ""
echo "--- 高频未定义函数 Top20 ---"
grep -o "未定义的函数 '[^']*'" "$LOG" | sort | uniq -c | sort -rn | head -20
echo ""
echo "--- 高频未定义变量 Top20 ---"
grep -o '未定义的变量 `[^`]*`' "$LOG" | sed 's/未定义的变量 //' | sort | uniq -c | sort -rn | head -20
echo ""
echo "原始日志: $LOG"
