//! Unified lexer / tokenizer for Qi v3 (Custom Lexer for LALRPOP).
//!
//! Single source of truth for scanning Qi source text into exact-byte-span
//! tokens:
//! - Preserves exact original UTF-8 byte offsets `(start, Tok, end)` (no space padding).
//! - Skips UTF-8 BOM, `//` line comments, and nested `/* ... */` block comments
//!   (unclosed block comments return a clear `LexError`).
//! - Uses Unicode XID (`unicode-ident`) for identifiers, covering all CJK extensions.
//! - Normalizes fullwidth Chinese punctuation & compound operators in a single pass.
//! - Splits `否则如果` directly into `Tok::Else` + `Tok::If` with exact byte offsets.
//! - Uses a lexer mode stack for arbitrarily nested string interpolation (`"${...}"`,
//!   `“...￥{...}...”`, `$｛...｝`, `￥【...】`, etc.), plus raw backtick strings `` `...` ``
//!   and ASCII/Chinese char literals `'a'` / `‘A’`.

use std::fmt;

/// Exact byte-offset spanned token for LALRPOP's Custom Lexer interface.
pub type SpannedTok = (usize, Tok, usize);

/// Lexical error with exact byte offset and 1-based line/column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexError {
    pub message: String,
    pub offset: usize,
    pub line: usize,
    pub column: usize,
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}（第 {} 行第 {} 列）",
            self.message, self.line, self.column
        )
    }
}

impl std::error::Error for LexError {}

/// Unified token enum consumed directly by LALRPOP (`extern { enum Tok { ... } }`),
/// `multilingual::normalize_tokens`, `asi::insert_semicolons`, and tooling.
#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    // ── Chinese keywords (48 total: 29 hard reserved + 19 contextual) ──
    AndKw,    // 且
    Wei,      // 为 (contextual)
    As,       // 作为
    False,    // 假
    Pub,      // 公开 (contextual)
    Fn,       // 函数
    To,       // 到
    Package,  // 包
    Match,    // 匹配
    Take,     // 取 (contextual)
    While,    // 只要
    Var,      // 变量
    Else,     // 否则
    Spawn,    // 启动
    Extern,   // 外部 (contextual)
    If,       // 如果
    Impl,     // 实现 (contextual)
    Import,   // 导入
    Export,   // 导出 (contextual)
    Try,      // 尝试 (contextual)
    Defer,    // 延迟 (contextual)
    Const,    // 常量
    Loop,     // 循环 (contextual)
    Async,    // 异步 (contextual)
    Weak,     // 弱 (contextual)
    OrKw,     // 或
    Throw,    // 抛出
    Catch,    // 捕获
    Array,    // 数组
    New,      // 新建 (contextual)
    Finally,  // 最终
    Enum,     // 枚举 (contextual)
    Trait,    // 特性 (contextual)
    Until,    // 直到
    True,     // 真
    Await,    // 等待
    Type,     // 类型 (contextual)
    Struct,   // 结构体 (contextual)
    Continue, // 继续
    Timeout,  // 超时 (contextual)
    Break,    // 跳出
    Return,   // 返回
    For,      // 遍历
    Select,   // 选择 (contextual)
    Chan,     // 通道
    Closure,  // 闭包
    NotKw,    // 非
    Default,  // 默认 (contextual)

    // ── Identifiers & Literals ──
    Ident(String),
    Underscore,           // _
    IntLit(String),       // 123, 1_000, 0xFF, 0b1010
    FloatLit(String),     // 3.14, 1e3, 1.5e-3
    StringLit(String),    // unescaped plain string ("..." / “...”) without interpolation
    RawStringLit(String), // raw backtick string `...`
    CharLit(char),        // 'a', '\n', ‘A’

    // ── Mode-stack nested string interpolation tokens ──
    InterpStart,        // opening " or “ of an interpolated string
    InterpText(String), // unescaped literal text fragment inside interpolated string
    InterpExprStart,    // ${ / $｛ / $【 / ￥{ / ￥｛ / ￥【 / ¥{ / ¥｛ / ¥【
    InterpExprEnd,      // matching } / ｝ / 】
    InterpEnd,          // closing " or ” of an interpolated string

    // ── Delimiters & Punctuation ──
    LParen,           // ( / （
    RParen,           // ) / ）
    LBrace,           // { / ｛ / 【
    RBrace,           // } / ｝ / 】
    LBracket,         // [ / ［ / 「
    RBracket,         // ] / ］ / 」
    Colon,            // : / ：
    ColonColon,       // :: / ：：
    Semi,             // ; / ；
    Comma,            // , / ，
    Dot,              // . / 。
    DotDot,           // .. / 。。
    DotDotDot,        // ... / 。。。
    Bang,             // ! / ！
    At,               // @ / ＠
    Question,         // ? / ？
    QuestionQuestion, // ?? / ？？

    // ── Operators & Arrows ──
    Eq,        // =
    EqEq,      // ==
    Ne,        // != / ！=
    Lt,        // < / 《
    Le,        // <= / 《=
    Gt,        // > / 》
    Ge,        // >= / 》=
    Plus,      // +
    Minus,     // -
    Star,      // *
    Slash,     // /
    Percent,   // %
    PlusEq,    // +=
    MinusEq,   // -=
    StarEq,    // *=
    SlashEq,   // /=
    PercentEq, // %=
    Amp,       // &
    AndAnd,    // &&
    Bar,       // | / ｜
    OrOr,      // || / ｜｜
    Caret,     // ^
    Shl,       // << / 《《
    Shr,       // >> / 》》
    FatArrow,  // => / =》
    ThinArrow, // -> / -》
    LeftArrow, // <- / 《-
    Pipe,      // |> / ｜》
}

