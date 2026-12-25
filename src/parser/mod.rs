//! Chinese grammar parsing for Qi language using LALRPOP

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

// Include the generated LALRPOP parser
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
    StructField, StructFieldValue, StructLiteralExpression, StructType, TypeNode,
    VariableDeclaration, WhileStatement,
};
pub use error::ParseError;

// LALRPOP 生成的 `XxxParser::new()` 每次都要现编一遍词法用的正则集（语法里
// 几百条 token 正则）。原先每解析一个文件 new 一个 ProgramParser、每个插值洞
// `${…}` 再 new 一个 ExprParser —— 家庭待办（带 qi-web + qi-harness）一次编译
// 要编上千遍同一组正则。解析器本身无状态（parse 取 &self），进程级单例即可。
fn cached_program_parser() -> &'static ProgramParser {
    static PARSER: std::sync::OnceLock<ProgramParser> = std::sync::OnceLock::new();
    PARSER.get_or_init(ProgramParser::new)
}

/// 插值洞解析用的 ExprParser 单例（见上）。
pub(crate) fn cached_expr_parser() -> &'static ExprParser {
    static PARSER: std::sync::OnceLock<ExprParser> = std::sync::OnceLock::new();
    PARSER.get_or_init(ExprParser::new)
}

/// Translate LALRPOP's `ParseError` into a rustc-style multi-line message with
/// a line/column header, a source snippet, a caret pointing at the offending
/// span, and a list of expected tokens (cleaned up — LALRPOP regex strings
/// like `r#"[\\u4e00-\\u9fff]..."#` are demangled to `<标识符>` / `<英文标识符>`).
///
/// Replaces the previous `format!("{:?}", e)` dump that exposed raw enum debug
/// info to end users.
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
            let len = hi.saturating_sub(lo).max(1);
            let (line, col) = byte_offset_to_line_col(source, lo);
            let snippet = snippet_with_caret(source, line, col, len);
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
            let len = hi.saturating_sub(lo).max(1);
            let (line, col) = byte_offset_to_line_col(source, lo);
            let snippet = snippet_with_caret(source, line, col, len);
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

/// Convert a UTF-8 byte offset into (1-based line, 1-based column).
/// Column counts characters, not bytes, so CJK content reads naturally.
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

/// Build a two-line snippet: the source line, then a caret line pointing at
/// columns `col..col+span_chars`. Column is 1-based, character-counted.
fn snippet_with_caret(source: &str, line: usize, col: usize, span_chars: usize) -> String {
    let line_text = source.lines().nth(line - 1).unwrap_or("");
    let line_no = format!("{line:4} | ");
    let padding = " ".repeat(line_no.len());
    let mut caret = String::new();
    // Each character on the line that's before the cursor: we just lay down spaces.
    let prefix_chars = col.saturating_sub(1);
    for c in line_text.chars().take(prefix_chars) {
        // Approximation: use 2 spaces for wide chars, 1 for narrow. Most terminals
        // align CJK to 2-cell width.
        if (c as u32) >= 0x2E80 {
            caret.push(' ');
            caret.push(' ');
        } else {
            caret.push(' ');
        }
    }
    for _ in 0..span_chars.max(1) {
        caret.push('^');
    }
    format!("{line_no}{line_text}\n{padding}{caret}")
}

