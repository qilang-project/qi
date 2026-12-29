//! Semantic tokens provider for Qi source.
//!
//! Scans the raw document and classifies each token into one of the
//! capability-declared types (KEYWORD/TYPE/FUNCTION/VARIABLE/STRING/NUMBER/
//! COMMENT/OPERATOR/PROPERTY), including v3 Chinese possessive `的` splitting
//! (e.g. `自身的姓名` → `VARIABLE("自身")` + `OPERATOR("的")` + `PROPERTY("姓名")`).
//! Token indices must match the order declared in `SemanticTokensLegend` at the
//! `lib.rs` server-capability site.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use log::{debug, warn};
use lsp_server::{Connection, Message, Request, Response};
use lsp_types::{SemanticTokens, SemanticTokensParams, SemanticTokensResult};
use qi_compiler::parser::ast::{AstNode, MatchPattern, Program, SelectCaseKind, TypeNode};

use crate::document::DocumentManager;

const TOKEN_KEYWORD: u32 = 0;
const TOKEN_TYPE: u32 = 1;
const TOKEN_FUNCTION: u32 = 2;
const TOKEN_VARIABLE: u32 = 3;
const TOKEN_STRING: u32 = 4;
const TOKEN_NUMBER: u32 = 5;
const TOKEN_COMMENT: u32 = 6;
const TOKEN_OPERATOR: u32 = 7;
const TOKEN_PROPERTY: u32 = 8;

/// Native zero-argument properties recognized on strings, arrays, and dictionaries.
const NATIVE_PROPERTIES: &[&str] = &["长度", "字数", "字节数", "为空"];

/// Native SVO methods recognized for possessive method calls (e.g. `词表的切分(",")`).
const NATIVE_METHODS: &[&str] = &[
    // String
    "包含",
    "开头是",
    "结尾是",
    "查找",
    "字节查找",
    "替换",
    "去空白",
    "转大写",
    "转小写",
    "取字",
    "切分",
    "字符数组",
    "长度",
    "字节数",
    "字数",
    "为空",
    // Array
    "添加",
    "弹出",
    "映射",
    "过滤",
    "归约",
    // Dict
    "存在",
    "获取",
    "删除",
    "清空",
    "键",
    "值",
];

/// Handle textDocument/semanticTokens/full.
pub async fn handle_semantic_tokens_full(
    connection: &Connection,
    request: Request,
    document_manager: &DocumentManager,
) -> Result<()> {
    debug!("Handling semanticTokens/full request");

    let params: SemanticTokensParams = serde_json::from_value(request.params)?;
    let uri = params.text_document.uri.to_string();

    let tokens = match document_manager.get_document_content(&uri) {
        Some(content) => {
            let ast = document_manager.get_document_ast(&uri);
            compute_tokens_with_ast(&content, ast.as_deref())
        }
        None => {
            warn!("Document not found for semantic tokens: {}", uri);
            Vec::new()
        }
    };

    let result = SemanticTokensResult::Tokens(SemanticTokens {
        result_id: None,
        data: tokens,
    });

    let response = Response {
        id: request.id,
        response_result: Ok(serde_json::to_value(result)?),
    };
    connection.sender.send(Message::Response(response))?;
    Ok(())
}

/// Raw token before delta-encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RawToken {
    line: u32,
    start_char: u32,
    length: u32,
    token_type: u32,
}

/// Per-file symbol context collected from the AST (with text fallback when parsing fails)
/// used to split Chinese possessive identifiers (`自身的姓名`, `客人的年龄`, `词表的长度`)
/// accurately without mis-splitting ordinary words like `目的`.
#[derive(Default)]
struct PossessiveContext {
    /// Known variable / parameter names in the document (always includes `"自身"`).
    known_vars: HashSet<String>,
    /// Variable name -> declared struct type name when statically evident.
    var_struct_types: HashMap<String, String>,
    /// Struct name -> declared field names.
    struct_fields: HashMap<String, HashSet<String>>,
    /// Union of all struct field names declared in this file.
    all_struct_fields: HashSet<String>,
    /// All method names declared in impl blocks, structs, or traits.
    struct_methods: HashSet<String>,
    /// Enum name -> declared variant names (for enum possessive `颜色的红`).
    enum_variants: HashMap<String, HashSet<String>>,
    /// Exact identifiers declared in the document (exact matches win over possessive split).
    exact_declared: HashSet<String>,
}

impl PossessiveContext {
    fn from_source_and_ast(source: &str, ast: Option<&Program>) -> Self {
        let mut ctx = Self::default();
        ctx.known_vars.insert("自身".to_string());
        if let Some(prog) = ast {
            ctx.collect_program(prog);
        } else if let Ok(prog) = qi_compiler::parser::Parser::new().parse_source(source) {
            ctx.collect_program(&prog);
        } else {
            ctx.collect_fallback_text(source);
        }
        ctx
    }

    fn collect_program(&mut self, program: &Program) {
        for stmt in &program.statements {
            self.collect_node(stmt);
        }
    }

