//! Parsing error handling for Qi language
//! 解析器错误处理和恢复机制

use crate::lexer::{Span, Token, TokenKind};
use crate::parser::ast::BasicType;
use crate::utils::diagnostics::{DiagnosticLevel, DiagnosticManager};

/// Parsing errors
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    /// Unexpected token
    #[error("意外的标记: {0:?} 在第 {1} 行第 {2} 列")]
    UnexpectedToken(crate::lexer::TokenKind, usize, usize),

    /// Expected token
    #[error("期望标记 {0:?} 但找到 {1:?} 在第 {2} 行第 {3} 列")]
    ExpectedToken(
        crate::lexer::TokenKind,
        crate::lexer::TokenKind,
        usize,
        usize,
    ),

    /// Invalid syntax
    #[error("语法错误: {0} 在第 {1} 行第 {2} 列")]
    InvalidSyntax(String, usize, usize),

    /// Unterminated expression
    #[error("未终止的表达式在第 {0} 行第 {1} 列")]
    UnterminatedExpression(usize, usize),

    /// Invalid function declaration
    #[error("无效的函数声明在第 {0} 行第 {1} 列")]
    InvalidFunctionDeclaration(usize, usize),

    /// Invalid variable declaration
    #[error("无效的变量声明在第 {0} 行第 {1} 列")]
    InvalidVariableDeclaration(usize, usize),

    /// Unexpected end of input
    #[error("意外的输入结束")]
    UnexpectedEof,

    /// Generic parsing error（消息本身已是完整的「语法错误：…」描述，不再重复前缀）
    #[error("{0}")]
    General(String),

    /// Parse failed
    #[error("解析失败")]
    ParseFailed,
}

impl ParseError {
    pub fn with_span(mut self, span: Span, source: &str) -> Self {
        // Calculate line and column from span
        let (line, column) = self.calculate_position(span.start, source);
        match self {
            ParseError::UnexpectedToken(_, ref mut l, ref mut c) => {
                *l = line;
                *c = column;
            }
            ParseError::ExpectedToken(_, _, ref mut l, ref mut c) => {
                *l = line;
                *c = column;
            }
            ParseError::InvalidSyntax(_, ref mut l, ref mut c) => {
                *l = line;
                *c = column;
            }
            ParseError::UnterminatedExpression(ref mut l, ref mut c) => {
                *l = line;
                *c = column;
            }
            ParseError::InvalidFunctionDeclaration(ref mut l, ref mut c) => {
                *l = line;
                *c = column;
            }
            ParseError::InvalidVariableDeclaration(ref mut l, ref mut c) => {
                *l = line;
                *c = column;
            }
            _ => {}
        }
        self
    }

    fn calculate_position(&self, offset: usize, source: &str) -> (usize, usize) {
        let mut line = 1;
        let mut column = 1;

        for (i, c) in source.chars().enumerate() {
            if i == offset {
                break;
            }
            if c == '\n' {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
        }

        (line, column)
    }
}

// ===== Enhanced Error Recovery | 增强错误恢复 =====

/// Parser error recovery strategies
/// 解析器错误恢复策略
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryStrategy {
    /// Skip to next semicolon
    /// 跳到下一个分号
    SkipToSemicolon,
    /// Skip to next line
    /// 跳到下一行
    SkipToNextLine,
    /// Skip to next token kind (removed since TokenKind is now Copy)
    /// 跳到下一个特定类型的token (已移除，因为TokenKind现在是Copy类型)
    SkipToNextToken,
    /// Skip to matching bracket
    /// 跳到匹配的括号
    SkipToMatchingBracket,
    /// Skip to next statement
    /// 跳到下一个语句
    SkipToNextStatement,
    /// Panic mode - skip until synchronization point
    /// 恐慌模式 - 跳过直到同步点
    PanicMode,
}

/// Parser error context information
/// 解析器错误上下文信息
#[derive(Debug, Clone)]
pub struct ErrorContext {
    /// Expected token kinds
    /// 期望的token类型
    pub expected: Vec<TokenKind>,
    /// Actual token received
    /// 实际收到的token
    pub actual: Token,
    /// Current parsing rule/function
    /// 当前解析规则/函数
    pub rule: String,
    /// Additional context information
    /// 额外的上下文信息
    pub context: String,
}

/// Enhanced parser error with recovery
/// 带恢复功能的增强解析器错误
#[derive(Debug, Clone)]
pub struct ParserError {
    /// Error code
    /// 错误代码
    pub code: String,
    /// Error message
    /// 错误消息
    pub message: String,
    /// English error message
    /// 英文错误消息
    pub english_message: String,
    /// Error context
    /// 错误上下文
    pub context: ErrorContext,
    /// Suggested recovery strategy
    /// 建议的恢复策略
    pub recovery_strategy: RecoveryStrategy,
    /// Suggestion for fixing the error
    /// 修复错误的建议
    pub suggestion: String,
}

/// Parser error recovery manager
/// 解析器错误恢复管理器
pub struct ParserErrorRecovery {
    diagnostics: DiagnosticManager,
    recovery_points: Vec<usize>,
    bracket_stack: Vec<TokenKind>,
    current_line: usize,
    current_column: usize,
}

impl ParserErrorRecovery {
    /// Create a new parser error recovery manager
    /// 创建新的解析器错误恢复管理器
    pub fn new() -> Self {
        Self {
            diagnostics: DiagnosticManager::new(),
            recovery_points: Vec::new(),
            bracket_stack: Vec::new(),
            current_line: 1,
            current_column: 1,
        }
    }

