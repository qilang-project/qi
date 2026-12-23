//! `qi 绑定` —— C 头文件 → qi 外部块绑定生成器（bindgen）。
//!
//! 手写 `外部 "z" { 函数 compress(...): 整数; }` 一两个函数还行，接一整个 C 库
//! （zlib 60 个函数、sqlite3 两百多个）就不可能了。这里把头文件交给 clang，
//! 让**它**去解析 C（预处理器、typedef、宏、平台条件编译全在里面），我们只读它
//! 吐出来的 AST JSON，翻译成 qi 的外部块。
//!
//! ```text
//! qi 绑定 /usr/include/zlib.h --库 z -o zlib绑定.qi
//! qi 绑定 sqlite3.h --库 sqlite3 --前缀 sqlite3_ -o sqlite绑定.qi
//! ```
//!
//! ## 为什么不自己写 C parser
//!
//! C 的声明语法（`int (*fp[3])(char*)`）、宏、`#if` 平台分支、typedef 链 ——
//! 自己写一个能对付真实系统头文件的解析器是几万行的事，而且永远比 clang 差。
//! `clang -Xclang -ast-dump=json -fsyntax-only` 现成、快（zlib.h 2MB JSON 约 60ms）、
//! 已经把 typedef 和条件编译都解开了。宏常量走另一趟 `clang -E -dD`
//! （AST 里没有宏，`-dD` 会把 `#define` 原样留在输出里，配合行标记还能知道
//! 每个宏出自哪个文件）。
//!
//! ## 边界：什么生成、什么跳过
//!
//! 跳过的一律记进生成文件顶部的「跳过清单」，不静默丢 —— 用户得知道
//! 这个库有哪几个函数是这台生成器给不出来的，好手写补上。
//!
//! - **变参函数**（`printf` 类）：qi 外部块不支持变参，`登记外部函数` 会直接报错。
//! - **按值传/返结构体**：qi v2 其实支持「≤16 字节、字段全标量」的小结构体，
//!   但那要求生成端同时产出 `类型 X { ... }` 声明并算准 C 的布局与大小
//!   （clang 的 AST JSON 不给字段偏移/大小），算错就是静默的 ABI 错位。
//!   v1 一律跳过并记录，需要的人按 `examples/advanced/FFI与导出库/指针与结构体返回.qi` 手写。
//! - **头文件里带函数体的定义**（`static inline`）：那些符号根本不在 .so/.a 里，
//!   声明出来只会在链接期报 undefined symbol，跳过更诚实。
//! - **`va_list` / `_Complex` / `__int128` / 嵌套函数指针**：没有对应的 qi 类型。
//!
//! ## 一个必须知道的坑：C 的 int 返回
//!
//! qi 的 整数 是 64 位，C 的 int 是 32 位。C 函数返回 `int` 时只写寄存器的低 32 位
//! （x86-64 写 eax、arm64 写 w0，两边都会把高 32 位清零），qi 按 64 位读回来，
//! 于是 `-1` 变成 4294967295。这不是本生成器引入的，手写外部块一样会踩，
//! 但绑定一次几百个函数会把它放大 —— 所以凡是 C 侧返回窄有符号整数的函数，
//! 生成的行尾都标一个 `// C:int 返回`，文件头也写清楚怎么把它转回负数。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

mod types;

use types::{
    get_type_str, is_narrow_signed_int, map_c_type, parse_numeric_macro, resolve_typedef,
    split_ret_type, TypeMapping, TypePos,
};

/// 生成选项（由 CLI 层填好后交给 [`运行`]）。
pub struct BindgenOptions {
    /// C 头文件路径。
    pub header: PathBuf,
    /// 外部块的库名（`外部 "<库>"`）。空串表示不额外链接。
    pub library: String,
    /// 只收这些前缀的函数（可给多个，任一命中即收）。空 = 全收。
    pub prefix: Vec<String>,
    /// 连被 `#include` 进来的头文件里的声明一起收（默认只收目标头文件自身的）。
    pub all_headers: bool,
    /// 不生成 `常量`（宏 + 枚举）。
    pub no_consts: bool,
    /// 透传给 clang 的 `-I` 目录。
    pub include_dirs: Vec<PathBuf>,
    /// 透传给 clang 的任意其他参数（`-D`、`-std=` 等）。
    pub clang_args: Vec<String>,
    /// 记进生成文件注释的命令行原文。
    pub cmdline: String,
}

