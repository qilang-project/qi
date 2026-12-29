//! Semantic analysis for Qi Language Server diagnostics
//!
//! This module provides semantic analysis capabilities including:
//! - Type checking
//! - Unused variable detection
//! - Function call validation
//! - Import analysis
//! - Scope analysis

use crate::document::DocumentManager;
use lsp_types::{Diagnostic, DiagnosticSeverity, NumberOrString, Position, Range};
use qi_compiler::parser::AstNode;
use std::collections::HashMap;

/// Perform semantic analysis on an AST and generate diagnostics
pub fn analyze_semantics(
    uri: &str,
    ast: &qi_compiler::parser::Program,
    diagnostics: &mut Vec<Diagnostic>,
    document_manager: &DocumentManager,
) {
    let mut analyzer = SemanticAnalyzer::new(uri, document_manager);
    analyzer.analyze_program(ast);
    diagnostics.extend(analyzer.diagnostics);
}

/// Semantic analyzer that walks the AST and checks for semantic issues
struct SemanticAnalyzer<'a> {
    /// File URI for error reporting
    uri: &'a str,
    /// Document manager for position conversion
    document_manager: &'a DocumentManager,
    /// Collected diagnostics
    diagnostics: Vec<Diagnostic>,
    /// Symbol table for scope tracking
    symbol_table: HashMap<String, SymbolInfo>,
    /// Current scope depth
    scope_depth: usize,
    /// Function stack for context
    function_stack: Vec<String>,
    /// Used variables tracking
    used_variables: HashMap<String, Vec<Position>>,
    /// Declared variables tracking
    declared_variables: HashMap<String, Vec<SymbolInfo>>,
    /// Current file being analyzed
    current_file: String,
}

/// Information about a symbol
#[derive(Debug, Clone)]
struct SymbolInfo {
    name: String,
    symbol_type: SymbolType,
    span: qi_compiler::lexer::Span,
    scope_depth: usize,
    is_used: bool,
}

/// Types of symbols
#[derive(Debug, Clone)]
enum SymbolType {
    Variable {
        is_mutable: bool,
        var_type: Option<String>,
    },
    Function {
        parameters: Vec<String>,
        return_type: Option<String>,
    },
    Struct {
        fields: Vec<String>,
    },
    Enum {
        variants: Vec<String>,
    },
    Parameter,
    Type,
}

impl<'a> SemanticAnalyzer<'a> {
    /// Create a new semantic analyzer
    fn new(uri: &'a str, document_manager: &'a DocumentManager) -> Self {
        let mut analyzer = Self {
            uri,
            document_manager,
            diagnostics: Vec::new(),
            symbol_table: HashMap::new(),
            scope_depth: 0,
            function_stack: Vec::new(),
            used_variables: HashMap::new(),
            declared_variables: HashMap::new(),
            current_file: uri.to_string(),
        };

        // 初始化内置函数和类型
        analyzer.initialize_builtins();
        analyzer
    }