    /// Get a reference to the diagnostics manager
    /// 获取诊断管理器的引用
    pub fn diagnostics(&self) -> &DiagnosticManager {
        &self.diagnostics
    }

    /// Consume the recovery manager and return diagnostics
    /// 消费恢复管理器并返回诊断信息
    pub fn into_diagnostics(self) -> DiagnosticManager {
        self.diagnostics
    }

    /// Update current position
    /// 更新当前位置
    pub fn update_position(&mut self, line: usize, column: usize) {
        self.current_line = line;
        self.current_column = column;
    }

    /// Add a recovery point
    /// 添加恢复点
    pub fn add_recovery_point(&mut self, position: usize) {
        self.recovery_points.push(position);
    }

    /// Remove the last recovery point
    /// 移除最后一个恢复点
    pub fn pop_recovery_point(&mut self) -> Option<usize> {
        self.recovery_points.pop()
    }

    /// Get the nearest recovery point
    /// 获取最近的恢复点
    pub fn get_nearest_recovery_point(&self, current_position: usize) -> Option<usize> {
        self.recovery_points
            .iter()
            .filter(|&&pos| pos >= current_position)
            .copied()
            .min()
    }

    /// Push opening bracket onto stack
    /// 将开括号推入栈中
    pub fn push_open_bracket(&mut self, bracket: TokenKind) {
        match bracket {
            TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => {
                self.bracket_stack.push(bracket);
            }
            _ => {}
        }
    }

    /// Pop closing bracket from stack
    /// 从栈中弹出闭括号
    pub fn pop_closing_bracket(&mut self, bracket: TokenKind) -> bool {
        match bracket {
            TokenKind::RParen => {
                matches!(self.bracket_stack.pop(), Some(TokenKind::LParen))
            }
            TokenKind::RBracket => {
                matches!(self.bracket_stack.pop(), Some(TokenKind::LBracket))
            }
            TokenKind::RBrace => {
                matches!(self.bracket_stack.pop(), Some(TokenKind::LBrace))
            }
            _ => false,
        }
    }

    /// Get the expected closing bracket for the top of the stack
    /// 获取栈顶期望的闭括号
    pub fn get_expected_closing_bracket(&self) -> Option<TokenKind> {
        match self.bracket_stack.last()? {
            TokenKind::LParen => Some(TokenKind::RParen),
            TokenKind::LBracket => Some(TokenKind::RBracket),
            TokenKind::LBrace => Some(TokenKind::RBrace),
            _ => None,
        }
    }

    /// Report a syntax error with enhanced information
    /// 报告带有增强信息的语法错误
    pub fn report_syntax_error(&mut self, context: ErrorContext) -> ParserError {
        let (code, message, english_message, suggestion) = self.generate_error_details(&context);

        let span = context.actual.span;
        let recovery_strategy = self.determine_recovery_strategy(&context);

        // Add diagnostic
        self.diagnostics.add_diagnostic({
            use crate::utils::diagnostics::Diagnostic;

            Diagnostic {
                level: DiagnosticLevel::Error,
                code: code.clone(),
                message: message.clone(),
                english_message: english_message.clone(),
                file_path: None,
                span: Some(span),
                suggestion: Some(suggestion.clone()),
                related_code: Some(context.actual.text.clone()),
            }
        });

        ParserError {
            code,
            message,
            english_message,
            context,
            recovery_strategy,
            suggestion,
        }
    }

