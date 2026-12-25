//! Semantic tokens provider for Qi source.
//!
//! Scans the raw document and classifies each token into one of the
//! capability-declared types (KEYWORD/TYPE/FUNCTION/VARIABLE/STRING/NUMBER/COMMENT).
//! Token indices must match the order declared in `SemanticTokensLegend` at the
//! lib.rs server-capability site.

use anyhow::Result;
use log::{debug, warn};
use lsp_server::{Connection, Message, Request, Response};
use lsp_types::{SemanticTokens, SemanticTokensParams, SemanticTokensResult};

use crate::document::DocumentManager;

const TOKEN_KEYWORD: u32 = 0;
const TOKEN_TYPE: u32 = 1;
const TOKEN_FUNCTION: u32 = 2;
const TOKEN_VARIABLE: u32 = 3;
const TOKEN_STRING: u32 = 4;
const TOKEN_NUMBER: u32 = 5;
const TOKEN_COMMENT: u32 = 6;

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
        Some(content) => compute_tokens(&content),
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
#[derive(Debug, Clone, Copy)]
struct RawToken {
    line: u32,
    start_char: u32,
    length: u32,
    token_type: u32,
}

/// Compute delta-encoded semantic tokens for the document.
pub fn compute_tokens(source: &str) -> Vec<lsp_types::SemanticToken> {
    let raw = scan(source);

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

fn scan(source: &str) -> Vec<RawToken> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = source.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut line: u32 = 0;
    let mut col: u32 = 0;

    // Track `函数 NAME` or `函数 (recv Type) NAME` so NAME is highlighted as FUNCTION.
    let mut expect_func_name = false;
    let mut after_func_kw_paren_depth = 0usize;
    let mut in_receiver_parens = false;

    while i < n {
        let ch = chars[i];
        match ch {
            '\n' => {
                line += 1;
                col = 0;
                i += 1;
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
            }
            // Double-quoted string (respecting interpolation holes via compiler scanner)
            '"' => {
                let end = qi_compiler::parser::quoted_string_end(&chars, i);
                (line, col) =
                    push_multiline_token(&mut tokens, &chars[i..end], line, col, TOKEN_STRING);
                i = end;
            }
            // Chinese curly double-quoted string `“...”`
            '“' => {
                let end = qi_compiler::parser::cn_quoted_string_end(&chars, i);
                (line, col) =
                    push_multiline_token(&mut tokens, &chars[i..end], line, col, TOKEN_STRING);
                i = end;
            }
            // Backtick raw string `` `...` ``
            '`' => {
                let end = qi_compiler::parser::raw_string_end(&chars, i);
                (line, col) =
                    push_multiline_token(&mut tokens, &chars[i..end], line, col, TOKEN_STRING);
                i = end;
            }
            // Char literal `'a'` / `‘a’`
            '\'' => {
                let end = qi_compiler::parser::char_literal_end(&chars, i);
                (line, col) =
                    push_multiline_token(&mut tokens, &chars[i..end], line, col, TOKEN_STRING);
                i = end;
            }
            '‘' => {
                let end = qi_compiler::parser::cn_char_literal_end(&chars, i);
                (line, col) =
                    push_multiline_token(&mut tokens, &chars[i..end], line, col, TOKEN_STRING);
                i = end;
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
            }
            c if is_ident_start(c) => {
                let start = col;
                let start_idx = i;
                let mut word = String::new();
                while i < n && is_ident_continue(chars[i]) {
                    word.push(chars[i]);
                    i += 1;
                }
                // Handle `f"..."` / `模板"..."` / `模板“...”` string prefix
                if matches!(word.as_str(), "f" | "模板" | "模版")
                    && i < n
                    && matches!(chars[i], '"' | '“')
                {
                    let end = if chars[i] == '“' {
                        qi_compiler::parser::cn_quoted_string_end(&chars, i)
                    } else {
                        qi_compiler::parser::quoted_string_end(&chars, i)
                    };
                    (line, col) = push_multiline_token(
                        &mut tokens,
                        &chars[start_idx..end],
                        line,
                        col,
                        TOKEN_STRING,
                    );
                    i = end;
                    continue;
                }

                let len: u32 = word.chars().map(|ch| ch.len_utf16() as u32).sum();
                let next_is_call = is_followed_by_call(&chars, i);

                // Builtin types come before keyword check so `数组`/`通道` highlight as TYPE.
                let token_type = if is_builtin_type(&word) {
                    TOKEN_TYPE
                } else if is_keyword(&word) {
                    if word == "函数" {
                        expect_func_name = true;
                        in_receiver_parens = false;
                        after_func_kw_paren_depth = 0;
                    }
                    TOKEN_KEYWORD
                } else if expect_func_name && !in_receiver_parens {
                    expect_func_name = false;
                    TOKEN_FUNCTION
                } else if next_is_call {
                    TOKEN_FUNCTION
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
            '(' | '（' => {
                if expect_func_name {
                    in_receiver_parens = true;
                    after_func_kw_paren_depth += 1;
                }
                col += ch.len_utf16() as u32;
                i += 1;
            }
            ')' | '）' => {
                if in_receiver_parens {
                    after_func_kw_paren_depth = after_func_kw_paren_depth.saturating_sub(1);
                    if after_func_kw_paren_depth == 0 {
                        in_receiver_parens = false;
                    }
                }
                col += ch.len_utf16() as u32;
                i += 1;
            }
            '{' | '【' | '｛' | ';' | '；' => {
                expect_func_name = false;
                in_receiver_parens = false;
                after_func_kw_paren_depth = 0;
                col += ch.len_utf16() as u32;
                i += 1;
            }
            _ => {
                col += ch.len_utf16() as u32;
                i += 1;
            }
        }
    }

    tokens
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
    // 唯一事实源：编译器 parser/reserved.rs（与 grammar.lalrpop 双向锁定）。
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
        // 计算 should be classified FUNCTION (right after 函数)
        let compute_val = raw
            .iter()
            .find(|t| t.start_char == 3)
            .expect("token at col 3");
        assert_eq!(compute_val.token_type, TOKEN_FUNCTION);
    }

    #[test]
    fn receiver_method_name_is_function_token() {
        let src = "函数 (自身 点) 移动(): 空 {}";
        let raw = scan(src);
        // 移动 starts at UTF-16 col 9: 函(0)数(1) (2)((3)自(4)身(5) (6)点(7))(8) (9)移(10)
        let move_val = raw
            .iter()
            .find(|t| t.start_char == 10)
            .expect("method token at col 10");
        assert_eq!(move_val.token_type, TOKEN_FUNCTION);
    }

    #[test]
    fn logical_qie_is_keyword_and_yu_is_variable() {
        let src = "变量 与 = 真 且 非 假;";
        let raw = scan(src);
        // 与 at col 3 -> VARIABLE, 且 at col 9 -> KEYWORD, 非 at col 11 -> KEYWORD
        let yu = raw.iter().find(|t| t.start_char == 3).unwrap();
        let qie = raw.iter().find(|t| t.start_char == 9).unwrap();
        let fei = raw.iter().find(|t| t.start_char == 11).unwrap();
        assert_eq!(yu.token_type, TOKEN_VARIABLE);
        assert_eq!(qie.token_type, TOKEN_KEYWORD);
        assert_eq!(fei.token_type, TOKEN_KEYWORD);
    }

    #[test]
    fn delta_encoding_first_token_uses_absolute_position() {
        // 4 lines of leading whitespace/comments then a keyword.
        let src = "// l0\n\n// l2\n变量 x = 1;";
        let encoded = compute_tokens(src);
        assert!(!encoded.is_empty());
        // First token should be absolute on its line; check we don't emit garbage.
        assert!(encoded[0].length > 0);
    }

    #[test]
    fn cjk_uses_utf16_lengths() {
        // 变量 = 2 chars but each is 1 utf-16 code unit (BMP). length == 2.
        let raw = scan("变量");
        assert_eq!(raw.len(), 1);
        assert_eq!(raw[0].length, 2);
    }
}