/// Demangle LALRPOP's regex-based expected list into a short user-facing summary.
/// Truncates to first 8 candidates with `…N more` suffix to avoid wall-of-text.
fn friendly_expected_list<T: std::fmt::Display>(expected: &[T]) -> String {
    let mut friendly: Vec<String> = Vec::new();
    let mut saw_cjk_ident = false;
    let mut saw_ascii_ident = false;
    // 把 LALRPOP 的原始正则终结符（如 [0-9]+、"([^"\\]|\\.)*" 等）映射成
    // 人话名字，否则报错里的「期望：」会直接吐一串难懂的正则。
    let mut specials: Vec<&str> = Vec::new();
    let push_special = |name: &'static str, bag: &mut Vec<&'static str>| {
        if !bag.contains(&name) {
            bag.push(name);
        }
    };
    for e in expected {
        let s = e.to_string();
        let is_regex = s.starts_with("r#") || s.contains("[0-9]") || s.contains("[^");
        if s.contains("u4e00") || s.contains("\\u4e00") {
            saw_cjk_ident = true;
        } else if s.contains("a-zA-Z") {
            saw_ascii_ident = true;
        } else if s.contains("\\{") || (s.contains("f\"") && s.contains("[^")) {
            // 格式字符串 f"...{...}..."
            push_special("<格式字符串>", &mut specials);
        } else if s.contains("'(") || s.contains("'.'") || s.contains("'\\") {
            // 字符字面量 '.' / '([^\\']|\\.)'（须先于字符串字面量判断，二者正则都含 [^）
            push_special("<字符字面量>", &mut specials);
        } else if s.contains("[^") {
            // 普通字符串字面量 "..."
            push_special("<字符串字面量>", &mut specials);
        } else if s.contains("[0-9]") && s.contains("\\.") {
            push_special("<浮点数字面量>", &mut specials);
        } else if s.contains("[0-9]") {
            push_special("<整数字面量>", &mut specials);
        } else if is_regex {
            // 兜底：未识别的正则，跳过（不往用户脸上糊正则）
        } else {
            let cleaned = s.trim_start_matches("r#").trim_matches('"').to_string();
            if !cleaned.is_empty() && !friendly.contains(&cleaned) {
                friendly.push(cleaned);
            }
        }
    }
    // 字面量类放在前面，运算符/符号类在后
    for sp in specials.into_iter().rev() {
        friendly.insert(0, sp.to_string());
    }
    if saw_ascii_ident && !saw_cjk_ident {
        friendly.insert(0, "<英文标识符>".to_string());
    }
    if saw_cjk_ident {
        // 上下文关键字（新建 / 长度）在这里就是标识符的一种写法，单列出来像是
        // 「这儿只能写 新建」，反而误导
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

/// Build the trailing hint line for an unexpected-token error. Returns `""` if
/// no specific hint applies. Hints are ordered most-specific first:
///   1. token is a known reserved word being used in identifier position
///   2. parser expected `;` → likely missing semicolon
///   3. parser expected `}` / `)` → likely unbalanced bracket
///   4. otherwise no hint
///
/// 保留字判定必须在括号判定**之前**。用保留字当参数名（`函数 f(类型: 字符串)`）
/// 时，parser 的 expected 集里往往同时有 `)`，于是先命中「缺少 `)`」那条 ——
/// 报出来的提示指着一个根本没缺的括号，真正的原因一个字不提。踩过一次，
/// 排查花了好几分钟，而正确提示一眼就能看出来。
/// 标记是不是本行第一个非空白的东西。「上一行漏写 `;`」只在这种时候说得通：
/// `变量 大 = 1e3;` 这种同一行里的意外标记，上一行好好的，那句提示只会把人
/// 往错的地方指。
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

    // 保留字提示只在 parser **确实想要一个标识符**时才给。
    //
    // 以前这里靠一份手抄的「地雷词」清单（故意不含 `变量` / `函数` 这类语句
    // 开头的词）来近似同一件事。清单在 2.0 放开十三个词之后立刻过期，而且它
    // 一开始就是在猜；`期望` 集本来就带着准确答案：`变量 x: 整数 = 1` 后面漏
    // 分号时，下一行的 `变量` 是意外标记，但期望集里只有 `;` 之类，没有标识符
    // —— 那就该报漏分号，不是报「`变量` 是保留字」。
    // expected 里的标识符是 LALRPOP 的原始正则（`r#"[\u4e00-\u9fff]..."#`），
    // 不是渲染后的 `<标识符>` —— 按 u4e00 认，跟上面渲染函数同一个判据。
    let want_ident = expected_strs
        .iter()
        .any(|s| s.contains("u4e00") || s.contains("\\u4e00"));
    if want_ident {
        if let Some(hint) = reserved_word_hint(tok) {
            return hint;
        }
    }

    if expects("\";\"") || expects("\"；\"") {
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
    // 词表只有一份：parser/reserved.rs，与 grammar.lalrpop 的终结符由
    // tests/关键字表一致性.rs 双向对齐。这里以前是第三份手抄清单，2.0 放开
    // 十三个词之后它立刻过期 —— 会对 `结果`、`列表` 这些已经合法的名字继续
    // 报「是保留字」。
    if !crate::parser::reserved::is_reserved(tok) {
        return None;
    }
    Some(format!(
        "\n  提示：`{tok}` 是 qi 的保留字，不能作为标识符名。换个别名（如 `{tok}值`）"
    ))
}

/// Qi language parser using LALRPOP-generated parser
pub struct Parser {
    _private: (),
}

impl Parser {
    /// Create a new parser
    pub fn new() -> Self {
        Self { _private: () }
    }

    /// Parse source code directly into an AST
    pub fn parse_source(&self, source: &str) -> Result<Program, ParseError> {
        let (source, has_html) =
            html::rewrite_html_templates(source).map_err(ParseError::General)?;
        let source = source.as_str();
        // Preprocess: strip BOM and comments to support fixtures that include them.
        //
        // 【保字节偏移】所有预处理都按「等字节数替换」实现：注释内容/BOM 用等量
        // 空格顶位、换行原样保留 —— 这样 LALRPOP @L/@R 产出的 AST span 就是
        // **原始源码**的 UTF-8 字节偏移，语义检查可直接换算行列。
        // （唯一例外：normalize_else_if 对连写 `否则如果` 插 1 个空格，见彼处注释。）
        fn strip_comments(input: &str) -> String {
            // UTF-8 BOM（3 字节）用 3 个空格顶位，不改变后续字节偏移
            let (bom_pad, s) = if input.starts_with('\u{feff}') {
                ("   ", &input["\u{feff}".len()..])
            } else {
                ("", input)
            };

            let bytes = s.as_bytes();
            let mut out = String::with_capacity(input.len());
            out.push_str(bom_pad);
            let mut i = 0;
            let n = bytes.len();

            let mut in_line_comment = false;
            // 块注释可嵌套（与 Rust 语义一致）：用深度计数配对 /* 与 */
            let mut block_comment_depth = 0usize;
            let mut in_char = false;
            // 反引号原始字符串：内部不做转义，也**不认注释**。内嵌 JS/CSS 里
            // 全是 "wss://" 和 "//" 这种，不单独跟踪的话会被当成行注释吃掉，
            // 连带把收尾的反引号一起吃了，报错点却落在几千字符之外。
            let mut in_raw = false;
            let mut escape = false;

            while i < n {
                if in_line_comment {
                    // End of line ends the comment
                    if bytes[i] == b'\n' {
                        in_line_comment = false;
                        out.push('\n');
                    } else {
                        out.push(' '); // 注释字节以空格顶位，保偏移
                    }
                    i += 1;
                    continue;
                }

                if block_comment_depth > 0 {
                    if i + 1 < n && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                        block_comment_depth += 1;
                        out.push_str("  ");
                        i += 2;
                    } else if i + 1 < n && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        block_comment_depth -= 1;
                        out.push_str("  ");
                        i += 2;
                    } else {
                        // 保留换行，让后续诊断的行号不漂移；其余字节空格顶位
                        if bytes[i] == b'\n' {
                            out.push('\n');
                        } else {
                            out.push(' ');
                        }
                        i += 1;
                    }
                    continue;
                }

                if in_raw {
                    let ch = s[i..].chars().next().unwrap();
                    let len = ch.len_utf8();
                    out.push(ch);
                    if ch == '`' {
                        in_raw = false;
                    }
                    i += len;
                    continue;
                }

                if in_char {
                    // Read next UTF-8 char
                    let ch = s[i..].chars().next().unwrap();
                    let len = ch.len_utf8();
                    out.push(ch);
                    if !escape {
                        if ch == '\'' {
                            in_char = false;
                        } else if ch == '\\' {
                            escape = true;
                        }
                    } else {
                        escape = false;
                    }
                    i += len;
                    continue;
                }

                // Not inside any literal or comment
                if i + 1 < n && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                    in_line_comment = true;
                    out.push_str("  "); // `//` 两字节空格顶位
                    i += 2;
                    continue;
                }
                if i + 1 < n && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    block_comment_depth = 1;
                    out.push_str("  "); // `/*` 两字节空格顶位
                    i += 2;
                    continue;
                }

                // Handle start of string/char literals or just copy next char
                let ch = s[i..].chars().next().unwrap();
                let len = ch.len_utf8();
                if ch == '"' {
                    // 整串原样复制。认得插值洞：`"${取(表, "甲")}"` 与 `"￥{取(表, "甲")}"`
                    // 都是一个串，洞里的 "甲" 不会把外层串提前截断（见 literal_scan）
                    let rest = &s[i..];
                    let end = if rest.contains('￥')
                        || rest.contains('¥')
                        || rest.contains('｛')
                        || rest.contains('【')
                    {
                        let slice_chars: Vec<char> = rest.chars().collect();
                        let end_chars = ascii_quoted_string_end_cn(&slice_chars, 0);
                        let byte_len: usize =
                            slice_chars[..end_chars].iter().map(|c| c.len_utf8()).sum();
                        i + byte_len
                    } else {
                        quoted_string_end(bytes, i)
                    };
                    out.push_str(&s[i..end]);
                    i = end;
                    continue;
                }
                if ch == '“' {
                    // 中文弯双引号字符串：整串原样复制，避免串内的 `//` 或 `/*` 被当注释吃掉
                    let slice_chars: Vec<char> = s[i..].chars().collect();
                    let end_chars = cn_quoted_string_end(&slice_chars, 0);
                    let byte_len: usize =
                        slice_chars[..end_chars].iter().map(|c| c.len_utf8()).sum();
                    out.push_str(&s[i..i + byte_len]);
                    i += byte_len;
                    continue;
                }
                if ch == '‘' {
                    // 中文弯单引号字符字面量：整段原样复制
                    let slice_chars: Vec<char> = s[i..].chars().collect();
                    let end_chars = cn_char_literal_end(&slice_chars, 0);
                    let byte_len: usize =
                        slice_chars[..end_chars].iter().map(|c| c.len_utf8()).sum();
                    out.push_str(&s[i..i + byte_len]);
                    i += byte_len;
                    continue;
                }
                if ch == '\'' {
                    in_char = true;
                    escape = false;
                    out.push(ch);
                    i += len;
                    continue;
                }
                if ch == '`' {
                    in_raw = true;
                    out.push(ch);
                    i += len;
                    continue;
                }

                out.push(ch);
                i += len;
            }

            out
        }

        let cleaned = strip_comments(source);

        // 全中文输入法标点归一化（注释与普通字符串正文之外）：
        // 支持在不切换英文键盘的情况下完整编写 Qi 代码。
        //
        // 【保字节偏移】单字符中文标点均为 3 字节 UTF-8，统一替换为「1 字节 ASCII + 2 空格」
        // （开引号为「2 空格 + 引号」，避免把空格塞进字面量内容里）；复合运算符优先整组替换，
        // 避免把 `：=`、`！=`、`《=`、`》=`、`=》`、`《-`、`《《`、`》》`、`。。` 拆散。
        //
        // 映射表（仅代码区，绝不动普通字符串正文、反引号原始串与注释）：
        //   ：→:   ；→;   ，→,   （→(   ）→)   ！→!   。→.   《→<   》→>
        //   【/｛→{   】/｝→}   ［/「→[   ］/」→]
        //   “...”→"..."（支持 模板“...” / `${...}` / `$｛...｝`）   ‘...’→'...'
        fn normalize_chinese_punctuation(s: &str) -> String {
            let chars: Vec<char> = s.chars().collect();
            let n = chars.len();
            let mut out = String::with_capacity(s.len());
            let mut i = 0;

            /// 改写格式串（`f"..."` / `模板"..."` / `模板“...”`）内部：`{...}` / `｛...｝` 洞里按代码递归归一化，
            /// 洞外纯文本原样保留（若源串为中文弯引号，正文里未转义的 ASCII `"` 自动补 `\"`）。
            fn write_format_body(out: &mut String, content: &[char], from_cn_quotes: bool) {
                let mut k = 0;
                let m = content.len();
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
                    if matches!(c, '{' | '｛' | '【') {
                        if let Some(close) = cn_hole_close(content, k + 1) {
                            let hole_src: String = content[k + 1..close].iter().collect();
                            out.push('{');
                            out.push_str(&normalize_chinese_punctuation(&hole_src));
                            out.push('}');
                            k = close + 1;
                            continue;
                        }
                    }
                    if from_cn_quotes && c == '"' {
                        out.push_str("\\\"");
                    } else {
                        out.push(c);
                    }
                    k += 1;
                }
            }

            /// 改写普通字符串（`"..."` / `“...”`）内部：将 `${...}` / `$｛...｝` / `$【...】`
            /// 及中文输入法 `Shift+4` 敲出的 `￥{...}` / `￥｛...｝` / `￥【...】`（含 `¥`）
            /// 统一归一化为 `${...}`，并对洞内代码递归归一化；其余正文逐字符保留
            /// （若源串为中文弯引号，正文里未转义的 ASCII `"` 自动补 `\"`）。
            fn write_plain_string_body(out: &mut String, content: &[char], from_cn_quotes: bool) {
                let mut k = 0;
                let m = content.len();
                while k < m {
                    let c = content[k];
                    if c == '\\' {
                        // `\￥{` / `\¥{` 转义为字面 `￥{` / `¥{`（不触发插值，也不留未知转义给词法器）
                        if k + 2 < m
                            && matches!(content[k + 1], '￥' | '¥')
                            && matches!(content[k + 2], '{' | '｛' | '【')
                        {
                            out.push(content[k + 1]);
                            k += 2;
                            continue;
                        }
                        out.push(c);
                        if k + 1 < m {
                            out.push(content[k + 1]);
                            k += 2;
                        } else {
                            k += 1;
                        }
                        continue;
                    }
                    if matches!(c, '$' | '￥' | '¥')
                        && k + 1 < m
                        && matches!(content[k + 1], '{' | '｛' | '【')
                    {
                        if let Some(close) = cn_hole_close(content, k + 2) {
                            let hole_src: String = content[k + 2..close].iter().collect();
                            out.push_str("${");
                            out.push_str(&normalize_chinese_punctuation(&hole_src));
                            out.push('}');
                            k = close + 1;
                            continue;
                        }
                    }
                    if from_cn_quotes && c == '"' {
                        out.push_str("\\\"");
                    } else {
                        out.push(c);
                    }
                    k += 1;
                }
            }

            while i < n {
                let ch = chars[i];
                let next = chars.get(i + 1).copied();

                // 1. 格式字符串：`模板"..."` / `模版"..."` / `模板“...”` / `模版“...”`
                if ch == '模'
                    && i + 2 < n
                    && (chars[i + 1] == '板' || chars[i + 1] == '版')
                    && (chars[i + 2] == '"' || chars[i + 2] == '“')
                {
                    let is_cn = chars[i + 2] == '“';
                    let close = if is_cn {
                        cn_quoted_string_close(&chars, i + 2)
                    } else {
                        quoted_string_close(&chars, i + 2)
                    };
                    let content_end = close.unwrap_or(n);
                    // `模板"`(7B)→`     f"`(7B)，`模板“`(9B)→`       f"`(9B)
                    if is_cn {
                        out.push_str("       f\"");
                    } else {
                        out.push_str("     f\"");
                    }
                    write_format_body(&mut out, &chars[i + 3..content_end], is_cn);
                    if close.is_some() {
                        if is_cn {
                            out.push_str("\"  ");
                        } else {
                            out.push('"');
                        }
                        i = content_end + 1;
                    } else {
                        i = n;
                    }
                    continue;
                }

                // 2. 格式字符串：`f"..."` / `f“...”`（前面不能紧贴标识符字符，免误伤 `if"..."` 等）
                if ch == 'f'
                    && matches!(next, Some('"' | '“'))
                    && (i == 0
                        || !(chars[i - 1].is_alphanumeric()
                            || chars[i - 1] == '_'
                            || ('\u{4e00}'..='\u{9fff}').contains(&chars[i - 1])))
                {
                    let is_cn = next == Some('“');
                    let close = if is_cn {
                        cn_quoted_string_close(&chars, i + 1)
                    } else {
                        quoted_string_close(&chars, i + 1)
                    };
                    let content_end = close.unwrap_or(n);
                    if is_cn {
                        out.push_str("  f\"");
                    } else {
                        out.push_str("f\"");
                    }
                    write_format_body(&mut out, &chars[i + 2..content_end], is_cn);
                    if close.is_some() {
                        if is_cn {
                            out.push_str("\"  ");
                        } else {
                            out.push('"');
                        }
                        i = content_end + 1;
                    } else {
                        i = n;
                    }
                    continue;
                }

                // 3. 普通 ASCII 双引号串：正文原样，只递归归一化 `${...}` / `￥{...}` 等插值洞内代码
                if ch == '"' {
                    let close = ascii_quoted_string_close_cn(&chars, i);
                    let content_end = close.unwrap_or(n);
                    let content = &chars[i + 1..content_end];
                    // 快路径：无 `$` / `￥` / `¥` 时整段原样复制，零开销
                    if !content.iter().any(|c| matches!(c, '$' | '￥' | '¥')) {
                        let end = close.map_or(n, |k| k + 1);
                        out.extend(&chars[i..end]);
                        i = end;
                    } else {
                        out.push('"');
                        write_plain_string_body(&mut out, content, false);
                        if close.is_some() {
                            out.push('"');
                            i = content_end + 1;
                        } else {
                            i = n;
                        }
                    }
                    continue;
                }

                // 4. 中文弯双引号串：`“...”` → `  "..."  `
                if ch == '“' {
                    let close = cn_quoted_string_close(&chars, i);
                    let content_end = close.unwrap_or(n);
                    out.push_str("  \"");
                    write_plain_string_body(&mut out, &chars[i + 1..content_end], true);
                    if close.is_some() {
                        out.push_str("\"  ");
                        i = content_end + 1;
                    } else {
                        i = n;
                    }
                    continue;
                }

                // 5. 反引号原始字符串：整段原样放行
                if ch == '`' {
                    let end = raw_string_end(&chars, i);
                    out.extend(&chars[i..end]);
                    i = end;
                    continue;
                }

                // 6. ASCII 字符字面量：整段原样放行
                if ch == '\'' {
                    let end = char_literal_end(&chars, i);
                    out.extend(&chars[i..end]);
                    i = end;
                    continue;
                }

                // 7. 中文弯单引号字符字面量：`‘A’` → `  'A'  `
                if ch == '‘' {
                    let end = cn_char_literal_end(&chars, i);
                    if end > i + 1 && chars[end - 1] == '’' {
                        out.push_str("  '");
                        out.extend(&chars[i + 1..end - 1]);
                        out.push_str("'  ");
                        i = end;
                        continue;
                    }
                }

                // 8. 复合运算符优先整组替换（保相邻性与字节偏移）
                if ch == '。' && next == Some('。') && chars.get(i + 2) == Some(&'。') {
                    out.push_str("...      ");
                    i += 3;
                    continue;
                }
                match (ch, next) {
                    ('。', Some('。')) => {
                        out.push_str("..    ");
                        i += 2;
                        continue;
                    }
                    ('：', Some('：')) => {
                        out.push_str("::    ");
                        i += 2;
                        continue;
                    }
                    ('：', Some(':')) | (':', Some('：')) => {
                        out.push_str("::  ");
                        i += 2;
                        continue;
                    }
                    ('：', Some('=')) => {
                        out.push_str(":=  ");
                        i += 2;
                        continue;
                    }
                    ('！', Some('=')) => {
                        out.push_str("!=  ");
                        i += 2;
                        continue;
                    }
                    ('《', Some('=')) => {
                        out.push_str("<=  ");
                        i += 2;
                        continue;
                    }
                    ('》', Some('=')) => {
                        out.push_str(">=  ");
                        i += 2;
                        continue;
                    }
                    ('=', Some('》')) => {
                        out.push_str("=>  ");
                        i += 2;
                        continue;
                    }
                    ('《', Some('-')) => {
                        out.push_str("<-  ");
                        i += 2;
                        continue;
                    }
                    ('-', Some('》')) => {
                        out.push_str("->  ");
                        i += 2;
                        continue;
                    }
                    ('《', Some('《')) => {
                        out.push_str("<<    ");
                        i += 2;
                        continue;
                    }
                    ('《', Some('<')) | ('<', Some('《')) => {
                        out.push_str("<<  ");
                        i += 2;
                        continue;
                    }
                    ('》', Some('》')) => {
                        out.push_str(">>    ");
                        i += 2;
                        continue;
                    }
                    ('》', Some('>')) | ('>', Some('》')) => {
                        out.push_str(">>  ");
                        i += 2;
                        continue;
                    }
                    ('｜', Some('》')) => {
                        out.push_str("|>    ");
                        i += 2;
                        continue;
                    }
                    ('|', Some('》')) | ('｜', Some('>')) => {
                        out.push_str("|>  ");
                        i += 2;
                        continue;
                    }
                    _ => {}
                }

                // 9. 单字符中文标点归一化（3 字节 → 1 字节 ASCII + 2 空格）
                match ch {
                    '：' => out.push_str(":  "),
                    '；' => out.push_str(";  "),
                    '，' => out.push_str(",  "),
                    '（' => out.push_str("(  "),
                    '）' => out.push_str(")  "),
                    '！' => out.push_str("!  "),
                    '＠' => out.push_str("@  "),
                    '《' => out.push_str("<  "),
                    '》' => out.push_str(">  "),
                    '【' | '｛' => out.push_str("{  "),
                    '】' | '｝' => out.push_str("}  "),
                    '［' | '「' => out.push_str("[  "),
                    '］' | '」' => out.push_str("]  "),
                    '。' => {
                        // 数字间小数点 `3。14` 不插空格，其余（成员/模块访问 `对象。字段`）保 3 字节
                        let between_digits = i > 0
                            && chars[i - 1].is_ascii_digit()
                            && next.is_some_and(|c| c.is_ascii_digit());
                        if between_digits {
                            out.push('.');
                        } else {
                            out.push_str(".  ");
                        }
                    }
                    _ => out.push(ch),
                }
                i += 1;
            }
            out
        }
        let cleaned = normalize_chinese_punctuation(&cleaned);
        let cleaned = multilingual::normalize_source(&cleaned);

        // 中文插值前缀归一化：字符串外的 模板"/模版" → f"。
        // 自定义 lexer 路径（run/compile）在 token text 里已做过同样归一化；
        // parse_source 直喂 LALRPOP（check/测试走这里），必须补齐，否则
        // qi check 对 模板"..." 误报语法错误。带字符串/字符/反引号状态机，
        // 绝不动字面量内部的「模板"」（如 "我的模板" 的闭引号）。
        fn normalize_template_prefix(s: &str) -> String {
            let chars: Vec<char> = s.chars().collect();
            let mut out = String::with_capacity(s.len());
            let mut i = 0;
            let (mut in_str, mut in_char, mut in_raw, mut escape) = (false, false, false, false);
            while i < chars.len() {
                let c = chars[i];
                if in_raw {
                    out.push(c);
                    if c == '`' {
                        in_raw = false;
                    }
                } else if in_str || in_char {
                    out.push(c);
                    if escape {
                        escape = false;
                    } else if c == '\\' {
                        escape = true;
                    } else if in_str && c == '"' {
                        in_str = false;
                    } else if in_char && c == '\'' {
                        in_char = false;
                    }
                } else {
                    match c {
                        '"' => {
                            // 整串跳过（认得插值洞）；-1 抵消循环末尾的 i += 1
                            let end = quoted_string_end(&chars, i);
                            out.extend(&chars[i..end]);
                            i = end - 1;
                        }
                        '\'' => {
                            in_char = true;
                            out.push(c);
                        }
                        '`' => {
                            in_raw = true;
                            out.push(c);
                        }
                        '模' if i + 2 < chars.len()
                            && (chars[i + 1] == '板' || chars[i + 1] == '版')
                            && chars[i + 2] == '"' =>
                        {
                            // 【保字节偏移】`模板`（6 字节）→ 5 空格 + `f`（6 字节），
                            // `f` 紧贴引号满足 f"..." 词法；串内内容偏移与原文一致。
                            out.push_str("     f");
                            let end = quoted_string_end(&chars, i + 2);
                            out.extend(&chars[i + 2..end]);
                            i = end - 1; // 抵消循环末尾的 i += 1
                        }
                        _ => out.push(c),
                    }
                }
                i += 1;
            }
            out
        }
        let cleaned = normalize_template_prefix(&cleaned);

        // `否则如果`（else if 连写）归一化：字符串外的连写 `否则如果` → `否则 如果`。
        // LALRPOP 内建词法器最大匹配：连写的 `否则如果` 会被中文标识符正则整吞成
        // 一个 4 字标识符（长度 4 > 关键字 `否则` 长度 2），于是 else-if 链解析失败。
        // 插一个空格后 LALRPOP 稳定切成 `否则`+`如果` 两个关键字 token，与用户
        // 手写空格分开的 `否则 如果` 归一，语法层统一按连续两 token 处理。
        // 自定义 lexer 路径（run/compile）把连写读成一个标识符 token，parse() 重组源码
        // 后仍是连写，同样在这里被接住 —— 双解析路径共用此归一化。
        fn normalize_else_if(s: &str) -> String {
            let chars: Vec<char> = s.chars().collect();
            let mut out = String::with_capacity(s.len() + 8);
            let mut i = 0;
            let (mut in_str, mut in_char, mut in_raw, mut escape) = (false, false, false, false);
            while i < chars.len() {
                let c = chars[i];
                if in_raw {
                    out.push(c);
                    if c == '`' {
                        in_raw = false;
                    }
                    i += 1;
                } else if in_str || in_char {
                    out.push(c);
                    if escape {
                        escape = false;
                    } else if c == '\\' {
                        escape = true;
                    } else if in_str && c == '"' {
                        in_str = false;
                    } else if in_char && c == '\'' {
                        in_char = false;
                    }
                    i += 1;
                } else if c == '"' {
                    // 整串跳过（认得插值洞）
                    let end = quoted_string_end(&chars, i);
                    out.extend(&chars[i..end]);
                    i = end;
                } else if c == '\'' {
                    in_char = true;
                    out.push(c);
                    i += 1;
                } else if c == '`' {
                    in_raw = true;
                    out.push(c);
                    i += 1;
                } else if c == '否'
                    && i + 3 < chars.len()
                    && chars[i + 1] == '则'
                    && chars[i + 2] == '如'
                    && chars[i + 3] == '果'
                {
                    out.push_str("否则 如果");
                    i += 4;
                } else {
                    out.push(c);
                    i += 1;
                }
            }
            out
        }
        let cleaned = normalize_else_if(&cleaned);

        // 把单个双引号串的内容（不含两端引号、转义仍是原始形态）改写成 f-string 体。
        // 返回 Ok(Some(体)) 表示含插值、已改写；Ok(None) 表示无插值、保持原样；
        // Err(消息) 表示空洞/未闭合/嵌套等错误。line 仅用于错误消息定位。
        // 洞里是代码。字符串字面量照常写 `${取(表, "甲")}`；下面三种写法给出明确报错，
        // 不让它们悄悄变成别的意思：
        //   · 洞里用 `\"` 转义引号 —— 洞是代码不是串，原来这样写洞会**静默变成空串**
        //   · 洞里再套 `${…}` —— 嵌套插值 v1 不支持
        //   · 洞里的字符串字面量里又有 `${…}` —— 洞会交给 ExprParser 解析，那里的
        //     字面量不再插值，写了也只会原样输出 `${…}` 几个字，同样按嵌套报错
        fn check_interp_hole_content(hole: &[char], line: usize) -> Result<(), String> {
            let nested_err = || {
                format!(
                    "字符串插值暂不支持嵌套：第 {line} 行的 ${{…}} 里又出现了 ${{…}}，请把内层表达式先存到变量再插值"
                )
            };
            let n = hole.len();
            let mut k = 0;
            while k < n {
                match hole[k] {
                    '\\' => {
                        return Err(format!(
                            "插值洞里是代码，字符串直接写引号、不用转义：第 {line} 行的 ${{…}} 里有反斜杠（把 \\\" 改成 \"）"
                        ));
                    }
                    '"' => {
                        // 洞里的字符串字面量：找它的结尾，顺便查里面有没有 ${
                        k += 1;
                        while k < n && hole[k] != '"' {
                            if hole[k] == '\\' {
                                k += 2;
                                continue;
                            }
                            if hole[k] == '$' && k + 1 < n && hole[k + 1] == '{' {
                                return Err(nested_err());
                            }
                            k += 1;
                        }
                        k += 1;
                    }
                    '`' => k = raw_string_end(hole, k),
                    '\'' => k = char_literal_end(hole, k),
                    '$' if k + 1 < n && hole[k + 1] == '{' => return Err(nested_err()),
                    _ => k += 1,
                }
            }
            Ok(())
        }

        fn rewrite_interp_body(content: &[char], line: usize) -> Result<Option<String>, String> {
            let n = content.len();
            let mut out = String::with_capacity(n + 8);
            let mut found = false;
            let mut i = 0;
            while i < n {
                let c = content[i];
                if c == '\\' {
                    // 转义序列。`\$` → 字面 `$`（其后的 `{` 走下方字面括号分支变 `\{`，
                    // 合起来 `\${` → `$\{` → 解析回字面 `${`）；其余 `\x` 原样保留交给
                    // f-string 词法/parse_format_string（`\n`/`\t`/`\"`/`\\`/`\{`…）。
                    if i + 1 < n {
                        let nx = content[i + 1];
                        if nx == '$' {
                            out.push('$');
                        } else {
                            out.push('\\');
                            out.push(nx);
                        }
                        i += 2;
                        continue;
                    }
                    out.push('\\');
                    i += 1;
                    continue;
                }
                if c == '$' && i + 1 < n && content[i + 1] == '{' {
                    found = true;
                    // 扫描配对花括号，定位洞尾。洞内字符串字面量整段跳过（其中的
                    // {}/引号不参与平衡）；洞内再出现 `${` → 嵌套，v1 明确报错。
                    let hole_start = i + 2;
                    let pair = interpolation_hole_close(content, hole_start);
                    let closed_ok = pair.is_some();
                    // j 指向配对的 `}`（下面沿用原来的写法）
                    let j = pair.unwrap_or(n);
                    if closed_ok {
                        check_interp_hole_content(&content[hole_start..j], line)?;
                    }
                    if !closed_ok {
                        return Err(format!(
                            "字符串插值未闭合：第 {line} 行的 ${{ 缺少配对的 }}"
                        ));
                    }
                    let hole: String = content[hole_start..j].iter().collect();
                    if hole.trim().is_empty() {
                        return Err(format!(
                            "字符串插值不能为空：第 {line} 行的 ${{}} 里必须写一个表达式"
                        ));
                    }
                    // 输出成 f-string 的洞：{原文}（洞原文原样交给 parse_format_string，
                    // 它对非平凡洞会用 ExprParser 真解析）。
                    out.push('{');
                    out.push_str(&hole);
                    out.push('}');
                    i = j + 1;
                    continue;
                }
                // 串里的字面花括号（如内嵌 JSON）：补反斜杠让 f-string 当字面文本，
                // 不被误判成洞。全/半角一并处理。
                match c {
                    '{' => out.push_str("\\{"),
                    '}' => out.push_str("\\}"),
                    '｛' => out.push_str("\\｛"),
                    '｝' => out.push_str("\\｝"),
                    _ => out.push(c),
                }
                i += 1;
            }
            if found {
                Ok(Some(out))
            } else {
                Ok(None)
            }
        }

        // 归一化字符串插值：扫描源码，普通双引号串含 `${` 时改写成 `f"..."`。
        // 带字符串/字符/反引号状态机，绝不动原始串与字符字面量内部。
        fn normalize_string_interpolation(s: &str) -> Result<String, String> {
            let chars: Vec<char> = s.chars().collect();
            let n = chars.len();
            let mut out = String::with_capacity(s.len() + 16);
            let mut i = 0;
            let mut line = 1usize;
            while i < n {
                let c = chars[i];
                match c {
                    '\n' => {
                        line += 1;
                        out.push(c);
                        i += 1;
                    }
                    '`' => {
                        // 原始字符串：整段原样复制，绝不插值
                        out.push(c);
                        i += 1;
                        while i < n && chars[i] != '`' {
                            if chars[i] == '\n' {
                                line += 1;
                            }
                            out.push(chars[i]);
                            i += 1;
                        }
                        if i < n {
                            out.push(chars[i]); // 闭合反引号
                            i += 1;
                        }
                    }
                    '\'' => {
                        // 字符字面量：'x' / '\n' / '"'。内部含 `"` 不能误当字符串开始。
                        out.push(c);
                        i += 1;
                        if i < n && chars[i] == '\\' {
                            out.push(chars[i]);
                            i += 1;
                            if i < n {
                                out.push(chars[i]);
                                i += 1;
                            }
                        } else if i < n {
                            out.push(chars[i]);
                            i += 1;
                        }
                        if i < n && chars[i] == '\'' {
                            out.push(chars[i]);
                            i += 1;
                        }
                    }
                    '"' => {
                        // 已带 f 前缀（含 模板→f 归一化后的）= 格式串，跳过插值改写，
                        // 整串原样复制交给已有 f-string 机制。
                        let is_fmt_str = out.ends_with('f');
                        // 串尾用共用扫描器找：洞里的字面量（"${取(表, "甲")}"）不截断外层串
                        let close_quote = quoted_string_close(&chars, i);
                        let has_close_quote = close_quote.is_some();
                        let content_start = i + 1;
                        let content_end = close_quote.unwrap_or(n);
                        let str_end = close_quote.map_or(n, |k| k + 1);
                        let content = &chars[content_start..content_end];
                        // 报错行号取串**起始**那一行：洞没闭合时串会一路读到文件尾，
                        // 按结束行报就指到了文件最后一行，离出错的地方十万八千里
                        let start_line = line;
                        line += content.iter().filter(|&&c| c == '\n').count();
                        i = str_end;
                        if is_fmt_str {
                            out.push('"');
                            out.extend(content.iter());
                            if has_close_quote {
                                out.push('"');
                            }
                            continue;
                        }
                        match rewrite_interp_body(content, start_line)? {
                            Some(body) => {
                                out.push('f');
                                out.push('"');
                                out.push_str(&body);
                                if has_close_quote {
                                    out.push('"');
                                }
                            }
                            None => {
                                out.push('"');
                                out.extend(content.iter());
                                if has_close_quote {
                                    out.push('"');
                                }
                            }
                        }
                    }
                    _ => {
                        out.push(c);
                        i += 1;
                    }
                }
            }
            Ok(out)
        }

        // 普通双引号字符串插值：`"你好 ${名}，n+1=${n + 1}"` → 归一化为已有的
        // 格式串形态 `f"你好 {名}，n+1={n + 1}"`，完全复用 f"..." 的脱糖链
        // （parse_format_string 造洞 + codegen 生成格式字符串 拿 ExprParser 真解析洞
        // + 类型检查/所有权/ARC 全部按 格式字符串表达式 走）——最终脱糖成字符串拼接。
        //
        // 设计要点：
        // - 仅**普通双引号**串参与；反引号原始串（内嵌 JS/qiMarkdown 的 `${}` 是 JS 语义）
        //   与字符字面量整段原样复制，绝不插值。
        // - 已带 `f`/`模板` 前缀的格式串（前缀归一化后都是 `f"`）跳过，避免二次改写。
        // - 只有真正含未转义 `${` 的串才改写；不含的原样字节复制 —— 存量零改动。
        // - `\${` 输出字面 `${`（escape）；串里其它字面 `{}`（如 JSON）在改写时补 `\{`
        //   `\}` 交给 f-string 当字面文本，语义不变。
        // - 空洞 `${}`、未闭合 `${`、嵌套 `${…${…}…}` → 清晰中文编译错误。
        // 放在归一化链末尾：前面的冒号/模板/else-if 各 pass 都按原始 `"..."` 串工作
        // （它们久经测试），改写成 `f"..."` 后只剩 LALRPOP 接手（其洞内含引号由
        // f-string 词法 `\{[^}]*\}` 一段吞掉，安全）。
        let cleaned = asi::insert_optional_semicolons(&cleaned);
        let cleaned = normalize_string_interpolation(&cleaned).map_err(ParseError::General)?;

        // Use LALRPOP-generated parser with cleaned string input
        let mut program = cached_program_parser()
            .parse(&cleaned)
            .map_err(|e| ParseError::General(format_lalrpop_error(&cleaned, &e)))?;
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

    /// Parse tokens into an AST (legacy method - tokenizes first)
    pub fn parse(&self, tokens: Vec<crate::lexer::Token>) -> Result<Program, ParseError> {
        // Reconstruct source from tokens preserving original structure.
        // 【保字节偏移】token.span 是原始源码的 UTF-8 字节偏移（lexer 按 len_utf8
        // 递增），重组时把每个 token 文本垫回它原来的字节偏移处（间隙 —— 原本的
        // 空白/注释 —— 用空格顶位），这样 @L/@R 产出的 span 与原文件字节偏移一致。
        // 注意不再 trim 开头空白，否则整体偏移左移。
        let mut source = String::new();

        for token in &tokens {
            let cur = source.len();
            if token.span.start > cur {
                // 垫空格到 token 的原始字节偏移
                source.push_str(&" ".repeat(token.span.start - cur));
            }
            // 若 cur > start（个别 token 文本经词法归一化变长），直接顺排，
            // 后续 token 仍会按各自偏移重新对齐。
            source.push_str(&token.text);
        }

        self.parse_source(&source)
    }

    /// 同 parse，但**保留换行**。
    ///
    /// parse 把 token 之间的空隙一律垫成空格，换行也不例外 —— 于是重组出来的
    /// 源码只有一行。@L/@R 的字节偏移仍然是对的，但报错时的「第几行第几列」
    /// 算出来永远是「第 1 行第 4195 列」，还要把整个文件当成一行打出来。
    /// 凡是经由 import 进来的模块（多文件编译走的就是这条路）报错都长这样，
    /// 几千列的一行糊在屏幕上，根本没法看。
    ///
    /// 这里改成按**原始源码**填空隙：空白字符原样保留，其余（注释内容）
    /// 换成空格。字节偏移一个不差，行结构也保住了。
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
                    // 越界只可能是 token 文本被词法归一化改长过（parse 里也
                    // 有同样的注解），那种情况顺排即可，用空格垫。
                    match orig_bytes.get(i) {
                        // 换行保留（\r\n 两个都留，字节数才对得上）
                        Some(b'\n') => source.push('\n'),
                        Some(b'\r') => source.push('\r'),
                        // 其余一律空格：注释内容在这儿被抹掉，且每个**字节**
                        // 换一个空格 —— 不能按字符算，中文注释一个字符三字节，
                        // 按字符垫会让后面所有偏移左移。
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

/// Helper function to unescape string literals
pub fn unescape_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                match next {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    '\'' => out.push('\''),
                    '0' => out.push('\0'),
                    _ => out.push(next),
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod error_format_tests {
    use super::*;

    #[test]
    fn reports_reserved_word_as_variable_name() {
        // 精简后 `类型` 等 19 词已转为上下文关键字，这里用仍是硬保留字的 `返回` 测保留字报错提示。
        let src = "包 主程序;\n函数 入口() {\n    变量 返回: 整数 = 1;\n}\n";
        let p = Parser::new();
        let err = p.parse_source(src).unwrap_err();
        let msg = format!("{}", err);
        assert!(msg.contains("第 3 行"), "msg lacks line: {msg}");
        assert!(msg.contains("保留字"), "msg lacks 保留字 hint: {msg}");
    }

    /// 保留字当形参名时，expected 集里同时有 `)` —— 提示必须报保留字，
    /// 不能报「缺少 `)`」。指着一个根本没缺的括号，真正的原因一个字不提。
    #[test]
    fn reserved_word_hint_beats_missing_paren_hint() {
        let src = "包 主程序;\n函数 甲(返回: 字符串) : 字符串 { 返回 返回; }\n";
        let p = Parser::new();
        let err = p.parse_source(src).unwrap_err();
        let msg = format!("{}", err);
        assert!(msg.contains("`返回` 是 qi 的保留字"), "{msg}");
        assert!(!msg.contains("缺少 `)`"), "括号提示会盖住真正的原因：{msg}");
    }

    #[test]
    fn contextual_keywords_usable_as_identifiers() {
        let src = concat!(
            "包 主程序\n",
            "函数 处理(类型: 字符串, 超时: 整数): 整数 {\n",
            "    变量 公开 = 1\n",
            "    变量 异步 = 2\n",
            "    变量 外部 = 3\n",
            "    变量 选择 = 4\n",
            "    变量 尝试 = 5\n",
            "    变量 弱 = 6\n",
            "    变量 在 = 7\n",
            "    变量 特性 = 8\n",
            "    变量 枚举 = 9\n",
            "    变量 结构体 = 10\n",
            "    变量 实现 = 11\n",
            "    变量 导出 = 12\n",
            "    返回 超时 + 公开 + 异步 + 外部 + 选择 + 尝试 + 弱 + 在 + 特性 + 枚举 + 结构体 + 实现 + 导出\n",
            "}\n",
            "函数 入口() {}\n",
        );
        Parser::new()
            .parse_source(src)
            .expect("all 17 contextual keywords should parse as ordinary identifiers");
    }

    /// 同一行里的意外标记不该怪到「上一行漏写 `;`」头上。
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
        // Two statements on the same line without `;` still trigger the semicolon hint
        // (newlines now insert optional semicolons automatically).
        let src = "包 主程序;\n变量 x: 整数 = 1 变量 y: 整数 = 2;\n";
        let p = Parser::new();
        let err = p.parse_source(src).unwrap_err();
        let msg = format!("{}", err);
        assert!(msg.contains("行"), "msg lacks line ref: {msg}");
        assert!(
            msg.contains("期望 `;`") || msg.contains("漏写"),
            "msg lacks semicolon hint: {msg}"
        );
    }

    #[test]
    fn expected_list_truncates_when_huge() {
        // Triggering a position with many possible operators creates a >8 entry list.
        let src = "包 主程序;\n变量 x: 整数 = 1 变量 y: 整数 = 2;\n";
        let p = Parser::new();
        let err = p.parse_source(src).unwrap_err();
        let msg = format!("{}", err);
        // Either the full list is short, or we see the truncation hint
        let truncated = msg.contains("以及") && msg.contains("个其他选项");
        let short = msg.matches(" / ").count() <= 8;
        assert!(
            truncated || short,
            "expected truncation or short list: {msg}"
        );
    }

    /// 反引号原始字符串里的 `//` 不是注释。
    ///
    /// 回归自一次真实事故：qi-web 把打包好的客户端 JS 塞进原始字符串常量，
    /// 里面有 `"wss://"`，被 strip_comments 当成行注释，从 `//` 一直吃到行尾，
    /// 连收尾的反引号一起吃掉 —— 该常量后面的整个文件都被卷进字符串里，
    /// 报错却是几千字符之外的「未定义的函数: 样式源」，极难定位。
    #[test]
    fn raw_string_keeps_double_slash() {
        let src = "包 主程序;\n函数 入口() {\n    变量 s: 字符串 = `a//b`;\n}\n";
        let p = Parser::new();
        assert!(p.parse_source(src).is_ok(), "原始字符串里的 // 不该当注释");
    }

    /// 原始字符串后面还有别的定义时，早闭合的破坏最明显
    #[test]
    fn raw_string_with_url_does_not_swallow_rest_of_file() {
        let src = concat!(
            "包 主程序;\n",
            "函数 脚本() : 字符串 {\n",
            "    返回 `var ws = new WebSocket(\"wss://\" + host);`;\n",
            "}\n",
            "函数 样式() : 字符串 {\n",
            "    返回 `:root{--a:1}`;\n",
            "}\n",
            "函数 入口() {}\n"
        );
        let p = Parser::new();
        assert!(p.parse_source(src).is_ok(), "后面的函数不该被卷进字符串");
    }

    /// 块注释起始 `/*` 同理
    #[test]
    fn raw_string_keeps_block_comment_marker() {
        let src = "包 主程序;\n函数 入口() {\n    变量 s: 字符串 = `/* not a comment */`;\n}\n";
        let p = Parser::new();
        assert!(p.parse_source(src).is_ok(), "原始字符串里的 /* 不该开注释");
    }

    /// 全角冒号归一化也不能动原始字符串 —— 里面是 JS/CSS/文案，改了就坏
    #[test]
    fn raw_string_keeps_fullwidth_colon() {
        let src = "包 主程序;\n函数 入口() {\n    变量 s: 字符串 = `提示：请稍候`;\n}\n";
        let p = Parser::new();
        let ast = p.parse_source(src).expect("应当解析通过");
        let dumped = format!("{ast:?}");
        assert!(
            dumped.contains('：'),
            "原始字符串里的全角冒号被改写了: {dumped}"
        );
    }

    #[test]
    fn byte_offset_chinese_correct_column() {
        // "包 主程序" — chars: 包(0), space(1), 主(2), 程(3), 序(4)
        // byte offsets: 包=3, space=1, 主=3, 程=3, 序=3
        // After "包 " (4 bytes), next char 主 starts at byte 4.
        let src = "包 主程序;\n";
        let (line, col) = byte_offset_to_line_col(src, 4);
        assert_eq!(line, 1);
        assert_eq!(col, 3); // 1-based: 包=1, space=2, 主=3
    }
}