    /// Generate error details based on context
    /// 根据上下文生成错误详情
    fn generate_error_details(&self, context: &ErrorContext) -> (String, String, String, String) {
        let expected_str = if context.expected.is_empty() {
            "未知".to_string()
        } else {
            context
                .expected
                .iter()
                .map(|k| format!("'{}'", self.token_kind_to_string(k)))
                .collect::<Vec<_>>()
                .join(" 或 ")
        };

        let actual_str = format!("'{}'", self.token_kind_to_string(&context.actual.kind));

        let (code, message, english_message, suggestion) = match context.context.as_str() {
            "function_declaration" => (
                "E008".to_string(),
                format!(
                    "函数声明语法错误: 期望 {}, 找到 {}",
                    expected_str, actual_str
                ),
                format!(
                    "Function declaration syntax error: expected {}, found {}",
                    expected_str, actual_str
                ),
                "检查函数声明语法是否正确: 函数名后面应该跟着括号和参数列表".to_string(),
            ),
            "variable_declaration" => (
                "E009".to_string(),
                format!(
                    "变量声明语法错误: 期望 {}, 找到 {}",
                    expected_str, actual_str
                ),
                format!(
                    "Variable declaration syntax error: expected {}, found {}",
                    expected_str, actual_str
                ),
                "检查变量声明语法: 变量名后面应该跟冒号和类型，或者直接赋值".to_string(),
            ),
            "expression" => (
                "E010".to_string(),
                format!("表达式语法错误: 期望 {}, 找到 {}", expected_str, actual_str),
                format!(
                    "Expression syntax error: expected {}, found {}",
                    expected_str, actual_str
                ),
                "检查表达式语法是否正确，确保操作符和操作数匹配".to_string(),
            ),
            "statement" => (
                "E011".to_string(),
                format!("语句语法错误: 期望 {}, 找到 {}", expected_str, actual_str),
                format!(
                    "Statement syntax error: expected {}, found {}",
                    expected_str, actual_str
                ),
                "检查语句语法是否正确，语句通常以分号或右大括号结束".to_string(),
            ),
            "type_annotation" => (
                "E012".to_string(),
                format!(
                    "类型注解语法错误: 期望 {}, 找到 {}",
                    expected_str, actual_str
                ),
                format!(
                    "Type annotation syntax error: expected {}, found {}",
                    expected_str, actual_str
                ),
                "检查类型注解语法，确保类型名称正确".to_string(),
            ),
            "function_call" => (
                "E013".to_string(),
                format!(
                    "函数调用语法错误: 期望 {}, 找到 {}",
                    expected_str, actual_str
                ),
                format!(
                    "Function call syntax error: expected {}, found {}",
                    expected_str, actual_str
                ),
                "检查函数调用语法: 函数名后面应该跟着括号和参数列表".to_string(),
            ),
            "block_statement" => (
                "E014".to_string(),
                format!("块语句语法错误: 期望 {}, 找到 {}", expected_str, actual_str),
                format!(
                    "Block statement syntax error: expected {}, found {}",
                    expected_str, actual_str
                ),
                "检查块语句语法: 确保左大括号和右大括号匹配".to_string(),
            ),
            "if_statement" => (
                "E015".to_string(),
                format!(
                    "如果语句语法错误: 期望 {}, 找到 {}",
                    expected_str, actual_str
                ),
                format!(
                    "If statement syntax error: expected {}, found {}",
                    expected_str, actual_str
                ),
                "检查如果语句语法: 如果 条件 { 语句体 }".to_string(),
            ),
            "while_loop" => (
                "E016".to_string(),
                format!(
                    "只要循环语法错误: 期望 {}, 找到 {}",
                    expected_str, actual_str
                ),
                format!(
                    "While loop syntax error: expected {}, found {}",
                    expected_str, actual_str
                ),
                "检查只要循环语法: 只要 条件 { 循环体 }".to_string(),
            ),
            "for_loop" => (
                "E017".to_string(),
                format!(
                    "遍历循环语法错误: 期望 {}, 找到 {}",
                    expected_str, actual_str
                ),
                format!(
                    "For loop syntax error: expected {}, found {}",
                    expected_str, actual_str
                ),
                "检查遍历循环语法: 遍历 目标 取 变量 { 循环体 }".to_string(),
            ),
            _ => (
                "E018".to_string(),
                format!("语法错误: 期望 {}, 找到 {}", expected_str, actual_str),
                format!(
                    "Syntax error: expected {}, found {}",
                    expected_str, actual_str
                ),
                "检查语法是否正确，参考Qi语言语法规范".to_string(),
            ),
        };

        (code, message, english_message, suggestion)
    }

