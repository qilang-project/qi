//! Token-stream Automatic Semicolon Insertion (ASI) for Qi v3.
//!
//! Operates directly on the [`SpannedTok`] stream produced by
//! [`crate::lexer::Tokenizer`] and [`super::multilingual::normalize_tokens`],
//! eliminating the duplicate scanner that previously existed here.

use crate::lexer::{SpannedTok, Tok};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BraceKind {
    TopLevel,
    Code,
    StructOrEnum,
    DataLit,
    /// Both `匹配` and `选择` arms use `=>` (no ASI between arms).
    Match,
    ImplOrTraitOrExtern,
    /// Inside `${ ... }` interpolation expression (no ASI directly inside the hole,
    /// while nested `{ ... }` blocks inside `${...}` push `Code` and DO get ASI).
    InterpExpr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClauseHead {
    Match, // `匹配` or `选择 {`
    StructOrEnum,
    New,
    ImplOrTraitOrExtern,
    Wei, // `为` (for `为 类型 实现 特性 {`)
    For, // `遍历` (for multi-line `遍历 集合\n 取 项`)
    Other,
}

#[derive(Debug, Clone)]
struct Frame {
    kind: BraceKind,
    paren_depth: usize,
    bracket_depth: usize,
    stmt_needs_semi: bool,
    at_stmt_start: bool,
    clause_head: Option<ClauseHead>,
    clause_saw_impl: bool,
    in_fn_header: bool,
    in_defer_head: bool,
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

#[inline]
fn is_ident_like(tok: &Tok) -> bool {
    matches!(tok, Tok::Ident(_)) || tok.is_contextual_keyword()
}

/// Whether a newline occurred in `source` between `prev_end` and `next_start`.
#[inline]
fn has_newline_between(source: &str, prev_end: usize, next_start: usize) -> bool {
    if next_start <= prev_end || prev_end > source.len() {
        return false;
    }
    let end = next_start.min(source.len());
    source.as_bytes()[prev_end..end].contains(&b'\n')
}

/// Whether `tok` can legally end a statement (excluding `}`, handled via `stmt_needs_semi`).
/// Contextual keywords (`取` / `循环` / `默认` / `类型` / `超时` / `选择` / ...) CAN end a
/// statement when used as ordinary variable / identifier / module names.
fn can_end_stmt_token(tok: &Tok) -> bool {
    match tok {
        Tok::Ident(_)
        | Tok::Underscore
        | Tok::IntLit(_)
        | Tok::FloatLit(_)
        | Tok::StringLit(_)
        | Tok::RawStringLit(_)
        | Tok::CharLit(_)
        | Tok::True
        | Tok::False
        | Tok::InterpEnd
        | Tok::RParen
        | Tok::RBracket
        | Tok::Question
        | Tok::Gt
        | Tok::Shr
        // Statements that take no operand: `返回`, `跳出`, `继续`
        | Tok::Return
        | Tok::Break
        | Tok::Continue
        // Field / module names allowed at statement end (`x.数组`, `导入 标准库.通道`)
        | Tok::Array
        | Tok::Chan => true,
        t if t.is_contextual_keyword() => true,
        // Hard keywords that cannot end a statement (`如果`, `否则`, `只要`, `遍历`, `匹配`, ...)
        // and all other operators / openers:
        _ => false,
    }
}

/// Whether `next` at the start of a new line continues the previous line rather than
/// starting a new statement.
fn is_continuation_token(frame: &Frame, next: &Tok) -> bool {
    match next {
        Tok::Dot
        | Tok::ColonColon
        | Tok::Pipe
        | Tok::QuestionQuestion
        | Tok::Question
        | Tok::FatArrow
        | Tok::LBrace
        | Tok::Comma
        | Tok::RParen
        | Tok::RBracket
        | Tok::Semi
        | Tok::Plus
        | Tok::Minus
        | Tok::Star
        | Tok::Slash
        | Tok::Percent
        | Tok::EqEq
        | Tok::Ne
        | Tok::Le
        | Tok::Ge
        | Tok::Lt
        | Tok::Gt
        | Tok::AndAnd
        | Tok::OrOr
        | Tok::Amp
        | Tok::Bar
        | Tok::Caret
        | Tok::Shl
        | Tok::Shr
        | Tok::Eq
        | Tok::PlusEq
        | Tok::MinusEq
        | Tok::StarEq
        | Tok::SlashEq
        | Tok::PercentEq
        | Tok::LeftArrow
        | Tok::DotDot
        | Tok::Else
        | Tok::Catch
        | Tok::Finally
        | Tok::AndKw
        | Tok::OrKw
        | Tok::As
        | Tok::To
        | Tok::Until => true,
        // Contextual continuation keywords: only continue their respective header clauses,
        // so `变量 x = 1\n取(表, "k")` and `变量 x = 1\n实现 Foo {}` still get `;`!
        Tok::Take => frame.clause_head == Some(ClauseHead::For),
        Tok::Impl => frame.clause_head == Some(ClauseHead::Wei),
        _ => false,
    }
}

/// Insert synthetic `Tok::Semi` tokens at statement-ending newlines and before `}` of
/// single-line value blocks (e.g. `如果 c { "甲" } 否则 { "乙" }`).
pub(crate) fn insert_semicolons(source: &str, tokens: Vec<SpannedTok>) -> Vec<SpannedTok> {
    if tokens.is_empty() {
        return tokens;
    }

    let mut stack: Vec<Frame> = vec![Frame::new(BraceKind::TopLevel)];
    let mut out: Vec<SpannedTok> = Vec::with_capacity(tokens.len() + tokens.len() / 8 + 4);

    for idx in 0..tokens.len() {
        let (lo, ref tok, hi) = tokens[idx];
        let prev = if idx > 0 {
            Some(&tokens[idx - 1])
        } else {
            None
        };
        let next = tokens.get(idx + 1);

        out.push(tokens[idx].clone());

        // 1) Update state for current token
        match tok {
            Tok::InterpExprStart => {
                stack.push(Frame::new(BraceKind::InterpExpr));
                continue;
            }
            Tok::InterpExprEnd => {
                if stack.len() > 1 {
                    stack.pop();
                }
                continue;
            }
            Tok::InterpStart => {
                let frame = stack.last_mut().unwrap();
                if frame.at_stmt_start {
                    frame.stmt_needs_semi = true;
                    frame.at_stmt_start = false;
                }
                continue;
            }
            Tok::InterpText(_) => {
                continue;
            }
            Tok::InterpEnd => {
                // Fall through to newline / `}` ASI check below!
            }
            Tok::LParen => {
                let frame = stack.last_mut().unwrap();
                if frame.at_stmt_start && !frame.in_annotation {
                    frame.stmt_needs_semi = true;
                    frame.at_stmt_start = false;
                }
                frame.paren_depth += 1;
                continue;
            }
            Tok::RParen => {
                let frame = stack.last_mut().unwrap();
                frame.paren_depth = frame.paren_depth.saturating_sub(1);
                if frame.in_annotation && frame.paren_depth == 0 {
                    frame.in_annotation = false;
                    continue;
                }
                // Fall through to newline / `}` ASI check below!
            }
            Tok::LBracket => {
                let frame = stack.last_mut().unwrap();
                if frame.at_stmt_start {
                    frame.stmt_needs_semi = true;
                    frame.at_stmt_start = false;
                }
                frame.bracket_depth += 1;
                continue;
            }
            Tok::RBracket => {
                let frame = stack.last_mut().unwrap();
                frame.bracket_depth = frame.bracket_depth.saturating_sub(1);
                // Fall through to newline / `}` ASI check below!
            }
            Tok::LBrace => {
                let frame = stack.last_mut().unwrap();
                let prev_is_colon_colon =
                    prev.is_some_and(|(_, t, _)| matches!(t, Tok::ColonColon));
                let prev_is_fat_arrow = prev.is_some_and(|(_, t, _)| matches!(t, Tok::FatArrow));
                let new_kind = if prev_is_colon_colon {
                    BraceKind::DataLit
                } else if prev_is_fat_arrow {
                    BraceKind::Code
                } else {
                    match frame.clause_head {
                        Some(ClauseHead::Match) => BraceKind::Match,
                        Some(ClauseHead::StructOrEnum) => BraceKind::StructOrEnum,
                        Some(ClauseHead::New) => BraceKind::DataLit,
                        Some(ClauseHead::ImplOrTraitOrExtern) => BraceKind::ImplOrTraitOrExtern,
                        Some(ClauseHead::Wei) if frame.clause_saw_impl => {
                            BraceKind::ImplOrTraitOrExtern
                        }
                        _ => BraceKind::Code,
                    }
                };
                if frame.in_defer_head {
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
            }
            Tok::RBrace => {
                if stack.len() > 1 {
                    stack.pop();
                }
                // Fall through to newline / `}` ASI check below!
            }
            Tok::Semi => {
                let frame = stack.last_mut().unwrap();
                if frame.paren_depth == 0 && frame.bracket_depth == 0 {
                    frame.reset_stmt();
                }
                continue;
            }
            _ => {
                let frame = stack.last_mut().unwrap();
                if frame.paren_depth == 0
                    && frame.bracket_depth == 0
                    && matches!(
                        tok,
                        Tok::Eq
                            | Tok::FatArrow
                            | Tok::Comma
                            | Tok::Colon
                            | Tok::LeftArrow
                            | Tok::Pipe
                            | Tok::QuestionQuestion
                    )
                {
                    if matches!(tok, Tok::FatArrow) && frame.in_fn_header {
                        // Single-expression arrow function `函数 f(): T => expr;` requires `;`
                        frame.stmt_needs_semi = true;
                        frame.in_fn_header = false;
                    }
                    if !(matches!(tok, Tok::Comma) && frame.clause_head == Some(ClauseHead::New)) {
                        frame.reset_clause();
                    }
                }

                if frame.in_defer_head {
                    // `延迟 清理()` (not `{`): requires trailing `;`
                    frame.stmt_needs_semi = true;
                    frame.in_defer_head = false;
                }

                if frame.paren_depth == 0 && frame.bracket_depth == 0 {
                    if matches!(tok, Tok::Impl) {
                        frame.clause_saw_impl = true;
                    }
                    if frame.clause_head.is_none() {
                        let head = match tok {
                            Tok::Struct | Tok::Enum
                                if next.is_some_and(|(_, nt, _)| is_ident_like(nt)) =>
                            {
                                Some(ClauseHead::StructOrEnum)
                            }
                            Tok::Trait | Tok::Impl
                                if next.is_some_and(|(_, nt, _)| is_ident_like(nt)) =>
                            {
                                Some(ClauseHead::ImplOrTraitOrExtern)
                            }
                            Tok::Extern
                                if next
                                    .is_some_and(|(_, nt, _)| matches!(nt, Tok::StringLit(_))) =>
                            {
                                Some(ClauseHead::ImplOrTraitOrExtern)
                            }
                            Tok::Match => Some(ClauseHead::Match),
                            Tok::Select
                                if next.is_some_and(|(_, nt, _)| matches!(nt, Tok::LBrace)) =>
                            {
                                Some(ClauseHead::Match)
                            }
                            Tok::Try
                                if next.is_some_and(|(_, nt, _)| matches!(nt, Tok::LBrace)) =>
                            {
                                Some(ClauseHead::Other)
                            }
                            Tok::Loop
                                if next.is_some_and(|(_, nt, _)| matches!(nt, Tok::LBrace)) =>
                            {
                                Some(ClauseHead::Other)
                            }
                            Tok::New if next.is_some_and(|(_, nt, _)| is_ident_like(nt)) => {
                                Some(ClauseHead::New)
                            }
                            Tok::Wei => Some(ClauseHead::Wei),
                            Tok::For => Some(ClauseHead::For),
                            Tok::Fn
                            | Tok::If
                            | Tok::Else
                            | Tok::While
                            | Tok::Catch
                            | Tok::Finally
                            | Tok::Closure => Some(ClauseHead::Other),
                            _ => None,
                        };
                        if head.is_some() {
                            frame.clause_head = head;
                        }
                    }

                    if frame.at_stmt_start {
                        match tok {
                            Tok::At => {
                                frame.in_annotation = true;
                            }
                            t if frame.in_annotation && is_ident_like(t) => {
                                if !next.is_some_and(|(_, nt, _)| matches!(nt, Tok::LParen)) {
                                    frame.in_annotation = false;
                                }
                            }
                            Tok::Pub => {
                                let is_mod = next.is_some_and(|(_, nt, _)| {
                                    matches!(
                                        nt,
                                        Tok::Fn
                                            | Tok::Async
                                            | Tok::Type
                                            | Tok::Struct
                                            | Tok::Enum
                                            | Tok::Trait
                                            | Tok::Import
                                            | Tok::Var
                                            | Tok::Const
                                    )
                                });
                                if !is_mod {
                                    frame.at_stmt_start = false;
                                    frame.stmt_needs_semi = true;
                                }
                            }
                            Tok::Export => {
                                let is_mod = next.is_some_and(|(_, nt, _)| {
                                    matches!(nt, Tok::Fn | Tok::StringLit(_))
                                });
                                if !is_mod {
                                    frame.at_stmt_start = false;
                                    frame.stmt_needs_semi = true;
                                }
                            }
                            Tok::Async => {
                                let is_mod = next
                                    .is_some_and(|(_, nt, _)| matches!(nt, Tok::Fn | Tok::LBrace));
                                if !is_mod {
                                    frame.at_stmt_start = false;
                                    frame.stmt_needs_semi = true;
                                }
                            }
                            Tok::Fn => {
                                frame.at_stmt_start = false;
                                frame.in_fn_header = true;
                                // In TraitDecl / ExternBlock, a signature without `{` needs `;`
                                frame.stmt_needs_semi =
                                    frame.kind == BraceKind::ImplOrTraitOrExtern;
                            }
                            Tok::Defer => {
                                frame.at_stmt_start = false;
                                frame.in_defer_head = true;
                                frame.stmt_needs_semi = true;
                            }
                            Tok::If | Tok::While | Tok::For | Tok::Match => {
                                frame.at_stmt_start = false;
                                frame.stmt_needs_semi = false;
                            }
                            Tok::Loop | Tok::Select | Tok::Try => {
                                let is_block =
                                    next.is_some_and(|(_, nt, _)| matches!(nt, Tok::LBrace));
                                frame.at_stmt_start = false;
                                frame.stmt_needs_semi = !is_block;
                            }
                            Tok::Struct | Tok::Enum | Tok::Trait | Tok::Impl => {
                                let is_decl = next.is_some_and(|(_, nt, _)| is_ident_like(nt));
                                frame.at_stmt_start = false;
                                frame.stmt_needs_semi = !is_decl;
                            }
                            Tok::Extern => {
                                let is_decl =
                                    next.is_some_and(|(_, nt, _)| matches!(nt, Tok::StringLit(_)));
                                frame.at_stmt_start = false;
                                frame.stmt_needs_semi = !is_decl;
                            }
                            Tok::Wei => {
                                let looks_like_trait_impl = next
                                    .is_some_and(|(_, nt, _)| is_ident_like(nt))
                                    && tokens
                                        .get(idx + 2)
                                        .is_some_and(|(_, t2, _)| matches!(t2, Tok::Impl));
                                frame.at_stmt_start = false;
                                frame.stmt_needs_semi = !looks_like_trait_impl;
                            }
                            // `类型 别名 = 原类型;` is NEVER a `{}` block in v3; always needs `;`!
                            Tok::Type => {
                                frame.at_stmt_start = false;
                                frame.stmt_needs_semi = true;
                            }
                            Tok::StringLit(_)
                                if prev.is_some_and(|(_, pt, _)| matches!(pt, Tok::Export)) =>
                            {
                                // `导出 "c_sym_name" 函数 ... { ... }`: wait for `函数`
                            }
                            _ => {
                                frame.at_stmt_start = false;
                                frame.stmt_needs_semi = true;
                            }
                        }
                    }
                } else {
                    // Inside parens/brackets: track nested `新建`/`匹配`/`选择`/`如果`/`闭包`
                    let nested_head = match tok {
                        Tok::New => Some(ClauseHead::New),
                        Tok::Match => Some(ClauseHead::Match),
                        Tok::Select if next.is_some_and(|(_, nt, _)| matches!(nt, Tok::LBrace)) => {
                            Some(ClauseHead::Match)
                        }
                        Tok::If | Tok::Closure => Some(ClauseHead::Other),
                        _ => None,
                    };
                    if nested_head.is_some() {
                        frame.clause_head = nested_head;
                    }
                }
            }
        }

        // 2) Check whether a synthetic `;` should be inserted immediately AFTER `tok`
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

        let is_rbrace = matches!(tok, Tok::RBrace);
        let at_eof = next.is_none();
        let next_is_rbrace = next.is_some_and(|(_, nt, _)| matches!(nt, Tok::RBrace));
        let followed_by_newline =
            next.is_some_and(|(n_lo, _, _)| has_newline_between(source, hi, *n_lo));

        // Case A: Inline tail statement/signature right before `}` inside a `Code` or
        // `ImplOrTraitOrExtern` block, e.g.:
        //   `如果 客人的年龄 >= 18 { "成年人" } 否则 { "少年" }`
        //   `特性 可介绍 { 函数 介绍(): 字符串 }`
        //   `实现 客人 { 函数 是否成年(): 布尔 => 自身的年龄 >= 18 }`
        if matches!(frame.kind, BraceKind::Code | BraceKind::ImplOrTraitOrExtern)
            && next_is_rbrace
            && frame.stmt_needs_semi
            && (can_end_stmt_token(tok) || is_rbrace)
        {
            out.push((hi, Tok::Semi, hi));
            frame.reset_stmt();
            continue;
        }

        // Case B: End-of-line or EOF statement termination
        let next_continues = next.is_some_and(|(_, nt, _)| is_continuation_token(frame, nt));
        if at_eof || followed_by_newline {
            if !next_continues {
                if frame.stmt_needs_semi && (can_end_stmt_token(tok) || is_rbrace) {
                    out.push((hi, Tok::Semi, hi));
                    frame.reset_stmt();
                } else if is_rbrace && !frame.stmt_needs_semi {
                    frame.reset_stmt();
                }
            }
        } else if is_rbrace && !frame.stmt_needs_semi && !next_continues && !next_is_rbrace {
            // Same-line statement right after a block-terminated statement: `如果 a { 1; } 打印行(2);`
            frame.reset_stmt();
        }
        let _ = lo;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::Tokenizer;

    fn asi_kinds(src: &str) -> Vec<Tok> {
        let toks = Tokenizer::tokenize(src).unwrap();
        insert_semicolons(src, toks)
            .into_iter()
            .map(|(_, t, _)| t)
            .collect()
    }

    #[test]
    fn preserves_explicit_semicolons_without_duplicates() {
        let src = "包 主程序;\n函数 入口() {\n    变量 x: 整数 = 1;\n    打印行(x);\n}\n";
        let raw: Vec<Tok> = Tokenizer::tokenize(src)
            .unwrap()
            .into_iter()
            .map(|(_, t, _)| t)
            .collect();
        assert_eq!(asi_kinds(src), raw);
    }

    #[test]
    fn inserts_semicolons_for_v3_type_alias_loop_select_and_pipes() {
        let src = concat!(
            "包 主程序\n",
            "类型 编号 = 整数\n",
            "类型 矩阵 = 数组<数组<整数>>\n",
            "函数 翻倍(x: 整数): 整数 => x * 2\n",
            "函数 入口() {\n",
            "    变量 称呼 = 如果 20 >= 18 { \"成年人\" } 否则 { \"少年\" }\n",
            "    变量 结果 = 3\n",
            "        |> 翻倍\n",
            "    循环 {\n",
            "        跳出\n",
            "    }\n",
            "    变量 循环 = 1\n",
            "    取(表, \"k\")\n",
            "    选择 {\n",
            "        变量 m = <-ch => 打印行(m),\n",
            "        超时(100) => 打印行(\"t\"),\n",
            "        默认 => 打印行(\"d\"),\n",
            "    }\n",
            "}\n",
        );
        let ks = asi_kinds(src);
        // `类型 编号 = 整数` gets `;`
        let pos_id = ks
            .iter()
            .position(|t| *t == Tok::Ident("编号".into()))
            .unwrap();
        assert_eq!(ks[pos_id + 3], Tok::Semi);
        // `类型 矩阵 = 数组<数组<整数>>` gets `;` after `>>`
        let pos_shr = ks.iter().position(|t| *t == Tok::Shr).unwrap();
        assert_eq!(ks[pos_shr + 1], Tok::Semi);
        // `变量 循环 = 1` gets `;` even though next line starts with `取(...)`
        let pos_take = ks.iter().position(|t| *t == Tok::Take).unwrap();
        assert_eq!(ks[pos_take - 1], Tok::Semi);
        // No stray `;` inserted inside `选择 { ... }` before `=>` or after arms
        let pos_sel = ks.iter().position(|t| *t == Tok::Select).unwrap();
        let pos_sel_end = ks[pos_sel..]
            .iter()
            .position(|t| *t == Tok::RBrace)
            .unwrap()
            + pos_sel;
        assert!(!ks[pos_sel..pos_sel_end].contains(&Tok::Semi));
    }

    #[test]
    fn preserves_multiline_for_take_and_dict_literal() {
        let src = concat!(
            "包 主程序\n",
            "函数 入口() {\n",
            "    遍历 集合\n",
            "        取 项 {\n",
            "            打印行(项)\n",
            "        }\n",
            "    变量 分数 = 新建 字典<字符串, 整数> {\n",
            "        \"张三\" => 95,\n",
            "        \"李四\" => 88\n",
            "    }\n",
            "}\n",
        );
        let ks = asi_kinds(src);
        let pos_take = ks.iter().position(|t| *t == Tok::Take).unwrap();
        // `集合` right before newline + `取` must NOT have a `;` inserted
        assert_eq!(ks[pos_take - 1], Tok::Ident("集合".into()));
    }
}
