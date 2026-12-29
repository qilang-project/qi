//! Token-stream multilingual surface normalization (Traditional Chinese + file-level English mode).
//!
//! Runs directly on the [`SpannedTok`] stream produced by [`crate::lexer::Tokenizer`],
//! BEFORE ASI (`asi::insert_semicolons`) and LALRPOP parsing. Because strings, raw strings,
//! chars, comments, and `${...}` interpolation fragments are already separated into distinct
//! tokens by the Tokenizer, this pass NEVER touches plain string text, raw strings, or
//! `Tok::InterpText`, while automatically normalizing code tokens inside `${...}` holes!

use crate::lexer::{SpannedTok, Tok};

/// Normalize a token stream for Traditional Chinese (always active) and file-level
/// English mode (activated only when the first token is `package` followed by a package name).
pub fn normalize_tokens(tokens: Vec<SpannedTok>) -> Vec<SpannedTok> {
    if tokens.is_empty() {
        return tokens;
    }
    let english = is_english_tokens(&tokens);
    let mut out = Vec::with_capacity(tokens.len() + 8);
    normalize_slice(&tokens, english, &mut out);
    out
}

/// Detect whether raw source text uses file-level English mode (`package <name>`).
/// Kept as a public helper for tooling (e.g. `qi-tools`).
pub fn is_english_mode(src: &str) -> bool {
    let chars: Vec<char> = src.chars().collect();
    let n = chars.len();
    let mut i = 0;
    while i < n && chars[i].is_whitespace() {
        i += 1;
    }
    if i >= n || !crate::lexer::tokenizer::is_ident_start(chars[i]) {
        return false;
    }
    let start = i;
    while i < n && crate::lexer::tokenizer::is_ident_continue(chars[i]) {
        i += 1;
    }
    let first: String = chars[start..i].iter().collect();
    if first != "package" {
        return false;
    }
    let ws_start = i;
    while i < n && chars[i].is_whitespace() {
        i += 1;
    }
    i > ws_start && i < n && crate::lexer::tokenizer::is_ident_start(chars[i])
}

fn is_english_tokens(tokens: &[SpannedTok]) -> bool {
    matches!(
        (tokens.first(), tokens.get(1)),
        (Some((_, Tok::Ident(first), _)), Some((_, second, _)))
            if first == "package" && is_name_like(second)
    )
}

#[inline]
fn is_name_like(tok: &Tok) -> bool {
    matches!(tok, Tok::Ident(_)) || tok.is_contextual_keyword()
}

/// Read a type head token slice (`Ident` + optional `.Ident` segments + optional `<...>`).
/// Returns `(start..end, end)` in `tokens`.
fn read_type_head_tokens(tokens: &[SpannedTok], start: usize) -> Option<(usize, usize)> {
    let mut i = start;
    if i >= tokens.len() || !is_name_like(&tokens[i].1) {
        return None;
    }
    i += 1;
    while i + 1 < tokens.len() && matches!(tokens[i].1, Tok::Dot) && is_name_like(&tokens[i + 1].1)
    {
        i += 2;
    }
    if i < tokens.len() && matches!(tokens[i].1, Tok::Lt) {
        let mut depth = 1usize;
        i += 1;
        while i < tokens.len() && depth > 0 {
            match tokens[i].1 {
                Tok::Lt => depth += 1,
                Tok::Gt => depth = depth.saturating_sub(1),
                Tok::Shr => depth = depth.saturating_sub(2),
                _ => {}
            }
            i += 1;
        }
    }
    Some((start, i))
}