/// 生成结果：qi 源码文本 + 统计（CLI 层打摘要用）。
pub struct BindgenOutput {
    pub source: String,
    pub fn_count: usize,
    pub const_count: usize,
    pub skip_count: usize,
}

/// 一条生成出来的外部函数。
struct ExternFnDecl {
    name: String,
    params: Vec<(String, TypeMapping)>,
    ret: TypeMapping,
    /// C 侧返回的是窄有符号整数（int/short/…）—— 行尾要标注。
    narrow_ret: bool,
}

/// 一条常量（宏或枚举值）。
struct ConstItem {
    name: String,
    val: String,
    source_url: &'static str,
}

/// 被跳过的东西：名字 + 人话原因。
struct SkippedItem {
    name: String,
    reason: String,
}

// ───────────────────────── 入口 ─────────────────────────

/// 跑一次生成。所有失败都返回人话错误（CLI 层直接打出去）。
pub fn run_bindgen(opts: &BindgenOptions) -> Result<BindgenOutput, String> {
    let header = opts
        .header
        .canonicalize()
        .map_err(|e| format!("读不到头文件 {:?}：{}", opts.header, e))?;

    let ast = dump_clang_ast(&header, opts)?;
    let tu = ast
        .get("inner")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "clang 的 AST JSON 里没有顶层声明（inner）—— 头文件是空的？".to_string())?;

    let alias_table = collect_typedefs(tu);

    let mut fn_table: Vec<ExternFnDecl> = Vec::new();
    let mut const_table: Vec<ConstItem> = Vec::new();
    let mut skip_list: Vec<SkippedItem> = Vec::new();
    let mut seen_fns: HashSet<String> = HashSet::new();
    let mut seen_consts: HashSet<String> = HashSet::new();

    // clang 的 JSON 位置信息是「变了才打」的增量编码：同一个文件里连续几个声明，
    // 只有第一个带 file 字段。所以得按文档顺序走一遍，自己维护「当前文件」。
    // glibc 把声明拆进 bits/*.h，只认「文件名相等」会一个函数都收不到。
    let direct_include = direct_includes(opts, &header);
    let mut current_file = String::new();
    for node in tu {
        if let Some(l) = node.get("loc") {
            collect_header_files(l, &mut current_file);
        }
        let node_file = current_file.clone();
        // 先把子树走完（保持文件跟踪对下一个兄弟节点准确），再处理本节点。
        if let Some(r) = node.get("range") {
            collect_header_files(r, &mut current_file);
        }
        if let Some(inner) = node.get("inner").and_then(|v| v.as_array()) {
            for child in inner {
                walk_ast_subtree(child, &mut current_file);
            }
        }

        if !opts.all_headers && !belongs_to_header(&node_file, &header, &direct_include) {
            continue;
        }
        if node.get("isImplicit").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }

        match node.get("kind").and_then(|v| v.as_str()) {
            Some("FunctionDecl") => collect_functions(
                node,
                &alias_table,
                opts,
                &mut seen_fns,
                &mut fn_table,
                &mut skip_list,
            ),
            Some("EnumDecl") if !opts.no_consts => {
                collect_enums(node, &mut seen_consts, &mut const_table)
            }
            _ => {}
        }
    }

    if !opts.no_consts {
        collect_macros(opts, &header, &mut seen_consts, &mut const_table)?;
    }

    // 常量名与函数名撞了就让函数赢（函数是主角），常量改记进跳过清单。
    let fn_name_set: HashSet<&str> = fn_table.iter().map(|f| f.name.as_str()).collect();
    let mut keep_consts = Vec::new();
    for c in const_table {
        if fn_name_set.contains(c.name.as_str()) {
            skip_list.push(SkippedItem {
                name: c.name,
                reason: "常量名与同名函数冲突（外部函数与常量共用命名空间）".to_string(),
            });
        } else {
            keep_consts.push(c);
        }
    }

    let source = render_qi_bindings(opts, &header, &fn_table, &keep_consts, &skip_list);
    Ok(BindgenOutput {
        source,
        fn_count: fn_table.len(),
        const_count: keep_consts.len(),
        skip_count: skip_list.len(),
    })
}