    fn collect_node(&mut self, node: &AstNode) {
        match node {
            AstNode::VarDecl(vd) => {
                self.known_vars.insert(vd.name.clone());
                self.exact_declared.insert(vd.name.clone());
                if let Some(ty) = vd.type_annotation.as_ref().and_then(extract_custom_type) {
                    self.var_struct_types.insert(vd.name.clone(), ty);
                } else if let Some(init) = &vd.initializer {
                    if let AstNode::StructInitExpr(si) = init.as_ref() {
                        self.var_struct_types
                            .insert(vd.name.clone(), si.struct_name.clone());
                    }
                }
                if let Some(init) = &vd.initializer {
                    self.collect_node(init);
                }
            }
            AstNode::TupleDestructureDecl(td) => {
                for name in &td.names {
                    if name != "_" {
                        self.known_vars.insert(name.clone());
                        self.exact_declared.insert(name.clone());
                    }
                }
                self.collect_node(&td.initializer);
            }
            AstNode::FnDecl(fd) => {
                self.exact_declared.insert(fd.name.clone());
                for p in &fd.parameters {
                    self.known_vars.insert(p.name.clone());
                    self.exact_declared.insert(p.name.clone());
                    if let Some(ty) = p.type_annotation.as_ref().and_then(extract_custom_type) {
                        self.var_struct_types.insert(p.name.clone(), ty);
                    }
                }
                for stmt in &fd.body {
                    self.collect_node(stmt);
                }
            }
            AstNode::MethodDecl(md) => {
                self.struct_methods.insert(md.method_name.clone());
                self.exact_declared.insert(md.method_name.clone());
                if !md.receiver_name.is_empty() {
                    self.known_vars.insert(md.receiver_name.clone());
                }
                for p in &md.parameters {
                    self.known_vars.insert(p.name.clone());
                    self.exact_declared.insert(p.name.clone());
                    if let Some(ty) = p.type_annotation.as_ref().and_then(extract_custom_type) {
                        self.var_struct_types.insert(p.name.clone(), ty);
                    }
                }
                for stmt in &md.body {
                    self.collect_node(stmt);
                }
            }
            AstNode::StructDecl(sd) => {
                self.exact_declared.insert(sd.name.clone());
                let entry = self.struct_fields.entry(sd.name.clone()).or_default();
                for f in &sd.fields {
                    entry.insert(f.name.clone());
                    self.all_struct_fields.insert(f.name.clone());
                }
                for m in &sd.methods {
                    self.collect_node(&AstNode::MethodDecl(m.clone()));
                }
            }
            AstNode::EnumDecl(ed) => {
                self.exact_declared.insert(ed.name.clone());
                let entry = self.enum_variants.entry(ed.name.clone()).or_default();
                for v in &ed.variants {
                    entry.insert(v.name.clone());
                }
            }
            AstNode::TypeAliasDecl(ta) => {
                self.exact_declared.insert(ta.name.clone());
            }
            AstNode::TraitDecl(td) => {
                self.exact_declared.insert(td.name.clone());
                for m in &td.methods {
                    self.struct_methods.insert(m.name.clone());
                    if let Some(body) = &m.default_body {
                        for stmt in body {
                            self.collect_node(stmt);
                        }
                    }
                }
            }
            AstNode::ImplBlock(ib) => {
                for m in &ib.methods {
                    self.collect_node(&AstNode::MethodDecl(m.clone()));
                }
            }
            AstNode::ExportFn(exp) => self.collect_node(&exp.decl),
            AstNode::BlockStmt(b) => {
                for stmt in &b.statements {
                    self.collect_node(stmt);
                }
            }
            AstNode::IfStmt(ifs) => {
                self.collect_node(&ifs.condition);
                for stmt in &ifs.then_branch {
                    self.collect_node(stmt);
                }
                if let Some(eb) = &ifs.else_branch {
                    self.collect_node(eb);
                }
            }
            AstNode::WhileStmt(ws) => {
                self.collect_node(&ws.condition);
                for stmt in &ws.body {
                    self.collect_node(stmt);
                }
            }
            AstNode::LoopStmt(ls) => {
                for stmt in &ls.body {
                    self.collect_node(stmt);
                }
            }
            AstNode::ForStmt(fs) => {
                if fs.variable != "_" {
                    self.known_vars.insert(fs.variable.clone());
                    self.exact_declared.insert(fs.variable.clone());
                }
                if let Some(v) = &fs.value_variable {
                    if v != "_" {
                        self.known_vars.insert(v.clone());
                        self.exact_declared.insert(v.clone());
                    }
                }
                self.collect_node(&fs.range);
                for stmt in &fs.body {
                    self.collect_node(stmt);
                }
            }
            AstNode::TryStmt(ts) => {
                for stmt in &ts.try_body {
                    self.collect_node(stmt);
                }
                for clause in &ts.catch_clauses {
                    if let Some(v) = &clause.error_var {
                        self.known_vars.insert(v.clone());
                        self.exact_declared.insert(v.clone());
                    }
                    for stmt in &clause.body {
                        self.collect_node(stmt);
                    }
                }
                if let Some(fb) = &ts.finally_body {
                    for stmt in fb {
                        self.collect_node(stmt);
                    }
                }
            }
            AstNode::DeferStmt(ds) => {
                for stmt in &ds.body {
                    self.collect_node(stmt);
                }
            }
            AstNode::MatchExpr(m) => {
                self.collect_node(&m.value);
                for arm in &m.arms {
                    self.collect_pattern_vars(&arm.pattern);
                    if let Some(g) = &arm.guard {
                        self.collect_node(g);
                    }
                    for stmt in &arm.body {
                        self.collect_node(stmt);
                    }
                }
            }
            AstNode::SelectExpr(sel) => {
                for case in sel
                    .cases
                    .iter()
                    .chain(sel.default_case.iter())
                    .chain(sel.timeout_case.iter())
                {
                    if let SelectCaseKind::ChannelRecv {
                        variable: Some(v), ..
                    } = &case.kind
                    {
                        if v != "_" {
                            self.known_vars.insert(v.clone());
                            self.exact_declared.insert(v.clone());
                        }
                    }
                    for stmt in &case.body {
                        self.collect_node(stmt);
                    }
                }
            }
            AstNode::ClosureExpr(cl) => {
                for p in &cl.parameters {
                    self.known_vars.insert(p.name.clone());
                    self.exact_declared.insert(p.name.clone());
                    if let Some(ty) = p.type_annotation.as_ref().and_then(extract_custom_type) {
                        self.var_struct_types.insert(p.name.clone(), ty);
                    }
                }
                for stmt in &cl.body {
                    self.collect_node(stmt);
                }
            }
            AstNode::AsyncBlockExpr(ab) => {
                for stmt in &ab.body {
                    self.collect_node(stmt);
                }
            }
            AstNode::ExprStmt(es) => self.collect_node(&es.expression),
            AstNode::ReturnStmt(rs) => {
                if let Some(v) = &rs.value {
                    self.collect_node(v);
                }
            }
            AstNode::BinaryExpr(b) => {
                self.collect_node(&b.left);
                self.collect_node(&b.right);
            }
            AstNode::AssignExpr(a) => {
                self.collect_node(&a.target);
                self.collect_node(&a.value);
            }
            AstNode::CallExpr(c) => {
                for arg in &c.arguments {
                    self.collect_node(arg);
                }
            }
            AstNode::MethodCallExpr(mc) => {
                self.collect_node(&mc.object);
                for arg in &mc.arguments {
                    self.collect_node(arg);
                }
            }
            AstNode::StructInitExpr(si) => {
                for f in &si.fields {
                    self.collect_node(&f.value);
                }
            }
            AstNode::ArrayLiteralExpr(al) => {
                for e in &al.elements {
                    self.collect_node(e);
                }
            }
            AstNode::FormatStringExpr(fs) => {
                for p in &fs.parts {
                    if let qi_compiler::parser::ast::FormatStringPart::Expr { expr, .. } = p {
                        self.collect_node(expr);
                    }
                }
            }
            _ => {}
        }
    }