fn normalize_slice(tokens: &[SpannedTok], english: bool, out: &mut Vec<SpannedTok>) {
    let n = tokens.len();
    let mut i = 0usize;

    while i < n {
        let (lo, ref tok, hi) = tokens[i];
        let after_dot = i > 0 && matches!(tokens[i - 1].1, Tok::Dot);

        // 1. Member access (`.prop` / `.method(...)`): only apply SVO member mapping
        if after_dot {
            if let Tok::Ident(ident) = tok {
                let is_call = matches!(tokens.get(i + 1), Some((_, Tok::LParen, _)));
                if let Some(mapped) = map_member_ident(ident, english, is_call) {
                    out.push((lo, Tok::Ident(mapped.to_string()), hi));
                    i += 1;
                    continue;
                }
            }
            out.push(tokens[i].clone());
            i += 1;
            continue;
        }

        // 2. Stdlib import rewrite: `导入`/`導入`/`import` `標準庫`/`标准库`/`std` `.` `<mod>`
        let is_import_kw = matches!(tok, Tok::Import)
            || matches!(tok, Tok::Ident(s) if s == "導入" || (english && s == "import"));
        if is_import_kw {
            if let Some(end_i) = try_rewrite_stdlib_import(tokens, i, english, out) {
                i = end_i;
                continue;
            }
            out.push((lo, Tok::Import, hi));
            i += 1;
            continue;
        }

        // 3. English-mode structural rewrites
        if english {
            if let Tok::Ident(ident) = tok {
                // 3a. `impl Trait for Type` → `为 Type 实现 Trait`; `impl Type` → `实现 Type`
                if ident == "impl" {
                    if let Some(end_i) = try_rewrite_english_impl(tokens, i, out) {
                        i = end_i;
                        continue;
                    }
                }

                // 3b. `for x in iterable {` / `for (k, v) in iterable {` → `遍历 iterable 取 binding {`
                if ident == "for" {
                    if let Some(end_i) = try_rewrite_english_for(tokens, i, out) {
                        i = end_i;
                        continue;
                    }
                }

                // 3c. `fn main(` → `函数 入口(`
                if ident == "fn" {
                    if let (Some((m_lo, Tok::Ident(fn_name), m_hi)), Some((_, Tok::LParen, _))) =
                        (tokens.get(i + 1), tokens.get(i + 2))
                    {
                        if fn_name == "main" {
                            out.push((lo, Tok::Fn, hi));
                            out.push((*m_lo, Tok::Ident("入口".to_string()), *m_hi));
                            i += 2;
                            continue;
                        }
                    }
                }
            }
        }

        // 4. Single-token identifier normalization (Traditional Chinese + English mode)
        if let Tok::Ident(ident) = tok {
            if ident == "否則如果" {
                let mid = lo + "否則".len();
                out.push((lo, Tok::Else, mid));
                out.push((mid, Tok::If, hi));
                i += 1;
                continue;
            }
            if let Some(mapped) = map_traditional_tok(ident) {
                out.push((lo, mapped, hi));
                i += 1;
                continue;
            }
            if english {
                if let Some(mapped) = map_english_tok(ident) {
                    out.push((lo, mapped, hi));
                    i += 1;
                    continue;
                }
            }
            // Traditional possessive suffixes for native string/array properties
            if let Some(prefix) = ident.strip_suffix("的長度") {
                out.push((lo, Tok::Ident(format!("{prefix}的长度")), hi));
                i += 1;
                continue;
            }
            if let Some(prefix) = ident.strip_suffix("的字數") {
                out.push((lo, Tok::Ident(format!("{prefix}的字数")), hi));
                i += 1;
                continue;
            }
            if let Some(prefix) = ident.strip_suffix("的為空") {
                out.push((lo, Tok::Ident(format!("{prefix}的为空")), hi));
                i += 1;
                continue;
            }
        }

        out.push(tokens[i].clone());
        i += 1;
    }
}

/// Rewrite `impl Trait for Type` → `为 Type 实现 Trait` (and `impl Type` → `实现 Type`).
fn try_rewrite_english_impl(
    tokens: &[SpannedTok],
    impl_idx: usize,
    out: &mut Vec<SpannedTok>,
) -> Option<usize> {
    let (impl_lo, _, impl_hi) = tokens[impl_idx];
    let (f_start, f_end) = read_type_head_tokens(tokens, impl_idx + 1)?;

    if let Some((for_lo, Tok::Ident(kw), for_hi)) = tokens.get(f_end) {
        if kw == "for" {
            if let Some((s_start, s_end)) = read_type_head_tokens(tokens, f_end + 1) {
                out.push((impl_lo, Tok::Wei, impl_hi));
                normalize_slice(&tokens[s_start..s_end], true, out);
                out.push((*for_lo, Tok::Impl, *for_hi));
                normalize_slice(&tokens[f_start..f_end], true, out);
                return Some(s_end);
            }
        }
    }

    out.push((impl_lo, Tok::Impl, impl_hi));
    normalize_slice(&tokens[f_start..f_end], true, out);
    Some(f_end)
}