// ───────────────────────── clang 调用 ─────────────────────────

fn clang_bin() -> String {
    std::env::var("QI_CLANG").unwrap_or_else(|_| "clang".to_string())
}

fn dump_clang_ast(header: &Path, opts: &BindgenOptions) -> Result<Value, String> {
    let mut cmd = Command::new(clang_bin());
    cmd.args(["-Xclang", "-ast-dump=json", "-fsyntax-only"]);
    for d in &opts.include_dirs {
        cmd.arg("-I").arg(d);
    }
    for a in &opts.clang_args {
        cmd.arg(a);
    }
    cmd.arg(header);
    let output = cmd.output().map_err(|e| {
        format!(
            "跑不起来 clang（{}）：{} —— 需要本机装有 clang。",
            clang_bin(),
            e
        )
    })?;
    if output.stdout.is_empty() {
        return Err(format!(
            "clang 没有产出 AST：\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    // clang 对系统头文件常有一堆 warning，只要 AST 出来了就不当失败。
    serde_json::from_slice(&output.stdout).map_err(|e| format!("clang 的 AST JSON 解析失败：{}", e))
}

/// 宏常量走 `-E -dD`：`-dD` 把 `#define` 留在预处理输出里，行标记
/// （`# 123 "file.h"`）给出每个宏来自哪个文件，据此只收目标头文件自己定义的宏。
/// `-dM` 只给一份「最终宏表」，没有文件归属，收进来会混一堆编译器内建宏。
fn collect_macros(
    opts: &BindgenOptions,
    header: &Path,
    seen: &mut HashSet<String>,
    out: &mut Vec<ConstItem>,
) -> Result<(), String> {
    let mut cmd = Command::new(clang_bin());
    cmd.args(["-E", "-dD"]);
    for d in &opts.include_dirs {
        cmd.arg("-I").arg(d);
    }
    for a in &opts.clang_args {
        cmd.arg(a);
    }
    cmd.arg(header);
    let output = cmd
        .output()
        .map_err(|e| format!("跑不起来 clang 预处理：{}", e))?;
    let text = String::from_utf8_lossy(&output.stdout);

    // 宏跟函数同一条规矩：glibc 的 math.h 把宏也散在 bits/ 里。
    let direct_include = direct_includes(opts, header);
    let mut current_file = String::new();
    for line in text.lines() {
        let line = line.trim_start();
        if let Some(rem) = line.strip_prefix("# ") {
            if let Some(f) = line_marker_file(rem) {
                current_file = f;
            }
            continue;
        }
        let Some(rem) = line.strip_prefix("#define ") else {
            continue;
        };
        if !opts.all_headers && !belongs_to_header(&current_file, header, &direct_include) {
            continue;
        }
        let rem = rem.trim();
        let name_end = rem
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rem.len());
        let nm = &rem[..name_end];
        if nm.is_empty() || nm.starts_with('_') {
            continue; // 下划线开头是编译器/实现保留名，噪音。
        }
        let tail = &rem[name_end..];
        if tail.starts_with('(') {
            continue; // 函数式宏，不是常量。
        }
        let Some(val) = parse_numeric_macro(tail.trim()) else {
            continue;
        };
        if !seen.insert(nm.to_string()) {
            continue;
        }
        out.push(ConstItem {
            name: nm.to_string(),
            val,
            source_url: "宏",
        });
    }
    Ok(())
}

/// 解析 `# 123 "path" 1 2` 里的文件名。
///
/// 这里必须按 **C 字符串字面量** 解转义，不能只处理 `\"` 和 `\\`：clang 打行标记时
/// 会把所有非 ASCII 字节写成八进制转义，路径 `.../绑定生成/...` 出来长这样：
/// `"/x/tests/\347\273\221\345\256\232.../bianjiao.h"`。只吃掉反斜杠的话，
/// 文件名会变成一串数字，跟目标头文件永远对不上 —— 表现是「中文目录下所有
/// #define 常量静默消失，enum 却好好的」（enum 走 AST JSON，那边是正经 UTF-8）。
fn line_marker_file(rem: &str) -> Option<String> {
    let start_pos = rem.find('"')? + 1;
    let byte_val = rem.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = start_pos;
    while i < byte_val.len() {
        match byte_val[i] {
            b'"' => return Some(String::from_utf8_lossy(&out).into_owned()),
            b'\\' => {
                i += 1;
                if i >= byte_val.len() {
                    break;
                }
                let c = byte_val[i];
                if c.is_ascii_digit() && c < b'8' {
                    // 八进制转义，最多三位
                    let mut val: u32 = 0;
                    let mut bits = 0;
                    while i < byte_val.len()
                        && bits < 3
                        && byte_val[i].is_ascii_digit()
                        && byte_val[i] < b'8'
                    {
                        val = val * 8 + (byte_val[i] - b'0') as u32;
                        i += 1;
                        bits += 1;
                    }
                    out.push(val as u8);
                    continue;
                }
                out.push(match c {
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'r' => b'\r',
                    other => other, // \" \\ \' 等原样
                });
                i += 1;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    None
}

// ───────────────────────── AST 遍历 ─────────────────────────

/// 递归更新「当前文件」。只认直接的 file 字段，不认 includedFrom
/// （那是「谁 include 了我」，不是当前位置）。
fn collect_header_files(pos: &Value, curr: &mut String) {
    if let Some(f) = pos.get("file").and_then(|v| v.as_str()) {
        *curr = f.to_string();
    }
    for k in ["begin", "end", "spellingLoc", "expansionLoc"] {
        if let Some(child) = pos.get(k) {
            collect_header_files(child, curr);
        }
    }
}

fn walk_ast_subtree(node: &Value, curr: &mut String) {
    if let Some(l) = node.get("loc") {
        collect_header_files(l, curr);
    }
    if let Some(r) = node.get("range") {
        collect_header_files(r, curr);
    }
    if let Some(inner) = node.get("inner").and_then(|v| v.as_array()) {
        for child in inner {
            walk_ast_subtree(child, curr);
        }
    }
}

fn is_same_file(a: &str, b: &Path) -> bool {
    if a.is_empty() {
        return false;
    }
    let pa = Path::new(a);
    match pa.canonicalize() {
        Ok(p) => p == b,
        Err(_) => pa == b,
    }
}

/// 「这个声明算不算目标头文件的」—— 目标头本身，或者它**直接** `#include` 的头。
///
/// 光比文件名在 glibc 上会颗粒无收：`/usr/include/math.h` 自己一个函数都不声明，
/// 全都在 `bits/mathcalls.h` 里（macOS 的 math.h 才是直接写在里面）。拆到 `bits/`
/// 是 glibc 的标准做法，那些声明**就是** math.h 对外的 API，不收等于什么都没生成。
///
/// 只放行深度 1，不放行整棵包含树：math.h 也会拉进 features.h / stddef.h，
/// 那些该由用户单独绑，不该混进 libm 的绑定里。
fn belongs_to_header(file: &str, header: &Path, direct_include: &HashSet<PathBuf>) -> bool {
    if is_same_file(file, header) {
        return true;
    }
    if file.is_empty() {
        return false;
    }
    let p = Path::new(file);
    let canonical = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    direct_include.contains(&canonical)
}

/// 跑一遍预处理，从行标记的进/出栈算出目标头文件**直接**包含了哪些头。
///
/// 行标记形如 `# 1 "/usr/include/bits/mathcalls.h" 1`，末尾的 `1` = 进入新文件、
/// `2` = 返回上一层。维护一个栈，凡是「栈顶是目标头时进入的那个文件」就是深度 1。
/// 拿不到（clang 跑不起来等）就返回空集 —— 退化成原来的「只认本文件」，不会更糟。
fn direct_includes(opts: &BindgenOptions, header: &Path) -> HashSet<PathBuf> {
    let mut out: HashSet<PathBuf> = HashSet::new();
    let mut cmd = Command::new(clang_bin());
    cmd.arg("-E");
    for d in &opts.include_dirs {
        cmd.arg("-I").arg(d);
    }
    for a in &opts.clang_args {
        cmd.arg(a);
    }
    cmd.arg(header);
    let Ok(output) = cmd.output() else {
        return out;
    };
    let text = String::from_utf8_lossy(&output.stdout);

    let mut stack: Vec<PathBuf> = Vec::new();
    for line in text.lines() {
        let Some(rem) = line.trim_start().strip_prefix("# ") else {
            continue;
        };
        let Some(f) = line_marker_file(rem) else {
            continue;
        };
        // `<built-in>` / `<command line>` / `<scratch space>` 是预处理器的伪文件，
        // 不是真 include。当成直接包含放进来的话，Apple clang 预定义的 TARGET_OS_*
        // 那一大票会被认成「目标头文件自己的宏」—— 实测漏进 18 个。
        if f.starts_with('<') {
            continue;
        }
        let p = Path::new(&f);
        let canonical = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        // 标记末尾的 1/2 是进栈/出栈；两者都没有就是同一文件内的行号重置。
        let tail: Vec<&str> = rem
            .rsplit('"')
            .next()
            .unwrap_or("")
            .split_whitespace()
            .collect();
        if tail.contains(&"1") {
            if stack
                .last()
                .map(|t| is_same_file(&t.to_string_lossy(), header))
                == Some(true)
            {
                out.insert(canonical.clone());
            }
            stack.push(canonical);
        } else if tail.contains(&"2") {
            stack.pop();
            // 返回后栈顶就是当前文件，行标记给的正是它，保持栈与文本同步。
            if stack.last() != Some(&canonical) {
                stack.push(canonical);
            }
        } else if stack.is_empty() {
            stack.push(canonical); // 最开头那条 `# 1 "目标.h"`，没有 flag
        }
    }
    out
}

/// typedef 名 → 底层类型串。clang 只对「最外层是 typedef」的类型给
/// desugaredQualType：`uLong` 有，`Bytef *`（指针里面才是 typedef）没有。
/// 所以自己建一张表，按名字逐步展开。
fn collect_typedefs(top_level: &[Value]) -> HashMap<String, String> {
    let mut table = HashMap::new();
    collect_typedefs_rec(top_level, &mut table);
    table
}

fn collect_typedefs_rec(node_set: &[Value], table: &mut HashMap<String, String>) {
    for n in node_set {
        if n.get("kind").and_then(|v| v.as_str()) == Some("TypedefDecl") {
            if let (Some(nm), Some(t)) = (
                n.get("name").and_then(|v| v.as_str()),
                n.get("type")
                    .and_then(|t| t.get("qualType"))
                    .and_then(|v| v.as_str()),
            ) {
                table.entry(nm.to_string()).or_insert_with(|| t.to_string());
            }
        }
        // 嵌在 extern "C" / 记录体里的 typedef 也要收。
        if let Some(inner) = n.get("inner").and_then(|v| v.as_array()) {
            collect_typedefs_rec(inner, table);
        }
    }
}

fn collect_functions(
    node: &Value,
    alias: &HashMap<String, String>,
    opts: &BindgenOptions,
    seen: &mut HashSet<String>,
    out: &mut Vec<ExternFnDecl>,
    skipped: &mut Vec<SkippedItem>,
) {
    let Some(nm) = node.get("name").and_then(|v| v.as_str()) else {
        return;
    };
    if nm.starts_with("__") {
        return; // 编译器内建，不是库 API。
    }
    if !opts.prefix.is_empty() && !opts.prefix.iter().any(|p| nm.starts_with(p.as_str())) {
        return;
    }
    // 重复声明（头文件里前向声明 + 正式声明）只留第一条。
    if !seen.insert(nm.to_string()) {
        return;
    }

    let record_skip = |skipped: &mut Vec<SkippedItem>, reason: String| {
        skipped.push(SkippedItem {
            name: nm.to_string(),
            reason,
        })
    };

    if node.get("variadic").and_then(|v| v.as_bool()) == Some(true) {
        record_skip(
            skipped,
            "变参函数（`...`）—— qi 的外部块不支持变参".to_string(),
        );
        return;
    }
    if node.get("storageClass").and_then(|v| v.as_str()) == Some("static") {
        record_skip(
            skipped,
            "头文件里的 static 定义 —— 内部链接，库里没有这个符号".to_string(),
        );
        return;
    }
    if has_function_body(node) {
        record_skip(
            skipped,
            "头文件里带函数体（inline 定义）—— 库里未必有外部符号".to_string(),
        );
        return;
    }

    let fn_type = node.get("type").map(get_type_str).unwrap_or_default();
    let Some(ret_str) = split_ret_type(&fn_type.1) else {
        record_skip(skipped, format!("看不懂的函数类型 `{}`", fn_type.1));
        return;
    };
    let ret = match map_c_type(&ret_str, &fn_type.0, alias, TypePos::Return) {
        Ok(t) => t,
        Err(e) => {
            record_skip(skipped, format!("返回类型 {}", e));
            return;
        }
    };
    if matches!(ret, TypeMapping::Function(..)) {
        record_skip(
            skipped,
            "返回函数指针 —— qi 外部块的返回位不收函数类型".to_string(),
        );
        return;
    }

    let mut params = Vec::new();
    let formal_params: Vec<&Value> = node
        .get("inner")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter(|p| p.get("kind").and_then(|v| v.as_str()) == Some("ParmVarDecl"))
                .collect()
        })
        .unwrap_or_default();
    for (i, p) in formal_params.iter().enumerate() {
        let (orig, used) = p.get("type").map(get_type_str).unwrap_or_default();
        let t = match map_c_type(&used, &orig, alias, TypePos::Param) {
            Ok(t) => t,
            Err(e) => {
                record_skip(skipped, format!("第 {} 个参数 {}", i + 1, e));
                return;
            }
        };
        if t == TypeMapping::Void {
            record_skip(skipped, format!("第 {} 个参数是 void", i + 1));
            return;
        }
        // C 允许不写形参名（`int f(int, char*)`），qi 的签名要名字，补一个。
        let nm = p
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("arg{}", i + 1));
        params.push((nm, t));
    }

    out.push(ExternFnDecl {
        name: nm.to_string(),
        params,
        ret,
        narrow_ret: is_narrow_signed_int(&resolve_typedef(&ret_str, alias)),
    });
}

fn has_function_body(node: &Value) -> bool {
    node.get("inner")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .any(|c| c.get("kind").and_then(|v| v.as_str()) == Some("CompoundStmt"))
        })
        .unwrap_or(false)
}