    /// Initialize built-in functions and types
    fn initialize_builtins(&mut self) {
        use qi_compiler::lexer::Span;

        // 创建一个假的 span 用于内置函数
        let dummy_span = Span { start: 0, end: 0 };

        // 输入输出函数
        let builtin_functions = vec![
            ("打印", "void", "打印内容到控制台"),
            ("打印行", "void", "打印内容到控制台并换行"),
            ("读取", "string", "从标准输入读取一行"),
            ("读取整数", "int", "从标准输入读取整数"),
            ("读取浮点数", "float", "从标准输入读取浮点数"),
        ];

        for (name, return_type, _description) in builtin_functions {
            self.symbol_table.insert(
                name.to_string(),
                SymbolInfo {
                    name: name.to_string(),
                    symbol_type: SymbolType::Function {
                        parameters: vec![],
                        return_type: Some(return_type.to_string()),
                    },
                    span: dummy_span,
                    scope_depth: 0,
                    is_used: false,
                },
            );
        }

        // 内置类型
        let builtin_types = vec![
            "整数",
            "长整数",
            "短整数",
            "字节",
            "浮点数",
            "双精度",
            "布尔",
            "字符",
            "字符串",
            "空",
            "数组",
            "字典",
            "列表",
            "集合",
            "指针",
            "引用",
        ];

        for type_name in builtin_types {
            self.symbol_table.insert(
                type_name.to_string(),
                SymbolInfo {
                    name: type_name.to_string(),
                    symbol_type: SymbolType::Type,
                    span: dummy_span,
                    scope_depth: 0,
                    is_used: false,
                },
            );
        }

        // 数学函数
        let math_functions = vec![
            ("绝对值", "int", "计算绝对值"),
            ("最大值", "int", "返回最大值"),
            ("最小值", "int", "返回最小值"),
            ("平方根", "float", "计算平方根"),
            ("幂", "float", "计算幂运算"),
            ("取整", "int", "向下取整"),
            ("四舍五入", "int", "四舍五入"),
        ];

        for (name, return_type, _description) in math_functions {
            self.symbol_table.insert(
                name.to_string(),
                SymbolInfo {
                    name: name.to_string(),
                    symbol_type: SymbolType::Function {
                        parameters: vec![],
                        return_type: Some(return_type.to_string()),
                    },
                    span: dummy_span,
                    scope_depth: 0,
                    is_used: false,
                },
            );
        }

        // 集合函数
        let collection_functions = vec![
            ("长度", "int", "获取集合长度"),
            ("添加", "void", "向集合添加元素"),
            ("移除", "bool", "从集合移除元素"),
            ("包含", "bool", "检查是否包含元素"),
            ("清空", "void", "清空集合"),
        ];

        for (name, return_type, _description) in collection_functions {
            self.symbol_table.insert(
                name.to_string(),
                SymbolInfo {
                    name: name.to_string(),
                    symbol_type: SymbolType::Function {
                        parameters: vec![],
                        return_type: Some(return_type.to_string()),
                    },
                    span: dummy_span,
                    scope_depth: 0,
                    is_used: false,
                },
            );
        }
    }

    /// Analyze a complete program
    fn analyze_program(&mut self, program: &qi_compiler::parser::Program) {
        // Analyze package declaration
        if let Some(ref package_name) = program.package_name {
            self.symbol_table.insert(
                package_name.clone(),
                SymbolInfo {
                    name: package_name.clone(),
                    symbol_type: SymbolType::Type,
                    span: Default::default(),
                    scope_depth: 0,
                    is_used: true,
                },
            );
        }

        // Analyze import statements
        for import in &program.imports {
            self.analyze_import(import);
        }

        // Analyze top-level statements
        for statement in &program.statements {
            self.analyze_statement(statement);
        }

        // 不报「未使用的变量」：使用标记不完整（结构体字面量、列表库::静态调用、
        // 函数值传递等用法都标不到），系统性误报。关掉以与编译器对齐；真未使用可 clippy 级别另做。
        // self.check_unused_variables();
    }

    /// Analyze an import statement
    fn analyze_import(&mut self, import: &qi_compiler::parser::ast::ImportStatement) {
        // Basic import validation
        if import.module_path.is_empty() {
            self.add_diagnostic(
                "导入路径不能为空",
                &import.span,
                DiagnosticSeverity::ERROR,
                "empty-import-path",
            );
        }

        // Track imports for potential circular dependencies
        let import_path_str = import.module_path.join(".");
        self.symbol_table.insert(
            format!("import.{}", import_path_str),
            SymbolInfo {
                name: import_path_str.clone(),
                symbol_type: SymbolType::Type,
                span: import.span,
                scope_depth: 0,
                is_used: false,
            },
        );

        // 把导入引入的名字注册成已知符号，否则 IO.打印行 / 字符串.长度 / 解构项
        // 的基名会被误报「未定义的符号」。覆盖三种导入形式：
        //   导入 标准库.输入输出 作为 IO        → 别名 IO
        //   导入 Web::{应用, 上下文}            → 解构项 应用 / 上下文
        //   导入 标准库.字符串                  → 末段 字符串
        let mut imported_name: Vec<String> = Vec::new();
        if let Some(ref alias) = import.alias {
            imported_name.push(alias.clone());
        }
        if let Some(ref items) = import.items {
            for it in items {
                imported_name.push(it.clone());
            }
        }
        if import.alias.is_none() && import.items.is_none() {
            if let Some(last) = import.module_path.last() {
                imported_name.push(last.clone());
            }
        }
        for name in imported_name {
            self.symbol_table.insert(
                name.clone(),
                SymbolInfo {
                    name,
                    symbol_type: SymbolType::Type,
                    span: import.span,
                    scope_depth: 0,
                    is_used: true,
                },
            );
        }
    }