/// Rewrite English `for x in target {` / `for (k, v) in target {` → `遍历 target 取 binding {`.
fn try_rewrite_english_for(
    tokens: &[SpannedTok],
    for_idx: usize,
    out: &mut Vec<SpannedTok>,
) -> Option<usize> {
    let (for_lo, _, for_hi) = tokens[for_idx];
    let bind_start = for_idx + 1;
    let bind_end = match tokens.get(bind_start) {
        // Destructuring pair: `(k, v)`
        Some((_, Tok::LParen, _)) => {
            let mut p = bind_start + 1;
            let mut depth = 1usize;
            while p < tokens.len() && depth > 0 {
                match tokens[p].1 {
                    Tok::LParen => depth += 1,
                    Tok::RParen => depth -= 1,
                    _ => {}
                }
                p += 1;
            }
            if depth != 0 {
                return None;
            }
            p
        }
        // Single binding: `x` or `_`
        Some((_, Tok::Ident(_) | Tok::Underscore, _)) => bind_start + 1,
        Some((_, t, _)) if t.is_contextual_keyword() => bind_start + 1,
        _ => return None,
    };

    let (in_lo, in_tok, in_hi) = tokens.get(bind_end)?;
    if !matches!(in_tok, Tok::Ident(s) if s == "in") {
        return None;
    }

    let iter_start = bind_end + 1;
    let mut p = iter_start;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    while p < tokens.len() {
        match tokens[p].1 {
            Tok::LParen => paren += 1,
            Tok::RParen => paren = paren.saturating_sub(1),
            Tok::LBracket => bracket += 1,
            Tok::RBracket => bracket = bracket.saturating_sub(1),
            Tok::LBrace if paren == 0 && bracket == 0 && brace == 0 => break,
            Tok::LBrace => brace += 1,
            Tok::RBrace => brace = brace.saturating_sub(1),
            _ => {}
        }
        p += 1;
    }
    if p <= iter_start || p >= tokens.len() {
        return None;
    }

    out.push((for_lo, Tok::For, for_hi));
    normalize_slice(&tokens[iter_start..p], true, out);
    out.push((*in_lo, Tok::Take, *in_hi));
    // Preserve binding tokens verbatim (so loop variable names aren't unexpectedly remapped)
    for tok in &tokens[bind_start..bind_end] {
        out.push(tok.clone());
    }
    Some(p)
}

/// Rewrite `import std.<mod>` / `導入 標準庫.<mod>` → `导入 标准库.<简体> [作为 <orig>]`.
fn try_rewrite_stdlib_import(
    tokens: &[SpannedTok],
    imp_idx: usize,
    english: bool,
    out: &mut Vec<SpannedTok>,
) -> Option<usize> {
    let (imp_lo, _, imp_hi) = tokens[imp_idx];
    let (root_lo, root_tok, root_hi) = tokens.get(imp_idx + 1)?;
    let root_seg = match root_tok {
        Tok::Ident(s) => s.as_str(),
        _ => return None,
    };
    let is_std_root =
        root_seg == "標準庫" || root_seg == "标准库" || (english && root_seg == "std");
    if !is_std_root {
        return None;
    }
    let (dot_lo, dot_tok, dot_hi) = tokens.get(imp_idx + 2)?;
    if !matches!(dot_tok, Tok::Dot) {
        return None;
    }
    let (mod_lo, mod_tok, mod_hi) = tokens.get(imp_idx + 3)?;
    let mod_seg = match mod_tok {
        Tok::Ident(s) => s.as_str(),
        _ => return None,
    };

    let canonical_mod = if root_seg == "std" {
        map_english_stdlib_module(mod_seg)?
    } else if let Some(cn) = map_traditional_stdlib_module(mod_seg) {
        cn
    } else if root_seg == "標準庫" {
        out.push((imp_lo, Tok::Import, imp_hi));
        out.push((*root_lo, Tok::Ident("标准库".to_string()), *root_hi));
        out.push((*dot_lo, Tok::Dot, *dot_hi));
        out.push((*mod_lo, Tok::Ident(mod_seg.to_string()), *mod_hi));
        return Some(imp_idx + 4);
    } else {
        return None;
    };

    let has_explicit_alias_or_destructure = match tokens.get(imp_idx + 4) {
        Some((_, Tok::ColonColon | Tok::As, _)) => true,
        Some((_, Tok::Ident(s), _)) => s == "作為" || (english && s == "as"),
        _ => false,
    };

    out.push((imp_lo, Tok::Import, imp_hi));
    out.push((*root_lo, Tok::Ident("标准库".to_string()), *root_hi));
    out.push((*dot_lo, Tok::Dot, *dot_hi));
    out.push((*mod_lo, Tok::Ident(canonical_mod.to_string()), *mod_hi));
    if !has_explicit_alias_or_destructure && canonical_mod != mod_seg {
        out.push((*mod_hi, Tok::As, *mod_hi));
        out.push((*mod_lo, Tok::Ident(mod_seg.to_string()), *mod_hi));
    }
    Some(imp_idx + 4)
}