fn collect_enums(node: &Value, seen: &mut HashSet<String>, out: &mut Vec<ConstItem>) {
    let Some(inner) = node.get("inner").and_then(|v| v.as_array()) else {
        return;
    };
    // C 的枚举：不写 `= n` 就是「上一个 + 1」，第一个默认 0。
    let mut next_val: i64 = 0;
    for c in inner {
        if c.get("kind").and_then(|v| v.as_str()) != Some("EnumConstantDecl") {
            continue;
        }
        let Some(nm) = c.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let val = find_explicit_enum_val(c).unwrap_or(next_val);
        next_val = val.saturating_add(1);
        if nm.starts_with('_') || !seen.insert(nm.to_string()) {
            continue;
        }
        out.push(ConstItem {
            name: nm.to_string(),
            val: val.to_string(),
            source_url: "枚举",
        });
    }
}

/// 枚举值写了 `= 表达式` 时，clang 会挂一个带 value 的 ConstantExpr。
fn find_explicit_enum_val(node: &Value) -> Option<i64> {
    if let Some(v) = node.get("value").and_then(|v| v.as_str()) {
        if let Ok(n) = v.parse::<i64>() {
            return Some(n);
        }
    }
    node.get("inner")
        .and_then(|v| v.as_array())
        .and_then(|a| a.iter().find_map(find_explicit_enum_val))
}