    /// Analyze a statement
    fn analyze_statement(&mut self, statement: &AstNode) {
        use qi_compiler::parser::AstNode;

        match statement {
            AstNode::FnDecl(func_decl) => {
                self.analyze_function_declaration(func_decl);
            }
            AstNode::AddrOfExpr(_) | AstNode::DerefExpr(_) => {
                // Pointer operations - analyzed as expressions
            }
            AstNode::StructDecl(struct_decl) => {
                self.analyze_struct_declaration(struct_decl);
            }
            AstNode::TypeAliasDecl(ta) => {
                self.symbol_table.insert(
                    ta.name.clone(),
                    SymbolInfo {
                        name: ta.name.clone(),
                        symbol_type: SymbolType::Type,
                        span: ta.span,
                        scope_depth: self.scope_depth,
                        is_used: false,
                    },
                );
            }
            AstNode::ImplBlock(ib) => {
                for method in &ib.methods {
                    self.analyze_method_declaration(method);
                }
            }
            AstNode::EnumDecl(enum_decl) => {
                self.analyze_enum_declaration(enum_decl);
            }
            AstNode::VarDecl(var_decl) => {
                self.analyze_variable_declaration(var_decl);
            }
            AstNode::MethodDecl(method_decl) => {
                self.analyze_method_declaration(method_decl);
            }
            AstNode::BlockStmt(block_stmt) => {
                self.analyze_block_statement(block_stmt);
            }
            AstNode::IfStmt(if_stmt) => {
                self.analyze_if_statement(if_stmt);
            }
            AstNode::WhileStmt(while_stmt) => {
                self.analyze_while_statement(while_stmt);
            }
            AstNode::ForStmt(for_stmt) => {
                self.analyze_for_statement(for_stmt);
            }
            AstNode::LoopStmt(loop_stmt) => {
                self.analyze_loop_statement(loop_stmt);
            }
            AstNode::ReturnStmt(return_stmt) => {
                self.analyze_return_statement(return_stmt);
            }
            AstNode::ExprStmt(expr_stmt) => {
                self.analyze_expression_statement(expr_stmt);
            }
            _ => {}
        }
    }

    /// Analyze function declaration
    fn analyze_function_declaration(
        &mut self,
        func_decl: &qi_compiler::parser::ast::FunctionDeclaration,
    ) {
        // Check for duplicate function names
        if let Some(_existing) = self.symbol_table.get(&func_decl.name) {
            self.add_diagnostic(
                &format!("函数 '{}' 已定义", func_decl.name),
                &func_decl.span,
                DiagnosticSeverity::ERROR,
                "duplicate-function",
            );
        }

        // Add function to symbol table
        self.symbol_table.insert(
            func_decl.name.clone(),
            SymbolInfo {
                name: func_decl.name.clone(),
                symbol_type: SymbolType::Function {
                    parameters: func_decl
                        .parameters
                        .iter()
                        .map(|p| p.name.clone())
                        .collect(),
                    return_type: func_decl.return_type.as_ref().map(|t| format!("{:?}", t)),
                },
                span: func_decl.span,
                scope_depth: self.scope_depth,
                is_used: false,
            },
        );

        // Push function context and analyze body
        self.function_stack.push(func_decl.name.clone());
        self.scope_depth += 1;

        // Analyze parameters
        for param in &func_decl.parameters {
            self.symbol_table.insert(
                param.name.clone(),
                SymbolInfo {
                    name: param.name.clone(),
                    symbol_type: SymbolType::Parameter,
                    span: param.span,
                    scope_depth: self.scope_depth,
                    is_used: false,
                },
            );
        }

        // Analyze function body
        for stmt in &func_decl.body {
            self.analyze_statement(stmt);
        }

        self.scope_depth -= 1;
        self.function_stack.pop();
    }

    // Note: Async functions are now handled by analyze_function_declaration
    // with the is_async flag in FunctionDeclaration

