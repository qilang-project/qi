//! 多语表面语法归一化（繁体中文 + 文件级纯英文模式）。
//!
//! 本模块在 `normalize_chinese_punctuation` 之后、`normalize_else_if` /
//! `rewrite_string_interpolation` / ASI 之前运行，只处理**代码区**及字符串插值洞
//! `${...}` 内的表达式，绝不触碰普通字符串正文、反引号原始串与字符字面量。
//!
//! 两种能力：
//! 1. **繁体中文（全局无损启用）**：按完整标识符边界将繁体关键字、内置类型、
//!    内置函数、`標準庫.*` 模块名及原生 SVO 方法映射到简体标准形式；用户自定义的
//!    繁体变量/结构体/字段名（如 `顧客`、`電話`）原样保留。
//! 2. **纯英文模式（文件级自动检测）**：仅当源码首个非空白标识符为 `package`
//!    （后跟包名）时开启，对现有中文 `.qi` 文件 **0 破坏性**（中文文件里的 `in`、
//!    `type`、`fn`、`let`、`for`、`match` 等仍可自由作变量名）。支持：
//!    - 全套英文关键字、类型与字面量（`fn` / `let` / `const` / `if` / `else` /
//!      `while` / `for` / `in` / `match` / `struct` / `enum` / `trait` / `impl` /
//!      `return` / `defer` / `spawn` / `chan` / `select` / `try` / `catch` / `throw` /
//!      `true` / `false` / `and` / `or` / `not` / `self` / `Some` / `None` / `Ok` / `Err`）
//!    - `fn main(` → `函数 入口(`
//!    - `impl Trait for Type` → `为 Type 实现 Trait`（及固有 `impl Type` → `实现 Type`）
//!    - `import std.<mod>` → `导入 标准库.<中文模块> 作为 <mod>`
//!    - 内建函数（`println` / `print` / `json_encode` / `json_decode` / `len` 等）与
//!      英文 SVO 方法（`.len` / `.is_empty` / `.trim()` / `.split()` / `.replace()` 等）

use super::literal_scan::{
    char_literal_end, interpolation_hole_close, quoted_string_close, raw_string_end,
};

/// 入口：对已完成去注释与全角标点归一化的源码执行繁体中文 + 文件级英文模式归一化。
pub fn normalize_source(src: &str) -> String {
    let english = is_english_mode(src);
    if !english && !has_possible_traditional_token(src) {
        return src.to_string();
    }
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len() + 32);
    normalize_slice(&chars, english, &mut out);
    out
}

/// 粗过滤：源码不含任何繁体关键字/类型常用字时直接跳过扫描，中文代码零开销。
fn has_possible_traditional_token(s: &str) -> bool {
    // 任一繁体关键字/内置类型/标准库/SVO 里的特征繁体字出现即可进入精确词边界扫描
    const TRAD_CHARS: &[char] = &[
        '數', '變', '體', '舉', '類', '閉', '導', '為', '開', '當', '對', '繼', '續', '啟', '選',
        '擇', '況', '異', '時', '嘗', '試', '捕', '獲', '拋', '終', '遲', '實', '現', '無', '敗',
        '與', '介', '長', '點', '陣', '單', '選', '項', '結', '標', '準', '庫', '印', '編', '碼',
        '解', '詢', '問', '轉', '誌', '測', '網', '絡', '徑', '隨', '環', '進', '統', '計', '資',
        '壓', '縮', '圖', '統', '雜', '湊', '號', '張', '郵', '換', '寫', '頭', '尾', '彈', '檔',
    ];
    s.chars().any(|c| TRAD_CHARS.contains(&c))
}

/// 检测文件是否处于纯英文模式：首个非空白标识符是 `package` 且后面紧跟包名标识符。
pub fn is_english_mode(src: &str) -> bool {
    let chars: Vec<char> = src.chars().collect();
    let n = chars.len();
    let mut i = 0;
    while i < n && chars[i].is_whitespace() {
        i += 1;
    }
    if i >= n || !is_ident_start(chars[i]) {
        return false;
    }
    let start = i;
    while i < n && is_ident_continue(chars[i]) {
        i += 1;
    }
    let first: String = chars[start..i].iter().collect();
    if first != "package" {
        return false;
    }
    // 后面至少有一个空白再接标识符（排除 `package = 1` 等非包声明写法）
    let ws_start = i;
    while i < n && chars[i].is_whitespace() {
        i += 1;
    }
    i > ws_start && i < n && is_ident_start(chars[i])
}