// ───────────────────────── 排版 ─────────────────────────

fn render_qi_bindings(
    opts: &BindgenOptions,
    header: &Path,
    fn_table: &[ExternFnDecl],
    const_table: &[ConstItem],
    skip_list: &[SkippedItem],
) -> String {
    let mut out = String::new();
    let narrow_count = fn_table.iter().filter(|f| f.narrow_ret).count();

    out.push_str("// 由 `qi 绑定` 自动生成 —— 请勿手改。头文件变了就重新生成一遍。\n");
    out.push_str(&format!("// 命令：{}\n", opts.cmdline));
    out.push_str(&format!("// 头文件：{}\n", header.display()));
    out.push_str(&format!(
        "// 生成日期：{}\n",
        chrono::Local::now().format("%Y-%m-%d")
    ));
    out.push_str(&format!(
        "// 链接：{}\n",
        if opts.library.is_empty() {
            "（库名为空，不额外链接）".to_string()
        } else {
            format!("外部 \"{}\"", opts.library)
        }
    ));
    out.push_str(&format!(
        "// 统计：函数 {} 个，常量 {} 个，跳过 {} 项。\n",
        fn_table.len(),
        const_table.len(),
        skip_list.len()
    ));
    out.push_str("//\n");
    out.push_str("// 类型映射：\n");
    out.push_str("//   int / long / size_t / int64_t / enum ...  → 整数\n");
    out.push_str("//   float / double                            → 浮点数\n");
    out.push_str(
        "//   const char* 形参 / char* 返回             → 字符串（返回值在调用点拷成 qi 堆串）\n",
    );
    out.push_str("//   非 const 的 char* 形参                    → 指针（多半是输出缓冲区，别拿 qi 串去接）\n");
    out.push_str(
        "//   其余一切指针（struct* / void* / T*）      → 指针（不透明句柄，qi 不解引用）\n",
    );
    out.push_str("//   void 返回                                 → 空\n");
    out.push_str("//   函数指针参数                              → 函数(...): ...（C 回调槽）\n");
    out.push_str("//\n");
    if narrow_count > 0 {
        out.push_str(&format!(
            "// C 的 int 返回（本文件 {} 个，行尾标了 `// C:int 返回`）写成 `C整数`：\n",
            narrow_count
        ));
        out.push_str("//   qi 的 整数 是 64 位，C 的 int 只写寄存器低 32 位 —— 直接当 整数 接，\n");
        out.push_str("//   负数返回码会读成 4294967295 那类大正数。`C整数` 让编译器按 i32 收、\n");
        out.push_str("//   再符号扩展成 整数，负数照常是负数，调用方拿到的仍是普通 整数。\n");
        out.push_str("//\n");
    }
    if skip_list.is_empty() {
        out.push_str("// 跳过清单：无。\n");
    } else {
        out.push_str(&format!(
            "// 跳过清单（{} 项，需要就照下面的原因手写补上）：\n",
            skip_list.len()
        ));
        for s in skip_list {
            out.push_str(&format!("//   - {}：{}\n", s.name, s.reason));
        }
    }
    out.push('\n');

    out.push_str(&format!(
        "外部 \"{}\" {{\n",
        opts.library.replace('\\', "\\\\").replace('"', "\\\"")
    ));
    for f in fn_table {
        let arg: Vec<String> = f
            .params
            .iter()
            .map(|(n, t)| format!("{}: {}", n, t.qi_syntax()))
            .collect();
        // 窄有符号返回（C 的 int/short/enum…）：写成 `C整数`，编译器就按 i32 收
        // 再符号扩展。写 `整数` 的话 -1 会读成 4294967295 —— 光靠注释提醒挡不住。
        let ret_syntax = if f.narrow_ret {
            "C整数".to_string()
        } else {
            f.ret.qi_syntax()
        };
        let trailing_note = if f.narrow_ret {
            "  // C:int 返回"
        } else {
            ""
        };
        out.push_str(&format!(
            "    函数 {}({}): {};{}\n",
            f.name,
            arg.join(", "),
            ret_syntax,
            trailing_note
        ));
    }
    out.push_str("}\n");

    if !const_table.is_empty() {
        out.push('\n');
        out.push_str("// 常量（来自 #define 数字宏与 enum）\n");
        for c in const_table {
            out.push_str(&format!(
                "常量 {} = {};  // {}\n",
                c.name, c.val, c.source_url
            ));
        }
    }
    out
}