    /// Determine the best recovery strategy for the given error context
    /// 确定给定错误上下文的最佳恢复策略
    fn determine_recovery_strategy(&self, context: &ErrorContext) -> RecoveryStrategy {
        match context.context.as_str() {
            "function_declaration" | "variable_declaration" | "statement" => {
                RecoveryStrategy::SkipToSemicolon
            }
            "expression" => {
                if context.actual.kind == TokenKind::Semicolon {
                    RecoveryStrategy::SkipToNextStatement
                } else {
                    RecoveryStrategy::SkipToNextLine
                }
            }
            "block_statement" => RecoveryStrategy::SkipToMatchingBracket,
            "function_call" => RecoveryStrategy::SkipToNextToken,
            _ => {
                // Default strategy: skip to next semicolon or line end
                if context.actual.kind == TokenKind::Semicolon {
                    RecoveryStrategy::SkipToNextStatement
                } else {
                    RecoveryStrategy::SkipToSemicolon
                }
            }
        }
    }

    /// Convert token kind to string representation
    /// 将token类型转换为字符串表示
    fn token_kind_to_string(&self, kind: &TokenKind) -> String {
        match kind {
            TokenKind::Identifier => "标识符".to_string(),
            TokenKind::IntLiteral(_) => "整数".to_string(),
            TokenKind::FloatLiteral => "浮点数".to_string(),
            TokenKind::StringLiteral => "字符串".to_string(),
            TokenKind::CharLiteral(_) => "字符".to_string(),
            TokenKind::BoolLiteral(_) => "布尔值".to_string(),
            TokenKind::LParen => "(".to_string(),
            TokenKind::RParen => ")".to_string(),
            TokenKind::CnLParen => "（".to_string(),
            TokenKind::CnRParen => "）".to_string(),
            TokenKind::LBracket => "[".to_string(),
            TokenKind::RBracket => "]".to_string(),
            TokenKind::LBrace => "{".to_string(),
            TokenKind::RBrace => "}".to_string(),
            TokenKind::CnLBrace => "【".to_string(),
            TokenKind::CnRBrace => "】".to_string(),
            TokenKind::Semicolon => ";".to_string(),
            TokenKind::CnSemicolon => "；".to_string(),
            TokenKind::Comma => ",".to_string(),
            TokenKind::CnComma => "，".to_string(),
            TokenKind::Colon => ":".to_string(),
            TokenKind::DoubleColon => "::".to_string(),
            TokenKind::Dot => ".".to_string(),
            TokenKind::Add => "+".to_string(),
            TokenKind::Sub => "-".to_string(),
            TokenKind::Mul => "*".to_string(),
            TokenKind::Div => "/".to_string(),
            TokenKind::Mod => "%".to_string(),
            TokenKind::Ampersand => "&".to_string(),
            TokenKind::Assign => "=".to_string(),
            TokenKind::AddAssign => "+=".to_string(),
            TokenKind::SubAssign => "-=".to_string(),
            TokenKind::MulAssign => "*=".to_string(),
            TokenKind::DivAssign => "/=".to_string(),
            TokenKind::ModAssign => "%=".to_string(),
            TokenKind::Eq => "==".to_string(),
            TokenKind::Ne => "!=".to_string(),
            TokenKind::Lt => "<".to_string(),
            TokenKind::Le => "<=".to_string(),
            TokenKind::Gt => ">".to_string(),
            TokenKind::Ge => ">=".to_string(),
            TokenKind::And => "&&".to_string(),
            TokenKind::Or => "||".to_string(),
            TokenKind::BitOr => "|".to_string(),
            TokenKind::BitXor => "^".to_string(),
            TokenKind::Not => "!".to_string(),
            TokenKind::Bang => "!".to_string(),
            TokenKind::Arrow => "->".to_string(),
            TokenKind::Function => "函数".to_string(),
            TokenKind::Variable => "变量".to_string(),
            TokenKind::Constant => "常量".to_string(),
            TokenKind::Return => "返回".to_string(),
            TokenKind::If => "如果".to_string(),
            TokenKind::Else => "否则".to_string(),
            TokenKind::While => "只要".to_string(),
            TokenKind::For => "遍历".to_string(),
            TokenKind::Break => "跳出".to_string(),
            TokenKind::Continue => "继续".to_string(),
            TokenKind::Deref => "解引用".to_string(),
            TokenKind::AddrOfKw => "取地址".to_string(),
            TokenKind::True => "真".to_string(),
            TokenKind::False => "假".to_string(),
            TokenKind::Void => "空".to_string(),
            TokenKind::Input => "输入".to_string(),
            TokenKind::Length => "长度".to_string(),
            TokenKind::Print => "打印".to_string(),
            TokenKind::Type => "类型".to_string(),
            TokenKind::Struct => "结构体".to_string(),
            TokenKind::String => "字符串".to_string(),
            TokenKind::Bool => "布尔".to_string(),
            TokenKind::Eof => "文件结束".to_string(),

            // Type keywords
            TokenKind::TypeKw(basic_type) => match basic_type {
                BasicType::Int => "整数".to_string(),
                BasicType::Long => "长整数".to_string(),
                BasicType::Short => "短整数".to_string(),
                BasicType::Byte => "字节".to_string(),
                BasicType::Float => "浮点数".to_string(),
                BasicType::Bool => "布尔".to_string(),
                BasicType::Char => "字符".to_string(),
                BasicType::String => "字符串".to_string(),
                BasicType::Void => "空".to_string(),
                BasicType::Array => "数组".to_string(),
                BasicType::Dict => "字典".to_string(),
                BasicType::List => "列表".to_string(),
                BasicType::Set => "集合".to_string(),
                BasicType::Pointer => "指针".to_string(),
                BasicType::Ref => "引用".to_string(),
                BasicType::MutRef => "可变引用".to_string(),
            },
            // Additional keywords that were missing
            TokenKind::Loop => "循环".to_string(),
            TokenKind::Enum => "枚举".to_string(),
            TokenKind::Array => "数组".to_string(),
            TokenKind::Method => "方法".to_string(),
            TokenKind::SelfKw => "自身".to_string(),
            TokenKind::Import => "导入".to_string(),
            TokenKind::Export => "导出".to_string(),
            TokenKind::As => "作为".to_string(),
            TokenKind::In => "在".to_string(),
            TokenKind::Char => "字符".to_string(),
            TokenKind::Param => "参数".to_string(),
            TokenKind::Package => "包".to_string(),
            TokenKind::Module => "模块".to_string(),
            TokenKind::Public => "公开".to_string(),
            TokenKind::Private => "私有".to_string(),
            TokenKind::Error => "错误".to_string(),
            TokenKind::CustomType => "自定义类型".to_string(),
            TokenKind::Spawn => "启动".to_string(),
            TokenKind::Coroutine => "协程".to_string(),
            TokenKind::Channel => "通道".to_string(),
            TokenKind::Select => "选择".to_string(),
            TokenKind::Case => "情况".to_string(),
            TokenKind::Concurrent => "并发".to_string(),
            TokenKind::Future => "未来".to_string(),

            // Synchronization keywords
            TokenKind::WaitGroup => "等待组".to_string(),
            TokenKind::Mutex => "互斥锁".to_string(),
            TokenKind::RwLock => "读写锁".to_string(),
            TokenKind::CondVar => "条件变量".to_string(),
            TokenKind::Once => "仅一次".to_string(),

            // Timeout and error handling keywords
            TokenKind::Try => "尝试".to_string(),
            TokenKind::Catch => "捕获".to_string(),
            TokenKind::Throw => "抛出".to_string(),
            TokenKind::Finally => "最终".to_string(),
            TokenKind::Retry => "重试".to_string(),
            TokenKind::Timeout => "超时".to_string(),

            // New language feature keywords
            TokenKind::Closure => "闭包".to_string(),
            TokenKind::Weak => "弱".to_string(),
            TokenKind::Match => "匹配".to_string(),
            TokenKind::Inline => "内联".to_string(),
            TokenKind::Union => "联合体".to_string(),
            TokenKind::Async => "异步".to_string(),
            TokenKind::AsyncBlock => "异步块".to_string(),

            // Struct instantiation
            TokenKind::New => "新建".to_string(),

            // Format string literal
            TokenKind::FormatStringLiteral => "格式字符串".to_string(),
        }
    }