#[inline]
fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

#[inline]
fn is_ident_continue(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn skip_ws(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    i
}

fn read_ident(chars: &[char], start: usize) -> (String, usize) {
    let mut i = start;
    while i < chars.len() && is_ident_continue(chars[i]) {
        i += 1;
    }
    (chars[start..i].iter().collect(), i)
}

/// 读取一个类型名（标识符 + 可选泛型参数 `<...>`），供 `impl Trait for Type` 使用。
fn read_type_head(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut i = skip_ws(chars, start);
    if i >= chars.len() || !is_ident_start(chars[i]) {
        return None;
    }
    let seg_start = i;
    while i < chars.len() && is_ident_continue(chars[i]) {
        i += 1;
    }
    // 允许 `Pkg.Type` / `Pkg::Type`
    while i + 1 < chars.len() && chars[i] == '.' && is_ident_start(chars[i + 1]) {
        i += 1;
        while i < chars.len() && is_ident_continue(chars[i]) {
            i += 1;
        }
    }
    // 允许泛型参数 `<...>`
    if i < chars.len() && chars[i] == '<' {
        let mut depth = 1usize;
        i += 1;
        while i < chars.len() && depth > 0 {
            if chars[i] == '<' {
                depth += 1;
            } else if chars[i] == '>' {
                depth -= 1;
            }
            i += 1;
        }
    }
    let raw: String = chars[seg_start..i].iter().collect();
    Some((raw, i))
}

fn normalize_slice(chars: &[char], english: bool, out: &mut String) {
    let n = chars.len();
    let mut i = 0;
    // 上一个非空白有效字符，用于区分成员访问 `obj.prop` 与独立关键字
    let mut prev_sig: Option<char> = None;
    let mut prev_ident = String::new();

    while i < n {
        let ch = chars[i];

        // 1. 格式字符串 `f"..."`：仅递归归一化 `{...}` 洞内代码
        if ch == 'f'
            && i + 1 < n
            && chars[i + 1] == '"'
            && (i == 0 || !is_ident_continue(chars[i - 1]))
        {
            let close = quoted_string_close(chars, i + 1);
            let content_end = close.unwrap_or(n);
            out.push_str("f\"");
            normalize_format_string_body(&chars[i + 2..content_end], english, out);
            if close.is_some() {
                out.push('"');
                i = content_end + 1;
            } else {
                i = n;
            }
            prev_sig = Some('"');
            prev_ident.clear();
            continue;
        }

        // 2. 普通双引号字符串 `"..."`：仅递归归一化 `${...}` 洞内代码
        if ch == '"' {
            let close = quoted_string_close(chars, i);
            let content_end = close.unwrap_or(n);
            let content = &chars[i + 1..content_end];
            if !content.contains(&'$') {
                let end = close.map_or(n, |k| k + 1);
                out.extend(&chars[i..end]);
                i = end;
            } else {
                out.push('"');
                normalize_plain_string_body(content, english, out);
                if close.is_some() {
                    out.push('"');
                    i = content_end + 1;
                } else {
                    i = n;
                }
            }
            prev_sig = Some('"');
            prev_ident.clear();
            continue;
        }

        // 3. 反引号原始串与字符字面量：整段原样复制
        if ch == '`' {
            let end = raw_string_end(chars, i);
            out.extend(&chars[i..end]);
            i = end;
            prev_sig = Some('`');
            prev_ident.clear();
            continue;
        }
        if ch == '\'' {
            let end = char_literal_end(chars, i);
            out.extend(&chars[i..end]);
            i = end;
            prev_sig = Some('\'');
            prev_ident.clear();
            continue;
        }

        // 4. `HTML { ... }` 结构化模板块在英文模式下原样跳过，避免误改 `<input type="text">` 等属性
        if english && ch == '{' && prev_ident == "HTML" {
            let mut depth = 1usize;
            let start = i;
            i += 1;
            while i < n && depth > 0 {
                match chars[i] {
                    '"' => i = quoted_string_close(chars, i).map_or(n, |k| k + 1),
                    '`' => i = raw_string_end(chars, i),
                    '\'' => i = char_literal_end(chars, i),
                    '{' => {
                        depth += 1;
                        i += 1;
                    }
                    '}' => {
                        depth -= 1;
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            out.extend(&chars[start..i]);
            prev_sig = Some('}');
            prev_ident.clear();
            continue;
        }

        // 5. 标识符（关键字 / 类型 / 内建 / 导入 / impl / SVO 成员）
        if is_ident_start(ch) {
            let (ident, next_i) = read_ident(chars, i);
            let after_dot = prev_sig == Some('.');

            // 5a. `导入` / `導入` / `import` 语句中的标准库路径归一化
            if !after_dot && (ident == "导入" || ident == "導入" || (english && ident == "import"))
            {
                if let Some((rewritten, end_i)) = try_rewrite_stdlib_import(chars, next_i, english)
                {
                    out.push_str(&rewritten);
                    i = end_i;
                    prev_sig = rewritten.chars().last();
                    prev_ident.clear();
                    continue;
                }
                out.push_str("导入");
                i = next_i;
                prev_sig = Some('入');
                prev_ident = "导入".to_string();
                continue;
            }

            // 5b. 英文 `impl Trait for Type` / `impl Type`
            if english && !after_dot && ident == "impl" {
                if let Some((rewritten, end_i)) = try_rewrite_english_impl(chars, next_i) {
                    out.push_str(&rewritten);
                    i = end_i;
                    prev_sig = rewritten.chars().last();
                    prev_ident.clear();
                    continue;
                }
            }

            // 5c. 英文 `fn main(` → `函数 入口(`
            if english && !after_dot && ident == "fn" {
                let p = skip_ws(chars, next_i);
                if p < n && is_ident_start(chars[p]) {
                    let (fn_name, fn_end) = read_ident(chars, p);
                    let after_name = skip_ws(chars, fn_end);
                    if fn_name == "main" && after_name < n && chars[after_name] == '(' {
                        out.push_str("函数");
                        out.extend(&chars[next_i..p]);
                        out.push_str("入口");
                        i = fn_end;
                        prev_sig = Some('口');
                        prev_ident = "入口".to_string();
                        continue;
                    }
                }
            }

            // 5d. 成员访问 `.prop` / `.method(...)`
            if after_dot {
                let after_id = skip_ws(chars, next_i);
                let is_call = after_id < n && chars[after_id] == '(';
                let mapped = map_member_ident(&ident, english, is_call);
                out.push_str(mapped.unwrap_or(&ident));
                i = next_i;
                prev_sig = mapped.unwrap_or(&ident).chars().last();
                prev_ident = mapped.unwrap_or(&ident).to_string();
                continue;
            }

            // 5e. 独立标识符：繁体关键字/类型/内建 + 英文模式关键字/类型/内建
            if let Some(m) = map_traditional_ident(&ident) {
                out.push_str(m);
                i = next_i;
                prev_sig = m.chars().last();
                prev_ident = m.to_string();
                continue;
            }
            if english {
                if let Some(m) = map_english_ident(&ident) {
                    out.push_str(m);
                    i = next_i;
                    prev_sig = m.chars().last();
                    prev_ident = m.to_string();
                    continue;
                }
            }

            // 繁体属格原生属性：`詞表的長度` → `詞表的长度`，`句的字數` → `句的字数`，`句的為空` → `句的为空`
            if let Some(prefix) = ident.strip_suffix("的長度") {
                let s = format!("{}的长度", prefix);
                out.push_str(&s);
                i = next_i;
                prev_sig = Some('度');
                prev_ident = s;
                continue;
            }
            if let Some(prefix) = ident.strip_suffix("的字數") {
                let s = format!("{}的字数", prefix);
                out.push_str(&s);
                i = next_i;
                prev_sig = Some('数');
                prev_ident = s;
                continue;
            }
            if let Some(prefix) = ident.strip_suffix("的為空") {
                let s = format!("{}的为空", prefix);
                out.push_str(&s);
                i = next_i;
                prev_sig = Some('空');
                prev_ident = s;
                continue;
            }

            out.push_str(&ident);
            i = next_i;
            prev_sig = ident.chars().last();
            prev_ident = ident;
            continue;
        }

        out.push(ch);
        if !ch.is_whitespace() {
            prev_sig = Some(ch);
            prev_ident.clear();
        }
        i += 1;
    }
}

fn normalize_plain_string_body(content: &[char], english: bool, out: &mut String) {
    let m = content.len();
    let mut k = 0;
    while k < m {
        let c = content[k];
        if c == '\\' {
            out.push(c);
            if k + 1 < m {
                out.push(content[k + 1]);
                k += 2;
            } else {
                k += 1;
            }
            continue;
        }
        if c == '$' && k + 1 < m && content[k + 1] == '{' {
            if let Some(close) = interpolation_hole_close(content, k + 2) {
                out.push_str("${");
                normalize_slice(&content[k + 2..close], english, out);
                out.push('}');
                k = close + 1;
                continue;
            }
        }
        out.push(c);
        k += 1;
    }
}

fn normalize_format_string_body(content: &[char], english: bool, out: &mut String) {
    let m = content.len();
    let mut k = 0;
    while k < m {
        let c = content[k];
        if c == '\\' {
            out.push(c);
            if k + 1 < m {
                out.push(content[k + 1]);
                k += 2;
            } else {
                k += 1;
            }
            continue;
        }
        if c == '{' {
            if let Some(close) = interpolation_hole_close(content, k + 1) {
                out.push('{');
                normalize_slice(&content[k + 1..close], english, out);
                out.push('}');
                k = close + 1;
                continue;
            }
        }
        out.push(c);
        k += 1;
    }
}

/// 改写 `impl Trait for Type` → `为 Type 实现 Trait`（以及 `impl Type` → `实现 Type`）。
fn try_rewrite_english_impl(chars: &[char], after_impl: usize) -> Option<(String, usize)> {
    let (first_raw, p1) = read_type_head(chars, after_impl)?;
    let p2 = skip_ws(chars, p1);
    let mut first_norm = String::new();
    let first_chars: Vec<char> = first_raw.chars().collect();
    normalize_slice(&first_chars, true, &mut first_norm);

    if p2 < chars.len() && is_ident_start(chars[p2]) {
        let (kw, p3) = read_ident(chars, p2);
        if kw == "for" {
            if let Some((second_raw, p4)) = read_type_head(chars, p3) {
                let mut second_norm = String::new();
                let second_chars: Vec<char> = second_raw.chars().collect();
                normalize_slice(&second_chars, true, &mut second_norm);
                return Some((format!("为 {} 实现 {}", second_norm, first_norm), p4));
            }
        }
    }
    Some((format!("实现 {}", first_norm), p1))
}

/// 改写 `import std.<mod>` / `導入 標準庫.<繁體模組>` 为 `导入 标准库.<简体模块> [作为 <原名>]`。
fn try_rewrite_stdlib_import(
    chars: &[char],
    after_kw: usize,
    english: bool,
) -> Option<(String, usize)> {
    let p0 = skip_ws(chars, after_kw);
    if p0 >= chars.len() || !is_ident_start(chars[p0]) {
        return None;
    }
    let (root_seg, p1) = read_ident(chars, p0);
    let is_std_root =
        root_seg == "標準庫" || root_seg == "标准库" || (english && root_seg == "std");
    if !is_std_root {
        return None;
    }
    let p_dot = skip_ws(chars, p1);
    if p_dot >= chars.len() || chars[p_dot] != '.' {
        return None;
    }
    let p_mod = skip_ws(chars, p_dot + 1);
    if p_mod >= chars.len() || !is_ident_start(chars[p_mod]) {
        return None;
    }
    let (mod_seg, p2) = read_ident(chars, p_mod);

    let canonical_mod = if root_seg == "std" {
        map_english_stdlib_module(&mod_seg)?
    } else if let Some(cn) = map_traditional_stdlib_module(&mod_seg) {
        cn
    } else {
        // 已是简体标准库模块名
        if root_seg == "標準庫" {
            return Some((format!("导入 标准库.{}", mod_seg), p2));
        }
        return None;
    };

    // 检查后面是否已有 `as` / `作为` / `作為` 或 `::`（有则不自动追加 `作为 <mod_seg>`）
    let p_next = skip_ws(chars, p2);
    let has_explicit_alias_or_destructure =
        if p_next + 1 < chars.len() && chars[p_next] == ':' && chars[p_next + 1] == ':' {
            true
        } else if p_next < chars.len() && is_ident_start(chars[p_next]) {
            let (next_kw, _) = read_ident(chars, p_next);
            next_kw == "作为" || next_kw == "作為" || (english && next_kw == "as")
        } else {
            false
        };

    if has_explicit_alias_or_destructure || canonical_mod == mod_seg {
        Some((format!("导入 标准库.{}", canonical_mod), p2))
    } else {
        Some((
            format!("导入 标准库.{} 作为 {}", canonical_mod, mod_seg),
            p2,
        ))
    }
}

/// 繁体中文关键字、内置类型与内置函数映射（精准全词匹配）。
fn map_traditional_ident(ident: &str) -> Option<&'static str> {
    Some(match ident {
        // 关键字
        "函數" => "函数",
        "變數" => "变量",
        "結構體" => "结构体",
        "枚舉" => "枚举",
        "類型" => "类型",
        "閉包" => "闭包",
        "導入" => "导入",
        "導出" => "导出",
        "作為" => "作为",
        "公開" => "公开",
        "當" => "当",
        "對於" => "对于",
        "繼續" => "继续",
        "啟動" => "启动",
        "選擇" => "选择",
        "情況" => "情况",
        "異步" => "异步",
        "超時" => "超时",
        "嘗試" => "尝试",
        "捕獲" => "捕获",
        "拋出" => "抛出",
        "最終" => "最终",
        "延遲" => "延迟",
        "為" => "为",
        "實現" => "实现",
        "介面" => "特性",
        "無" => "无",
        "敗" => "败",
        "與" => "与",
        // 内置类型
        "整數" => "整数",
        "長整數" => "长整数",
        "短整數" => "短整数",
        "浮點數" => "浮点数",
        "字元" => "字符",
        "字串" => "字符串",
        "布爾" | "布林" => "布尔",
        "位元組" | "字節" => "字节",
        "數組" | "陣列" => "数组",
        "清單" => "列表",
        "選項" => "选项",
        "結果" => "结果",
        "指標" => "指针",
        "未來" => "未来",
        // 内置函数与宏
        "列印行" => "打印行",
        "列印" => "打印",
        "輸入" => "输入",
        "長度" => "长度",
        "JSON編碼" => "JSON编码",
        "JSON解碼" => "JSON解码",
        "嘗試JSON解碼" => "尝试JSON解码",
        "詢問" => "询问",
        "嘗試詢問" => "尝试询问",
        "異步詢問" => "异步询问",
        "整數轉字串" | "整數轉字符串" => "整数转字符串",
        "字串轉整數" | "字符串轉整數" => "字符串转整数",
        "浮點轉字串" | "浮點轉字符串" => "浮点转字符串",
        "字串轉浮點" | "字符串轉浮點" => "字符串转浮点数",
        "標準庫" => "标准库",
        _ => return None,
    })
}

/// 英文模式关键字、内置类型与内置函数映射（仅 `package ...` 文件启用）。
fn map_english_ident(ident: &str) -> Option<&'static str> {
    Some(match ident {
        // 声明与模块
        "package" => "包",
        "import" => "导入",
        "export" => "导出",
        "as" => "作为",
        "pub" => "公开",
        "fn" => "函数",
        "let" | "var" => "变量",
        "const" => "常量",
        "type" => "类型",
        "struct" => "结构体",
        "enum" => "枚举",
        "trait" => "特性",
        "new" => "新建",
        "weak" => "弱",
        "closure" => "闭包",
        "extern" => "外部",
        // 控制流
        "if" => "如果",
        "else" => "否则",
        "while" => "当",
        "for" => "对于",
        "in" => "在",
        "return" => "返回",
        "break" => "跳出",
        "continue" => "继续",
        "match" => "匹配",
        "defer" => "延迟",
        // 并发与异常
        "spawn" | "go" => "启动",
        "chan" => "通道",
        "select" => "选择",
        "case" => "情况",
        "async" => "异步",
        "await" => "等待",
        "timeout" => "超时",
        "try" => "尝试",
        "catch" => "捕获",
        "throw" => "抛出",
        "finally" => "最终",
        // 字面量与逻辑
        "true" => "真",
        "false" => "假",
        "and" => "且",
        "or" => "或",
        "not" => "非",
        "self" => "自身",
        "None" => "无",
        "Some" => "有",
        "Ok" => "成",
        "Err" => "败",
        // 基础与泛型类型
        "int" | "i64" => "整数",
        "long" => "长整数",
        "short" => "短整数",
        "byte" | "u8" => "字节",
        "float" | "f64" => "浮点数",
        "bool" => "布尔",
        "char" => "字符",
        "string" => "字符串",
        "void" => "空",
        "Array" | "Vec" => "数组",
        "List" => "列表",
        "Dict" | "Map" => "字典",
        "Set" => "集合",
        "Option" => "选项",
        "Result" => "结果",
        "Chan" => "通道",
        "Future" => "未来",
        "Ptr" => "指针",
        // 内建函数与编译期原语
        "println" => "打印行",
        "print" => "打印",
        "input" => "输入",
        "len" => "长度",
        "json_encode" => "JSON编码",
        "json_decode" => "JSON解码",
        "try_json_decode" => "尝试JSON解码",
        "ask" => "询问",
        "try_ask" => "尝试询问",
        "async_ask" => "异步询问",
        "embed" => "嵌入",
        "similarity" => "相似度",
        "int_to_str" => "整数转字符串",
        "str_to_int" => "字符串转整数",
        "float_to_str" => "浮点转字符串",
        "str_to_float" => "字符串转浮点数",
        _ => return None,
    })
}

/// 成员访问（`.` 之后）的繁体/英文 SVO 原生属性与方法映射。
fn map_member_ident(ident: &str, english: bool, is_call: bool) -> Option<&'static str> {
    // 繁体 SVO 属性与方法（全局生效）
    match ident {
        "長度" => return Some("长度"),
        "為空" => return Some("为空"),
        "替換" if is_call => return Some("替换"),
        "轉大寫" if is_call => return Some("转大写"),
        "轉小寫" if is_call => return Some("转小写"),
        "開頭是" if is_call => return Some("开头是"),
        "結尾是" if is_call => return Some("结尾是"),
        "彈出" if is_call => return Some("弹出"),
        "獲取" if is_call => return Some("获取"),
        _ => {}
    }
    if english {
        return Some(match ident {
            "len" if !is_call => "长度",
            "char_len" if !is_call => "字数",
            "is_empty" if !is_call => "为空",
            "trim" if is_call => "去空白",
            "split" if is_call => "切分",
            "contains" if is_call => "包含",
            "replace" if is_call => "替换",
            "to_upper" if is_call => "转大写",
            "to_lower" if is_call => "转小写",
            "starts_with" if is_call => "开头是",
            "ends_with" if is_call => "结尾是",
            "push" if is_call => "添加",
            "pop" if is_call => "弹出",
            _ => return None,
        });
    }
    None
}

fn map_traditional_stdlib_module(name: &str) -> Option<&'static str> {
    Some(match name {
        "輸入輸出" => "输入输出",
        "數學" => "数学",
        "字串" => "字符串",
        "時間" => "时间",
        "隨機" => "随机",
        "路徑" => "路径",
        "環境" => "环境",
        "進程" => "进程",
        "進程統計" => "进程统计",
        "日誌" => "日志",
        "定時" => "定时",
        "測試" => "测试",
        "正則" => "正则",
        "操作系統" | "作業系統" => "操作系统",
        "壓縮" => "压缩",
        "資料庫" | "數據庫" => "数据库",
        "網路" | "網絡" => "网络",
        "圖形化" => "图形化",
        "位元組切片" | "字節切片" => "字节切片",
        "雜湊表" => "哈希表",
        "信號" => "信号",
        "張量" => "张量",
        "本地嵌入" | "本機嵌入" => "本地嵌入",
        "郵箱" => "邮箱",
        "子進程" => "子进程",
        _ => return None,
    })
}

