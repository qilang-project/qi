//! 中文关键字表（诊断/工具用）。
//!
//! ⚠ **这张表不是语法事实源。** 真正的保留字是 `parser/grammar.lalrpop` 里的
//! 字面量终结符 —— 解析走 `Parser::parse_source`（LALRPOP 内建词法器），
//! 本表的分类结果只影响手写 lexer 的 TokenKind（报错提示、工具链）。
//! 唯一事实源是 `parser/reserved.rs`（它又与 grammar.lalrpop 的终结符双向对齐），
//! 本表必须是它的子集，由 `tests/关键字表一致性.rs` 强制。
//! 2026-09 的 2.0 放开了 整数 / 字符串 / 字节 / 空 / 指针 / 列表 / 结果 / 选项 /
//! 未来 / 浮点数 / 布尔 / 字符 / 模块 —— 它们只在类型位置特殊，现在是普通名字。
//! 往语法里加保留字前先想清楚 —— 每个保留字都从用户手里偷走一个标识符。

use crate::lexer::tokens::TokenKind;
use std::collections::HashMap;

/// Chinese keyword lookup table
pub struct KeywordTable {
    keywords: HashMap<String, TokenKind>,
}

impl KeywordTable {
    pub fn new() -> Self {
        let mut keywords = HashMap::new();

        // 控制流
        keywords.insert("如果".to_string(), TokenKind::If);
        keywords.insert("否则".to_string(), TokenKind::Else);
        keywords.insert("当".to_string(), TokenKind::While);
        keywords.insert("对于".to_string(), TokenKind::For);
        keywords.insert("在".to_string(), TokenKind::In);
        keywords.insert("返回".to_string(), TokenKind::Return);
        keywords.insert("跳出".to_string(), TokenKind::Break);
        keywords.insert("继续".to_string(), TokenKind::Continue);
        keywords.insert("匹配".to_string(), TokenKind::Match);

        // 声明
        keywords.insert("函数".to_string(), TokenKind::Function);
        keywords.insert("变量".to_string(), TokenKind::Variable);
        keywords.insert("常量".to_string(), TokenKind::Constant);
        keywords.insert("类型".to_string(), TokenKind::Type);
        keywords.insert("结构体".to_string(), TokenKind::Struct);
        keywords.insert("枚举".to_string(), TokenKind::Enum);
        keywords.insert("闭包".to_string(), TokenKind::Closure);
        keywords.insert("新建".to_string(), TokenKind::New);

        // 模块
        keywords.insert("包".to_string(), TokenKind::Package);
        keywords.insert("导入".to_string(), TokenKind::Import);
        keywords.insert("导出".to_string(), TokenKind::Export);
        keywords.insert("作为".to_string(), TokenKind::As);
        keywords.insert("公开".to_string(), TokenKind::Public);

        // 逻辑运算（词形统一为 且/或/非 + 符号 &&/||/!）
        keywords.insert("且".to_string(), TokenKind::And);
        keywords.insert("或".to_string(), TokenKind::Or);
        keywords.insert("非".to_string(), TokenKind::Not);

        // 字面量
        keywords.insert("真".to_string(), TokenKind::BoolLiteral(true));
        keywords.insert("假".to_string(), TokenKind::BoolLiteral(false));

        // 基础类型

        // 容器 / 泛型类型
        keywords.insert("数组".to_string(), TokenKind::Array);

        // 并发
        keywords.insert("启动".to_string(), TokenKind::Spawn);
        keywords.insert("通道".to_string(), TokenKind::Channel);
        keywords.insert("选择".to_string(), TokenKind::Select);
        keywords.insert("情况".to_string(), TokenKind::Case);
        keywords.insert("异步".to_string(), TokenKind::Async);
        keywords.insert("超时".to_string(), TokenKind::Timeout);

        // 错误处理
        keywords.insert("尝试".to_string(), TokenKind::Try);
        keywords.insert("捕获".to_string(), TokenKind::Catch);
        keywords.insert("抛出".to_string(), TokenKind::Throw);
        keywords.insert("最终".to_string(), TokenKind::Finally);

        // 其他
        keywords.insert("弱".to_string(), TokenKind::Weak);

        Self { keywords }
    }

    /// Check if a string is a keyword and return the corresponding token kind
    pub fn lookup(&self, text: &str) -> Option<TokenKind> {
        self.keywords.get(text).cloned()
    }

    /// Check if a string is a keyword
    pub fn is_keyword(&self, text: &str) -> bool {
        self.keywords.contains_key(text)
    }

    /// 全部关键字（给一致性测试与工具用）
    pub fn all_keywords(&self) -> Vec<String> {
        self.keywords.keys().cloned().collect()
    }
}

impl Default for KeywordTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Global keyword lookup table
pub static KEYWORDS: once_cell::sync::Lazy<KeywordTable> =
    once_cell::sync::Lazy::new(KeywordTable::new);