    fn collect_pattern_vars(&mut self, pat: &MatchPattern) {
        match pat {
            MatchPattern::Binding(name) if name != "_" => {
                self.known_vars.insert(name.clone());
                self.exact_declared.insert(name.clone());
            }
            MatchPattern::EnumVariantPattern { bindings, .. }
            | MatchPattern::TuplePattern(bindings)
            | MatchPattern::ArrayPattern(bindings)
            | MatchPattern::OrPattern(bindings) => {
                for sub in bindings {
                    self.collect_pattern_vars(sub);
                }
            }
            MatchPattern::StructPattern { fields, .. } => {
                for (_, sub) in fields {
                    self.collect_pattern_vars(sub);
                }
            }
            _ => {}
        }
    }

    /// Lightweight fallback when the document is mid-edit and cannot parse into an AST.
    fn collect_fallback_text(&mut self, source: &str) {
        let mut in_struct = false;
        for raw in source.lines() {
            let line = raw.split("//").next().unwrap_or(raw).trim();
            if line.starts_with("结构体 ") || line.starts_with("公开 结构体 ") {
                in_struct = true;
                continue;
            }
            if in_struct {
                if line.starts_with('}') {
                    in_struct = false;
                    continue;
                }
                if let Some((field, _)) = line.split_once([':', '：']) {
                    let field = field
                        .trim()
                        .trim_start_matches("公开 ")
                        .trim_start_matches("弱 ")
                        .trim();
                    if !field.is_empty() && field.chars().all(is_ident_continue) {
                        self.all_struct_fields.insert(field.to_string());
                    }
                }
                continue;
            }
            let words: Vec<&str> = line
                .split(|c: char| !is_ident_continue(c))
                .filter(|w| !w.is_empty())
                .collect();
            for (idx, &w) in words.iter().enumerate() {
                if matches!(w, "变量" | "常量" | "捕获") {
                    if let Some(&name) = words.get(idx + 1) {
                        self.known_vars.insert(name.to_string());
                        self.exact_declared.insert(name.to_string());
                    }
                } else if w == "取" {
                    for &name in words[idx + 1..].iter().take(2) {
                        self.known_vars.insert(name.to_string());
                        self.exact_declared.insert(name.to_string());
                    }
                }
            }
        }
    }

    /// Check whether `member` is a recognized field or native property for `head`.
    fn is_valid_property(&self, head: &str, member: &str) -> bool {
        if NATIVE_PROPERTIES.contains(&member) {
            return true;
        }
        if let Some(struct_name) = self.var_struct_types.get(head) {
            if let Some(fields) = self.struct_fields.get(struct_name) {
                return fields.contains(member);
            }
        }
        self.all_struct_fields.contains(member)
    }

    /// Check whether `member` is a recognized method for possessive calls like `客人的问候()`.
    fn is_valid_method(&self, member: &str) -> bool {
        self.struct_methods.contains(member) || NATIVE_METHODS.contains(&member)
    }