    /// Attempt to recover from an error using the specified strategy
    /// 尝试使用指定策略从错误中恢复
    pub fn recover_from_error(
        &self,
        tokens: &[Token],
        current_position: usize,
        strategy: RecoveryStrategy,
    ) -> usize {
        match strategy {
            RecoveryStrategy::SkipToSemicolon => {
                self.skip_to_token(tokens, current_position, &[TokenKind::Semicolon])
            }
            RecoveryStrategy::SkipToNextLine => self.skip_to_next_line(tokens, current_position),
            RecoveryStrategy::SkipToNextToken => self.skip_to_next_token(tokens, current_position),
            RecoveryStrategy::SkipToMatchingBracket => {
                self.skip_to_matching_bracket(tokens, current_position)
            }
            RecoveryStrategy::SkipToNextStatement => {
                self.skip_to_next_statement(tokens, current_position)
            }
            RecoveryStrategy::PanicMode => self.panic_mode_recovery(tokens, current_position),
        }
    }

    /// Skip tokens until finding one of the target kinds
    /// 跳过token直到找到目标类型之一
    fn skip_to_token(
        &self,
        tokens: &[Token],
        start_pos: usize,
        target_kinds: &[TokenKind],
    ) -> usize {
        for (i, token) in tokens.iter().enumerate().skip(start_pos).take(50) {
            // Limit lookahead to prevent infinite loops
            if target_kinds.contains(&token.kind) {
                return i + 1; // Return position after the found token
            }
        }
        tokens.len().min(start_pos + 50)
    }