impl Tok {
    /// If this token is one of the 48 Chinese keywords, return its canonical Chinese spelling.
    pub fn keyword_str(&self) -> Option<&'static str> {
        Some(match self {
            Tok::AndKw => "且",
            Tok::Wei => "为",
            Tok::As => "作为",
            Tok::False => "假",
            Tok::Pub => "公开",
            Tok::Fn => "函数",
            Tok::To => "到",
            Tok::Package => "包",
            Tok::Match => "匹配",
            Tok::Take => "取",
            Tok::While => "只要",
            Tok::Var => "变量",
            Tok::Else => "否则",
            Tok::Spawn => "启动",
            Tok::Extern => "外部",
            Tok::If => "如果",
            Tok::Impl => "实现",
            Tok::Import => "导入",
            Tok::Export => "导出",
            Tok::Try => "尝试",
            Tok::Defer => "延迟",
            Tok::Const => "常量",
            Tok::Loop => "循环",
            Tok::Async => "异步",
            Tok::Weak => "弱",
            Tok::OrKw => "或",
            Tok::Throw => "抛出",
            Tok::Catch => "捕获",
            Tok::Array => "数组",
            Tok::New => "新建",
            Tok::Finally => "最终",
            Tok::Enum => "枚举",
            Tok::Trait => "特性",
            Tok::Until => "直到",
            Tok::True => "真",
            Tok::Await => "等待",
            Tok::Type => "类型",
            Tok::Struct => "结构体",
            Tok::Continue => "继续",
            Tok::Timeout => "超时",
            Tok::Break => "跳出",
            Tok::Return => "返回",
            Tok::For => "遍历",
            Tok::Select => "选择",
            Tok::Chan => "通道",
            Tok::Closure => "闭包",
            Tok::NotKw => "非",
            Tok::Default => "默认",
            _ => return None,
        })
    }

    /// Look up a keyword token by its canonical Chinese spelling.
    pub fn from_keyword(text: &str) -> Option<Tok> {
        Some(match text {
            "且" => Tok::AndKw,
            "为" => Tok::Wei,
            "作为" => Tok::As,
            "假" => Tok::False,
            "公开" => Tok::Pub,
            "函数" => Tok::Fn,
            "到" => Tok::To,
            "包" => Tok::Package,
            "匹配" => Tok::Match,
            "取" => Tok::Take,
            "只要" => Tok::While,
            "变量" => Tok::Var,
            "否则" => Tok::Else,
            "启动" => Tok::Spawn,
            "外部" => Tok::Extern,
            "如果" => Tok::If,
            "实现" => Tok::Impl,
            "导入" => Tok::Import,
            "导出" => Tok::Export,
            "尝试" => Tok::Try,
            "延迟" => Tok::Defer,
            "常量" => Tok::Const,
            "循环" => Tok::Loop,
            "异步" => Tok::Async,
            "弱" => Tok::Weak,
            "或" => Tok::OrKw,
            "抛出" => Tok::Throw,
            "捕获" => Tok::Catch,
            "数组" => Tok::Array,
            "新建" => Tok::New,
            "最终" => Tok::Finally,
            "枚举" => Tok::Enum,
            "特性" => Tok::Trait,
            "直到" => Tok::Until,
            "真" => Tok::True,
            "等待" => Tok::Await,
            "类型" => Tok::Type,
            "结构体" => Tok::Struct,
            "继续" => Tok::Continue,
            "超时" => Tok::Timeout,
            "跳出" => Tok::Break,
            "返回" => Tok::Return,
            "遍历" => Tok::For,
            "选择" => Tok::Select,
            "通道" => Tok::Chan,
            "闭包" => Tok::Closure,
            "非" => Tok::NotKw,
            "默认" => Tok::Default,
            _ => return None,
        })
    }

    /// Whether this token is a contextual keyword (valid in identifier positions).
    pub fn is_contextual_keyword(&self) -> bool {
        matches!(
            self,
            Tok::Wei
                | Tok::Pub
                | Tok::Take
                | Tok::Extern
                | Tok::Impl
                | Tok::Export
                | Tok::Try
                | Tok::Defer
                | Tok::Loop
                | Tok::Async
                | Tok::Weak
                | Tok::New
                | Tok::Enum
                | Tok::Trait
                | Tok::Type
                | Tok::Struct
                | Tok::Timeout
                | Tok::Select
                | Tok::Default
        )
    }
}