    /// Analyze struct declaration
    fn analyze_struct_declaration(
        &mut self,
        struct_decl: &qi_compiler::parser::ast::StructDeclaration,
    ) {
        if let Some(_existing) = self.symbol_table.get(&struct_decl.name) {
            self.add_diagnostic(
                &format!("结构体 '{}' 已定义", struct_decl.name),
                &struct_decl.span,
                DiagnosticSeverity::ERROR,
                "duplicate-struct",
            );
        }

        let field_names: Vec<String> = struct_decl.fields.iter().map(|f| f.name.clone()).collect();

        self.symbol_table.insert(
            struct_decl.name.clone(),
            SymbolInfo {
                name: struct_decl.name.clone(),
                symbol_type: SymbolType::Struct {
                    fields: field_names,
                },
                span: struct_decl.span,
                scope_depth: self.scope_depth,
                is_used: false,
            },
        );

        // Analyze methods
        for method in &struct_decl.methods {
            self.analyze_statement(&AstNode::MethodDecl(method.clone()));
        }
    }

    /// Analyze enum declaration
    fn analyze_enum_declaration(&mut self, enum_decl: &qi_compiler::parser::ast::EnumDeclaration) {
        if let Some(_existing) = self.symbol_table.get(&enum_decl.name) {
            self.add_diagnostic(
                &format!("枚举 '{}' 已定义", enum_decl.name),
                &enum_decl.span,
                DiagnosticSeverity::ERROR,
                "duplicate-enum",
            );
        }

        let variant_names: Vec<String> =
            enum_decl.variants.iter().map(|v| v.name.clone()).collect();

        self.symbol_table.insert(
            enum_decl.name.clone(),
            SymbolInfo {
                name: enum_decl.name.clone(),
                symbol_type: SymbolType::Enum {
                    variants: variant_names,
                },
                span: enum_decl.span,
                scope_depth: self.scope_depth,
                is_used: false,
            },
        );
    }

    /// Analyze variable declaration
    fn analyze_variable_declaration(
        &mut self,
        var_decl: &qi_compiler::parser::ast::VariableDeclaration,
    ) {
        // 不报「变量重复定义」：符号表是全局的、没有按函数/块隔离作用域，
        // 不同函数里重名的局部变量（如各 helper 里的 r）会被误报重定义（红错）。
        // 真·重定义由编译器兜底。这里只注册符号。
        let symbol_info = SymbolInfo {
            name: var_decl.name.clone(),
            symbol_type: SymbolType::Variable {
                is_mutable: var_decl.is_mutable,
                var_type: var_decl
                    .type_annotation
                    .as_ref()
                    .map(|t| format!("{:?}", t)),
            },
            span: var_decl.span,
            scope_depth: self.scope_depth,
            is_used: false,
        };

        self.symbol_table
            .insert(var_decl.name.clone(), symbol_info.clone());

        // Track declared variables for unused variable checking
        self.declared_variables
            .entry(var_decl.name.clone())
            .or_default()
            .push(symbol_info);

        // Analyze initial value expression if present
        if let Some(ref expr) = var_decl.initializer {
            self.analyze_expression(expr);
        }
    }

    /// Analyze method declaration
    fn analyze_method_declaration(
        &mut self,
        method_decl: &qi_compiler::parser::ast::MethodDeclaration,
    ) {
        // Method analysis similar to function but with receiver
        self.scope_depth += 1;

        for param in &method_decl.parameters {
            self.symbol_table.insert(
                param.name.clone(),
                SymbolInfo {
                    name: param.name.clone(),
                    symbol_type: SymbolType::Parameter,
                    span: param.span,
                    scope_depth: self.scope_depth,
                    is_used: false,
                },
            );
        }

        for stmt in &method_decl.body {
            self.analyze_statement(stmt);
        }

        self.scope_depth -= 1;
    }

    /// Analyze block statement
    fn analyze_block_statement(&mut self, block_stmt: &qi_compiler::parser::ast::BlockStatement) {
        self.scope_depth += 1;

        for stmt in &block_stmt.statements {
            self.analyze_statement(stmt);
        }

        self.scope_depth -= 1;
    }

    /// Analyze if statement
    fn analyze_if_statement(&mut self, if_stmt: &qi_compiler::parser::ast::IfStatement) {
        self.analyze_expression(&if_stmt.condition);

        for stmt in &if_stmt.then_branch {
            self.analyze_statement(stmt);
        }

        if let Some(ref else_branch) = if_stmt.else_branch {
            self.analyze_statement(else_branch);
        }
    }