/// Traditional Chinese global keyword / constructor / builtin type & function mappings.
/// Note: old `對於` / `當` / `情況` mappings are intentionally removed in v3.
fn map_traditional_tok(ident: &str) -> Option<Tok> {
    Some(match ident {
        // Keywords
        "函數" => Tok::Fn,
        "變數" => Tok::Var,
        "結構體" => Tok::Struct,
        "枚舉" => Tok::Enum,
        "類型" => Tok::Type,
        "閉包" => Tok::Closure,
        "導入" => Tok::Import,
        "導出" => Tok::Export,
        "作為" => Tok::As,
        "公開" => Tok::Pub,
        "否則" => Tok::Else,
        "遍歷" => Tok::For,
        "循環" => Tok::Loop,
        "繼續" => Tok::Continue,
        "啟動" => Tok::Spawn,
        "選擇" => Tok::Select,
        "預設" => Tok::Default,
        "異步" => Tok::Async,
        "超時" => Tok::Timeout,
        "嘗試" => Tok::Try,
        "捕獲" => Tok::Catch,
        "拋出" => Tok::Throw,
        "最終" => Tok::Finally,
        "延遲" => Tok::Defer,
        "為" => Tok::Wei,
        "實現" => Tok::Impl,
        "介面" => Tok::Trait,
        "數組" | "陣列" => Tok::Array,

        // Constructors & builtins (v3 standard: 成功/失败/没有)
        "沒有" | "無" => Tok::Ident("没有".to_string()),
        "失敗" | "敗" => Tok::Ident("失败".to_string()),

        // Builtin types
        "整數" => Tok::Ident("整数".to_string()),
        "長整數" => Tok::Ident("长整数".to_string()),
        "短整數" => Tok::Ident("短整数".to_string()),
        "浮點數" => Tok::Ident("浮点数".to_string()),
        "字元" => Tok::Ident("字符".to_string()),
        "字串" => Tok::Ident("字符串".to_string()),
        "布爾" | "布林" => Tok::Ident("布尔".to_string()),
        "位元組" | "字節" => Tok::Ident("字节".to_string()),
        "清單" => Tok::Ident("列表".to_string()),
        "選項" => Tok::Ident("选项".to_string()),
        "結果" => Tok::Ident("结果".to_string()),
        "指標" => Tok::Ident("指针".to_string()),
        "未來" => Tok::Ident("未来".to_string()),

        // Builtin functions & compiler primitives
        "列印行" => Tok::Ident("打印行".to_string()),
        "列印" => Tok::Ident("打印".to_string()),
        "輸入" => Tok::Ident("输入".to_string()),
        "長度" => Tok::Ident("长度".to_string()),
        "JSON編碼" => Tok::Ident("JSON编码".to_string()),
        "JSON解碼" => Tok::Ident("JSON解码".to_string()),
        "嘗試JSON解碼" => Tok::Ident("尝试JSON解码".to_string()),
        "詢問" => Tok::Ident("询问".to_string()),
        "嘗試詢問" => Tok::Ident("尝试询问".to_string()),
        "異步詢問" => Tok::Ident("异步询问".to_string()),
        "整數轉字串" | "整數轉字符串" => Tok::Ident("整数转字符串".to_string()),
        "字串轉整數" | "字符串轉整數" => Tok::Ident("字符串转整数".to_string()),
        "浮點轉字串" | "浮點轉字符串" => Tok::Ident("浮点转字符串".to_string()),
        "字串轉浮點" | "字符串轉浮點" => Tok::Ident("字符串转浮点数".to_string()),
        "標準庫" => Tok::Ident("标准库".to_string()),
        _ => return None,
    })
}

