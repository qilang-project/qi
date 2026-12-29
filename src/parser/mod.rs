//! Qi v3 grammar parsing pipeline:
//! `HTML template rewrite -> Unified Tokenizer -> Token-stream multilingual -> Token-stream ASI -> LALRPOP Custom Lexer`.

mod asi;
pub mod ast;
pub mod error;
pub(crate) mod html;
mod literal_scan;
pub mod multilingual;
pub use literal_scan::{
    ascii_quoted_string_close_cn, ascii_quoted_string_end_cn, char_literal_end,
    cn_char_literal_end, cn_hole_close, cn_hole_end, cn_quoted_string_close, cn_quoted_string_end,
    interpolation_hole_close, interpolation_hole_end, quoted_string_close, quoted_string_end,
    raw_string_end,
};
pub mod reserved;
pub mod span;

// Include the generated LALRPOP parser (Custom Lexer over `crate::lexer::Tok`)
#[allow(clippy::all)] // generated code
mod grammar {
    include!(concat!(env!("OUT_DIR"), "/parser/grammar.rs"));
}
pub use grammar::*;

pub use ast::{
    ArrayAccessExpression, ArrayLiteralExpression, ArrayType, AssignmentExpression, AstNode,
    AwaitExpression, BasicType, BinaryExpression, BinaryOperator, EnumDeclaration, EnumType,
    EnumVariant, ExpressionStatement, FieldAccessExpression, ForStatement, FunctionCallExpression,
    FunctionDeclaration, IdentifierExpression, IfStatement, LiteralExpression, LiteralValue,
    LoopStatement, Parameter, Program, ReturnStatement, StringConcatExpression, StructDeclaration,
    StructField, StructFieldValue, StructLiteralExpression, StructType, TypeAliasDeclaration,
    TypeNode, VariableDeclaration, WhileStatement,
};
pub use error::ParseError;

fn cached_program_parser() -> &'static ProgramParser {
    static PARSER: std::sync::OnceLock<ProgramParser> = std::sync::OnceLock::new();
    PARSER.get_or_init(ProgramParser::new)
}

/// Format a lexical error with a rustc-style line/column header and source caret snippet.
fn format_lex_error(source: &str, err: &crate::lexer::LexError) -> String {
    let snippet = snippet_with_caret(source, err.line, err.column, 1);
    format!(
        "词法错误：{}\n  --> 第 {} 行第 {} 列\n{}",
        err.message, err.line, err.column, snippet
    )
}

/// Translate LALRPOP's `ParseError` into a rustc-style multi-line Chinese diagnostic with
/// exact line/column header, caret snippet, friendly expected-token list, and smart hints.
fn format_lalrpop_error<L, T, E>(source: &str, err: &lalrpop_util::ParseError<L, T, E>) -> String
where
    L: Copy + Into<usize>,
    T: std::fmt::Display,
    E: std::fmt::Display,
{
    use lalrpop_util::ParseError as LE;
    match err {
        LE::InvalidToken { location } => {
            let off: usize = (*location).into();
            let (line, col) = byte_offset_to_line_col(source, off);
            let snippet = snippet_with_caret(source, line, col, 1);
            format!(
                "语法错误：无法识别的标记\n  --> 第 {line} 行第 {col} 列\n{snippet}\n  提示：检查是否有非法字符或拼写错误"
            )
        }
        LE::UnrecognizedEof { location, expected } => {
            let off: usize = (*location).into();
            let (line, col) = byte_offset_to_line_col(source, off);
            let snippet = snippet_with_caret(source, line, col, 1);
            let exp = friendly_expected_list(expected);
            format!(
                "语法错误：源码意外结束\n  --> 第 {line} 行第 {col} 列\n{snippet}\n  期望：{exp}"
            )
        }
        LE::UnrecognizedToken {
            token: (start, tok, end),
            expected,
        } => {
            let lo: usize = (*start).into();
            let hi: usize = (*end).into();
            let caret_width = source
                .get(lo..hi)
                .map(|s| {
                    s.chars()
                        .map(|c| if (c as u32) >= 0x2E80 { 2 } else { 1 })
                        .sum::<usize>()
                })
                .unwrap_or(1)
                .max(1);
            let (line, col) = byte_offset_to_line_col(source, lo);
            let snippet = snippet_with_caret(source, line, col, caret_width);
            let exp_summary = friendly_expected_list(expected);
            let tok_str = tok.to_string();
            let hint = build_unexpected_token_hint(&tok_str, expected, starts_line(source, lo));
            format!(
                "语法错误：意外的标记 `{tok}`\n  --> 第 {line} 行第 {col} 列\n{snippet}\n  期望：{exp_summary}{hint}"
            )
        }
        LE::ExtraToken {
            token: (start, tok, end),
        } => {
            let lo: usize = (*start).into();
            let hi: usize = (*end).into();
            let caret_width = source
                .get(lo..hi)
                .map(|s| {
                    s.chars()
                        .map(|c| if (c as u32) >= 0x2E80 { 2 } else { 1 })
                        .sum::<usize>()
                })
                .unwrap_or(1)
                .max(1);
            let (line, col) = byte_offset_to_line_col(source, lo);
            let snippet = snippet_with_caret(source, line, col, caret_width);
            let hint = if starts_line(source, lo) {
                "删除多余的标记，或检查上一行是否漏写 `;` / `}`"
            } else {
                "删除多余的标记"
            };
            format!(
                "语法错误：多余的标记 `{tok}`\n  --> 第 {line} 行第 {col} 列\n{snippet}\n  提示：{hint}"
            )
        }
        LE::User { error } => format!("语法错误：{error}"),
    }
}