    /// Analyze while statement
    fn analyze_while_statement(&mut self, while_stmt: &qi_compiler::parser::ast::WhileStatement) {
        self.analyze_expression(&while_stmt.condition);

        for stmt in &while_stmt.body {
            self.analyze_statement(stmt);
        }
    }

    /// Analyze for statement
    fn analyze_for_statement(&mut self, for_stmt: &qi_compiler::parser::ast::ForStatement) {
        self.scope_depth += 1;

        // Add loop variable(s) to symbol table
        self.symbol_table.insert(
            for_stmt.variable.clone(),
            SymbolInfo {
                name: for_stmt.variable.clone(),
                symbol_type: SymbolType::Variable {
                    is_mutable: false,
                    var_type: None,
                },
                span: for_stmt.span,
                scope_depth: self.scope_depth,
                is_used: true, // Loop variables are typically used
            },
        );
        if let Some(val_var) = &for_stmt.value_variable {
            self.symbol_table.insert(
                val_var.clone(),
                SymbolInfo {
                    name: val_var.clone(),
                    symbol_type: SymbolType::Variable {
                        is_mutable: false,
                        var_type: None,
                    },
                    span: for_stmt.span,
                    scope_depth: self.scope_depth,
                    is_used: true,
                },
            );
        }

        self.analyze_expression(&for_stmt.range);

        for stmt in &for_stmt.body {
            self.analyze_statement(stmt);
        }

        self.scope_depth -= 1;
    }

    /// Analyze loop statement
    fn analyze_loop_statement(&mut self, loop_stmt: &qi_compiler::parser::ast::LoopStatement) {
        for stmt in &loop_stmt.body {
            self.analyze_statement(stmt);
        }
    }

    /// Analyze return statement
    fn analyze_return_statement(
        &mut self,
        return_stmt: &qi_compiler::parser::ast::ReturnStatement,
    ) {
        if let Some(ref value) = return_stmt.value {
            self.analyze_expression(value);
        }
    }

    /// Analyze expression statement
    fn analyze_expression_statement(
        &mut self,
        expr_stmt: &qi_compiler::parser::ast::ExpressionStatement,
    ) {
        self.analyze_expression(&expr_stmt.expression);
    }

    /// Analyze an expression
    fn analyze_expression(&mut self, expr: &AstNode) {
        use qi_compiler::parser::AstNode;

        match expr {
            AstNode::IdentExpr(ident_expr) => {
                self.analyze_identifier_expression(ident_expr);
            }
            AstNode::CallExpr(func_call) => {
                self.analyze_function_call_expression(func_call);
            }
            AstNode::MethodCallExpr(method_call) => {
                self.analyze_method_call_expression(method_call);
            }
            AstNode::BinaryExpr(binary_expr) => {
                self.analyze_binary_expression(binary_expr);
            }
            AstNode::AssignExpr(assign_expr) => {
                self.analyze_assignment_expression(assign_expr);
            }
            AstNode::IndexExpr(array_access) => {
                self.analyze_array_access_expression(array_access);
            }
            AstNode::AwaitExpr(await_expr) => {
                self.analyze_await_expression(await_expr);
            }
            // 字段访问 p.x：递归基对象，否则 p 会被误报「未使用」
            AstNode::FieldAccessExpr(field_access) => {
                self.analyze_expression(&field_access.object);
            }
            // 字符串连接 "x" + 整数转字符串(d)：独立 AST 节点，递归左右，否则里面的变量被误报未使用
            AstNode::StringConcatExpr(concat) => {
                self.analyze_expression(&concat.left);
                self.analyze_expression(&concat.right);
            }
            _ => {}
        }
    }

    /// Analyze identifier expression
    fn analyze_identifier_expression(
        &mut self,
        ident_expr: &qi_compiler::parser::ast::IdentifierExpression,
    ) {
        // 不再因「不在符号表」就报未定义：LSP 的符号宇宙不完整（缺大量全局内置、
        // 模块成员 IO.xx / 字符串::xx、跨包导入符号），误报会让有效代码满屏红错，
        // 反而跟编译器对不上。真·未定义交给 qi check / 编译兜底。这里只做使用标记。
        if let Some(symbol) = self.symbol_table.get_mut(&ident_expr.name) {
            symbol.is_used = true;
        }
        let position = self.span_to_position(&ident_expr.span);
        if let Some(pos) = position {
            self.used_variables
                .entry(ident_expr.name.clone())
                .or_default()
                .push(pos);
        }
    }