    /// Skip to the next token (simple one-token skip)
    /// 跳到下一个token（简单的单token跳过）
    fn skip_to_next_token(&self, tokens: &[Token], start_pos: usize) -> usize {
        if start_pos < tokens.len() {
            start_pos + 1
        } else {
            start_pos
        }
    }

    /// Skip to the next line (look for newline in source)
    /// 跳到下一行（在源代码中查找换行符）
    fn skip_to_next_line(&self, tokens: &[Token], start_pos: usize) -> usize {
        for (i, token) in tokens.iter().enumerate().skip(start_pos).take(50) {
            if token.line > self.current_line {
                return i;
            }
        }
        tokens.len().min(start_pos + 50)
    }

    /// Skip to matching bracket
    /// 跳到匹配的括号
    fn skip_to_matching_bracket(&self, tokens: &[Token], start_pos: usize) -> usize {
        if let Some(expected_closing) = self.get_expected_closing_bracket() {
            let mut depth = 1;

            for (i, token) in tokens.iter().enumerate().skip(start_pos).take(100) {
                match token.kind {
                    TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => {
                        depth += 1;
                    }
                    TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                        depth -= 1;
                        if depth == 0 && token.kind == expected_closing {
                            return i + 1;
                        }
                    }
                    _ => {}
                }
            }
        }
        tokens.len().min(start_pos + 50)
    }

    /// Skip to next statement (semicolon or right brace)
    /// 跳到下一个语句（分号或右大括号）
    fn skip_to_next_statement(&self, tokens: &[Token], start_pos: usize) -> usize {
        for (i, token) in tokens.iter().enumerate().skip(start_pos).take(50) {
            match token.kind {
                TokenKind::Semicolon | TokenKind::RBrace => {
                    return i + 1;
                }
                _ => {}
            }
        }
        tokens.len().min(start_pos + 50)
    }

    /// Panic mode recovery - skip to next recovery point or significant token
    /// 恢复模式 - 跳到下一个恢复点或重要token
    fn panic_mode_recovery(&self, tokens: &[Token], start_pos: usize) -> usize {
        // Try to find the nearest recovery point first
        if let Some(recovery_point) = self.get_nearest_recovery_point(start_pos) {
            return recovery_point;
        }

        // If no recovery point, skip to next significant token
        for (i, token) in tokens.iter().enumerate().skip(start_pos).take(100) {
            match token.kind {
                TokenKind::Function
                | TokenKind::Variable
                | TokenKind::Constant
                | TokenKind::If
                | TokenKind::While
                | TokenKind::For
                | TokenKind::RBrace
                | TokenKind::Eof => {
                    return i;
                }
                _ => {}
            }
        }
        tokens.len().min(start_pos + 100)
    }

    /// Get error summary statistics
    /// 获取错误摘要统计
    pub fn get_error_summary(&self) -> (usize, usize) {
        (
            self.diagnostics.error_count(),
            self.diagnostics.warning_count(),
        )
    }

    /// Check if any critical errors occurred
    /// 检查是否发生了关键错误
    pub fn has_critical_errors(&self) -> bool {
        self.diagnostics.error_count() > 0
    }

    /// Format all diagnostics as Chinese messages
    /// 将所有诊断信息格式化为中文消息
    pub fn format_diagnostics(&self) -> String {
        self.diagnostics.format_chinese_messages()
    }
}

impl Default for ParserErrorRecovery {
    fn default() -> Self {
        Self::new()
    }
}
