//! Automatic Semicolon Insertion (ASI) for Qi.
//!
//! Runs after `strip_comments` and `normalize_chinese_punctuation`, and before
//! `normalize_string_interpolation`. Preserves all line numbers; for source that
//! already uses explicit semicolons, returns the input unchanged byte-for-byte.

use super::quoted_string_close;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokKind {
    Ident,
    Literal,
    Punct,
}

#[derive(Debug, Clone)]
struct Tok {
    kind: TokKind,
    text: String,
    start: usize,
    end: usize,
    line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BraceKind {
    TopLevel,
    Code,
    StructOrEnum,
    DataLit,
    Match,
    ImplOrTraitOrExtern,
}

#[derive(Debug, Clone)]
struct Frame {
    kind: BraceKind,
    paren_depth: usize,
    bracket_depth: usize,
    stmt_needs_semi: bool,
    at_stmt_start: bool,
    /// First significant keyword of the current clause (used to classify the next `{`).
    clause_head: Option<String>,
    /// Whether `实现` appeared in the current clause (for `为 类型 实现 特性 {`).
    clause_saw_impl: bool,
    /// Whether `函数` header in this frame is currently awaiting `{` or `=>` or `;`.
    in_fn_header: bool,
    /// Whether the current statement is `延迟` (if `{` follows immediately, no trailing `;`).
    in_defer_head: bool,
    /// Whether currently inside an `@注解` or `@注解(...)` prefix before the annotated decl.
    in_annotation: bool,
}

impl Frame {
    fn new(kind: BraceKind) -> Self {
        Self {
            kind,
            paren_depth: 0,
            bracket_depth: 0,
            stmt_needs_semi: false,
            at_stmt_start: true,
            clause_head: None,
            clause_saw_impl: false,
            in_fn_header: false,
            in_defer_head: false,
            in_annotation: false,
        }
    }

    fn reset_stmt(&mut self) {
        self.stmt_needs_semi = false;
        self.at_stmt_start = true;
        self.clause_head = None;
        self.clause_saw_impl = false;
        self.in_fn_header = false;
        self.in_defer_head = false;
        self.in_annotation = false;
    }