    /// Attempt to split a Chinese possessive identifier (`自身的姓名`, `客人的年龄`,
    /// `词表的长度`, `订单的客人的姓名`, `颜色的红`) into `(slice, token_type)` segments.
    /// Returns `None` for ordinary words like `目的` or when `word` itself is declared verbatim.
    fn split_possessive<'a>(
        &self,
        word: &'a str,
        next_is_call: bool,
    ) -> Option<Vec<(&'a str, u32)>> {
        if !word.contains('的') || self.exact_declared.contains(word) {
            return None;
        }
        let de_len = '的'.len_utf8();
        for (pos, ch) in word.char_indices() {
            if ch != '的' || pos == 0 {
                continue;
            }
            let head = &word[..pos];
            let rest = &word[pos + de_len..];
            if rest.is_empty() {
                continue;
            }
            // 1) Variable / parameter / `自身` possessive chain
            if self.known_vars.contains(head) {
                if let Some(tail_segs) = self.split_possessive_tail(head, rest, next_is_call) {
                    let mut out = Vec::with_capacity(2 + tail_segs.len());
                    out.push((head, TOKEN_VARIABLE));
                    out.push(("的", TOKEN_OPERATOR));
                    out.extend(tail_segs);
                    return Some(out);
                }
            }
            // 2) Enum variant possessive: `颜色的红` -> TYPE("颜色") + OPERATOR("的") + PROPERTY("红")
            if !self.known_vars.contains(head)
                && self
                    .enum_variants
                    .get(head)
                    .is_some_and(|variants| variants.contains(rest))
            {
                return Some(vec![
                    (head, TOKEN_TYPE),
                    ("的", TOKEN_OPERATOR),
                    (rest, TOKEN_PROPERTY),
                ]);
            }
        }
        None
    }

    fn split_possessive_tail<'a>(
        &self,
        head: &str,
        rest: &'a str,
        next_is_call: bool,
    ) -> Option<Vec<(&'a str, u32)>> {
        if next_is_call && self.is_valid_method(rest) {
            return Some(vec![(rest, TOKEN_FUNCTION)]);
        }
        if self.is_valid_property(head, rest) {
            return Some(vec![(rest, TOKEN_PROPERTY)]);
        }
        // Chained possessive: e.g. `订单的客人的姓名`
        let de_len = '的'.len_utf8();
        for (pos, ch) in rest.char_indices() {
            if ch != '的' || pos == 0 {
                continue;
            }
            let seg = &rest[..pos];
            let rem = &rest[pos + de_len..];
            if rem.is_empty() {
                continue;
            }
            if self.all_struct_fields.contains(seg) {
                if let Some(sub) = self.split_possessive_tail(seg, rem, next_is_call) {
                    let mut out = Vec::with_capacity(2 + sub.len());
                    out.push((seg, TOKEN_PROPERTY));
                    out.push(("的", TOKEN_OPERATOR));
                    out.extend(sub);
                    return Some(out);
                }
            }
        }
        None
    }
}

fn extract_custom_type(ty: &TypeNode) -> Option<String> {
    match ty {
        TypeNode::CustomType(name) => Some(name.clone()),
        TypeNode::GenericType(g) => Some(g.base_type.clone()),
        _ => None,
    }
}

/// Compute delta-encoded semantic tokens for the document.
pub fn compute_tokens(source: &str) -> Vec<lsp_types::SemanticToken> {
    compute_tokens_with_ast(source, None)
}

/// Compute delta-encoded semantic tokens using a pre-parsed AST when available.
pub fn compute_tokens_with_ast(
    source: &str,
    ast: Option<&Program>,
) -> Vec<lsp_types::SemanticToken> {
    let raw = scan_with_ast(source, ast);

    // Delta-encode per LSP spec: tokens are sorted by (line, start_char),
    // each emitted as (delta_line, delta_start, length, type, modifiers).
    let mut out = Vec::with_capacity(raw.len());
    let mut prev_line: u32 = 0;
    let mut prev_start: u32 = 0;
    for t in &raw {
        if t.length == 0 {
            continue;
        }
        let delta_line = t.line - prev_line;
        let delta_start = if delta_line == 0 {
            t.start_char.saturating_sub(prev_start)
        } else {
            t.start_char
        };
        out.push(lsp_types::SemanticToken {
            delta_line,
            delta_start,
            length: t.length,
            token_type: t.token_type,
            token_modifiers_bitset: 0,
        });
        prev_line = t.line;
        prev_start = t.start_char;
    }
    out
}

/// Emit per-line tokens for a potentially multi-line span (LSP semantic tokens
/// cannot span multiple lines in delta encoding).
fn push_multiline_token(
    tokens: &mut Vec<RawToken>,
    slice: &[char],
    start_line: u32,
    start_col: u32,
    token_type: u32,
) -> (u32, u32) {
    let mut line = start_line;
    let mut col = start_col;
    let mut seg_start = col;
    let mut seg_len = 0u32;

    for &c in slice {
        if c == '\n' {
            if seg_len > 0 {
                tokens.push(RawToken {
                    line,
                    start_char: seg_start,
                    length: seg_len,
                    token_type,
                });
            }
            line += 1;
            col = 0;
            seg_start = 0;
            seg_len = 0;
        } else {
            let u16_len = c.len_utf16() as u32;
            seg_len += u16_len;
            col += u16_len;
        }
    }
    if seg_len > 0 {
        tokens.push(RawToken {
            line,
            start_char: seg_start,
            length: seg_len,
            token_type,
        });
    }
    (line, col)
}

