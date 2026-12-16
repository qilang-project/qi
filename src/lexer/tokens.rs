//! Token definitions for Qi language

/// Source code span
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }
}

/// Token kinds for Qi language
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    // Chinese Keywords (multi-character)
    If,       // if
    Else,     // else
    Loop,     // loop
    While,    // while
    For,      // for
    Function, // function
    Return,   // return
    Variable, // variable
    Constant, // constant
    String,   // string
    Bool,     // boolean
    Type,     // type
    Struct,   // struct
    Enum,     // enum
    Array,    // array
    Method,   // method
    SelfKw,   // self

    // Single-character tokens
    Assign,    // =
    Add,       // +
    Sub,       // -
    Mul,       // *
    Div,       // /
    Mod,       // %
    Ampersand, // &
    Bang,      // ! (logical not)

    // Compound assignment operators
    AddAssign, // +=
    SubAssign, // -=
    MulAssign, // *=
    DivAssign, // /=
    ModAssign, // %=

    Eq,          // ==
    Ne,          // !=
    Gt,          // >
    Lt,          // <
    Ge,          // >=
    Le,          // <=
    Semicolon,   // ;
    Comma,       // ,
    LParen,      // (
    RParen,      // )
    LBrace,      // {
    RBrace,      // }
    LBracket,    // [
    RBracket,    // ]
    Colon,       // :
    DoubleColon, // ::
    Arrow,       // ->
    Dot,         // .

    // Chinese punctuation tokens
    CnLParen,    // （
    CnRParen,    // ）
    CnLBrace,    // 【
    CnRBrace,    // 】
    CnComma,     // ，
    CnSemicolon, // ；

    // Additional keywords for grammar
    Import,  // import
    Export,  // export
    As,      // as
    In,      // in
    Char,    // char
    Void,    // null/void
    Param,   // parameter
    And,     // and
    Or,      // or
    BitOr,   // | (位或 / 闭包竖线；|| 为逻辑或)
    BitXor,  // ^ (位异或)
    Package, // package
    Module,  // module
    Public,  // public
    Private, // private

    // Concurrency keywords - 并发关键字
    Spawn,      // go/spawn
    Coroutine,  // coroutine/goroutine
    Channel,    // channel
    Select,     // select
    Case,       // case (for select statements)
    Concurrent, // concurrent/parallel
    Future,     // future (async type)

    // Synchronization keywords - 同步关键字
    WaitGroup, // waitgroup
    Mutex,     // mutex
    RwLock,    // rwmutex
    CondVar,   // condvar
    Once,      // once

    // Timeout and error handling keywords - 超时和错误处理关键字
    Try,     // try
    Catch,   // catch
    Throw,   // throw
    Finally, // finally
    Retry,   // retry
    Timeout, // timeout

    // Additional keywords for new features
    Closure,    // closure/lambda
    Weak,       // weak (弱捕获：闭包 [弱 x] — 打破 ARC 引用环)
    Match,      // match
    Inline,     // inline
    Union,      // union
    Async,      // async (function prefix: 异步 函数 X(...))
    AsyncBlock, // async block expression: 异步块 { ... } — 跟 异步 函数 区分以避 LALR 冲突

    // Boolean literal constants
    True,  // true
    False, // false

    // Identifiers and literals
    Identifier,          // Variable/function names (stored in text field)
    StringLiteral,       // String literals (stored in text field)
    FormatStringLiteral, // Format string literals f"..." with interpolation
    IntLiteral(i64),     // Integer literals
    FloatLiteral,        // Float literals (stored in text field)
    BoolLiteral(bool),   // Boolean literals
    CharLiteral(char),   // Character literals

    // Additional keywords
    Not,        // not
    Break,      // break
    Continue,   // continue
    Input,      // input
    Length,     // length
    Print,      // print
    CustomType, // custom type declaration keyword
    Deref,      // dereference
    AddrOfKw,   // address-of keyword
    New,        // new (struct instantiation)

    // Type keywords
    TypeKw(crate::parser::ast::BasicType),

    // Special
    Eof,
    Error, // Lexical error (stored in text field)
}

/// Token with source location information
#[derive(Debug, Clone)]
pub struct Token {
    pub kind: TokenKind,
    pub text: String,
    pub span: Span,
    pub line: usize,
    pub column: usize,
}

impl Token {
    pub fn new(kind: TokenKind, text: String, span: Span, line: usize, column: usize) -> Self {
        Self {
            kind,
            text,
            span,
            line,
            column,
        }
    }
}

// Basic Display implementation for debugging
impl std::fmt::Display for TokenKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TokenKind::IntLiteral(n) => write!(f, "{}", n),
            TokenKind::BoolLiteral(b) => write!(f, "{}", b),
            TokenKind::CharLiteral(c) => write!(f, "'{}'", c),
            TokenKind::TypeKw(bt) => write!(f, "{:?}", bt),
            _ => write!(f, "{:?}", self),
        }
    }
}