/// File-level English mode keyword / type / builtin mappings (only active for `package <name>`).
fn map_english_tok(ident: &str) -> Option<Tok> {
    Some(match ident {
        // Declarations & modules
        "package" => Tok::Package,
        "import" => Tok::Import,
        "export" => Tok::Export,
        "as" => Tok::As,
        "pub" => Tok::Pub,
        "fn" => Tok::Fn,
        "let" | "var" => Tok::Var,
        "const" => Tok::Const,
        "type" => Tok::Type,
        "struct" => Tok::Struct,
        "enum" => Tok::Enum,
        "trait" => Tok::Trait,
        "new" => Tok::New,
        "weak" => Tok::Weak,
        "closure" => Tok::Closure,
        "extern" => Tok::Extern,

        // Control flow (v3: while→只要, loop→循环, for→handled structurally above)
        "if" => Tok::If,
        "else" => Tok::Else,
        "while" => Tok::While,
        "loop" => Tok::Loop,
        "return" => Tok::Return,
        "break" => Tok::Break,
        "continue" => Tok::Continue,
        "match" => Tok::Match,
        "defer" => Tok::Defer,

        // Concurrency & exceptions
        "spawn" | "go" => Tok::Spawn,
        "chan" | "Chan" => Tok::Chan,
        "select" => Tok::Select,
        "default" => Tok::Default,
        "async" => Tok::Async,
        "await" => Tok::Await,
        "timeout" => Tok::Timeout,
        "try" => Tok::Try,
        "catch" => Tok::Catch,
        "throw" => Tok::Throw,
        "finally" => Tok::Finally,

        // Literals, logic & v3 constructors
        "true" => Tok::True,
        "false" => Tok::False,
        "and" => Tok::AndKw,
        "or" => Tok::OrKw,
        "not" => Tok::NotKw,
        "self" => Tok::Ident("自身".to_string()),
        "Some" => Tok::Ident("有".to_string()),
        "None" => Tok::Ident("没有".to_string()),
        "Ok" => Tok::Ident("成功".to_string()),
        "Err" => Tok::Ident("失败".to_string()),

        // Types
        "Array" | "Vec" => Tok::Array,
        "int" | "i64" => Tok::Ident("整数".to_string()),
        "long" => Tok::Ident("长整数".to_string()),
        "short" => Tok::Ident("短整数".to_string()),
        "byte" | "u8" => Tok::Ident("字节".to_string()),
        "float" | "f64" => Tok::Ident("浮点数".to_string()),
        "bool" => Tok::Ident("布尔".to_string()),
        "char" => Tok::Ident("字符".to_string()),
        "string" => Tok::Ident("字符串".to_string()),
        "void" => Tok::Ident("空".to_string()),
        "List" => Tok::Ident("列表".to_string()),
        "Dict" | "Map" => Tok::Ident("字典".to_string()),
        "Set" => Tok::Ident("集合".to_string()),
        "Option" => Tok::Ident("选项".to_string()),
        "Result" => Tok::Ident("结果".to_string()),
        "Future" => Tok::Ident("未来".to_string()),
        "Ptr" => Tok::Ident("指针".to_string()),

        // Builtin functions & primitives
        "println" => Tok::Ident("打印行".to_string()),
        "print" => Tok::Ident("打印".to_string()),
        "input" => Tok::Ident("输入".to_string()),
        "len" => Tok::Ident("长度".to_string()),
        "json_encode" => Tok::Ident("JSON编码".to_string()),
        "json_decode" => Tok::Ident("JSON解码".to_string()),
        "try_json_decode" => Tok::Ident("尝试JSON解码".to_string()),
        "ask" => Tok::Ident("询问".to_string()),
        "try_ask" => Tok::Ident("尝试询问".to_string()),
        "async_ask" => Tok::Ident("异步询问".to_string()),
        "embed" => Tok::Ident("嵌入".to_string()),
        "similarity" => Tok::Ident("相似度".to_string()),
        "int_to_str" => Tok::Ident("整数转字符串".to_string()),
        "str_to_int" => Tok::Ident("字符串转整数".to_string()),
        "float_to_str" => Tok::Ident("浮点转字符串".to_string()),
        "str_to_float" => Tok::Ident("字符串转浮点数".to_string()),
        _ => return None,
    })
}