    /// Analyze function call expression
    fn analyze_function_call_expression(
        &mut self,
        func_call: &qi_compiler::parser::ast::FunctionCallExpression,
    ) {
        // 不报「未定义的函数」（同标识符：全局内置/模块成员/导入函数 LSP 无法完整掌握，
        // 误报有害）。已知则标记已用，并递归参数（保证嵌套里的变量被标记使用）。
        if let Some(symbol) = self.symbol_table.get_mut(&func_call.callee) {
            symbol.is_used = true;
        }

        // Analyze arguments
        for arg in &func_call.arguments {
            self.analyze_expression(arg);
        }
    }

    /// Analyze method call expression
    fn analyze_method_call_expression(
        &mut self,
        method_call: &qi_compiler::parser::ast::MethodCallExpression,
    ) {
        self.analyze_expression(&method_call.object);

        for arg in &method_call.arguments {
            self.analyze_expression(arg);
        }
    }

    /// Analyze binary expression
    fn analyze_binary_expression(
        &mut self,
        binary_expr: &qi_compiler::parser::ast::BinaryExpression,
    ) {
        self.analyze_expression(&binary_expr.left);
        self.analyze_expression(&binary_expr.right);
    }

    /// Analyze assignment expression
    fn analyze_assignment_expression(
        &mut self,
        assign_expr: &qi_compiler::parser::ast::AssignmentExpression,
    ) {
        self.analyze_expression(&assign_expr.target);
        self.analyze_expression(&assign_expr.value);
    }

    /// Analyze array access expression
    fn analyze_array_access_expression(
        &mut self,
        array_access: &qi_compiler::parser::ast::ArrayAccessExpression,
    ) {
        self.analyze_expression(&array_access.array);
        self.analyze_expression(&array_access.index);
    }

    /// Analyze await expression
    fn analyze_await_expression(&mut self, await_expr: &qi_compiler::parser::ast::AwaitExpression) {
        self.analyze_expression(&await_expr.expression);
    }

    /// Check for unused variables
    fn check_unused_variables(&mut self) {
        let unused_vars: Vec<(String, Vec<SymbolInfo>)> = self
            .declared_variables
            .iter()
            .filter(|(var_name, _)| {
                !self.used_variables.contains_key(*var_name) && !var_name.starts_with('_')
            })
            .map(|(var_name, symbols)| (var_name.clone(), symbols.clone()))
            .collect();

        for (var_name, symbols) in unused_vars {
            for symbol in symbols {
                if !symbol.is_used {
                    self.add_diagnostic(
                        &format!("未使用的变量: '{}'", var_name),
                        &symbol.span,
                        DiagnosticSeverity::WARNING,
                        "unused-variable",
                    );
                }
            }
        }
    }

    /// Add a diagnostic
    fn add_diagnostic(
        &mut self,
        message: &str,
        span: &qi_compiler::lexer::Span,
        severity: DiagnosticSeverity,
        code: &str,
    ) {
        let range = self.span_to_range(span);
        let diagnostic = Diagnostic {
            range,
            severity: Some(severity),
            code: Some(NumberOrString::String(code.to_string())),
            code_description: None,
            source: Some("qi-semantic-analyzer".to_string()),
            message: message.to_string(),
            related_information: None,
            tags: None,
            data: None,
        };
        self.diagnostics.push(diagnostic);
    }

    /// Convert span to range
    fn span_to_range(&self, span: &qi_compiler::lexer::Span) -> Range {
        crate::definition::span_to_location(span, self.uri, self.document_manager)
            .map(|loc| loc.range)
            .unwrap_or_else(|| Range {
                start: Position {
                    line: 0,
                    character: 0,
                },
                end: Position {
                    line: 0,
                    character: 0,
                },
            })
    }

    /// Convert span to position
    fn span_to_position(&self, span: &qi_compiler::lexer::Span) -> Option<Position> {
        crate::definition::span_to_location(span, self.uri, self.document_manager)
            .map(|loc| loc.range.start)
    }
}