    fn reset_clause(&mut self) {
        self.clause_head = None;
        self.clause_saw_impl = false;
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || ('\u{4e00}'..='\u{9fff}').contains(&c)
}

fn is_ident_cont(c: char) -> bool {
    is_ident_start(c) || c.is_ascii_digit()
}

fn tokenize_for_asi(s: &str) -> Vec<Tok> {
    let chars: Vec<char> = s.chars().collect();
    let mut byte_offs: Vec<usize> = Vec::with_capacity(chars.len() + 1);
    let mut off = 0usize;
    for &c in &chars {
        byte_offs.push(off);
        off += c.len_utf8();
    }
    byte_offs.push(off);

    let n = chars.len();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut toks = Vec::new();

    while i < n {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        let tok_line = line;
        let start = byte_offs[i];

        // Raw backtick string
        if c == '`' {
            i += 1;
            while i < n && chars[i] != '`' {
                if chars[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            if i < n {
                i += 1;
            }
            toks.push(Tok {
                kind: TokKind::Literal,
                text: String::new(),
                start,
                end: byte_offs[i],
                line: tok_line,
            });
            continue;
        }

        // Format string `f"..."` or plain string `"..."`
        if c == '"' || (c == 'f' && i + 1 < n && chars[i + 1] == '"') {
            let q_idx = if c == 'f' { i + 1 } else { i };
            let end_idx = quoted_string_close(&chars, q_idx).map_or(n, |k| k + 1);
            for &ch in &chars[i..end_idx] {
                if ch == '\n' {
                    line += 1;
                }
            }
            i = end_idx;
            toks.push(Tok {
                kind: TokKind::Literal,
                text: String::new(),
                start,
                end: byte_offs[i],
                line: tok_line,
            });
            continue;
        }

        // Char literal `'x'` / `'\n'`
        if c == '\'' {
            i += 1;
            if i < n && chars[i] == '\\' {
                i += 2.min(n - i);
            } else if i < n {
                if chars[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            if i < n && chars[i] == '\'' {
                i += 1;
            }
            toks.push(Tok {
                kind: TokKind::Literal,
                text: String::new(),
                start,
                end: byte_offs[i],
                line: tok_line,
            });
            continue;
        }

        // Number literal (int / hex / bin / float / scientific)
        if c.is_ascii_digit() {
            i += 1;
            while i < n {
                let ch = chars[i];
                if ch.is_ascii_alphanumeric() || ch == '_' {
                    i += 1;
                } else if ch == '.' && i + 1 < n && chars[i + 1].is_ascii_digit() {
                    i += 1;
                } else if (ch == '+' || ch == '-') && i > 0 && matches!(chars[i - 1], 'e' | 'E') {
                    i += 1;
                } else {
                    break;
                }
            }
            toks.push(Tok {
                kind: TokKind::Literal,
                text: String::new(),
                start,
                end: byte_offs[i],
                line: tok_line,
            });
            continue;
        }

        // Identifier / keyword
        if is_ident_start(c) {
            let start_i = i;
            i += 1;
            while i < n && is_ident_cont(chars[i]) {
                i += 1;
            }
            let text: String = chars[start_i..i].iter().collect();
            toks.push(Tok {
                kind: TokKind::Ident,
                text,
                start,
                end: byte_offs[i],
                line: tok_line,
            });
            continue;
        }

        // Two-char punctuation operators
        if i + 1 < n {
            let two: [char; 2] = [c, chars[i + 1]];
            let matched = match two {
                ['|', '>'] => Some("|>"),
                ['=', '>'] => Some("=>"),
                [':', ':'] => Some("::"),
                ['.', '.'] => Some(".."),
                ['?', '?'] => Some("??"),
                ['<', '-'] => Some("<-"),
                [':', '='] => Some(":="),
                ['+', '='] => Some("+="),
                ['-', '='] => Some("-="),
                ['*', '='] => Some("*="),
                ['/', '='] => Some("/="),
                ['%', '='] => Some("%="),
                ['=', '='] => Some("=="),
                ['!', '='] => Some("!="),
                ['<', '='] => Some("<="),
                ['>', '='] => Some(">="),
                ['&', '&'] => Some("&&"),
                ['|', '|'] => Some("||"),
                ['<', '<'] => Some("<<"),
                ['>', '>'] => Some(">>"),
                _ => None,
            };
            if let Some(op) = matched {
                i += 2;
                toks.push(Tok {
                    kind: TokKind::Punct,
                    text: op.to_string(),
                    start,
                    end: byte_offs[i],
                    line: tok_line,
                });
                continue;
            }
        }

        // Single-char punctuation
        i += 1;
        toks.push(Tok {
            kind: TokKind::Punct,
            text: c.to_string(),
            start,
            end: byte_offs[i],
            line: tok_line,
        });
    }

    toks
}

/// Whether `tok` can legally end a statement (excluding `}`, handled via `stmt_needs_semi`).
/// Contextual keywords (类型/超时/包/公开/异步/弱/在/新建/延迟/为/...) CAN end a statement
/// when used as ordinary variable/identifier expressions.
fn can_end_stmt_token(tok: &Tok) -> bool {
    match tok.kind {
        TokKind::Literal => true,
        TokKind::Punct => matches!(tok.text.as_str(), ")" | "]" | "?" | ">"),
        TokKind::Ident => !matches!(
            tok.text.as_str(),
            "如果"
                | "否则"
                | "当"
                | "对于"
                | "到"
                | "直到"
                | "循环"
                | "匹配"
                | "情况"
                | "默认"
                | "捕获"
                | "最终"
                | "抛出"
                | "函数"
                | "变量"
                | "常量"
                | "且"
                | "或"
                | "非"
                | "作为"
                | "启动"
                | "等待"
                | "闭包"
        ),
    }
}

/// Whether `next` at the start of a new line continues the previous line rather than starting a new statement.
fn is_continuation_token(next: &Tok) -> bool {
    match next.kind {
        TokKind::Punct => matches!(
            next.text.as_str(),
            "." | "::"
                | "|>"
                | "??"
                | "?"
                | "=>"
                | "{"
                | ","
                | ")"
                | "]"
                | ";"
                | "+"
                | "-"
                | "*"
                | "/"
                | "%"
                | "=="
                | "!="
                | "<="
                | ">="
                | "<"
                | ">"
                | "&&"
                | "||"
                | "&"
                | "|"
                | "^"
                | "<<"
                | ">>"
                | "="
                | "+="
                | "-="
                | "*="
                | "/="
                | "%="
                | "<-"
                | ".."
        ),
        TokKind::Ident => matches!(
            next.text.as_str(),
            "否则" | "捕获" | "最终" | "且" | "或" | "作为" | "到" | "直到" | "实现"
        ),
        TokKind::Literal => false,
    }
}

/// Insert optional semicolons at statement-ending newlines and before `}` of single-line
/// value blocks (e.g. `如果 c { "甲" } 否则 { "乙" }`).
pub(crate) fn insert_optional_semicolons(s: &str) -> String {
    let toks = tokenize_for_asi(s);
    if toks.is_empty() {
        return s.to_string();
    }

    let mut stack: Vec<Frame> = vec![Frame::new(BraceKind::TopLevel)];
    // Byte positions in `s` where `;` should be inserted (strictly ascending).
    let mut inserts: Vec<usize> = Vec::new();

    for idx in 0..toks.len() {
        let tok = &toks[idx];
        let prev = if idx > 0 { Some(&toks[idx - 1]) } else { None };
        let next = toks.get(idx + 1);

        // 1) Update state for current token
        if tok.kind == TokKind::Punct && tok.text == "(" {
            let frame = stack.last_mut().unwrap();
            if frame.at_stmt_start && !frame.in_annotation {
                frame.stmt_needs_semi = true;
                frame.at_stmt_start = false;
            }
            frame.paren_depth += 1;
            continue;
        }
        if tok.kind == TokKind::Punct && tok.text == ")" {
            let frame = stack.last_mut().unwrap();
            frame.paren_depth = frame.paren_depth.saturating_sub(1);
            if frame.in_annotation && frame.paren_depth == 0 {
                frame.in_annotation = false;
                continue;
            }
            // Fall through to newline / `}` ASI check below!
        } else if tok.kind == TokKind::Punct && tok.text == "[" {
            let frame = stack.last_mut().unwrap();
            if frame.at_stmt_start {
                frame.stmt_needs_semi = true;
                frame.at_stmt_start = false;
            }
            frame.bracket_depth += 1;
            continue;
        } else if tok.kind == TokKind::Punct && tok.text == "]" {
            let frame = stack.last_mut().unwrap();
            frame.bracket_depth = frame.bracket_depth.saturating_sub(1);
            // Fall through to newline / `}` ASI check below!
        } else if tok.kind == TokKind::Punct && tok.text == "{" {
            let frame = stack.last_mut().unwrap();
            // Classify the new brace block using the current frame's clause head & previous token.
            let prev_is_colon_colon =
                prev.is_some_and(|p| p.kind == TokKind::Punct && p.text == "::");
            let prev_is_fat_arrow =
                prev.is_some_and(|p| p.kind == TokKind::Punct && p.text == "=>");
            let new_kind = if prev_is_colon_colon {
                BraceKind::DataLit
            } else if prev_is_fat_arrow {
                BraceKind::Code
            } else {
                match frame.clause_head.as_deref() {
                    Some("匹配") => BraceKind::Match,
                    Some("结构体" | "类型" | "枚举" | "联合体") => {
                        BraceKind::StructOrEnum
                    }
                    Some("新建") => BraceKind::DataLit,
                    Some("实现" | "特性" | "外部") => BraceKind::ImplOrTraitOrExtern,
                    Some("为") if frame.clause_saw_impl => BraceKind::ImplOrTraitOrExtern,
                    _ => BraceKind::Code,
                }
            };
            if frame.in_defer_head {
                // `延迟 { ... }` block form has no trailing `;`
                frame.stmt_needs_semi = false;
                frame.in_defer_head = false;
            }
            if frame.in_fn_header {
                frame.in_fn_header = false;
                frame.stmt_needs_semi = false;
            }
            frame.reset_clause();
            stack.push(Frame::new(new_kind));
            continue;
        } else if tok.kind == TokKind::Punct && tok.text == "}" {
            if stack.len() > 1 {
                stack.pop();
            }
            // Fall through to newline / `}` ASI check below!
        } else if tok.kind == TokKind::Punct && tok.text == ";" {
            let frame = stack.last_mut().unwrap();
            if frame.paren_depth == 0 && frame.bracket_depth == 0 {
                frame.reset_stmt();
            }
            continue;
        } else {
            let frame = stack.last_mut().unwrap();
            // Reset clause head on expression separators at paren/bracket depth 0 so nested
            // `匹配`/`新建`/`如果` classify cleanly without `,` inside `匹配 除法(10, 2) {`
            // or `新建 字典<字符串, 整数> {` wiping out the outer clause head.
            if frame.paren_depth == 0
                && frame.bracket_depth == 0
                && tok.kind == TokKind::Punct
                && matches!(
                    tok.text.as_str(),
                    "=" | "=>" | "," | ":" | "<-" | "|>" | "??"
                )
            {
                if tok.text == "=>" && frame.in_fn_header {
                    // Single-expression arrow function `函数 f(): T => expr;` requires `;`
                    frame.stmt_needs_semi = true;
                    frame.in_fn_header = false;
                }
                if tok.text == ":"
                    && frame.kind == BraceKind::Code
                    && frame
                        .clause_head
                        .as_deref()
                        .is_some_and(|h| matches!(h, "情况" | "默认"))
                {
                    frame.reset_stmt();
                    continue;
                }
                if !(tok.text == "," && frame.clause_head.as_deref() == Some("新建"))
                    && !(tok.text == "<-" && frame.clause_head.as_deref() == Some("情况"))
                {
                    frame.reset_clause();
                }
            }

            if frame.in_defer_head {
                // `延迟 清理()` (not `{`): requires trailing `;`
                frame.stmt_needs_semi = true;
                frame.in_defer_head = false;
            }

            if frame.paren_depth == 0 && frame.bracket_depth == 0 {
                if tok.kind == TokKind::Ident && tok.text == "实现" {
                    frame.clause_saw_impl = true;
                }
                if frame.clause_head.is_none() && tok.kind == TokKind::Ident {
                    let is_clause_head = match tok.text.as_str() {
                        "结构体" | "类型" | "枚举" | "联合体" | "特性" | "实现" => {
                            next.is_some_and(|nt| nt.kind == TokKind::Ident)
                        }
                        "外部" => next.is_some_and(|nt| nt.kind == TokKind::Literal),
                        "选择" | "尝试" => {
                            next.is_some_and(|nt| nt.kind == TokKind::Punct && nt.text == "{")
                        }
                        "新建" => next.is_some_and(|nt| nt.kind == TokKind::Ident),
                        "匹配" | "为" | "函数" | "如果" | "否则" | "当" | "对于" | "循环"
                        | "捕获" | "最终" | "情况" | "默认" | "闭包" => true,
                        _ => false,
                    };
                    if is_clause_head {
                        frame.clause_head = Some(tok.text.clone());
                    }
                }
                if frame.at_stmt_start {
                    match tok.kind {
                        TokKind::Punct if tok.text == "@" => {
                            // Annotation prefix (`@工具("...")`): keep `at_stmt_start` until target decl
                            frame.in_annotation = true;
                        }
                        TokKind::Ident if frame.in_annotation => {
                            // Annotation name after `@`: if `(` doesn't immediately follow, end annotation
                            if !next.is_some_and(|nt| nt.kind == TokKind::Punct && nt.text == "(") {
                                frame.in_annotation = false;
                            }
                        }
                        TokKind::Ident => match tok.text.as_str() {
                            "公开" => {
                                let is_mod = next.is_some_and(|nt| {
                                    nt.kind == TokKind::Ident
                                        && matches!(
                                            nt.text.as_str(),
                                            "函数"
                                                | "异步"
                                                | "类型"
                                                | "结构体"
                                                | "枚举"
                                                | "特性"
                                                | "导入"
                                                | "变量"
                                                | "常量"
                                        )
                                });
                                if !is_mod {
                                    frame.at_stmt_start = false;
                                    frame.stmt_needs_semi = true;
                                }
                            }
                            "导出" => {
                                let is_mod = next.is_some_and(|nt| {
                                    (nt.kind == TokKind::Ident && nt.text == "函数")
                                        || nt.kind == TokKind::Literal
                                });
                                if !is_mod {
                                    frame.at_stmt_start = false;
                                    frame.stmt_needs_semi = true;
                                }
                            }
                            "异步" => {
                                let is_mod = next.is_some_and(|nt| {
                                    (nt.kind == TokKind::Ident && nt.text == "函数")
                                        || (nt.kind == TokKind::Punct && nt.text == "{")
                                });
                                if !is_mod {
                                    frame.at_stmt_start = false;
                                    frame.stmt_needs_semi = true;
                                }
                            }
                            "私有" => {}
                            "函数" => {
                                frame.at_stmt_start = false;
                                frame.in_fn_header = true;
                                // In TraitDecl / ExternBlock, a signature without `{` needs `;`
                                frame.stmt_needs_semi =
                                    frame.kind == BraceKind::ImplOrTraitOrExtern;
                            }
                            "延迟" => {
                                frame.at_stmt_start = false;
                                frame.in_defer_head = true;
                                frame.stmt_needs_semi = true;
                            }
                            "如果" | "当" | "对于" | "循环" | "匹配" | "情况" | "默认" =>
                            {
                                frame.at_stmt_start = false;
                                frame.stmt_needs_semi = false;
                            }
                            "选择" | "尝试" => {
                                let is_block = next
                                    .is_some_and(|nt| nt.kind == TokKind::Punct && nt.text == "{");
                                frame.at_stmt_start = false;
                                frame.stmt_needs_semi = !is_block;
                            }
                            "结构体" | "类型" | "枚举" | "联合体" | "特性" | "实现" =>
                            {
                                let is_decl = next.is_some_and(|nt| nt.kind == TokKind::Ident);
                                frame.at_stmt_start = false;
                                frame.stmt_needs_semi = !is_decl;
                            }
                            "外部" => {
                                let is_decl = next.is_some_and(|nt| nt.kind == TokKind::Literal);
                                frame.at_stmt_start = false;
                                frame.stmt_needs_semi = !is_decl;
                            }
                            "为" => {
                                // `为 类型 实现 特性 { ... }` has no trailing `;`;
                                // `为 = 1` or `为()` is a regular expression statement needing `;`.
                                let looks_like_trait_impl = next
                                    .is_some_and(|nt| nt.kind == TokKind::Ident)
                                    && toks.get(idx + 2).is_some_and(|t2| {
                                        t2.kind == TokKind::Ident && t2.text == "实现"
                                    });
                                frame.at_stmt_start = false;
                                frame.stmt_needs_semi = !looks_like_trait_impl;
                            }
                            _ => {
                                frame.at_stmt_start = false;
                                frame.stmt_needs_semi = true;
                            }
                        },
                        TokKind::Literal
                            if prev
                                .is_some_and(|p| p.kind == TokKind::Ident && p.text == "导出") =>
                        {
                            // `导出 "c_sym_name" 函数 ... { ... }`: keep waiting for `函数`
                        }
                        _ => {
                            frame.at_stmt_start = false;
                            frame.stmt_needs_semi = true;
                        }
                    }
                }
            } else if tok.kind == TokKind::Ident
                && matches!(tok.text.as_str(), "新建" | "匹配" | "如果" | "闭包")
            {
                frame.clause_head = Some(tok.text.clone());
            }
        }

        // 2) Check whether a `;` should be inserted immediately AFTER `tok`
        let frame = stack.last_mut().unwrap();
        if frame.paren_depth != 0 || frame.bracket_depth != 0 {
            continue;
        }
        let allow_asi = matches!(
            frame.kind,
            BraceKind::TopLevel | BraceKind::Code | BraceKind::ImplOrTraitOrExtern
        );
        if !allow_asi {
            continue;
        }

        let is_rbrace = tok.kind == TokKind::Punct && tok.text == "}";
        let at_eof = next.is_none();
        let next_is_rbrace = next.is_some_and(|nt| nt.kind == TokKind::Punct && nt.text == "}");
        let followed_by_newline = next.is_some_and(|nt| nt.line > tok.line);

        // Case A: Inline value-block tail expression right before `}` inside a `Code` block,
        // e.g. `如果 客人的年龄 >= 18 { "成年人" } 否则 { "少年" }`
        if frame.kind == BraceKind::Code
            && next_is_rbrace
            && frame.stmt_needs_semi
            && (can_end_stmt_token(tok) || is_rbrace)
        {
            inserts.push(tok.end);
            frame.reset_stmt();
            continue;
        }

        // Case B: End-of-line or EOF statement termination
        let next_continues = next.is_some_and(is_continuation_token);
        if at_eof || followed_by_newline {
            if !next_continues {
                if frame.stmt_needs_semi && (can_end_stmt_token(tok) || is_rbrace) {
                    inserts.push(tok.end);
                    frame.reset_stmt();
                } else if is_rbrace && !frame.stmt_needs_semi {
                    // Block-terminated statement (`如果 {}`, `函数 f() {}`, `结构体 S {}`) finished
                    frame.reset_stmt();
                }
            }
        } else if is_rbrace && !frame.stmt_needs_semi && !next_continues && !next_is_rbrace {
            // Same-line statement right after a block-terminated statement: `如果 a { 1; } 打印行(2);`
            frame.reset_stmt();
        }
    }

    if inserts.is_empty() {
        return s.to_string();
    }

    let mut out = String::with_capacity(s.len() + inserts.len());
    let mut last = 0usize;
    for pos in inserts {
        out.push_str(&s[last..pos]);
        out.push(';');
        last = pos;
    }
    out.push_str(&s[last..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_explicit_semicolons_byte_for_byte() {
        let src = "包 主程序;\n函数 入口() {\n    变量 x: 整数 = 1;\n    打印行(x);\n}\n";
        assert_eq!(insert_optional_semicolons(src), src);
    }

    #[test]
    fn inserts_semicolons_for_semicolon_free_code() {
        let src = concat!(
            "包 主程序\n",
            "函数 翻倍(x: 整数): 整数 => x * 2\n",
            "函数 入口() {\n",
            "    变量 称呼 = 如果 20 >= 18 { \"成年人\" } 否则 { \"少年\" }\n",
            "    变量 结果 = 3\n",
            "        |> 翻倍\n",
            "    打印行(称呼)\n",
            "    打印行(结果)\n",
            "}\n"
        );
        let out = insert_optional_semicolons(src);
        assert!(out.contains("包 主程序;"), "got:\n{out}");
        assert!(out.contains("=> x * 2;"), "got:\n{out}");
        assert!(
            out.contains("{ \"成年人\"; } 否则 { \"少年\"; };"),
            "got:\n{out}"
        );
        assert!(
            out.contains("变量 结果 = 3\n        |> 翻倍;"),
            "got:\n{out}"
        );
        assert!(out.contains("打印行(称呼);"), "got:\n{out}");
        assert!(out.contains("打印行(结果);"), "got:\n{out}");
    }

    #[test]
    fn preserves_multiline_generic_dict_literal_without_semicolons() {
        let src = concat!(
            "包 主程序;\n",
            "函数 入口() {\n",
            "    变量 分数 = 新建 字典<字符串, 整数> {\n",
            "        \"张三\" => 95,\n",
            "        \"李四\" => 88\n",
            "    };\n",
            "}\n"
        );
        assert_eq!(insert_optional_semicolons(src), src);
    }

    #[test]
    fn preserves_match_with_multi_arg_scrutinee_call() {
        let src = concat!(
            "包 主程序;\n",
            "函数 入口() {\n",
            "    匹配 除法(10, 2) {\n",
            "        成(商) => { 打印行(商); }\n",
            "        败(错) => { 打印行(错); }\n",
            "    }\n",
            "}\n"
        );
        assert_eq!(insert_optional_semicolons(src), src);
    }
}