fn map_english_stdlib_module(name: &str) -> Option<&'static str> {
    Some(match name {
        "io" => "输入输出",
        "math" => "数学",
        "str" | "text" => "字符串",
        "time" | "datetime" => "时间",
        "random" | "rand" => "随机",
        "path" => "路径",
        "env" => "环境",
        "process" | "proc" => "进程",
        "stats" => "进程统计",
        "csv" | "CSV" => "CSV",
        "yaml" | "YAML" => "YAML",
        "jwt" | "JWT" => "JWT",
        "log" | "logger" => "日志",
        "cron" => "定时",
        "test" => "测试",
        "regex" => "正则",
        "os" => "操作系统",
        "compress" | "gzip" => "压缩",
        "crypto" => "加密",
        "http" | "HTTP" => "HTTP",
        "json" | "JSON" => "JSON",
        "db" | "sqlite" => "数据库",
        "redis" => "Redis",
        "sync" => "同步",
        "cancel" => "取消",
        "net" => "网络",
        "ws" => "WebSocket",
        "list" => "列表",
        "hashmap" => "哈希表",
        "bytes" => "字节切片",
        "vector" => "向量",
        "tensor" => "张量",
        "llm" => "大模型",
        "gui" => "图形化",
        "cli" => "命令行",
        "config" => "配置",
        "signal" => "信号",
        "grpc" => "gRPC",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_file_stays_in_chinese_mode() {
        let src = "包 主程序\n函数 入口() { 变量 fn = 1; 变量 in = 2; 打印行(fn + in) }";
        assert!(!is_english_mode(src));
        assert_eq!(normalize_source(src), src);
    }

    #[test]
    fn traditional_chinese_normalizes_keywords_and_keeps_user_idents() {
        let src = "包 主程式\n結構體 顧客 { 電話: 字串 }\n函數 入口() {\n  變數 顧客甲 = 新建 顧客 { 電話: \"123\" }\n  列印行(\"顧客: ${顧客甲.電話}\")\n}";
        let out = normalize_source(src);
        assert!(out.contains("结构体 顧客 { 電話: 字符串 }"));
        assert!(out.contains("函数 入口()"));
        assert!(out.contains("变量 顧客甲 = 新建 顧客"));
        assert!(out.contains("打印行(\"顧客: ${顧客甲.電話}\")"));
    }

    #[test]
    fn english_mode_rewrites_keywords_impl_main_and_std_imports() {
        let src = r#"package main

import std.math
import std.log

trait Describable {
    fn describe(): string
}

struct User {
    name: string,
    age: int,
}

impl Describable for User {
    fn describe(): string => "${self.name} (${self.age})"
}

fn main() {
    let u = new User { name: "Alice", age: 20 }
    println("${u.describe()} ${math.sqrt(16.0)} ${u.name.len}")
}
"#;
        assert!(is_english_mode(src));
        let out = normalize_source(src);
        assert!(out.contains("包 main"));
        assert!(out.contains("导入 标准库.数学 作为 math"));
        assert!(out.contains("导入 标准库.日志 作为 log"));
        assert!(out.contains("特性 Describable"));
        assert!(out.contains("结构体 User"));
        assert!(out.contains("为 User 实现 Describable"));
        assert!(out.contains("函数 入口()"));
        assert!(out.contains("变量 u = 新建 User"));
        assert!(out.contains("打印行(\"${u.describe()} ${math.sqrt(16.0)} ${u.name.长度}\")"));
    }
}
