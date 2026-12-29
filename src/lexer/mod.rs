//! 奇语统一词法层（`Tokenizer` + `Tok`）与兼容公共类型导出。
//!
//! - [`Tokenizer`] / [`Tok`] / [`SpannedTok`] / [`LexError`]：v3 单一事实源词法器，
//!   直供 LALRPOP Custom Lexer、`multilingual`、`asi` 及周边工具使用。
//! - [`Span`] / [`Token`] / [`TokenKind`] / [`keywords::KEYWORDS`]：稳定公共路径，
//!   供 `qi-lsp` 与诊断工具零破坏复用。

pub mod keywords;
pub mod tokenizer;
pub mod tokens;

pub use tokenizer::{LexError, SpannedTok, Tok, Tokenizer};
pub use tokens::{Span, Token, TokenKind};