#[cfg(test)]
fn scan(source: &str) -> Vec<RawToken> {
    scan_with_ast(source, None)
}

fn scan_with_ast(source: &str, ast: Option<&Program>) -> Vec<RawToken> {
    let ctx = PossessiveContext::from_source_and_ast(source, ast);
    let mut tokens = Vec::new();
    let chars: Vec<char> = source.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut line: u32 = 0;
    let mut col: u32 = 0;

    // Track `函数 NAME` (top-level functions and `实现`/`为...实现...` block methods)
    // so NAME is highlighted as FUNCTION.
    let mut expect_func_name = false;
    // Track declaration keyword directly preceding an identifier (e.g. `变量 名称`, `类型 别名`)
    // so new declarations are not misclassified as constructors or possessive chains.
    let mut prev_was_decl_kw = false;
    // Track `.` / `。` directly preceding an identifier so field/method names aren't treated as keywords.
    let mut after_dot = false;

    while i < n {
        let ch = chars[i];
        match ch {
            '\n' => {
                line += 1;
                col = 0;
                i += 1;
                expect_func_name = false;
                prev_was_decl_kw = false;
                after_dot = false;
            }
            ' ' | '\t' | '\r' => {
                col += ch.len_utf16() as u32;
                i += 1;
            }
            // Line comment `// ...`
            '/' if i + 1 < n && chars[i + 1] == '/' => {
                let start = col;
                let mut len = 0u32;
                while i < n && chars[i] != '\n' {
                    len += chars[i].len_utf16() as u32;
                    i += 1;
                }
                tokens.push(RawToken {
                    line,
                    start_char: start,
                    length: len,
                    token_type: TOKEN_COMMENT,
                });
                col += len;
                after_dot = false;
            }
            // Nested block comment `/* ... */`
            '/' if i + 1 < n && chars[i + 1] == '*' => {
                let start_idx = i;
                let mut depth = 1usize;
                i += 2;
                while i < n && depth > 0 {
                    if i + 1 < n && chars[i] == '/' && chars[i + 1] == '*' {
                        depth += 1;
                        i += 2;
                    } else if i + 1 < n && chars[i] == '*' && chars[i + 1] == '/' {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                (line, col) = push_multiline_token(
                    &mut tokens,
                    &chars[start_idx..i],
                    line,
                    col,
                    TOKEN_COMMENT,
                );
                after_dot = false;
            }
            // Double-quoted string (respecting nested `${...}` and IME interpolation holes)
            '"' => {
                let end = qi_compiler::parser::ascii_quoted_string_end_cn(&chars, i);
                (line, col) =
                    push_multiline_token(&mut tokens, &chars[i..end], line, col, TOKEN_STRING);
                i = end;
                prev_was_decl_kw = false;
                after_dot = false;
            }
            // Chinese curly double-quoted string `“...”`
            '“' => {
                let end = qi_compiler::parser::cn_quoted_string_end(&chars, i);
                (line, col) =
                    push_multiline_token(&mut tokens, &chars[i..end], line, col, TOKEN_STRING);
                i = end;
                prev_was_decl_kw = false;
                after_dot = false;
            }
            // Backtick raw string `` `...` ``
            '`' => {
                let end = qi_compiler::parser::raw_string_end(&chars, i);
                (line, col) =
                    push_multiline_token(&mut tokens, &chars[i..end], line, col, TOKEN_STRING);
                i = end;
                prev_was_decl_kw = false;
                after_dot = false;
            }
            // Char literal `'a'` / `‘a’`
            '\'' => {
                let end = qi_compiler::parser::char_literal_end(&chars, i);
                (line, col) =
                    push_multiline_token(&mut tokens, &chars[i..end], line, col, TOKEN_STRING);
                i = end;
                prev_was_decl_kw = false;
                after_dot = false;
            }
            '‘' => {
                let end = qi_compiler::parser::cn_char_literal_end(&chars, i);
                (line, col) =
                    push_multiline_token(&mut tokens, &chars[i..end], line, col, TOKEN_STRING);
                i = end;
                prev_was_decl_kw = false;
                after_dot = false;
            }
            // Numbers: hex 0x..., binary 0b..., float/scientific, with `_` separators
            c if c.is_ascii_digit() => {
                let start = col;
                let start_idx = i;
                if c == '0' && i + 1 < n && matches!(chars[i + 1], 'x' | 'X' | 'b' | 'B') {
                    let is_hex = matches!(chars[i + 1], 'x' | 'X');
                    i += 2;
                    while i < n
                        && (chars[i] == '_'
                            || (is_hex && chars[i].is_ascii_hexdigit())
                            || (!is_hex && matches!(chars[i], '0' | '1')))
                    {
                        i += 1;
                    }
                } else {
                    i += 1;
                    while i < n && (chars[i].is_ascii_digit() || chars[i] == '_') {
                        i += 1;
                    }
                    // Fractional part (avoid eating range `0..10`)
                    if i + 1 < n && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                        i += 1;
                        while i < n && (chars[i].is_ascii_digit() || chars[i] == '_') {
                            i += 1;
                        }
                    }
                    // Scientific exponent `e`/`E`
                    if i < n && matches!(chars[i], 'e' | 'E') {
                        let mut k = i + 1;
                        if k < n && matches!(chars[k], '+' | '-') {
                            k += 1;
                        }
                        if k < n && chars[k].is_ascii_digit() {
                            i = k;
                            while i < n && (chars[i].is_ascii_digit() || chars[i] == '_') {
                                i += 1;
                            }
                        }
                    }
                }
                let len: u32 = chars[start_idx..i]
                    .iter()
                    .map(|ch| ch.len_utf16() as u32)
                    .sum();
                tokens.push(RawToken {
                    line,
                    start_char: start,
                    length: len,
                    token_type: TOKEN_NUMBER,
                });
                col += len;
                prev_was_decl_kw = false;
                after_dot = false;
            }
            c if is_ident_start(c) => {
                let start = col;
                let mut word = String::new();
                while i < n && is_ident_continue(chars[i]) {
                    word.push(chars[i]);
                    i += 1;
                }

                let len: u32 = word.chars().map(|ch| ch.len_utf16() as u32).sum();
                let next_is_call = is_followed_by_call(&chars, i);
                let was_decl = prev_was_decl_kw;
                let was_after_dot = after_dot;
                prev_was_decl_kw = false;
                after_dot = false;

                // Try Chinese possessive `的` splitting first for non-declaration, non-dot identifiers
                // (e.g. `自身的姓名`, `客人的年龄`, `词表的长度`), leaving ordinary words like `目的` intact.
                if !was_decl
                    && !was_after_dot
                    && !expect_func_name
                    && !is_builtin_type(&word)
                    && !is_keyword(&word)
                {
                    if let Some(parts) = ctx.split_possessive(&word, next_is_call) {
                        let mut cur_col = start;
                        for (seg, seg_type) in parts {
                            let seg_len: u32 = seg.chars().map(|ch| ch.len_utf16() as u32).sum();
                            tokens.push(RawToken {
                                line,
                                start_char: cur_col,
                                length: seg_len,
                                token_type: seg_type,
                            });
                            cur_col += seg_len;
                        }
                        col += len;
                        continue;
                    }
                }

                // Builtin types come before keyword check so `数组`/`通道` highlight as TYPE.
                let token_type = if is_builtin_type(&word) && !was_after_dot {
                    expect_func_name = false;
                    TOKEN_TYPE
                } else if expect_func_name {
                    expect_func_name = false;
                    TOKEN_FUNCTION
                } else if !was_decl && !was_after_dot && is_keyword(&word) {
                    if word == "函数" {
                        expect_func_name = true;
                    } else if is_decl_intro_keyword(&word) {
                        prev_was_decl_kw = true;
                    }
                    TOKEN_KEYWORD
                } else if !was_decl
                    && !was_after_dot
                    && is_v3_constructor(&word, next_is_call, &ctx)
                {
                    TOKEN_KEYWORD
                } else if next_is_call {
                    TOKEN_FUNCTION
                } else if was_after_dot {
                    TOKEN_PROPERTY
                } else {
                    TOKEN_VARIABLE
                };
                tokens.push(RawToken {
                    line,
                    start_char: start,
                    length: len,
                    token_type,
                });
                col += len;
            }
            '.' | '。' => {
                // Range `..` / `...` is not member access
                if ch == '.' && i + 1 < n && chars[i + 1] == '.' {
                    after_dot = false;
                } else {
                    after_dot = true;
                }
                prev_was_decl_kw = false;
                col += ch.len_utf16() as u32;
                i += 1;
            }
            '{' | '【' | '｛' | ';' | '；' => {
                expect_func_name = false;
                prev_was_decl_kw = false;
                after_dot = false;
                col += ch.len_utf16() as u32;
                i += 1;
            }
            _ => {
                prev_was_decl_kw = false;
                after_dot = false;
                col += ch.len_utf16() as u32;
                i += 1;
            }
        }
    }

    tokens
}

fn is_decl_intro_keyword(word: &str) -> bool {
    matches!(
        word,
        "变量" | "常量" | "结构体" | "枚举" | "特性" | "类型" | "包" | "导入" | "作为" | "取"
    )
}

/// v3 Result/Option constructors (`成功(...)`, `失败(...)`, `有(...)`, `没有`).
/// Scalar/object variables named `成功`/`失败`/`有` stay `VARIABLE` unless invoked as a ctor call;
/// `没有` is highlighted as constructor when not shadowed by a declared variable.
fn is_v3_constructor(word: &str, next_is_call: bool, ctx: &PossessiveContext) -> bool {
    match word {
        "没有" => !ctx.known_vars.contains("没有"),
        "成功" | "失败" | "有" => next_is_call,
        _ => false,
    }
}

fn is_followed_by_call(chars: &[char], mut idx: usize) -> bool {
    let n = chars.len();
    while idx < n && matches!(chars[idx], ' ' | '\t') {
        idx += 1;
    }
    if idx >= n {
        return false;
    }
    if matches!(chars[idx], '(' | '（') {
        return true;
    }
    // Turbofish call: `最大::<整数>(...)` / `最大：：《整数》（...）`
    if idx + 2 < n
        && matches!(chars[idx], ':' | '：')
        && matches!(chars[idx + 1], ':' | '：')
        && matches!(chars[idx + 2], '<' | '《')
    {
        return true;
    }
    false
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || is_cjk(c)
}

fn is_ident_continue(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || is_cjk(c)
}

fn is_cjk(c: char) -> bool {
    let u = c as u32;
    (0x4E00..=0x9FFF).contains(&u)
}

fn is_keyword(word: &str) -> bool {
    // 唯一事实源：编译器 parser/reserved.rs（v3 48 个终结符：遍历/只要/循环/取/默认 等，
    // 已彻底删除旧的 对于/当/情况/在）。
    matches!(
        word,
        "否则如果"
            | "为"
            | "延迟"
            | "弱"
            | "JSON编码"
            | "JSON解码"
            | "尝试JSON解码"
            | "询问"
            | "尝试询问"
            | "异步询问"
            | "流式"
            | "嵌入"
            | "相似度"
    ) || qi_compiler::parser::reserved::RESERVED_WORDS.contains(&word)
        || qi_compiler::lexer::keywords::KEYWORDS.is_keyword(word)
}

fn is_builtin_type(word: &str) -> bool {
    matches!(
        word,
        "整数"
            | "C整数"
            | "长整数"
            | "短整数"
            | "字节"
            | "浮点数"
            | "布尔"
            | "字符"
            | "字符串"
            | "空"
            | "数组"
            | "字典"
            | "列表"
            | "通道"
            | "指针"
            | "选项"
            | "结果"
            | "未来"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token_kinds(source: &str) -> Vec<u32> {
        scan(source).iter().map(|t| t.token_type).collect()
    }

    fn slice_utf16(line: &str, start: u32, len: u32) -> String {
        let mut out = String::new();
        let mut col = 0u32;
        for ch in line.chars() {
            let w = ch.len_utf16() as u32;
            if col >= start && col < start + len {
                out.push(ch);
            }
            col += w;
        }
        out
    }

    fn labeled_tokens(source: &str) -> Vec<(String, u32)> {
        let lines: Vec<&str> = source.lines().collect();
        scan(source)
            .into_iter()
            .map(|t| {
                let text = lines
                    .get(t.line as usize)
                    .map(|l| slice_utf16(l, t.start_char, t.length))
                    .unwrap_or_default();
                (text, t.token_type)
            })
            .collect()
    }

    #[test]
    fn classifies_keyword_type_string_number_comment() {
        let src = "// hi\n变量 x: 整数 = 42; 变量 s: 字符串 = \"hello\";";
        let kinds = token_kinds(src);
        assert!(kinds.contains(&TOKEN_COMMENT));
        assert!(kinds.contains(&TOKEN_KEYWORD));
        assert!(kinds.contains(&TOKEN_TYPE));
        assert!(kinds.contains(&TOKEN_STRING));
        assert!(kinds.contains(&TOKEN_NUMBER));
    }

    #[test]
    fn classifies_block_comment_raw_string_dict_and_hex() {
        let src = "/* 外层 /* 内层 */ */\n变量 d: 字典<字符串, 整数> = 新建 字典<字符串, 整数> { `原始` => 0xFF_01 };\n";
        let raw = scan(src);
        assert!(raw.iter().any(|t| t.token_type == TOKEN_COMMENT));
        assert!(raw.iter().any(|t| t.token_type == TOKEN_TYPE));
        assert!(raw.iter().any(|t| t.token_type == TOKEN_STRING));
        assert!(raw
            .iter()
            .any(|t| t.token_type == TOKEN_NUMBER && t.length == 7));
    }

    #[test]
    fn function_name_after_keyword_is_function_token() {
        let src = "函数 计算(x: 整数) : 整数 { 返回 x; }";
        let raw = scan(src);
        let compute_val = raw
            .iter()
            .find(|t| t.start_char == 3)
            .expect("token at col 3");
        assert_eq!(compute_val.token_type, TOKEN_FUNCTION);
    }

    #[test]
    fn impl_method_name_is_function_token() {
        let src = "实现 点 {\n    函数 移动(): 空 {}\n}";
        let labeled = labeled_tokens(src);
        assert!(labeled.contains(&("实现".to_string(), TOKEN_KEYWORD)));
        assert!(labeled.contains(&("移动".to_string(), TOKEN_FUNCTION)));
    }

    #[test]
    fn logical_qie_is_keyword_and_yu_is_variable() {
        let src = "变量 与 = 真 且 非 假;";
        let raw = scan(src);
        let yu = raw.iter().find(|t| t.start_char == 3).unwrap();
        let qie = raw.iter().find(|t| t.start_char == 9).unwrap();
        let fei = raw.iter().find(|t| t.start_char == 11).unwrap();
        assert_eq!(yu.token_type, TOKEN_VARIABLE);
        assert_eq!(qie.token_type, TOKEN_KEYWORD);
        assert_eq!(fei.token_type, TOKEN_KEYWORD);
    }

    #[test]
    fn v3_keywords_and_constructors_vs_removed_v2_words() {
        let src = r#"包 主程序
变量 失败: 整数 = 0
函数 演示(列表: 数组<整数>): 结果<整数, 字符串> {
    遍历 列表 取 项 { 打印行(项) }
    只要 假 { 跳出 }
    循环 { 跳出 }
    选择 {
        默认 => 打印行("ok"),
    }
    变量 备: 选项<整数> = 没有
    变量 含: 选项<整数> = 有(1)
    失败 = 失败 + 1
    如果 假 { 返回 失败("错") }
    返回 成功(42)
}
函数 旧词测试() {
    变量 对于 = 1
    变量 当 = 2
    变量 情况 = 3
    变量 成 = 4
    变量 败 = 5
    变量 无 = 6
    打印行(对于 + 当 + 情况 + 成 + 败 + 无)
}
"#;
        let labeled = labeled_tokens(src);
        for kw in [
            "遍历", "取", "只要", "循环", "选择", "默认", "没有", "有", "成功",
        ] {
            assert!(
                labeled.contains(&(kw.to_string(), TOKEN_KEYWORD)),
                "expected `{kw}` to be KEYWORD in {labeled:?}"
            );
        }
        // `失败` appears both as a scalar variable (`变量 失败`, `失败 = 失败 + 1`) and as ctor (`失败("错")`)
        assert!(labeled.contains(&("失败".to_string(), TOKEN_VARIABLE)));
        assert!(labeled.contains(&("失败".to_string(), TOKEN_KEYWORD)));
        // Removed v2 words are ordinary identifiers, NOT keywords
        for old in ["对于", "当", "情况", "成", "败", "无"] {
            assert!(
                !labeled.contains(&(old.to_string(), TOKEN_KEYWORD)),
                "removed v2 word `{old}` must not be KEYWORD"
            );
            assert!(labeled.contains(&(old.to_string(), TOKEN_VARIABLE)));
        }
    }

    #[test]
    fn possessive_de_splits_variable_operator_property_without_touching_ordinary_words() {
        let src = r#"包 主程序

结构体 客人 {
    姓名: 字符串,
    年龄: 整数,
}

实现 客人 {
    函数 问候(): 字符串 => "你好，${自身的姓名}"
}

函数 入口() {
    变量 客人 = 新建 客人 { 姓名: "张三", 年龄: 20 }
    变量 岁 = 客人的年龄
    变量 词表 = "甲,乙".切分(",")
    变量 数量 = 词表的长度
    变量 目的 = "测试"
    变量 字量 = 目的的字数
    打印行(目的)
    打印行(岁 + 数量 + 字量)
}
"#;
        let lines: Vec<&str> = src.lines().collect();
        let raw = scan(src);
        let tokens_on = |line_substr: &str| -> Vec<(String, u32)> {
            let li = lines
                .iter()
                .position(|l| l.contains(line_substr))
                .expect(line_substr) as u32;
            raw.iter()
                .filter(|t| t.line == li)
                .map(|t| {
                    (
                        slice_utf16(lines[li as usize], t.start_char, t.length),
                        t.token_type,
                    )
                })
                .collect()
        };

        // 客人的年龄 -> VARIABLE("客人") + OPERATOR("的") + PROPERTY("年龄")
        let age_line = tokens_on("客人的年龄");
        assert!(
            age_line.windows(3).any(|w| {
                w[0] == ("客人".to_string(), TOKEN_VARIABLE)
                    && w[1] == ("的".to_string(), TOKEN_OPERATOR)
                    && w[2] == ("年龄".to_string(), TOKEN_PROPERTY)
            }),
            "expected possessive split for 客人的年龄, got {age_line:?}"
        );

        // 词表的长度 -> VARIABLE("词表") + OPERATOR("的") + PROPERTY("长度")
        let len_line = tokens_on("词表的长度");
        assert!(
            len_line.windows(3).any(|w| {
                w[0] == ("词表".to_string(), TOKEN_VARIABLE)
                    && w[1] == ("的".to_string(), TOKEN_OPERATOR)
                    && w[2] == ("长度".to_string(), TOKEN_PROPERTY)
            }),
            "expected possessive split for 词表的长度, got {len_line:?}"
        );

        // 目的的字数 -> VARIABLE("目的") + OPERATOR("的") + PROPERTY("字数")
        let char_line = tokens_on("目的的字数");
        assert!(
            char_line.windows(3).any(|w| {
                w[0] == ("目的".to_string(), TOKEN_VARIABLE)
                    && w[1] == ("的".to_string(), TOKEN_OPERATOR)
                    && w[2] == ("字数".to_string(), TOKEN_PROPERTY)
            }),
            "expected possessive split for 目的的字数, got {char_line:?}"
        );

        // Ordinary word `目的` must NOT be split into 目 + 的!
        let mudi_line = tokens_on("打印行(目的)");
        assert!(
            mudi_line.contains(&("目的".to_string(), TOKEN_VARIABLE)),
            "ordinary word 目的 must stay intact, got {mudi_line:?}"
        );
        assert!(
            !mudi_line.iter().any(|(s, _)| s == "的"),
            "ordinary word 目的 must not emit OPERATOR(的), got {mudi_line:?}"
        );

        // 自身的姓名 (outside string literal, direct expression)
        let self_src = r#"包 主程序
结构体 客人 { 姓名: 字符串 }
实现 客人 {
    函数 取名(): 字符串 => 自身的姓名
}
"#;
        let self_tokens = labeled_tokens(self_src);
        assert!(
            self_tokens.windows(3).any(|w| {
                w[0] == ("自身".to_string(), TOKEN_VARIABLE)
                    && w[1] == ("的".to_string(), TOKEN_OPERATOR)
                    && w[2] == ("姓名".to_string(), TOKEN_PROPERTY)
            }),
            "expected possessive split for 自身的姓名, got {self_tokens:?}"
        );
    }

    #[test]
    fn delta_encoding_first_token_uses_absolute_position() {
        let src = "// l0\n\n// l2\n变量 x = 1;";
        let encoded = compute_tokens(src);
        assert!(!encoded.is_empty());
        assert!(encoded[0].length > 0);
    }

    #[test]
    fn cjk_uses_utf16_lengths() {
        let raw = scan("变量");
        assert_eq!(raw.len(), 1);
        assert_eq!(raw[0].length, 2);
    }
}