impl fmt::Display for Tok {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(kw) = self.keyword_str() {
            return f.write_str(kw);
        }
        match self {
            Tok::Ident(s) => f.write_str(s),
            Tok::Underscore => f.write_str("_"),
            Tok::IntLit(s) | Tok::FloatLit(s) => f.write_str(s),
            Tok::StringLit(s) => write!(f, "\"{}\"", s),
            Tok::RawStringLit(s) => write!(f, "`{}`", s),
            Tok::CharLit(c) => write!(f, "'{}'", c),
            Tok::InterpStart => f.write_str("\""),
            Tok::InterpText(s) => f.write_str(s),
            Tok::InterpExprStart => f.write_str("${"),
            Tok::InterpExprEnd => f.write_str("}"),
            Tok::InterpEnd => f.write_str("\""),
            Tok::LParen => f.write_str("("),
            Tok::RParen => f.write_str(")"),
            Tok::LBrace => f.write_str("{"),
            Tok::RBrace => f.write_str("}"),
            Tok::LBracket => f.write_str("["),
            Tok::RBracket => f.write_str("]"),
            Tok::Colon => f.write_str(":"),
            Tok::ColonColon => f.write_str("::"),
            Tok::Semi => f.write_str(";"),
            Tok::Comma => f.write_str(","),
            Tok::Dot => f.write_str("."),
            Tok::DotDot => f.write_str(".."),
            Tok::DotDotDot => f.write_str("..."),
            Tok::Bang => f.write_str("!"),
            Tok::At => f.write_str("@"),
            Tok::Question => f.write_str("?"),
            Tok::QuestionQuestion => f.write_str("??"),
            Tok::Eq => f.write_str("="),
            Tok::EqEq => f.write_str("=="),
            Tok::Ne => f.write_str("!="),
            Tok::Lt => f.write_str("<"),
            Tok::Le => f.write_str("<="),
            Tok::Gt => f.write_str(">"),
            Tok::Ge => f.write_str(">="),
            Tok::Plus => f.write_str("+"),
            Tok::Minus => f.write_str("-"),
            Tok::Star => f.write_str("*"),
            Tok::Slash => f.write_str("/"),
            Tok::Percent => f.write_str("%"),
            Tok::PlusEq => f.write_str("+="),
            Tok::MinusEq => f.write_str("-="),
            Tok::StarEq => f.write_str("*="),
            Tok::SlashEq => f.write_str("/="),
            Tok::PercentEq => f.write_str("%="),
            Tok::Amp => f.write_str("&"),
            Tok::AndAnd => f.write_str("&&"),
            Tok::Bar => f.write_str("|"),
            Tok::OrOr => f.write_str("||"),
            Tok::Caret => f.write_str("^"),
            Tok::Shl => f.write_str("<<"),
            Tok::Shr => f.write_str(">>"),
            Tok::FatArrow => f.write_str("=>"),
            Tok::ThinArrow => f.write_str("->"),
            Tok::LeftArrow => f.write_str("<-"),
            Tok::Pipe => f.write_str("|>"),
            // Keywords already handled above
            _ => unreachable!(),
        }
    }
}

#[derive(Debug, Clone)]
enum LexMode {
    InterpString {
        close_quote: char,
        start_offset: usize,
        start_line: usize,
        start_col: usize,
    },
    InterpExpr {
        brace_depth: usize,
        start_offset: usize,
        start_line: usize,
        start_col: usize,
        has_tokens: bool,
    },
}

/// Unified single-pass Tokenizer for Qi source code.
pub struct Tokenizer<'a> {
    src: &'a str,
    pos: usize,
    line: usize,
    col: usize,
    modes: Vec<LexMode>,
    tokens: Vec<SpannedTok>,
}

#[inline]
pub fn is_ident_start(c: char) -> bool {
    c == '_' || unicode_ident::is_xid_start(c)
}

#[inline]
pub fn is_ident_continue(c: char) -> bool {
    c == '_' || unicode_ident::is_xid_continue(c)
}

#[inline]
fn is_interp_dollar(c: char) -> bool {
    matches!(c, '$' | '￥' | '¥')
}

#[inline]
fn is_open_brace(c: char) -> bool {
    matches!(c, '{' | '｛' | '【')
}

#[inline]
fn is_close_brace(c: char) -> bool {
    matches!(c, '}' | '｝' | '】')
}

impl<'a> Tokenizer<'a> {
    /// Tokenize `src` into a vector of exact-byte-span tokens.
    pub fn tokenize(src: &'a str) -> Result<Vec<SpannedTok>, LexError> {
        let mut t = Self {
            src,
            pos: 0,
            line: 1,
            col: 1,
            modes: Vec::new(),
            tokens: Vec::with_capacity(src.len() / 4 + 8),
        };
        t.run()?;
        Ok(t.tokens)
    }

    #[inline]
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    #[inline]
    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    #[inline]
    fn peek2(&self) -> Option<char> {
        let mut it = self.rest().chars();
        it.next()?;
        it.next()
    }

    #[inline]
    fn peek3(&self) -> Option<char> {
        let mut it = self.rest().chars();
        it.next()?;
        it.next()?;
        it.next()
    }

