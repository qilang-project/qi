//! 保留字防漂移：`parser/reserved.rs` 的 RESERVED_WORDS 必须**恰好等于**
//! `grammar.lalrpop` 里的中文终结符集，`lexer/keywords.rs` 必须是它的子集。
//!
//! 为什么要双向：2026-08 只强制了单向（keywords.rs ⊆ 语法），于是「语法有、
//! 表里没有」的十来个词长期让报错提示失真。2026-09 放开十三个词时又发现
//! 全仓一共有**三份**手抄的保留字清单（keywords.rs、grammar 里两条 if 链、
//! parser/mod.rs 的 RESERVED_LANDMINES），其中两份已经过期，会对已经合法的
//! 名字继续报「是保留字」。现在只剩一份，本测试钉住它。

use std::collections::HashSet;

/// 从 grammar.lalrpop 抽出全部中文**终结符**字面量。
///
/// 按词法状态机跳过注释与 `=>` / `=>?` 之后的 Rust 动作体（含多行 `{ ... }` 与
/// 跨行表达式，直到动作层级 0 的 `,` / `;` / `}` 结束），只扫描文法模式侧的 `"..."`。
/// 这样动作代码里的 Rust 字符串（如 `receiver_name: "自己".to_string()`）绝不会被
/// 误抓成语法保留字。
fn grammar_terminals() -> HashSet<String> {
    let src = include_str!("../src/parser/grammar.lalrpop");
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut out = HashSet::new();
    let mut i = 0;
    let mut in_action = false;
    let mut action_depth = 0i32;

    while i < n {
        // 跳过行注释
        if i + 1 < n && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // 跳过块注释
        if i + 1 < n && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(n);
            continue;
        }
        // 跳过原始字符串 r#"..."# / r"..."（正则终结符或动作内 raw string）
        if bytes[i] == b'r' && i + 1 < n && (bytes[i + 1] == b'"' || bytes[i + 1] == b'#') {
            let mut j = i + 1;
            let mut hashes = 0usize;
            while j < n && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < n && bytes[j] == b'"' {
                j += 1;
                while j < n {
                    if bytes[j] == b'"' {
                        let mut k = j + 1;
                        let mut matched = 0usize;
                        while matched < hashes && k < n && bytes[k] == b'#' {
                            matched += 1;
                            k += 1;
                        }
                        if matched == hashes {
                            j = k;
                            break;
                        }
                    }
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        // 字符串字面量
        if bytes[i] == b'"' {
            let start = i + 1;
            let mut j = start;
            while j < n {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'"' {
                    break;
                }
                j += 1;
            }
            if !in_action && j <= n {
                let seg = &src[start..j];
                if !seg.is_empty() && seg.chars().all(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) {
                    out.insert(seg.to_string());
                }
            }
            i = (j + 1).min(n);
            continue;
        }
        // 字符字面量（防止 '"' / '{' / ',' 扰乱动作深度）
        if bytes[i] == b'\'' {
            let mut j = i + 1;
            if j < n && bytes[j] == b'\\' {
                j += 2;
            } else if j < n {
                j += src[j..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            }
            if j < n && bytes[j] == b'\'' {
                i = j + 1;
                continue;
            }
        }
        if !in_action {
            if i + 1 < n && bytes[i] == b'=' && bytes[i + 1] == b'>' {
                in_action = true;
                action_depth = 0;
                i += 2;
                if i < n && bytes[i] == b'?' {
                    i += 1;
                }
                continue;
            }
        } else {
            match bytes[i] {
                b'{' | b'(' | b'[' => action_depth += 1,
                b'}' | b')' | b']' => {
                    if action_depth == 0 {
                        in_action = false;
                    } else {
                        action_depth -= 1;
                    }
                }
                b',' | b';' if action_depth == 0 => {
                    in_action = false;
                }
                _ => {}
            }
        }
        i += 1;
    }
    out
}

#[test]
fn test_lexer_and_grammar_terminals_match() {
    let grammar = grammar_terminals();
    assert!(
        grammar.len() > 30,
        "只从 grammar.lalrpop 抽到 {} 个中文终结符，抽取逻辑坏了？",
        grammar.len()
    );
    let table: HashSet<String> = qi_compiler::parser::reserved::RESERVED_WORDS
        .iter()
        .map(|s| s.to_string())
        .collect();

    let mut extra_in_table: Vec<_> = table.difference(&grammar).cloned().collect();
    let mut extra_in_grammar: Vec<_> = grammar.difference(&table).cloned().collect();
    extra_in_table.sort();
    extra_in_grammar.sort();
    assert!(
        extra_in_table.is_empty(),
        "reserved.rs 里这些词语法根本没有 —— 白占用户的名字：{:?}\n\
         语法里删掉一个终结符后，记得同步 reserved.rs。",
        extra_in_table
    );
    assert!(
        extra_in_grammar.is_empty(),
        "语法里这些终结符没进 reserved.rs —— 报错提示会说不出「是保留字」：{:?}",
        extra_in_grammar
    );
}

#[test]
fn test_keywords_subset_of_reserved() {
    let reserved: HashSet<String> = qi_compiler::parser::reserved::RESERVED_WORDS
        .iter()
        .map(|s| s.to_string())
        .collect();
    let mut stale: Vec<_> = qi_compiler::lexer::keywords::KEYWORDS
        .all_keywords()
        .into_iter()
        .filter(|k| !reserved.contains(k))
        .collect();
    stale.sort();
    assert!(
        stale.is_empty(),
        "keywords.rs 里这些词已经不是保留字了，删掉它们（否则手写 lexer 会把\
         合法名字标成关键字，LSP 高亮和格式化都跟着错）：{:?}",
        stale
    );
}

/// 上下文关键字必须**同时**是语法终结符（在 RESERVED_WORDS 里）且被 `Identifier`
/// 规则收回（语法里有 `"词" => "词".to_string()` 这一臂）。只在表里登记、语法没收回，
/// 报错提示会说「能当名字」，实际却解析失败；反过来则提示说它是保留字。
#[test]
fn test_contextual_keywords_recovered_as_ident() {
    let src = include_str!("../src/parser/grammar.lalrpop");
    let reserved: HashSet<&str> = qi_compiler::parser::reserved::RESERVED_WORDS
        .iter()
        .copied()
        .collect();
    for w in qi_compiler::parser::reserved::CONTEXTUAL_WORDS {
        assert!(reserved.contains(w), "上下文关键字 `{w}` 不是语法终结符");
        let arm = format!("\"{w}\" => \"{w}\".to_string()");
        assert!(
            src.contains(&arm),
            "上下文关键字 `{w}` 没有被 Identifier 规则收回（缺 `{arm}`）"
        );
        assert!(
            !qi_compiler::parser::reserved::is_reserved(w),
            "上下文关键字 `{w}` 不该被报成保留字"
        );
    }
}