/// Member access (`.prop` / `.method(...)`) Traditional Chinese & English SVO mappings.
fn map_member_ident(ident: &str, english: bool, is_call: bool) -> Option<&'static str> {
    match ident {
        "長度" => return Some("长度"),
        "字數" => return Some("字数"),
        "為空" => return Some("为空"),
        "替換" if is_call => return Some("替换"),
        "轉大寫" if is_call => return Some("转大写"),
        "轉小寫" if is_call => return Some("转小写"),
        "開頭是" if is_call => return Some("开头是"),
        "結尾是" if is_call => return Some("结尾是"),
        "彈出" if is_call => return Some("弹出"),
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
            "map" if is_call => "映射",
            "filter" if is_call => "过滤",
            "reduce" if is_call => "归约",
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
    use crate::lexer::Tokenizer;

    fn norm_kinds(src: &str) -> Vec<Tok> {
        let toks = Tokenizer::tokenize(src).unwrap();
        normalize_tokens(toks)
            .into_iter()
            .map(|(_, t, _)| t)
            .collect()
    }

    #[test]
    fn chinese_file_stays_in_chinese_mode() {
        let src = "包 主程序\n函数 入口() { 变量 fn = 1; 变量 for = 2; 打印行(fn + for) }";
        assert!(!is_english_mode(src));
        let toks = Tokenizer::tokenize(src).unwrap();
        let norm = normalize_tokens(toks.clone());
        assert_eq!(norm, toks);
    }

    #[test]
    fn traditional_chinese_normalizes_v3_keywords_and_keeps_user_idents() {
        let src = "包 主程式\n結構體 顧客 { 電話: 字串 }\n函數 入口() {\n  變數 顧客甲 = 新建 顧客 { 電話: \"123\" }\n  遍歷 列表 取 項 { 列印行(\"顧客: ${顧客甲.電話}\") }\n  循環 { 跳出 }\n}";
        let ks = norm_kinds(src);
        assert!(ks.contains(&Tok::Struct));
        assert!(ks.contains(&Tok::Ident("顧客".into())));
        assert!(ks.contains(&Tok::Ident("字符串".into())));
        assert!(ks.contains(&Tok::Fn));
        assert!(ks.contains(&Tok::Var));
        assert!(ks.contains(&Tok::For));
        assert!(ks.contains(&Tok::Take));
        assert!(ks.contains(&Tok::Loop));
        assert!(ks.contains(&Tok::Ident("打印行".into())));
    }

    #[test]
    fn english_mode_rewrites_v3_for_while_loop_impl_and_constructors() {
        let src = r#"package main
import std.math
trait Describable { fn describe(): string }
impl Describable for User { fn describe(): string => "${self.name.len}" }
fn main() {
    for (k, v) in items { println("${k}:${v}") }
    while x < 10 { x = x + 1 }
    loop { break }
    let a = Ok(1)
    let b = Err("e")
    let c = None
    let d = Some(2)
}
"#;
        let ks = norm_kinds(src);
        assert!(ks.contains(&Tok::Package));
        assert!(ks.contains(&Tok::Wei));
        assert!(ks.contains(&Tok::Impl));
        assert!(ks.contains(&Tok::For));
        assert!(ks.contains(&Tok::Take));
        assert!(ks.contains(&Tok::While));
        assert!(ks.contains(&Tok::Loop));
        assert!(ks.contains(&Tok::Ident("入口".into())));
        assert!(ks.contains(&Tok::Ident("成功".into())));
        assert!(ks.contains(&Tok::Ident("失败".into())));
        assert!(ks.contains(&Tok::Ident("没有".into())));
        assert!(ks.contains(&Tok::Ident("有".into())));
        assert!(ks.contains(&Tok::Ident("自身".into())));
        assert!(ks.contains(&Tok::Ident("长度".into())));
        // Check `for (k, v) in items` reordered to `遍历 items 取 (k, v)`
        let for_pos = ks.iter().position(|t| *t == Tok::For).unwrap();
        assert_eq!(ks[for_pos + 1], Tok::Ident("items".into()));
        assert_eq!(ks[for_pos + 2], Tok::Take);
        assert_eq!(ks[for_pos + 3], Tok::LParen);
    }
}