    #[inline]
    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(ch)
    }

    #[inline]
    fn mark_interp_expr_has_tokens(&mut self) {
        if let Some(LexMode::InterpExpr { has_tokens, .. }) = self.modes.last_mut() {
            *has_tokens = true;
        }
    }

    fn err(
        &self,
        message: impl Into<String>,
        offset: usize,
        line: usize,
        column: usize,
    ) -> LexError {
        LexError {
            message: message.into(),
            offset,
            line,
            column,
        }
    }

    fn run(&mut self) -> Result<(), LexError> {
        // Strip leading UTF-8 BOM without shifting subsequent byte offsets
        if self.src.starts_with('\u{feff}') {
            self.pos = '\u{feff}'.len_utf8();
        }

        loop {
            // If currently resuming an interpolated string after `}` of an expression hole:
            if matches!(self.modes.last(), Some(LexMode::InterpString { .. })) {
                self.scan_interp_string_cont()?;
                continue;
            }

            // Otherwise we are in Code mode (or inside an InterpExpr hole).
            self.skip_ws_and_comments()?;

            let Some(ch) = self.peek() else {
                // Reached EOF: check for any unclosed interpolation mode
                if let Some(mode) = self.modes.last() {
                    return match *mode {
                        LexMode::InterpExpr {
                            start_offset,
                            start_line,
                            start_col,
                            ..
                        } => Err(self.err(
                            format!("字符串插值未闭合：第 {} 行的 ${{ 缺少配对的 }}", start_line),
                            start_offset,
                            start_line,
                            start_col,
                        )),
                        LexMode::InterpString {
                            start_offset,
                            start_line,
                            start_col,
                            ..
                        } => Err(self.err(
                            "未闭合的字符串字面量",
                            start_offset,
                            start_line,
                            start_col,
                        )),
                    };
                }
                break;
            };

            let start_pos = self.pos;
            let start_line = self.line;
            let start_col = self.col;

            // 1. Handle `{` / `}` brace nesting when inside an interpolation expression hole
            if matches!(self.modes.last(), Some(LexMode::InterpExpr { .. })) {
                if is_open_brace(ch) {
                    self.bump();
                    if let Some(LexMode::InterpExpr {
                        brace_depth,
                        has_tokens,
                        ..
                    }) = self.modes.last_mut()
                    {
                        *brace_depth += 1;
                        *has_tokens = true;
                    }
                    self.tokens.push((start_pos, Tok::LBrace, self.pos));
                    continue;
                }
                if is_close_brace(ch) {
                    if let Some(LexMode::InterpExpr {
                        brace_depth,
                        start_offset,
                        start_line: hole_line,
                        start_col: hole_col,
                        has_tokens,
                    }) = self.modes.last_mut()
                    {
                        if *brace_depth == 0 {
                            if !*has_tokens {
                                let (off, ln, cl) = (*start_offset, *hole_line, *hole_col);
                                return Err(self.err(
                                    format!(
                                        "字符串插值不能为空：第 {} 行的 ${{}} 里必须写一个表达式",
                                        ln
                                    ),
                                    off,
                                    ln,
                                    cl,
                                ));
                            }
                            self.bump();
                            self.modes.pop();
                            self.tokens.push((start_pos, Tok::InterpExprEnd, self.pos));
                            continue;
                        } else {
                            *brace_depth -= 1;
                            self.bump();
                            self.tokens.push((start_pos, Tok::RBrace, self.pos));
                            continue;
                        }
                    }
                }
            }

            // 2. Plain / interpolated string literals ("..." / “...”)
            if ch == '"' || ch == '“' {
                self.mark_interp_expr_has_tokens();
                let close_quote = if ch == '“' { '”' } else { '"' };
                self.scan_string_start(close_quote, start_pos, start_line, start_col)?;
                continue;
            }

            // 3. Raw backtick string literal (`...`)
            if ch == '`' {
                self.mark_interp_expr_has_tokens();
                self.scan_raw_string(start_pos, start_line, start_col)?;
                continue;
            }

            // 4. Char literal ('x' / ‘x’)
            if ch == '\'' || ch == '‘' {
                self.mark_interp_expr_has_tokens();
                let close_quote = if ch == '‘' { '’' } else { '\'' };
                self.scan_char_literal(close_quote, start_pos, start_line, start_col)?;
                continue;
            }

            // 5. Number literal (int / hex / bin / float / scientific)
            if ch.is_ascii_digit() {
                self.mark_interp_expr_has_tokens();
                self.scan_number(start_pos, start_line, start_col)?;
                continue;
            }

            // 6. Identifier / keyword / `否则如果` / `_`
            if is_ident_start(ch) {
                self.mark_interp_expr_has_tokens();
                self.scan_ident_or_keyword(start_pos);
                continue;
            }

            // 7. Punctuation & operators (3-char, then 2-char, then 1-char)
            if let Some(tok) = self.scan_punctuation()? {
                self.mark_interp_expr_has_tokens();
                self.tokens.push((start_pos, tok, self.pos));
                continue;
            }

            // 8. Unrecognized character
            if ch == '\\' && matches!(self.modes.last(), Some(LexMode::InterpExpr { .. })) {
                return Err(self.err(
                    format!(
                        "插值洞里是代码，字符串直接写引号、不用转义：第 {} 行的 ${{…}} 里有反斜杠（把 \\\" 改成 \"）",
                        start_line
                    ),
                    start_pos,
                    start_line,
                    start_col,
                ));
            }
            return Err(self.err(
                format!("无法识别的字符 `{}`", ch),
                start_pos,
                start_line,
                start_col,
            ));
        }

        Ok(())
    }

    fn skip_ws_and_comments(&mut self) -> Result<(), LexError> {
        loop {
            while let Some(c) = self.peek() {
                if c.is_whitespace() {
                    self.bump();
                } else {
                    break;
                }
            }
            let rest = self.rest();
            if rest.starts_with("//") {
                self.bump();
                self.bump();
                while let Some(c) = self.peek() {
                    if c == '\n' {
                        break;
                    }
                    self.bump();
                }
                continue;
            }
            if rest.starts_with("/*") {
                let start_off = self.pos;
                let start_line = self.line;
                let start_col = self.col;
                self.bump();
                self.bump();
                let mut depth = 1usize;
                while depth > 0 {
                    let r = self.rest();
                    if r.is_empty() {
                        return Err(self.err("未闭合的块注释", start_off, start_line, start_col));
                    }
                    if r.starts_with("/*") {
                        depth += 1;
                        self.bump();
                        self.bump();
                    } else if r.starts_with("*/") {
                        depth -= 1;
                        self.bump();
                        self.bump();
                    } else {
                        self.bump();
                    }
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    fn scan_escape(&mut self) -> Option<char> {
        let next = self.bump()?;
        Some(match next {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            '\\' => '\\',
            '"' => '"',
            '\'' => '\'',
            '0' => '\0',
            c => c,
        })
    }

    fn unclosed_string_error(
        &self,
        start_pos: usize,
        start_line: usize,
        start_col: usize,
    ) -> LexError {
        // If we opened a string inside an interpolation hole and hit EOF, the user very
        // likely forgot `}` before the outer closing quote (e.g. `"foo ${x"`).
        if let Some(LexMode::InterpExpr {
            start_offset,
            start_line: h_line,
            start_col: h_col,
            ..
        }) = self
            .modes
            .iter()
            .rev()
            .find(|m| matches!(m, LexMode::InterpExpr { .. }))
        {
            return self.err(
                format!(
                    "字符串插值未闭合：第 {} 行的 ${{ 缺少配对的 }}（或插值内的字符串缺少闭合引号）",
                    h_line
                ),
                *start_offset,
                *h_line,
                *h_col,
            );
        }
        self.err("未闭合的字符串字面量", start_pos, start_line, start_col)
    }

    fn scan_string_start(
        &mut self,
        close_quote: char,
        start_pos: usize,
        start_line: usize,
        start_col: usize,
    ) -> Result<(), LexError> {
        self.bump(); // opening quote
        let open_end = self.pos;
        let mut buf = String::new();

        loop {
            let Some(ch) = self.peek() else {
                return Err(self.unclosed_string_error(start_pos, start_line, start_col));
            };

            if ch == close_quote {
                self.bump();
                self.tokens.push((start_pos, Tok::StringLit(buf), self.pos));
                return Ok(());
            }

            if ch == '\\' {
                self.bump();
                let Some(esc) = self.scan_escape() else {
                    return Err(self.unclosed_string_error(start_pos, start_line, start_col));
                };
                buf.push(esc);
                continue;
            }

            // Interpolation trigger: `${`, `$｛`, `$【`, `￥{`, `￥｛`, `￥【`, `¥{`, `¥｛`, `¥【`
            if is_interp_dollar(ch) && self.peek2().is_some_and(is_open_brace) {
                let trig_start = self.pos;
                let trig_line = self.line;
                let trig_col = self.col;
                self.bump(); // $ / ￥ / ¥
                self.bump(); // { / ｛ / 【
                let trig_end = self.pos;

                self.tokens.push((start_pos, Tok::InterpStart, open_end));
                if !buf.is_empty() {
                    self.tokens
                        .push((open_end, Tok::InterpText(buf), trig_start));
                }
                self.tokens
                    .push((trig_start, Tok::InterpExprStart, trig_end));

                self.modes.push(LexMode::InterpString {
                    close_quote,
                    start_offset: start_pos,
                    start_line,
                    start_col,
                });
                self.modes.push(LexMode::InterpExpr {
                    brace_depth: 0,
                    start_offset: trig_start,
                    start_line: trig_line,
                    start_col: trig_col,
                    has_tokens: false,
                });
                return Ok(());
            }

            self.bump();
            buf.push(ch);
        }
    }

    fn scan_interp_string_cont(&mut self) -> Result<(), LexError> {
        let (close_quote, start_offset, start_line, start_col) = match self.modes.last() {
            Some(&LexMode::InterpString {
                close_quote,
                start_offset,
                start_line,
                start_col,
            }) => (close_quote, start_offset, start_line, start_col),
            _ => unreachable!(),
        };

        let seg_start = self.pos;
        let mut buf = String::new();

        loop {
            let Some(ch) = self.peek() else {
                return Err(self.err("未闭合的字符串字面量", start_offset, start_line, start_col));
            };

            if ch == close_quote {
                let close_pos = self.pos;
                if !buf.is_empty() {
                    self.tokens
                        .push((seg_start, Tok::InterpText(buf), close_pos));
                }
                self.bump();
                self.modes.pop();
                self.tokens.push((close_pos, Tok::InterpEnd, self.pos));
                return Ok(());
            }

            if ch == '\\' {
                self.bump();
                let Some(esc) = self.scan_escape() else {
                    return Err(self.err(
                        "未闭合的字符串字面量",
                        start_offset,
                        start_line,
                        start_col,
                    ));
                };
                buf.push(esc);
                continue;
            }

            if is_interp_dollar(ch) && self.peek2().is_some_and(is_open_brace) {
                let trig_start = self.pos;
                let trig_line = self.line;
                let trig_col = self.col;
                if !buf.is_empty() {
                    self.tokens
                        .push((seg_start, Tok::InterpText(buf), trig_start));
                }
                self.bump(); // $ / ￥ / ¥
                self.bump(); // { / ｛ / 【
                let trig_end = self.pos;
                self.tokens
                    .push((trig_start, Tok::InterpExprStart, trig_end));
                self.modes.push(LexMode::InterpExpr {
                    brace_depth: 0,
                    start_offset: trig_start,
                    start_line: trig_line,
                    start_col: trig_col,
                    has_tokens: false,
                });
                return Ok(());
            }

            self.bump();
            buf.push(ch);
        }
    }

    fn scan_raw_string(
        &mut self,
        start_pos: usize,
        start_line: usize,
        start_col: usize,
    ) -> Result<(), LexError> {
        self.bump(); // opening `
        let content_start = self.pos;
        loop {
            let Some(ch) = self.peek() else {
                return Err(self.err("未闭合的原始字符串字面量", start_pos, start_line, start_col));
            };
            if ch == '`' {
                let content_end = self.pos;
                self.bump();
                let content = self.src[content_start..content_end].to_string();
                self.tokens
                    .push((start_pos, Tok::RawStringLit(content), self.pos));
                return Ok(());
            }
            self.bump();
        }
    }

    fn scan_char_literal(
        &mut self,
        close_quote: char,
        start_pos: usize,
        start_line: usize,
        start_col: usize,
    ) -> Result<(), LexError> {
        self.bump(); // opening ' or ‘
        let Some(ch) = self.peek() else {
            return Err(self.err("未闭合的字符字面量", start_pos, start_line, start_col));
        };
        if ch == close_quote {
            return Err(self.err("字符字面量不能为空", start_pos, start_line, start_col));
        }
        let val = if ch == '\\' {
            self.bump();
            let Some(esc) = self.scan_escape() else {
                return Err(self.err("未闭合的字符字面量", start_pos, start_line, start_col));
            };
            esc
        } else {
            self.bump();
            ch
        };
        if self.peek() != Some(close_quote) {
            return Err(self.err("未闭合的字符字面量", start_pos, start_line, start_col));
        }
        self.bump(); // closing ' or ’
        self.tokens.push((start_pos, Tok::CharLit(val), self.pos));
        Ok(())
    }

    fn scan_number(
        &mut self,
        start_pos: usize,
        start_line: usize,
        start_col: usize,
    ) -> Result<(), LexError> {
        // Check hex (`0x` / `0X`) or binary (`0b` / `0B`)
        if self.peek() == Some('0') {
            match self.peek2() {
                Some('x' | 'X') => {
                    let prefix_char = self.peek2().unwrap();
                    self.bump(); // '0'
                    self.bump(); // 'x'/'X'
                    let mut text = String::from("0");
                    text.push(prefix_char);
                    let mut digits = 0usize;
                    while let Some(c) = self.peek() {
                        if c.is_ascii_hexdigit() {
                            self.bump();
                            text.push(c);
                            digits += 1;
                        } else if c == '_'
                            && digits > 0
                            && self.peek2().is_some_and(|n| n.is_ascii_hexdigit())
                        {
                            self.bump();
                            text.push('_');
                        } else {
                            break;
                        }
                    }
                    if digits == 0 {
                        return Err(self.err(
                            "无效的十六进制整数字面量",
                            start_pos,
                            start_line,
                            start_col,
                        ));
                    }
                    self.tokens.push((start_pos, Tok::IntLit(text), self.pos));
                    return Ok(());
                }
                Some('b' | 'B') => {
                    let prefix_char = self.peek2().unwrap();
                    self.bump(); // '0'
                    self.bump(); // 'b'/'B'
                    let mut text = String::from("0");
                    text.push(prefix_char);
                    let mut digits = 0usize;
                    while let Some(c) = self.peek() {
                        if c == '0' || c == '1' {
                            self.bump();
                            text.push(c);
                            digits += 1;
                        } else if c == '_'
                            && digits > 0
                            && self.peek2().is_some_and(|n| n == '0' || n == '1')
                        {
                            self.bump();
                            text.push('_');
                        } else {
                            break;
                        }
                    }
                    if digits == 0 {
                        return Err(self.err(
                            "无效的二进制整数字面量",
                            start_pos,
                            start_line,
                            start_col,
                        ));
                    }
                    self.tokens.push((start_pos, Tok::IntLit(text), self.pos));
                    return Ok(());
                }
                _ => {}
            }
        }

        // Decimal integer / float / scientific notation
        let mut text = String::new();
        let mut is_float = false;

        // Integer part
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.bump();
                text.push(c);
            } else if c == '_'
                && !text.is_empty()
                && self.peek2().is_some_and(|n| n.is_ascii_digit())
            {
                self.bump();
                text.push('_');
            } else {
                break;
            }
        }

        // Fractional part: `.` or `。` followed IMMEDIATELY by an ASCII digit
        // (guarantees `0..5` / `0。。5` / `1.方法()` split cleanly!)
        if matches!(self.peek(), Some('.' | '。'))
            && self.peek2().is_some_and(|n| n.is_ascii_digit())
        {
            is_float = true;
            self.bump(); // '.' or '。'
            text.push('.');
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    self.bump();
                    text.push(c);
                } else if c == '_' && self.peek2().is_some_and(|n| n.is_ascii_digit()) {
                    self.bump();
                    text.push('_');
                } else {
                    break;
                }
            }
        }

        // Scientific exponent: `e`/`E` followed by optional `+`/`-` and at least one digit
        if matches!(self.peek(), Some('e' | 'E')) {
            let has_exp = match self.peek2() {
                Some(d) if d.is_ascii_digit() => true,
                Some('+' | '-') => self.peek3().is_some_and(|d| d.is_ascii_digit()),
                _ => false,
            };
            if has_exp {
                is_float = true;
                let e = self.bump().unwrap();
                text.push(e);
                if matches!(self.peek(), Some('+' | '-')) {
                    text.push(self.bump().unwrap());
                }
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() {
                        self.bump();
                        text.push(c);
                    } else if c == '_' && self.peek2().is_some_and(|n| n.is_ascii_digit()) {
                        self.bump();
                        text.push('_');
                    } else {
                        break;
                    }
                }
            }
        }

        let tok = if is_float {
            Tok::FloatLit(text)
        } else {
            Tok::IntLit(text)
        };
        self.tokens.push((start_pos, tok, self.pos));
        Ok(())
    }

    fn scan_ident_or_keyword(&mut self, start_pos: usize) {
        self.bump();
        while let Some(c) = self.peek() {
            if is_ident_continue(c) {
                self.bump();
            } else {
                break;
            }
        }
        let end_pos = self.pos;
        let text = &self.src[start_pos..end_pos];

        if text == "_" {
            self.tokens.push((start_pos, Tok::Underscore, end_pos));
            return;
        }

        // Compound keyword `否则如果` → emit `Tok::Else` + `Tok::If` directly with exact spans!
        if text == "否则如果" {
            let mid = start_pos + "否则".len();
            self.tokens.push((start_pos, Tok::Else, mid));
            self.tokens.push((mid, Tok::If, end_pos));
            return;
        }

        let tok = Tok::from_keyword(text).unwrap_or_else(|| Tok::Ident(text.to_string()));
        self.tokens.push((start_pos, tok, end_pos));
    }

    fn scan_punctuation(&mut self) -> Result<Option<Tok>, LexError> {
        let c1 = match self.peek() {
            Some(c) => c,
            None => return Ok(None),
        };
        let c2 = self.peek2();
        let c3 = self.peek3();

        // 3-char operators: `...` / `。。。`
        if matches!(c1, '.' | '。')
            && matches!(c2, Some('.' | '。'))
            && matches!(c3, Some('.' | '。'))
        {
            self.bump();
            self.bump();
            self.bump();
            return Ok(Some(Tok::DotDotDot));
        }

        // 2-char operators (note: `:=` is intentionally removed in v3!)
        if let Some(c2) = c2 {
            let two = match (c1, c2) {
                ('.' | '。', '.' | '。') => Some(Tok::DotDot),
                (':' | '：', ':' | '：') => Some(Tok::ColonColon),
                ('=', '>' | '》') => Some(Tok::FatArrow),
                ('-', '>' | '》') => Some(Tok::ThinArrow),
                ('<' | '《', '-') => Some(Tok::LeftArrow),
                ('<' | '《', '<' | '《') => Some(Tok::Shl),
                ('>' | '》', '>' | '》') => Some(Tok::Shr),
                ('|' | '｜', '>' | '》') => Some(Tok::Pipe),
                ('?' | '？', '?' | '？') => Some(Tok::QuestionQuestion),
                ('!' | '！', '=') => Some(Tok::Ne),
                ('<' | '《', '=') => Some(Tok::Le),
                ('>' | '》', '=') => Some(Tok::Ge),
                ('=', '=') => Some(Tok::EqEq),
                ('&', '&') => Some(Tok::AndAnd),
                ('|' | '｜', '|' | '｜') => Some(Tok::OrOr),
                ('+', '=') => Some(Tok::PlusEq),
                ('-', '=') => Some(Tok::MinusEq),
                ('*', '=') => Some(Tok::StarEq),
                ('/', '=') => Some(Tok::SlashEq),
                ('%', '=') => Some(Tok::PercentEq),
                _ => None,
            };
            if let Some(tok) = two {
                self.bump();
                self.bump();
                return Ok(Some(tok));
            }
        }

        // 1-char punctuation & operators (with fullwidth Chinese normalization)
        let one = match c1 {
            '(' | '（' => Some(Tok::LParen),
            ')' | '）' => Some(Tok::RParen),
            '{' | '｛' | '【' => Some(Tok::LBrace),
            '}' | '｝' | '】' => Some(Tok::RBrace),
            '[' | '［' | '「' => Some(Tok::LBracket),
            ']' | '］' | '」' => Some(Tok::RBracket),
            ':' | '：' => Some(Tok::Colon),
            ';' | '；' => Some(Tok::Semi),
            ',' | '，' => Some(Tok::Comma),
            '.' | '。' => Some(Tok::Dot),
            '!' | '！' => Some(Tok::Bang),
            '@' | '＠' => Some(Tok::At),
            '?' | '？' => Some(Tok::Question),
            '<' | '《' => Some(Tok::Lt),
            '>' | '》' => Some(Tok::Gt),
            '=' => Some(Tok::Eq),
            '+' => Some(Tok::Plus),
            '-' => Some(Tok::Minus),
            '*' => Some(Tok::Star),
            '/' => Some(Tok::Slash),
            '%' => Some(Tok::Percent),
            '&' => Some(Tok::Amp),
            '|' | '｜' => Some(Tok::Bar),
            '^' => Some(Tok::Caret),
            _ => None,
        };
        if let Some(tok) = one {
            self.bump();
            return Ok(Some(tok));
        }

        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<Tok> {
        Tokenizer::tokenize(src)
            .expect("tokenize should succeed")
            .into_iter()
            .map(|(_, t, _)| t)
            .collect()
    }

    #[test]
    fn unicode_xid_cjk_extension_identifiers_and_exact_spans() {
        // 𠮷 is U+20BB7 (CJK Unified Ideographs Extension B, 4 UTF-8 bytes)
        let src = "变量 𠮷野家 = 1";
        let toks = Tokenizer::tokenize(src).unwrap();
        assert_eq!(toks.len(), 4);
        assert_eq!(toks[0], (0, Tok::Var, "变量".len()));
        let ident_start = "变量 ".len();
        let ident_end = ident_start + "𠮷野家".len();
        assert_eq!(
            toks[1],
            (ident_start, Tok::Ident("𠮷野家".to_string()), ident_end)
        );
        assert_eq!(&src[toks[1].0..toks[1].2], "𠮷野家");
    }

    #[test]
    fn fullwidth_punctuation_normalizes_with_exact_original_spans() {
        let src = "函数 甲（数：整数）：整数【返回 数】";
        let toks = Tokenizer::tokenize(src).unwrap();
        let ks: Vec<Tok> = toks.iter().map(|(_, t, _)| t.clone()).collect();
        assert_eq!(
            ks,
            vec![
                Tok::Fn,
                Tok::Ident("甲".into()),
                Tok::LParen,
                Tok::Ident("数".into()),
                Tok::Colon,
                Tok::Ident("整数".into()),
                Tok::RParen,
                Tok::Colon,
                Tok::Ident("整数".into()),
                Tok::LBrace,
                Tok::Return,
                Tok::Ident("数".into()),
                Tok::RBrace,
            ]
        );
        // Check exact byte spans of fullwidth punctuation (each is 3 UTF-8 bytes)
        assert_eq!(&src[toks[2].0..toks[2].2], "（");
        assert_eq!(&src[toks[4].0..toks[4].2], "：");
        assert_eq!(&src[toks[9].0..toks[9].2], "【");
        assert_eq!(&src[toks[12].0..toks[12].2], "】");
    }

    #[test]
    fn else_if_splits_into_else_and_if_with_exact_spans() {
        let src = "否则如果";
        let toks = Tokenizer::tokenize(src).unwrap();
        assert_eq!(toks.len(), 2);
        assert_eq!(toks[0], (0, Tok::Else, 6));
        assert_eq!(toks[1], (6, Tok::If, 12));
        // Longer identifier containing `否则如果` stays a single Ident
        assert_eq!(kinds("否则如果值"), vec![Tok::Ident("否则如果值".into())]);
    }

    #[test]
    fn nested_string_interpolation_and_yen_and_escapes() {
        let src = r#""外${f("内${x}")}尾""#;
        assert_eq!(
            kinds(src),
            vec![
                Tok::InterpStart,
                Tok::InterpText("外".into()),
                Tok::InterpExprStart,
                Tok::Ident("f".into()),
                Tok::LParen,
                Tok::InterpStart,
                Tok::InterpText("内".into()),
                Tok::InterpExprStart,
                Tok::Ident("x".into()),
                Tok::InterpExprEnd,
                Tok::InterpEnd,
                Tok::RParen,
                Tok::InterpExprEnd,
                Tok::InterpText("尾".into()),
                Tok::InterpEnd,
            ]
        );

        // Chinese curved quotes + ￥{...} + ￥｛...｝ + ￥【...】
        let cn = "“值=￥{a}，另=￥｛b｝，末=￥【c】”";
        assert_eq!(
            kinds(cn),
            vec![
                Tok::InterpStart,
                Tok::InterpText("值=".into()),
                Tok::InterpExprStart,
                Tok::Ident("a".into()),
                Tok::InterpExprEnd,
                Tok::InterpText("，另=".into()),
                Tok::InterpExprStart,
                Tok::Ident("b".into()),
                Tok::InterpExprEnd,
                Tok::InterpText("，末=".into()),
                Tok::InterpExprStart,
                Tok::Ident("c".into()),
                Tok::InterpExprEnd,
                Tok::InterpEnd,
            ]
        );

        // Escaped \${x} and \￥{x} become plain StringLit
        assert_eq!(
            kinds(r#""字面\${x}和\￥{y}""#),
            vec![Tok::StringLit("字面${x}和￥{y}".into())]
        );
    }

    #[test]
    fn numbers_ranges_and_tuple_index_chain() {
        assert_eq!(
            kinds("0..5 0。。5 3。14 1e3 1.5e-3 2E+10 1_000e1_0 0xE3 0b1010_0101"),
            vec![
                Tok::IntLit("0".into()),
                Tok::DotDot,
                Tok::IntLit("5".into()),
                Tok::IntLit("0".into()),
                Tok::DotDot,
                Tok::IntLit("5".into()),
                Tok::FloatLit("3.14".into()),
                Tok::FloatLit("1e3".into()),
                Tok::FloatLit("1.5e-3".into()),
                Tok::FloatLit("2E+10".into()),
                Tok::FloatLit("1_000e1_0".into()),
                Tok::IntLit("0xE3".into()),
                Tok::IntLit("0b1010_0101".into()),
            ]
        );
        // Nested tuple index t.0.1
        assert_eq!(
            kinds("t.0.1"),
            vec![
                Tok::Ident("t".into()),
                Tok::Dot,
                Tok::FloatLit("0.1".into()),
            ]
        );
    }

    #[test]
    fn nested_block_comments_and_unclosed_errors() {
        assert_eq!(
            kinds("/* 外 /* 内 */ 外 */ 42"),
            vec![Tok::IntLit("42".into())]
        );
        let err = Tokenizer::tokenize("/* 未闭合 /* 内 */").unwrap_err();
        assert!(err.message.contains("未闭合的块注释"), "{err}");

        let empty_hole = Tokenizer::tokenize(r#""空${}""#).unwrap_err();
        assert!(empty_hole.message.contains("不能为空"), "{empty_hole}");

        let unclosed_hole = Tokenizer::tokenize(r#""未闭合${x + 1"#).unwrap_err();
        assert!(unclosed_hole.message.contains("未闭合"), "{unclosed_hole}");
    }

    #[test]
    fn colon_eq_is_no_longer_single_token() {
        assert_eq!(
            kinds("x := 1"),
            vec![
                Tok::Ident("x".into()),
                Tok::Colon,
                Tok::Eq,
                Tok::IntLit("1".into())
            ]
        );
    }

    #[test]
    fn bom_chars_raw_strings_and_fullwidth_operators() {
        let bom_src = "\u{feff}包 主程序";
        let toks = Tokenizer::tokenize(bom_src).unwrap();
        assert_eq!(toks[0], (3, Tok::Package, 6));

        // Adjacent interpolations, struct braces inside hole, char '}' inside hole, raw string inside hole
        let tricky = r#""${a}${b}" "${新建 点 { 横: 1 }.横}" "${f('}')}" "${`raw ${x}`}""#;
        let toks = Tokenizer::tokenize(tricky).unwrap();
        assert!(toks
            .iter()
            .any(|(_, t, _)| matches!(t, Tok::RawStringLit(s) if s == "raw ${x}")));
        assert!(toks.iter().any(|(_, t, _)| matches!(t, Tok::CharLit('}'))));

        // Chinese curved single quotes + fullwidth compound operators
        assert_eq!(
            kinds("‘A’ ‘\\n’ 《= 》= ！= =》 《- 《《 》》 ｜》 ？？ ？ ：： 。。 。。。 ＠"),
            vec![
                Tok::CharLit('A'),
                Tok::CharLit('\n'),
                Tok::Le,
                Tok::Ge,
                Tok::Ne,
                Tok::FatArrow,
                Tok::LeftArrow,
                Tok::Shl,
                Tok::Shr,
                Tok::Pipe,
                Tok::QuestionQuestion,
                Tok::Question,
                Tok::ColonColon,
                Tok::DotDot,
                Tok::DotDotDot,
                Tok::At,
            ]
        );

        // Escaped quote inside interpolation hole gives clear guidance
        let err = Tokenizer::tokenize(r#""${f(\"a\")}""#).unwrap_err();
        assert!(err.message.contains("不用转义"), "{err}");
    }
}