/// Convert a UTF-8 byte offset into (1-based line, 1-based char column).
fn byte_offset_to_line_col(source: &str, byte_off: usize) -> (usize, usize) {
    let mut line = 1usize;
    let mut col = 1usize;
    let mut byte_seen = 0usize;
    for ch in source.chars() {
        if byte_seen >= byte_off {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
        byte_seen += ch.len_utf8();
    }
    (line, col)
}

/// Build a two-line snippet with a caret underlining `span_width` display columns.
fn snippet_with_caret(source: &str, line: usize, col: usize, span_width: usize) -> String {
    let line_text = source.lines().nth(line.saturating_sub(1)).unwrap_or("");
    let line_no = format!("{line:4} | ");
    let padding = " ".repeat(line_no.len());
    let mut caret = String::new();
    let prefix_chars = col.saturating_sub(1);
    for c in line_text.chars().take(prefix_chars) {
        if (c as u32) >= 0x2E80 {
            caret.push_str("  ");
        } else {
            caret.push(' ');
        }
    }
    for _ in 0..span_width.max(1) {
        caret.push('^');
    }
    format!("{line_no}{line_text}\n{padding}{caret}")
}

/// Map LALRPOP Custom Lexer terminal names into a concise user-facing Chinese summary.
fn friendly_expected_list<T: std::fmt::Display>(expected: &[T]) -> String {
    let mut friendly: Vec<String> = Vec::new();
    let mut saw_ident = false;
    let mut specials: Vec<&str> = Vec::new();
    let push_special = |name: &'static str, bag: &mut Vec<&'static str>| {
        if !bag.contains(&name) {
            bag.push(name);
        }
    };

    for e in expected {
        let s = e.to_string();
        match s.as_str() {
            "Ident" => saw_ident = true,
            "IntLit" => push_special("<整数字面量>", &mut specials),
            "FloatLit" => push_special("<浮点数字面量>", &mut specials),
            "StringLit" | "RawStringLit" => push_special("<字符串字面量>", &mut specials),
            "CharLit" => push_special("<字符字面量>", &mut specials),
            "InterpStart" => push_special("<插值字符串>", &mut specials),
            "InterpText" => push_special("<插值文本>", &mut specials),
            "InterpExprStart" => push_special("${", &mut specials),
            "InterpExprEnd" => push_special("}", &mut specials),
            "InterpEnd" => push_special("\"", &mut specials),
            _ => {
                let cleaned = s.trim_matches('"').to_string();
                if !cleaned.is_empty() && !friendly.contains(&cleaned) {
                    friendly.push(cleaned);
                }
            }
        }
    }

    for sp in specials.into_iter().rev() {
        friendly.insert(0, sp.to_string());
    }
    if saw_ident {
        // Contextual keywords are accepted wherever Ident is expected; hide them so they
        // don't clutter the expected list.
        friendly.retain(|w| !crate::parser::reserved::is_contextual(w));
        friendly.insert(0, "<标识符>".to_string());
    }
    if friendly.is_empty() {
        return "（无）".to_string();
    }
    if friendly.len() > 8 {
        let total = friendly.len();
        friendly.truncate(8);
        format!("{} ... 以及 {} 个其他选项", friendly.join(" / "), total - 8)
    } else {
        friendly.join(" / ")
    }
}

fn starts_line(source: &str, byte_off: usize) -> bool {
    let before = source.get(..byte_off).unwrap_or("");
    let line_head = before.rsplit('\n').next().unwrap_or("");
    line_head.trim().is_empty() && before.contains('\n')
}

fn build_unexpected_token_hint<T: std::fmt::Display>(
    tok: &str,
    expected: &[T],
    at_line_start: bool,
) -> String {
    let expected_strs: Vec<String> = expected.iter().map(|e| e.to_string()).collect();
    let expects = |needle: &str| expected_strs.iter().any(|s| s == needle);

    // Reserved-word check MUST precede bracket checks so `函数 甲(返回: 字符串)` reports
    // the reserved word rather than a misleading "missing `)`".
    let want_ident = expected_strs.iter().any(|s| s == "Ident");
    if want_ident {
        if let Some(hint) = reserved_word_hint(tok) {
            return hint;
        }
    }

    if expects("\";\"") {
        if at_line_start {
            return "\n  提示：上一行可能漏写了 `;`，或本行多写了 `变量` / `函数` 关键字"
                .to_string();
        }
        return format!(
            "\n  提示：这里期望 `;`，却遇到了 `{tok}` —— 检查本行它前面是不是少了运算符，\
             或者用了 qi 不认识的写法"
        );
    }
    if expects("\"}\"") {
        return "\n  提示：缺少 `}` — 检查上面的代码块是否漏写收尾大括号".to_string();
    }
    if expects("\")\"") {
        return "\n  提示：缺少 `)` — 检查函数调用 / 参数列表是否漏写右括号".to_string();
    }

    String::new()
}

fn reserved_word_hint(tok: &str) -> Option<String> {
    if !crate::parser::reserved::is_reserved(tok) {
        return None;
    }
    Some(format!(
        "\n  提示：`{tok}` 是 qi 的保留字，不能作为标识符名。换个别名（如 `{tok}值`）"
    ))
}

/// Qi language parser powered by the unified Tokenizer and LALRPOP Custom Lexer.
pub struct Parser {
    _private: (),
}

impl Parser {
    pub fn new() -> Self {
        Self { _private: () }
    }

    /// Parse Qi source code directly into an AST.
    pub fn parse_source(&self, source: &str) -> Result<Program, ParseError> {
        let (rewritten, has_html) =
            html::rewrite_html_templates(source).map_err(ParseError::General)?;
        let src = rewritten.as_str();

        // 1. Unified Tokenizer (exact byte spans, Unicode XID, fullwidth punctuation, nested interp)
        let tokens = crate::lexer::Tokenizer::tokenize(src)
            .map_err(|e| ParseError::General(format_lex_error(src, &e)))?;

        // 2. Token-stream multilingual normalization (Traditional Chinese + English mode)
        let tokens = multilingual::normalize_tokens(tokens);

        // 3. Token-stream ASI (optional semicolons)
        let tokens = asi::insert_semicolons(src, tokens);

        // 4. LALRPOP Custom Lexer parse
        let token_iter = tokens
            .into_iter()
            .map(Ok::<crate::lexer::SpannedTok, &'static str>);
        let mut program = cached_program_parser()
            .parse(token_iter)
            .map_err(|e| ParseError::General(format_lalrpop_error(src, &e)))?;

        if has_html {
            program.imports.push(ast::ImportStatement {
                module_path: vec!["Web".to_string(), "HTML块".to_string()],
                items: Some(vec![
                    "HTML块".to_string(),
                    "__qi_html模板".to_string(),
                    "__qi_html循环块".to_string(),
                    "__qi_html渲染块组".to_string(),
                    "创建片段".to_string(),
                    "块加子块".to_string(),
                    "渲染块".to_string(),
                ]),
                alias: None,
                is_public: false,
                span: Default::default(),
            });
        }
        Ok(program)
    }

    /// Legacy compatibility shim: reconstructs text from `Vec<Token>` and parses it.
    pub fn parse(&self, tokens: Vec<crate::lexer::Token>) -> Result<Program, ParseError> {
        let mut source = String::new();
        for token in &tokens {
            let cur = source.len();
            if token.span.start > cur {
                source.push_str(&" ".repeat(token.span.start - cur));
            }
            source.push_str(&token.text);
        }
        self.parse_source(&source)
    }

    /// Legacy compatibility shim preserving original line breaks.
    pub fn parse_with_source(
        &self,
        tokens: Vec<crate::lexer::Token>,
        orig_text: &str,
    ) -> Result<Program, ParseError> {
        let orig_bytes = orig_text.as_bytes();
        let mut source = String::new();
        for token in &tokens {
            let cur = source.len();
            if token.span.start > cur {
                for i in cur..token.span.start {
                    match orig_bytes.get(i) {
                        Some(b'\n') => source.push('\n'),
                        Some(b'\r') => source.push('\r'),
                        _ => source.push(' '),
                    }
                }
            }
            source.push_str(&token.text);
        }
        self.parse_source(&source)
    }
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

/// Helper function to unescape string literals.
pub fn unescape_string(s: &str) -> String {
    ast::unescape_string(s)
}

#[cfg(test)]
mod error_format_tests {
    use super::*;

    #[test]
    fn reports_reserved_word_as_variable_name() {
        let src = "包 主程序;\n函数 入口() {\n    变量 返回: 整数 = 1;\n}\n";
        let err = Parser::new().parse_source(src).unwrap_err();
        let msg = format!("{}", err);
        assert!(msg.contains("第 3 行"), "msg lacks line: {msg}");
        assert!(msg.contains("保留字"), "msg lacks 保留字 hint: {msg}");
    }

    #[test]
    fn reserved_word_hint_beats_missing_paren_hint() {
        let src = "包 主程序;\n函数 甲(返回: 字符串) : 字符串 { 返回 返回; }\n";
        let err = Parser::new().parse_source(src).unwrap_err();
        let msg = format!("{}", err);
        assert!(msg.contains("`返回` 是 qi 的保留字"), "{msg}");
        assert!(!msg.contains("缺少 `)`"), "括号提示会盖住真正的原因：{msg}");
    }

    #[test]
    fn contextual_keywords_usable_as_identifiers() {
        let src = concat!(
            "包 主程序\n",
            "导入 Harness.循环\n",
            "函数 处理(类型: 字符串, 超时: 整数): 整数 {\n",
            "    变量 公开 = 1\n",
            "    变量 异步 = 2\n",
            "    变量 外部 = 3\n",
            "    变量 选择 = 4\n",
            "    变量 尝试 = 5\n",
            "    变量 弱 = 6\n",
            "    变量 取 = 7\n",
            "    变量 特性 = 8\n",
            "    变量 枚举 = 9\n",
            "    变量 结构体 = 10\n",
            "    变量 实现 = 11\n",
            "    变量 导出 = 12\n",
            "    变量 循环 = 13\n",
            "    变量 默认 = 14\n",
            "    变量 在 = 15\n",
            "    变量 情况 = 16\n",
            "    返回 超时 + 公开 + 异步 + 外部 + 选择 + 尝试 + 弱 + 取 + 特性 + 枚举 + 结构体 + 实现 + 导出 + 循环 + 默认 + 在 + 情况\n",
            "}\n",
            "函数 入口() {}\n",
        );
        Parser::new().parse_source(src).expect(
            "all 19 contextual keywords + freed old words should parse as ordinary identifiers",
        );
    }

    #[test]
    fn same_line_error_does_not_blame_previous_line() {
        let src = "包 主程序;\n函数 入口() {\n    变量 甲 = 1 乙;\n}\n";
        let msg = format!("{}", Parser::new().parse_source(src).unwrap_err());
        assert!(msg.contains("第 3 行"), "{msg}");
        assert!(
            !msg.contains("上一行"),
            "同一行的错误提示指向了上一行：{msg}"
        );
        assert!(msg.contains("这里期望 `;`"), "{msg}");
    }

    #[test]
    fn scientific_float_literals_parse() {
        let src = "包 主程序;\n函数 入口() {\n    变量 甲 = 1e3;\n    变量 乙 = 1.5e-3;\n    \
                   变量 丙 = 2E+10;\n    变量 丁 = 1_000e1_0;\n    变量 戊 = 0xE3;\n}\n";
        let program = Parser::new().parse_source(src).expect("科学计数法应能解析");
        let floats: Vec<f64> = format!("{:?}", program.statements)
            .split("Float(")
            .skip(1)
            .filter_map(|rest| rest.split(')').next()?.parse().ok())
            .collect();
        assert_eq!(floats, vec![1e3, 1.5e-3, 2e10, 1000e10], "{floats:?}");
        assert!(format!("{:?}", program.statements).contains("Int(227)"));
    }

    #[test]
    fn reports_missing_semicolon_hint() {
        let src = "包 主程序;\n变量 x: 整数 = 1 变量 y: 整数 = 2;\n";
        let err = Parser::new().parse_source(src).unwrap_err();
        let msg = format!("{}", err);
        assert!(msg.contains("行"), "msg lacks line ref: {msg}");
        assert!(
            msg.contains("期望 `;`") || msg.contains("漏写"),
            "msg lacks semicolon hint: {msg}"
        );
    }

    #[test]
    fn expected_list_truncates_when_huge() {
        let src = "包 主程序;\n变量 x: 整数 = 1 变量 y: 整数 = 2;\n";
        let err = Parser::new().parse_source(src).unwrap_err();
        let msg = format!("{}", err);
        let truncated = msg.contains("以及") && msg.contains("个其他选项");
        let short = msg.matches(" / ").count() <= 8;
        assert!(
            truncated || short,
            "expected truncation or short list: {msg}"
        );
    }

    #[test]
    fn raw_string_keeps_double_slash_block_comment_and_fullwidth() {
        let src = concat!(
            "包 主程序;\n",
            "函数 脚本() : 字符串 {\n",
            "    返回 `var ws = new WebSocket(\"wss://\" + host); /* not comment */ 提示：请稍候`;\n",
            "}\n",
            "函数 样式() : 字符串 {\n",
            "    返回 `:root{--a:1}`;\n",
            "}\n",
            "函数 入口() {}\n"
        );
        let ast = Parser::new().parse_source(src).expect("应当解析通过");
        let dumped = format!("{ast:?}");
        assert!(
            dumped.contains('：'),
            "原始字符串里的全角冒号被改写了: {dumped}"
        );
    }

    #[test]
    fn byte_offset_chinese_correct_column() {
        let src = "包 主程序;\n";
        let (line, col) = byte_offset_to_line_col(src, 4);
        assert_eq!(line, 1);
        assert_eq!(col, 3);
    }

    // ── Qi v3 comprehensive syntax & lexer regression tests ──

    #[test]
    fn v3_loops_take_no_conflict_and_contextual_loop() {
        let src = concat!(
            "包 主程序\n",
            "导入 Harness.循环\n",
            "函数 入口() {\n",
            "    遍历 列表 取 项 { 打印行(项) }\n",
            "    遍历 1 到 5 取 (i, v) { 打印行(i + v) }\n",
            "    遍历 0..10 取 n { 打印行(n) }\n",
            "    遍历 0 直到 10 取 _ { 打印行(\"ok\") }\n",
            "    遍历 取(表, \"k\") 取 项 { 打印行(项) }\n",
            "    变量 x = 0\n",
            "    只要 x < 10 { x += 1 }\n",
            "    循环 {\n",
            "        如果 x >= 10 { 跳出 }\n",
            "    }\n",
            "    变量 循环 = 1\n",
            "    变量 取 = 循环 + 2\n",
            "    打印行(取)\n",
            "}\n",
        );
        let prog = Parser::new()
            .parse_source(src)
            .expect("v3 loops + contextual 取/循环 must parse cleanly");
        assert_eq!(prog.imports[0].module_path, vec!["Harness", "循环"]);
    }

    #[test]
    fn v3_nested_string_interpolation_and_yen_and_escapes() {
        let src = concat!(
            "包 主程序\n",
            "函数 入口() {\n",
            "    变量 a = \"外${f(\"内${x}\")}\"\n",
            "    变量 b = “中文￥{a}与￥｛b｝和￥【c】”\n",
            "    变量 c = \"转义\\${不是插值}与\\￥{也不是}\"\n",
            "    变量 d = \"条件=${如果 1 > 0 { \"真\" } 否则 { \"假\" }}\"\n",
            "}\n",
        );
        let prog = Parser::new()
            .parse_source(src)
            .expect("nested interpolation + ￥{} + escapes should parse");
        let dump = format!("{prog:?}");
        assert!(dump.contains("FormatStringExpr"), "{dump}");
        assert!(dump.contains("转义${不是插值}与￥{也不是}"), "{dump}");
    }

    #[test]
    fn v3_select_fat_arrow_syntax() {
        let src = concat!(
            "包 主程序\n",
            "函数 入口() {\n",
            "    选择 {\n",
            "        变量 m = <-ch => 打印行(m),\n",
            "        <-done => {\n",
            "            打印行(\"done\")\n",
            "        }\n",
            "        out <- 42 => 打印行(\"sent\"),\n",
            "        超时(100) => 打印行(\"timeout\"),\n",
            "        默认 => 打印行(\"default\")\n",
            "    }\n",
            "}\n",
        );
        let prog = Parser::new()
            .parse_source(src)
            .expect("new v3 select => syntax should parse");
        if let AstNode::FnDecl(f) = &prog.statements[0] {
            if let AstNode::SelectExpr(sel) = &f.body[0] {
                assert_eq!(sel.cases.len(), 3);
                assert!(sel.timeout_case.is_some());
                assert!(sel.default_case.is_some());
            } else {
                panic!("expected SelectExpr");
            }
        } else {
            panic!("expected FnDecl");
        }
    }

    #[test]
    fn v3_type_alias_struct_impl_and_nested_generics() {
        let src = concat!(
            "包 主程序\n",
            "类型 编号 = 整数\n",
            "公开 类型 矩阵 = 数组<数组<整数>>\n",
            "公开 类型 映射表 = 字典<字符串, 数组<整数>>\n",
            "结构体 客人 { 姓名: 字符串, 年龄: 整数 }\n",
            "特性 可介绍 { 函数 介绍(): 字符串 }\n",
            "实现 客人 { 函数 是否成年(): 布尔 => 自身的年龄 >= 18 }\n",
            "为 客人 实现 可介绍 { 函数 介绍(): 字符串 => \"${自身的姓名}\" }\n",
        );
        let prog = Parser::new()
            .parse_source(src)
            .expect("v3 type alias, struct, impl, and nested generics should parse");
        assert!(matches!(prog.statements[0], AstNode::TypeAliasDecl(_)));
        assert!(matches!(prog.statements[1], AstNode::TypeAliasDecl(_)));
        if let AstNode::ImplBlock(ib) = &prog.statements[5] {
            assert_eq!(ib.methods[0].receiver_name, "自身");
        } else {
            panic!("expected ImplBlock");
        }
    }

    #[test]
    fn v3_else_if_and_unicode_ext_and_fullwidth_punctuation() {
        let src = concat!(
            "包 主程序\n",
            "函数 入口（）【\n",
            "    变量 𠮷野 = 3。14\n",
            "    如果 𠮷野 > 5 {\n",
            "        打印行（“大”）\n",
            "    } 否则如果 𠮷野 > 2 {\n",
            "        打印行（“中”）\n",
            "    } 否则 {\n",
            "        打印行（“小”）\n",
            "    }\n",
            "】\n",
        );
        let prog = Parser::new()
            .parse_source(src)
            .expect("Unicode CJK ext + fullwidth punctuation + 否则如果 should parse");
        let dump = format!("{prog:?}");
        assert!(dump.contains("𠮷野"));
    }

    #[test]
    fn v3_rejects_all_removed_legacy_syntax() {
        let p = Parser::new();
        let legacy_cases = [
            ("旧 类型 结构体", "包 主程序\n类型 Foo { x: 整数 }\n"),
            ("旧 C 风格字段", "包 主程序\n结构体 Foo { 整数 x; }\n"),
            ("旧 Go 接收器", "包 主程序\n函数 (自身 Foo) 跑() {}\n"),
            ("旧 实现..对于..", "包 主程序\n实现 Trait 对于 Foo {}\n"),
            (
                "旧 对于..在..",
                "包 主程序\n函数 入口() { 对于 x 在 列表 {} }\n",
            ),
            ("旧 当 循环", "包 主程序\n函数 入口() { 当 x < 10 {} }\n"),
            (
                "旧 选择 情况/:=",
                "包 主程序\n函数 入口() { 选择 { 情况 x := <-ch: 打印行(x) } }\n",
            ),
            (
                "旧 :: 静态调用",
                "包 主程序\n函数 入口() { 数学::最大(1, 2) }\n",
            ),
            (
                "旧 模板\"...\"",
                "包 主程序\n函数 入口() { 变量 s = 模板\"你好{x}\" }\n",
            ),
            (
                "旧 f\"...\"",
                "包 主程序\n函数 入口() { 变量 s = f\"你好{x}\" }\n",
            ),
        ];
        for (label, code) in legacy_cases {
            assert!(
                p.parse_source(code).is_err(),
                "{label} 应当被 v3 语法拒绝，却解析成功了:\n{code}"
            );
        }
    }

    #[test]
    fn v3_english_mode_full_program_parses() {
        let src = r#"package main
import std.math
type UserId = int
trait Describable { fn describe(): string }
struct User { name: string, age: int }
impl Describable for User {
    fn describe(): string => "${self.name} (${self.age})"
}
fn main() {
    let u = new User { name: "Alice", age: 25 }
    let label = if u.age >= 18 { "adult" } else { "minor" }
    for (i, item) in items {
        println("${i}: ${item}")
    }
    while x < 10 { x += 1 }
    loop { break }
    select {
        let m = <-ch => println(m),
        timeout(100) => println("t"),
        default => println("d"),
    }
    println("${u.describe()} ${label} ${math.sqrt(16.0)} ${u.name.len}")
}
"#;
        Parser::new()
            .parse_source(src)
            .expect("English mode v3 program should parse cleanly");
    }

    #[test]
    fn v3_html_loop_end_to_end_and_edge_cases() {
        let src = concat!(
            "包 主程序\n",
            "类型 映射 = 字典<字符串, 数组<数组<整数>>>\n",
            "类型 回调 = 函数(整数, 字符串): 布尔\n",
            "类型 对偶 = (整数, 字符串)\n",
            "函数 循环(x: 整数): 整数 => x + 1\n",
            "函数 页面(项列表: 数组<字符串>): HTML块 {\n",
            "    返回 HTML {\n",
            "        <ul>\n",
            "            <li 遍历={项列表 取 项} 键={项}>{项}</li>\n",
            "            <li 遍历={项列表 取 (位, 项)}>{位}:{项}</li>\n",
            "        </ul>\n",
            "    }\n",
            "}\n",
            "函数 入口() {\n",
            "    变量 x = 1\n",
            "    取(表, \"k\")\n",
            "    遍历 集合\n",
            "        取 项 { 打印行(项) }\n",
            "    变量 默 = 0\n",
            "    选择 {\n",
            "        超时 <- 1 => 打印行(\"send to var named 超时\"),\n",
            "        默认 <- 2 => 打印行(\"send to var named 默认\"),\n",
            "        s.ch <- 3 => { 打印行(\"field chan\") }\n",
            "        chs[0] <- 4 => 打印行(\"indexed chan\"),\n",
            "        超时(50) => { 打印行(\"timeout\") }\n",
            "        默认 => 打印行(\"default\")\n",
            "    }\n",
            "    变量 内 = \"${新建 点 { 横: 1 }.横}${`原始${不变}`}${f('}')}\"\n",
            "    打印行(循环(1))\n",
            "}\n",
        );
        let prog = Parser::new().parse_source(src).expect(
            "HTML v3 loop + select contextual channels + deep generics + ASI edges should parse",
        );
        assert!(prog
            .imports
            .iter()
            .any(|i| i.module_path == vec!["Web", "HTML块"]));
    }
}
