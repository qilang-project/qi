//! Type checking and inference for Qi language

use crate::parser::ast::{AstNode, BasicType, TypeNode};
use crate::semantic::symbol_table::SymbolTable;

/// Type checker
pub struct TypeChecker {
    pub symbol_table: SymbolTable,
    errors: Vec<TypeError>,
}

/// Type checking errors
#[derive(Debug, thiserror::Error)]
pub enum TypeError {
    /// Type mismatch
    #[error("类型不匹配: 期望 {expected}, 实际 {actual}")]
    TypeMismatch {
        expected: String,
        actual: String,
        span: crate::lexer::Span,
    },

    /// Undefined variable
    #[error("未定义的变量: {name}")]
    UndefinedVariable {
        name: String,
        span: crate::lexer::Span,
    },

    /// Invalid operation
    #[error("无效的操作: {operation} 对于类型 {type_name}")]
    InvalidOperation {
        operation: String,
        type_name: String,
        span: crate::lexer::Span,
    },

    /// Function call error
    #[error("函数调用错误: {message}")]
    FunctionCallError {
        message: String,
        span: crate::lexer::Span,
    },

    /// Generic type error
    #[error("类型错误: {message}")]
    General {
        message: String,
        span: crate::lexer::Span,
    },
}

impl TypeChecker {
    pub fn new() -> Self {
        Self {
            symbol_table: SymbolTable::new(),
            errors: Vec::new(),
        }
    }

    pub fn with_symbol_table(symbol_table: SymbolTable) -> Self {
        Self {
            symbol_table,
            errors: Vec::new(),
        }
    }

    pub fn check(&mut self, ast: &AstNode) -> Result<TypeNode, TypeError> {
        match ast {
            AstNode::LiteralExpr(literal) => self.check_literal(literal),
            AstNode::IdentExpr(identifier) => self.check_identifier(identifier),
            AstNode::BinaryExpr(binary) => self.check_binary(binary),
            AstNode::UnaryExpr(unary) => self.check_unary(unary),
            AstNode::CastExpr(cast) => self.check_type_cast(cast),
            AstNode::CallExpr(call) => self.check_function_call(call),
            AstNode::IndirectCallExpr(ic) => {
                let ct = self.check(&ic.callee)?;
                for arg in &ic.arguments {
                    self.check(arg)?;
                }
                match ct {
                    TypeNode::FnType(ft) => Ok((*ft.return_type).clone()),
                    _ => Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Int)),
                }
            }
            AstNode::DeferStmt(d) => {
                for s in &d.body {
                    self.check(s)?;
                }
                Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Void))
            }
            AstNode::TryPropagateExpr(tp) => {
                let t = self.check(&tp.expression)?;
                match t {
                    TypeNode::ResultType(rt) => Ok((*rt.ok_type).clone()),
                    TypeNode::OptionType(ot) => Ok((*ot.inner_type).clone()),
                    _ => Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Int)),
                }
            }
            AstNode::NullCoalesceExpr(nc) => {
                let lt = self.check(&nc.left)?;
                let rt = self.check(&nc.right)?;
                match lt {
                    TypeNode::OptionType(ot) => Ok((*ot.inner_type).clone()),
                    _ => Ok(rt),
                }
            }
            AstNode::AwaitExpr(await_expr) => self.check_await_expression(await_expr),
            AstNode::AssignExpr(assignment) => self.check_assignment(assignment),
            AstNode::VarDecl(decl) => self.check_variable_declaration(decl),
            AstNode::FnDecl(func) => self.check_function_declaration(func),
            AstNode::StructInitExpr(struct_literal) => self.check_struct_literal(struct_literal),
            AstNode::FieldAccessExpr(field_access) => self.check_field_access(field_access),
            AstNode::IndexExpr(array_access) => self.check_array_access(array_access),
            AstNode::SliceExpr(sl) => {
                let arr_t = self.check(&sl.array)?;
                if let Some(s) = &sl.start {
                    self.check(s)?;
                }
                if let Some(e) = &sl.end {
                    self.check(e)?;
                }
                Ok(arr_t)
            }
            AstNode::TupleLiteralExpr(tup) => {
                let mut elem_types = Vec::with_capacity(tup.elements.len());
                for e in &tup.elements {
                    elem_types.push(self.check(e)?);
                }
                Ok(TypeNode::TupleType(elem_types))
            }
            AstNode::TupleDestructureDecl(td) => {
                let _ = self.check(&td.initializer)?;
                Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Void))
            }
            AstNode::ArrayLiteralExpr(array_literal) => self.check_array_literal(array_literal),
            // 数组<T>(n)：长度必须是整数表达式；结果类型就是注解里那个 数组<T>
            AstNode::ArrayNewExpr(cre) => {
                self.check(&cre.length)?;
                Ok(cre.element_type.clone())
            }
            AstNode::DictNewExpr(cre) => {
                for (k, v) in &cre.entries {
                    self.check(k)?;
                    self.check(v)?;
                }
                Ok(TypeNode::DictType(crate::parser::ast::DictionaryType {
                    key_type: Box::new(cre.key_type.clone()),
                    value_type: Box::new(cre.value_type.clone()),
                }))
            }
            // 区间只出现在 对于 循环目标位置：起止各自检查，本身无值
            AstNode::RangeExpr(range) => {
                self.check(&range.start)?;
                self.check(&range.end)?;
                Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Void))
            }
            AstNode::StringConcatExpr(string_concat) => self.check_string_concat(string_concat),
            AstNode::IfStmt(if_stmt) => self.check_if_statement(if_stmt),
            AstNode::WhileStmt(while_stmt) => self.check_while_statement(while_stmt),
            AstNode::ForStmt(for_stmt) => self.check_for_statement(for_stmt),
            AstNode::ReturnStmt(return_stmt) => self.check_return_statement(return_stmt),
            AstNode::BreakStmt(_) => Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Void)),
            AstNode::ContinueStmt(_) => {
                Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Void))
            }
            AstNode::ExprStmt(expr_stmt) => self.check_expression_statement(expr_stmt),
            AstNode::Program(program) => self.check_program(program),
            AstNode::StructDecl(struct_decl) => self.check_struct_declaration(struct_decl),
            AstNode::EnumDecl(enum_decl) => self.check_enum_declaration(enum_decl),
            AstNode::LoopStmt(loop_stmt) => self.check_loop_statement(loop_stmt),
            AstNode::BlockStmt(block_stmt) => self.check_block_statement(block_stmt),
            AstNode::MethodDecl(method_decl) => self.check_method_declaration(method_decl),
            AstNode::MethodCallExpr(method_call) => self.check_method_call(method_call),
            AstNode::SpawnExpr(goroutine_expr) => self.check_goroutine_spawn(goroutine_expr),
            AstNode::ChannelNewExpr(channel_expr) => self.check_channel_create(channel_expr),
            AstNode::ChannelSendExpr(send_expr) => self.check_channel_send(send_expr),
            AstNode::ChannelRecvExpr(recv_expr) => self.check_channel_receive(recv_expr),
            AstNode::SelectExpr(select_expr) => self.check_select(select_expr),
            AstNode::AddrOfExpr(addr_of_expr) => self.check_address_of(addr_of_expr),
            AstNode::DerefExpr(deref_expr) => self.check_dereference(deref_expr),
            AstNode::TraitDecl(_) => Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Void)),
            AstNode::TypeAliasDecl(_) => {
                Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Void))
            }
            AstNode::ImplBlock(_) => Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Void)),
            // New language features - type checking placeholder
            AstNode::UnionDecl(_) => Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Void)),
            // 外部 C 函数声明块：无函数体，语义分析无需检查（codegen 侧登记原型）。
            AstNode::ExternDecl(_) => Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Void)),
            // 反向 FFI 导出：检查内部函数声明本体（C ABI 校验在 codegen 侧）。
            AstNode::ExportFn(ef) => self.check(&ef.decl),
            AstNode::TryStmt(_) => Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Void)),
            AstNode::ThrowStmt(_) => Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Void)),
            AstNode::AsyncBlockExpr(_) => {
                Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Void))
            }
            AstNode::ClosureExpr(_) => Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Void)),
            AstNode::MatchExpr(_) => Ok(TypeNode::BasicType(crate::parser::ast::BasicType::Void)),
            // Format string expression returns a string type
            AstNode::FormatStringExpr(_) => {
                Ok(TypeNode::BasicType(crate::parser::ast::BasicType::String))
            }
        }
    }

    fn check_literal(
        &self,
        literal: &crate::parser::ast::LiteralExpression,
    ) -> Result<TypeNode, TypeError> {
        let type_node = match literal.value {
            crate::parser::ast::LiteralValue::Int(_) => TypeNode::BasicType(BasicType::Int),
            crate::parser::ast::LiteralValue::Float(_) => TypeNode::BasicType(BasicType::Float),
            crate::parser::ast::LiteralValue::String(_) => TypeNode::BasicType(BasicType::String),
            crate::parser::ast::LiteralValue::Bool(_) => TypeNode::BasicType(BasicType::Bool),
            crate::parser::ast::LiteralValue::Char(_) => TypeNode::BasicType(BasicType::Char),
        };
        Ok(type_node)
    }

    fn check_identifier(
        &self,
        identifier: &crate::parser::ast::IdentifierExpression,
    ) -> Result<TypeNode, TypeError> {
        match self.symbol_table.lookup_symbol(&identifier.name) {
            Some(symbol) => Ok(symbol.type_node.clone()),
            None => Err(TypeError::UndefinedVariable {
                name: identifier.name.clone(),
                span: identifier.span,
            }),
        }
    }

    fn check_binary(
        &mut self,
        binary: &crate::parser::ast::BinaryExpression,
    ) -> Result<TypeNode, TypeError> {
        let left_type = self.check(&binary.left)?;
        let right_type = self.check(&binary.right)?;

        // Check operator and determine result type
        match binary.operator {
            // Comparison operators always return boolean
            crate::parser::ast::BinaryOperator::Gt
            | crate::parser::ast::BinaryOperator::Lt
            | crate::parser::ast::BinaryOperator::Ge
            | crate::parser::ast::BinaryOperator::Le
            | crate::parser::ast::BinaryOperator::Eq
            | crate::parser::ast::BinaryOperator::Ne => {
                // Check that operands are compatible (both numeric or both strings for equality)
                if self.are_comparable_types(&left_type, &right_type) {
                    Ok(TypeNode::BasicType(BasicType::Bool))
                } else {
                    Err(TypeError::TypeMismatch {
                        expected: format!("{:?}", left_type),
                        actual: format!("{:?}", right_type),
                        span: binary.span,
                    })
                }
            }
            // Arithmetic operators
            crate::parser::ast::BinaryOperator::Add => {
                // Special handling for string concatenation
                let is_left_string = matches!(left_type, TypeNode::BasicType(BasicType::String));
                let is_right_string = matches!(right_type, TypeNode::BasicType(BasicType::String));

                if is_left_string && is_right_string {
                    // Both operands are strings - string concatenation
                    Ok(TypeNode::BasicType(BasicType::String))
                } else if is_left_string || is_right_string {
                    // One operand is string, other is not - invalid operation
                    Err(TypeError::InvalidOperation {
                        operation: "字符串连接".to_string(),
                        type_name: format!("{:?} + {:?}", left_type, right_type),
                        span: binary.span,
                    })
                } else if left_type == right_type {
                    // Both operands are the same numeric type
                    Ok(left_type)
                } else {
                    Err(TypeError::TypeMismatch {
                        expected: format!("{:?}", left_type),
                        actual: format!("{:?}", right_type),
                        span: binary.span,
                    })
                }
            }
            crate::parser::ast::BinaryOperator::Sub
            | crate::parser::ast::BinaryOperator::Mul
            | crate::parser::ast::BinaryOperator::Div
            | crate::parser::ast::BinaryOperator::Mod => {
                if left_type == right_type {
                    Ok(left_type)
                } else {
                    Err(TypeError::TypeMismatch {
                        expected: format!("{:?}", left_type),
                        actual: format!("{:?}", right_type),
                        span: binary.span,
                    })
                }
            }
            // Bitwise operators: integers only, result is integer
            crate::parser::ast::BinaryOperator::BitAnd
            | crate::parser::ast::BinaryOperator::BitOr
            | crate::parser::ast::BinaryOperator::BitXor
            | crate::parser::ast::BinaryOperator::Shl
            | crate::parser::ast::BinaryOperator::Shr => {
                let is_int = |t: &TypeNode| {
                    matches!(
                        t,
                        TypeNode::BasicType(BasicType::Int)
                            | TypeNode::BasicType(BasicType::Long)
                            | TypeNode::BasicType(BasicType::Short)
                            | TypeNode::BasicType(BasicType::Byte)
                    )
                };
                if is_int(&left_type) && is_int(&right_type) {
                    Ok(TypeNode::BasicType(BasicType::Int))
                } else {
                    Err(TypeError::InvalidOperation {
                        operation: "位运算".to_string(),
                        type_name: format!("{:?} 和 {:?}", left_type, right_type),
                        span: binary.span,
                    })
                }
            }
            // Logical operators work with boolean operands and return boolean
            crate::parser::ast::BinaryOperator::And | crate::parser::ast::BinaryOperator::Or => {
                match (&left_type, &right_type) {
                    (
                        TypeNode::BasicType(BasicType::Bool),
                        TypeNode::BasicType(BasicType::Bool),
                    ) => Ok(TypeNode::BasicType(BasicType::Bool)),
                    _ => Err(TypeError::TypeMismatch {
                        expected: "布尔".to_string(),
                        actual: format!("{:?} 和 {:?}", left_type, right_type),
                        span: binary.span,
                    }),
                }
            }
        }
    }

    fn check_unary(
        &mut self,
        unary: &crate::parser::ast::UnaryExpression,
    ) -> Result<TypeNode, TypeError> {
        let operand_type = self.check(&unary.operand)?;

        match unary.operator {
            crate::parser::ast::UnaryOperator::Neg | crate::parser::ast::UnaryOperator::Pos => {
                // Negation and positive: operand must be numeric
                match operand_type {
                    TypeNode::BasicType(BasicType::Int) | TypeNode::BasicType(BasicType::Float) => {
                        Ok(operand_type)
                    }
                    _ => Err(TypeError::InvalidOperation {
                        operation: "一元运算符".to_string(),
                        type_name: format!("{:?}", operand_type),
                        span: unary.span,
                    }),
                }
            }
            crate::parser::ast::UnaryOperator::Not => {
                // Logical not: operand should be boolean (or convertible to boolean)
                // For now, accept any type and convert to boolean (0 = false, non-zero = true)
                Ok(TypeNode::BasicType(BasicType::Bool))
            }
        }
    }

    fn check_type_cast(
        &mut self,
        cast: &crate::parser::ast::TypeCastExpression,
    ) -> Result<TypeNode, TypeError> {
        // Check the expression being cast
        let source_type = self.check(&cast.expression)?;

        // Validate that the conversion is allowed
        let can_cast = match (&source_type, &cast.target_type) {
            // Numeric to numeric conversions are always allowed
            (
                TypeNode::BasicType(
                    BasicType::Int
                    | BasicType::Long
                    | BasicType::Short
                    | BasicType::Byte
                    | BasicType::Float,
                ),
                TypeNode::BasicType(
                    BasicType::Int
                    | BasicType::Long
                    | BasicType::Short
                    | BasicType::Byte
                    | BasicType::Float,
                ),
            ) => true,

            // Boolean to integer and vice versa
            (
                TypeNode::BasicType(BasicType::Bool),
                TypeNode::BasicType(
                    BasicType::Int | BasicType::Long | BasicType::Short | BasicType::Byte,
                ),
            ) => true,
            (
                TypeNode::BasicType(
                    BasicType::Int | BasicType::Long | BasicType::Short | BasicType::Byte,
                ),
                TypeNode::BasicType(BasicType::Bool),
            ) => true,

            // Same type (no-op cast, but allowed)
            (s, t) if s == t => true,

            // All other conversions are not allowed
            _ => false,
        };

        if !can_cast {
            return Err(TypeError::InvalidOperation {
                operation: format!("类型转换: {:?} 作为 {:?}", source_type, cast.target_type),
                type_name: format!("{:?} -> {:?}", source_type, cast.target_type),
                span: cast.span,
            });
        }

        Ok(cast.target_type.clone())
    }

    /// Check if two types are compatible (for assignment/initialization)
    fn are_types_compatible(&self, expected: &TypeNode, actual: &TypeNode) -> bool {
        match (expected, actual) {
            // Exact types are always compatible
            (expected, actual) if expected == actual => true,

            // Array type compatibility: Array<T> is compatible with Array<T>[N] regardless of size
            (TypeNode::ArrayType(expected_array), TypeNode::ArrayType(actual_array)) => {
                // Check if element types are compatible, ignore size differences
                self.are_types_compatible(&expected_array.element_type, &actual_array.element_type)
            }

            // Basic type compatibility with implicit conversions
            (TypeNode::BasicType(BasicType::Int), TypeNode::BasicType(BasicType::Float)) => true,
            (TypeNode::BasicType(BasicType::Float), TypeNode::BasicType(BasicType::Int)) => true,

            // Function type compatibility
            (TypeNode::FnType(expected_func), TypeNode::FnType(actual_func)) => {
                if expected_func.parameters.len() != actual_func.parameters.len() {
                    return false;
                }

                // Check parameter types (contravariant)
                for (exp_param, act_param) in expected_func
                    .parameters
                    .iter()
                    .zip(actual_func.parameters.iter())
                {
                    if !self.are_types_compatible(act_param, exp_param) {
                        return false;
                    }
                }

                // Check return types (covariant)
                self.are_types_compatible(&expected_func.return_type, &actual_func.return_type)
            }

            _ => false,
        }
    }

    /// Check if two types are comparable
    fn are_comparable_types(&self, left: &TypeNode, right: &TypeNode) -> bool {
        match (left, right) {
            // Numbers can be compared with each other
            (TypeNode::BasicType(BasicType::Int), TypeNode::BasicType(BasicType::Int)) => true,
            (TypeNode::BasicType(BasicType::Float), TypeNode::BasicType(BasicType::Float)) => true,
            (TypeNode::BasicType(BasicType::Int), TypeNode::BasicType(BasicType::Float)) => true,
            (TypeNode::BasicType(BasicType::Float), TypeNode::BasicType(BasicType::Int)) => true,
            // Strings can be compared with each other (for equality)
            (TypeNode::BasicType(BasicType::String), TypeNode::BasicType(BasicType::String)) => {
                true
            }
            // Booleans can be compared with each other
            (TypeNode::BasicType(BasicType::Bool), TypeNode::BasicType(BasicType::Bool)) => true,
            // Otherwise not comparable
            _ => false,
        }
    }

    pub fn check_function_call(
        &self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<TypeNode, TypeError> {
        match self.symbol_table.lookup_symbol(&call.callee) {
            Some(symbol) => {
                if let crate::semantic::symbol_table::SymbolKind::Function(func_info) = &symbol.kind
                {
                    // TODO: Check parameter count and types
                    Ok(func_info.return_type.clone())
                } else {
                    Err(TypeError::FunctionCallError {
                        message: format!("'{}' 不是一个函数", call.callee),
                        span: call.span,
                    })
                }
            }
            None => Err(TypeError::FunctionCallError {
                message: format!("未定义的函数 '{}'", call.callee),
                span: call.span,
            }),
        }
    }

    fn check_assignment(
        &mut self,
        assignment: &crate::parser::ast::AssignmentExpression,
    ) -> Result<TypeNode, TypeError> {
        let value_type = self.check(&assignment.value)?;

        // Check the target (LValue) and get its type
        let target_type = match assignment.target.as_ref() {
            AstNode::IdentExpr(ident) => {
                // Simple variable assignment
                match self.symbol_table.lookup_symbol(&ident.name) {
                    Some(symbol) => {
                        // Check if the variable is mutable (not a constant)
                        if !symbol.is_mutable {
                            return Err(TypeError::General {
                                message: format!("常量 '{}' 不能重新赋值", ident.name),
                                span: assignment.span,
                            });
                        }
                        Ok(symbol.type_node.clone())
                    }
                    None => Err(TypeError::UndefinedVariable {
                        name: ident.name.clone(),
                        span: assignment.span,
                    }),
                }
            }
            AstNode::FieldAccessExpr(field_access) => {
                // Field assignment (e.g., obj.field = value)
                self.check_field_access(field_access)
            }
            AstNode::IndexExpr(array_access) => {
                // Array element assignment (e.g., arr[0] = value)
                self.check_array_access(array_access)
            }
            _ => {
                // This should never happen if the grammar is correct
                Err(TypeError::InvalidOperation {
                    operation: "assignment".to_string(),
                    type_name: "invalid target".to_string(),
                    span: assignment.span,
                })
            }
        }?;

        // Check type compatibility
        if target_type == value_type {
            Ok(value_type)
        } else {
            Err(TypeError::TypeMismatch {
                expected: format!("{:?}", target_type),
                actual: format!("{:?}", value_type),
                span: assignment.span,
            })
        }
    }

    pub fn check_variable_declaration(
        &mut self,
        decl: &crate::parser::ast::VariableDeclaration,
    ) -> Result<TypeNode, TypeError> {
        let declared_type = decl.type_annotation.clone();

        let initializer_type = if let Some(initializer) = &decl.initializer {
            Some(self.check(initializer)?)
        } else {
            None
        };

        // If no type annotation, use type inference
        let final_type = if let Some(declared) = declared_type {
            // Check type compatibility
            if let Some(init_type) = initializer_type {
                if !self.are_types_compatible(&declared, &init_type) {
                    return Err(TypeError::TypeMismatch {
                        expected: format!("{:?}", declared),
                        actual: format!("{:?}", init_type),
                        span: decl.span,
                    });
                }
            }
            declared
        } else {
            // Type inference: use initializer type or default to 空
            initializer_type.unwrap_or(TypeNode::BasicType(BasicType::Void))
        };

        // Register the variable in the symbol table
        let var_symbol = crate::semantic::symbol_table::Symbol {
            name: decl.name.clone(),
            kind: crate::semantic::symbol_table::SymbolKind::Variable,
            type_node: final_type.clone(),
            scope_level: self.symbol_table.current_scope(),
            span: decl.span,
            is_mutable: decl.is_mutable,
        };

        if let Err(scope_error) = self.symbol_table.define_symbol(var_symbol) {
            return Err(TypeError::General {
                message: format!("变量定义错误: {}", scope_error),
                span: decl.span,
            });
        }

        Ok(final_type)
    }

    pub fn check_function_declaration(
        &mut self,
        func: &crate::parser::ast::FunctionDeclaration,
    ) -> Result<TypeNode, TypeError> {
        // §4-2 异步函数 语义检查（docs/编译器异步状态机里程碑.md）：
        // 1. 异步函数 必须返回 未来<T>（裸值不行）
        // 2. 异步 + 内联 互斥（内联函数被展开，没有状态机帧）
        if func.is_async {
            if func.is_inline {
                self.errors.push(TypeError::General {
                    message: format!(
                        "函数 `{}`：异步函数不能同时是内联函数（异步需要状态机帧，内联会展开抹掉）",
                        func.name
                    ),
                    span: func.span,
                });
            }
            match &func.return_type {
                Some(TypeNode::FutureType(_)) => {
                    // OK
                }
                Some(other) => {
                    self.errors.push(TypeError::General {
                        message: format!(
                            "函数 `{}`：异步函数 必须返回 未来<T>，当前返回类型 {:?} 不是 未来<T>",
                            func.name, other
                        ),
                        span: func.span,
                    });
                }
                None => {
                    self.errors.push(TypeError::General {
                        message: format!(
                            "函数 `{}`：异步函数 必须显式声明返回类型 未来<T>",
                            func.name
                        ),
                        span: func.span,
                    });
                }
            }
        }

        // Create function info
        let function_info = crate::semantic::symbol_table::FunctionInfo {
            parameters: func.parameters.clone(),
            return_type: func
                .return_type
                .clone()
                .unwrap_or(TypeNode::BasicType(BasicType::Void)),
            is_defined: true,
        };

        // Register function in current scope
        let function_symbol = crate::semantic::symbol_table::Symbol {
            name: func.name.clone(),
            kind: crate::semantic::symbol_table::SymbolKind::Function(function_info),
            type_node: func
                .return_type
                .clone()
                .unwrap_or(TypeNode::BasicType(BasicType::Void)),
            scope_level: self.symbol_table.current_scope(),
            span: func.span,
            is_mutable: false,
        };

        if let Err(scope_error) = self.symbol_table.define_symbol(function_symbol) {
            return Err(TypeError::General {
                message: format!("符号定义错误: {}", scope_error),
                span: func.span,
            });
        }

        // Enter new scope for function parameters and body
        self.symbol_table.enter_scope();

        // Process parameters and add them to function scope
        for param in &func.parameters {
            let param_type = param
                .type_annotation
                .clone()
                .unwrap_or(TypeNode::BasicType(BasicType::Void));

            let param_symbol = crate::semantic::symbol_table::Symbol {
                name: param.name.clone(),
                kind: crate::semantic::symbol_table::SymbolKind::Variable,
                type_node: param_type,
                scope_level: self.symbol_table.current_scope(),
                span: param.span,
                is_mutable: false,
            };

            if let Err(scope_error) = self.symbol_table.define_symbol(param_symbol) {
                self.errors.push(TypeError::General {
                    message: format!("参数定义错误: {}", scope_error),
                    span: param.span,
                });
            }
        }

        // Type check function body statements
        for stmt in &func.body {
            if let Err(e) = self.check(stmt) {
                self.errors.push(e);
            }
        }

        // Exit function scope
        self.symbol_table.exit_scope();

        // Return function type
        Ok(func
            .return_type
            .clone()
            .unwrap_or(TypeNode::BasicType(BasicType::Void)))
    }

    fn check_array_access(
        &mut self,
        array_access: &crate::parser::ast::ArrayAccessExpression,
    ) -> Result<TypeNode, TypeError> {
        // Check array type
        let array_type = self.check(&array_access.array)?;

        // Check that it's an array type and extract element type
        let element_type = match array_type {
            TypeNode::ArrayType(array_type) => *array_type.element_type,
            _ => {
                return Err(TypeError::InvalidOperation {
                    operation: "数组访问".to_string(),
                    type_name: format!("{:?}", array_type),
                    span: array_access.span,
                });
            }
        };

        // Check index type (should be integer)
        let index_type = self.check(&array_access.index)?;
        match index_type {
            TypeNode::BasicType(BasicType::Int) => {
                // Good, index is integer
            }
            _ => {
                return Err(TypeError::TypeMismatch {
                    expected: "整数".to_string(),
                    actual: format!("{:?}", index_type),
                    span: array_access.span,
                });
            }
        }

        Ok(element_type)
    }

    fn check_array_literal(
        &mut self,
        array_literal: &crate::parser::ast::ArrayLiteralExpression,
    ) -> Result<TypeNode, TypeError> {
        // Empty array: infer as empty integer array for now
        if array_literal.elements.is_empty() {
            return Ok(TypeNode::ArrayType(crate::parser::ast::ArrayType {
                element_type: Box::new(TypeNode::BasicType(BasicType::Int)),
                size: Some(0),
            }));
        }

        // Get type of first element
        let first_type = self.check(&array_literal.elements[0])?;

        // Check that all elements have the same type
        for element in &array_literal.elements[1..] {
            let element_type = self.check(element)?;
            if element_type != first_type {
                return Err(TypeError::TypeMismatch {
                    expected: format!("{:?}", first_type),
                    actual: format!("{:?}", element_type),
                    span: array_literal.span, // Use array literal span as fallback
                });
            }
        }

        Ok(TypeNode::ArrayType(crate::parser::ast::ArrayType {
            element_type: Box::new(first_type),
            size: Some(array_literal.elements.len()),
        }))
    }

    fn check_string_concat(
        &mut self,
        string_concat: &crate::parser::ast::StringConcatExpression,
    ) -> Result<TypeNode, TypeError> {
        let left_type = self.check(&string_concat.left)?;
        let right_type = self.check(&string_concat.right)?;

        // At least one operand should be string
        let is_left_string = matches!(left_type, TypeNode::BasicType(BasicType::String));
        let is_right_string = matches!(right_type, TypeNode::BasicType(BasicType::String));

        if !is_left_string && !is_right_string {
            return Err(TypeError::InvalidOperation {
                operation: "字符串连接".to_string(),
                type_name: format!("{:?} + {:?}", left_type, right_type),
                span: string_concat.span,
            });
        }

        // String concatenation always results in string type
        Ok(TypeNode::BasicType(BasicType::String))
    }

    fn check_struct_literal(
        &mut self,
        struct_literal: &crate::parser::ast::StructLiteralExpression,
    ) -> Result<TypeNode, TypeError> {
        // Look up struct type definition
        let struct_type = match self.symbol_table.lookup_symbol(&struct_literal.struct_name) {
            Some(symbol) => match &symbol.type_node {
                TypeNode::StructType(struct_type) => struct_type.clone(),
                _ => {
                    return Err(TypeError::General {
                        message: format!("'{}' 不是一个结构体类型", struct_literal.struct_name),
                        span: struct_literal.span,
                    });
                }
            },
            None => {
                return Err(TypeError::General {
                    message: format!("未定义的结构体类型 '{}'", struct_literal.struct_name),
                    span: struct_literal.span,
                });
            }
        };

        // Check that all required fields are provided
        for field in &struct_type.fields {
            let provided = struct_literal.fields.iter().any(|f| f.name == field.name);

            if !provided {
                return Err(TypeError::General {
                    message: format!(
                        "结构体 '{}' 缺少必填字段 '{}'",
                        struct_literal.struct_name, field.name
                    ),
                    span: struct_literal.span,
                });
            }
        }

        // Check field types
        for provided_field in &struct_literal.fields {
            let expected_field = struct_type
                .fields
                .iter()
                .find(|f| f.name == provided_field.name);

            if let Some(expected_field) = expected_field {
                let provided_type = self.check(&provided_field.value)?;
                if provided_type != expected_field.type_annotation {
                    return Err(TypeError::TypeMismatch {
                        expected: format!("{:?}", expected_field.type_annotation),
                        actual: format!("{:?}", provided_type),
                        span: provided_field.span,
                    });
                }
            } else {
                return Err(TypeError::General {
                    message: format!(
                        "结构体 '{}' 没有字段 '{}'",
                        struct_literal.struct_name, provided_field.name
                    ),
                    span: provided_field.span,
                });
            }
        }

        // Return the struct type
        Ok(TypeNode::StructType(struct_type))
    }

    fn check_field_access(
        &mut self,
        field_access: &crate::parser::ast::FieldAccessExpression,
    ) -> Result<TypeNode, TypeError> {
        // Check object type
        let object_type = self.check(&field_access.object)?;

        // Check that object is a struct type
        match object_type {
            TypeNode::StructType(struct_type) => {
                // Check that field exists
                if let Some(field) = struct_type
                    .fields
                    .iter()
                    .find(|f| f.name == field_access.field)
                {
                    // Return the field's type
                    Ok(field.type_annotation.clone())
                } else {
                    Err(TypeError::General {
                        message: format!(
                            "结构体 '{}' 没有字段 '{}'",
                            struct_type.name, field_access.field
                        ),
                        span: field_access.span,
                    })
                }
            }
            _ => Err(TypeError::InvalidOperation {
                operation: "字段访问".to_string(),
                type_name: format!("{:?}", object_type),
                span: field_access.span,
            }),
        }
    }

    fn check_if_statement(
        &mut self,
        if_stmt: &crate::parser::ast::IfStatement,
    ) -> Result<TypeNode, TypeError> {
        // Check condition type
        let condition_type = self.check(&if_stmt.condition)?;
        match condition_type {
            TypeNode::BasicType(BasicType::Bool) => {
                // Good, condition is boolean
            }
            _ => {
                return Err(TypeError::TypeMismatch {
                    expected: "布尔".to_string(),
                    actual: format!("{:?}", condition_type),
                    span: if_stmt.span,
                });
            }
        }

        // Enter new scope for then branch
        self.symbol_table.enter_scope();
        for stmt in &if_stmt.then_branch {
            if let Err(e) = self.check(stmt) {
                self.errors.push(e);
            }
        }
        self.symbol_table.exit_scope();

        // Type check else branch if present
        if let Some(else_branch) = &if_stmt.else_branch {
            self.symbol_table.enter_scope();
            if let Err(e) = self.check(else_branch) {
                self.errors.push(e);
            }
            self.symbol_table.exit_scope();
        }
        Ok(TypeNode::BasicType(BasicType::Void))
    }

    fn check_while_statement(
        &mut self,
        while_stmt: &crate::parser::ast::WhileStatement,
    ) -> Result<TypeNode, TypeError> {
        // Check condition type
        let condition_type = self.check(&while_stmt.condition)?;
        match condition_type {
            TypeNode::BasicType(BasicType::Bool) => {
                // Good, condition is boolean
            }
            _ => {
                return Err(TypeError::TypeMismatch {
                    expected: "布尔".to_string(),
                    actual: format!("{:?}", condition_type),
                    span: while_stmt.span,
                });
            }
        }

        // Enter new scope for loop body
        self.symbol_table.enter_scope();

        // Type check loop body
        for stmt in &while_stmt.body {
            if let Err(e) = self.check(stmt) {
                self.errors.push(e);
            }
        }

        // Exit loop scope
        self.symbol_table.exit_scope();

        // While statement doesn't produce a value
        Ok(TypeNode::BasicType(BasicType::Void))
    }

    fn check_for_statement(
        &mut self,
        for_stmt: &crate::parser::ast::ForStatement,
    ) -> Result<TypeNode, TypeError> {
        // Check range type
        let range_type = self.check(&for_stmt.range)?;

        // Range should be array-like
        match range_type {
            TypeNode::ArrayType(_) => {
                // Good, range is an array
            }
            _ => {
                return Err(TypeError::TypeMismatch {
                    expected: "数组".to_string(),
                    actual: format!("{:?}", range_type),
                    span: for_stmt.span,
                });
            }
        }

        // Enter new scope for loop body
        self.symbol_table.enter_scope();

        // Add loop variable to scope with array element type
        let element_type = match &range_type {
            TypeNode::ArrayType(array_type) => *array_type.element_type.clone(),
            _ => TypeNode::BasicType(BasicType::Void),
        };

        let loop_var_symbol = crate::semantic::symbol_table::Symbol {
            name: for_stmt.variable.clone(),
            kind: crate::semantic::symbol_table::SymbolKind::Variable,
            type_node: element_type.clone(),
            scope_level: self.symbol_table.current_scope(),
            span: for_stmt.span,
            is_mutable: false,
        };

        if let Err(scope_error) = self.symbol_table.define_symbol(loop_var_symbol) {
            self.errors.push(TypeError::General {
                message: format!("循环变量定义错误: {}", scope_error),
                span: for_stmt.span,
            });
        }

        // Type check loop body
        for stmt in &for_stmt.body {
            if let Err(e) = self.check(stmt) {
                self.errors.push(e);
            }
        }

        // Exit loop scope
        self.symbol_table.exit_scope();

        // For statement doesn't produce a value
        Ok(TypeNode::BasicType(BasicType::Void))
    }

    fn check_return_statement(
        &mut self,
        return_stmt: &crate::parser::ast::ReturnStatement,
    ) -> Result<TypeNode, TypeError> {
        // Type check return value if present
        if let Some(value) = &return_stmt.value {
            let value_type = self.check(value)?;
            // TODO: Check that return type matches function's declared return type
            Ok(value_type)
        } else {
            // Return without value returns 空 type
            Ok(TypeNode::BasicType(BasicType::Void))
        }
    }

    fn check_expression_statement(
        &mut self,
        expr_stmt: &crate::parser::ast::ExpressionStatement,
    ) -> Result<TypeNode, TypeError> {
        // Type check the expression
        self.check(&expr_stmt.expression)
    }

    fn check_block_statement(
        &mut self,
        block_stmt: &crate::parser::ast::BlockStatement,
    ) -> Result<TypeNode, TypeError> {
        // Enter new scope for block
        self.symbol_table.enter_scope();

        // Type check all statements in block
        for stmt in &block_stmt.statements {
            if let Err(e) = self.check(stmt) {
                self.errors.push(e);
            }
        }

        // Exit block scope
        self.symbol_table.exit_scope();

        // Block statement doesn't produce a value
        Ok(TypeNode::BasicType(BasicType::Void))
    }

    fn check_program(
        &mut self,
        program: &crate::parser::ast::Program,
    ) -> Result<TypeNode, TypeError> {
        // Enter global scope
        self.symbol_table.enter_scope();

        // Type check all statements
        for stmt in &program.statements {
            if let Err(e) = self.check(stmt) {
                self.errors.push(e);
            }
        }

        // Exit global scope
        self.symbol_table.exit_scope();

        Ok(TypeNode::BasicType(BasicType::Void))
    }

    fn check_struct_declaration(
        &mut self,
        struct_decl: &crate::parser::ast::StructDeclaration,
    ) -> Result<TypeNode, TypeError> {
        // Create struct type
        let struct_type = TypeNode::StructType(crate::parser::ast::StructType {
            name: struct_decl.name.clone(),
            fields: struct_decl.fields.clone(),
            methods: vec![], // 方法在方法声明时添加
        });

        // Create type info for struct
        let type_info = crate::semantic::symbol_table::TypeInfo {
            definition: crate::semantic::symbol_table::TypeDefinition {},
            is_builtin: false,
        };

        // Register struct type in symbol table
        let struct_symbol = crate::semantic::symbol_table::Symbol {
            name: struct_decl.name.clone(),
            kind: crate::semantic::symbol_table::SymbolKind::Type(type_info),
            type_node: struct_type.clone(),
            scope_level: self.symbol_table.current_scope(),
            span: struct_decl.span,
            is_mutable: false,
        };

        if let Err(scope_error) = self.symbol_table.define_symbol(struct_symbol) {
            return Err(TypeError::General {
                message: format!("结构体定义错误: {}", scope_error),
                span: struct_decl.span,
            });
        }

        Ok(struct_type)
    }

    fn check_enum_declaration(
        &mut self,
        enum_decl: &crate::parser::ast::EnumDeclaration,
    ) -> Result<TypeNode, TypeError> {
        // Create enum type
        let enum_type = TypeNode::EnumType(crate::parser::ast::EnumType {
            name: enum_decl.name.clone(),
            variants: enum_decl.variants.clone(),
        });

        // Create type info for enum
        let type_info = crate::semantic::symbol_table::TypeInfo {
            definition: crate::semantic::symbol_table::TypeDefinition {},
            is_builtin: false,
        };

        // Register enum type in symbol table
        let enum_symbol = crate::semantic::symbol_table::Symbol {
            name: enum_decl.name.clone(),
            kind: crate::semantic::symbol_table::SymbolKind::Type(type_info),
            type_node: enum_type.clone(),
            scope_level: self.symbol_table.current_scope(),
            span: enum_decl.span,
            is_mutable: false,
        };

        if let Err(scope_error) = self.symbol_table.define_symbol(enum_symbol) {
            return Err(TypeError::General {
                message: format!("枚举定义错误: {}", scope_error),
                span: enum_decl.span,
            });
        }

        Ok(enum_type)
    }

    fn check_loop_statement(
        &mut self,
        loop_stmt: &crate::parser::ast::LoopStatement,
    ) -> Result<TypeNode, TypeError> {
        // Enter new scope for loop body
        self.symbol_table.enter_scope();

        // Type check loop body
        for stmt in &loop_stmt.body {
            if let Err(e) = self.check(stmt) {
                self.errors.push(e);
            }
        }

        // Exit loop scope
        self.symbol_table.exit_scope();

        // Loop statement doesn't produce a value
        Ok(TypeNode::BasicType(BasicType::Void))
    }

    pub fn get_errors(&self) -> &[TypeError] {
        &self.errors
    }

    fn check_method_declaration(
        &mut self,
        method_decl: &crate::parser::ast::MethodDeclaration,
    ) -> Result<TypeNode, TypeError> {
        // 1. 验证接收者类型存在
        if self
            .symbol_table
            .lookup_symbol(&method_decl.receiver_type)
            .is_none()
        {
            return Err(TypeError::General {
                message: format!("接收者类型 '{}' 未定义", method_decl.receiver_type),
                span: method_decl.span,
            });
        }

        // 2. 进入新作用域处理方法体
        self.symbol_table.enter_scope();

        // 添加接收者参数到作用域 (类似 self 参数)
        let receiver_symbol = crate::semantic::symbol_table::Symbol {
            name: method_decl.receiver_name.clone(),
            kind: crate::semantic::symbol_table::SymbolKind::Variable,
            type_node: TypeNode::BasicType(BasicType::Int), // 简化：暂时用整数类型
            scope_level: self.symbol_table.current_scope(),
            span: method_decl.span,
            is_mutable: method_decl.is_receiver_mutable,
        };

        if let Err(e) = self.symbol_table.define_symbol(receiver_symbol) {
            self.errors.push(TypeError::General {
                message: format!("接收者参数定义错误: {}", e),
                span: method_decl.span,
            });
        }

        // 添加方法参数到作用域
        for param in &method_decl.parameters {
            let param_type = param
                .type_annotation
                .clone()
                .unwrap_or(TypeNode::BasicType(BasicType::Void));

            let param_symbol = crate::semantic::symbol_table::Symbol {
                name: param.name.clone(),
                kind: crate::semantic::symbol_table::SymbolKind::Variable,
                type_node: param_type,
                scope_level: self.symbol_table.current_scope(),
                span: param.span,
                is_mutable: false,
            };

            if let Err(e) = self.symbol_table.define_symbol(param_symbol) {
                self.errors.push(TypeError::General {
                    message: format!("参数定义错误: {}", e),
                    span: param.span,
                });
            }
        }

        // 类型检查方法体
        for stmt in &method_decl.body {
            if let Err(e) = self.check(stmt) {
                self.errors.push(e);
            }
        }

        self.symbol_table.exit_scope();

        // 3. TODO: 将方法添加到类型的方法列表
        // 这需要在符号表中维护类型的方法信息

        // 返回方法返回类型
        Ok(method_decl
            .return_type
            .clone()
            .unwrap_or(TypeNode::BasicType(BasicType::Void)))
    }

    fn check_method_call(
        &mut self,
        method_call: &crate::parser::ast::MethodCallExpression,
    ) -> Result<TypeNode, TypeError> {
        // 1. 检查对象类型
        let object_type = self.check(&method_call.object)?;

        // 2. 验证对象是结构体类型
        match &object_type {
            TypeNode::StructType(_struct_type) => {
                // TODO: 验证方法存在于结构体类型中
                // 目前简化处理：假设方法存在

                // 3. TODO: 检查参数类型
                // 需要获取方法签名并验证参数
                for arg in &method_call.arguments {
                    if let Err(e) = self.check(arg) {
                        self.errors.push(e);
                    }
                }

                // 4. TODO: 返回方法的实际返回类型
                // 目前简化：返回整数类型
                Ok(TypeNode::BasicType(BasicType::Int))
            }
            _ => Err(TypeError::InvalidOperation {
                operation: format!("方法调用 '{}'", method_call.method_name),
                type_name: format!("{:?}", object_type),
                span: method_call.span,
            }),
        }
    }

    fn check_await_expression(
        &mut self,
        await_expr: &crate::parser::ast::AwaitExpression,
    ) -> Result<TypeNode, TypeError> {
        // Type check the awaited expression
        let awaited_type = self.check(&await_expr.expression)?;

        // For now, assume await expressions return the type of the awaited expression
        // TODO: Add proper async type checking when futures/promises are implemented
        Ok(awaited_type)
    }

    fn check_goroutine_spawn(
        &mut self,
        goroutine_expr: &crate::parser::ast::GoroutineSpawnExpression,
    ) -> Result<TypeNode, TypeError> {
        // Type check the goroutine expression
        self.check(&goroutine_expr.expression)?;

        // Goroutine spawn expressions return void (no meaningful return value)
        Ok(TypeNode::BasicType(BasicType::Void))
    }

    fn check_channel_create(
        &mut self,
        channel_expr: &crate::parser::ast::ChannelCreateExpression,
    ) -> Result<TypeNode, TypeError> {
        // Type check the capacity if present
        if let Some(capacity) = &channel_expr.capacity {
            self.check(capacity)?;
        }

        // 通道创建 → 通道<元素>
        Ok(TypeNode::ChannelType(crate::parser::ast::ChannelType {
            element_type: Box::new(channel_expr.element_type.clone()),
        }))
    }

    fn check_channel_send(
        &mut self,
        send_expr: &crate::parser::ast::ChannelSendExpression,
    ) -> Result<TypeNode, TypeError> {
        // Type check the channel
        self.check(&send_expr.channel)?;

        // Type check the value to send
        self.check(&send_expr.value)?;

        // Channel send expressions return void
        Ok(TypeNode::BasicType(BasicType::Void))
    }

    fn check_channel_receive(
        &mut self,
        recv_expr: &crate::parser::ast::ChannelReceiveExpression,
    ) -> Result<TypeNode, TypeError> {
        // 通道接收 → 通道的元素类型（认不出通道类型时保守按 整数）
        Ok(Self::channel_element_type(self.check(&recv_expr.channel)?))
    }

    fn channel_element_type(t: TypeNode) -> TypeNode {
        match t {
            TypeNode::ChannelType(ct) => *ct.element_type,
            _ => TypeNode::BasicType(BasicType::Int),
        }
    }

    fn check_select(
        &mut self,
        select_expr: &crate::parser::ast::SelectExpression,
    ) -> Result<TypeNode, TypeError> {
        // Type check each select case
        for case in &select_expr.cases {
            // 每个分支一层作用域：`情况 消息 := <- 信:` 的绑定只在本分支可见
            self.symbol_table.enter_scope();
            match &case.kind {
                crate::parser::ast::SelectCaseKind::ChannelRecv { channel, variable } => {
                    let element = Self::channel_element_type(self.check(channel)?);
                    if let Some(name) = variable {
                        let symbol = crate::semantic::symbol_table::Symbol {
                            name: name.clone(),
                            kind: crate::semantic::symbol_table::SymbolKind::Variable,
                            type_node: element,
                            scope_level: self.symbol_table.current_scope(),
                            span: case.span,
                            is_mutable: false,
                        };
                        if let Err(scope_error) = self.symbol_table.define_symbol(symbol) {
                            self.symbol_table.exit_scope();
                            return Err(TypeError::General {
                                message: format!("变量定义错误: {}", scope_error),
                                span: case.span,
                            });
                        }
                    }
                }
                crate::parser::ast::SelectCaseKind::ChannelSend { channel, value } => {
                    self.check(channel)?;
                    self.check(value)?;
                }
                crate::parser::ast::SelectCaseKind::Default => {
                    // Default case has no type checking requirements
                }
                crate::parser::ast::SelectCaseKind::Timeout { ms } => {
                    self.check(ms)?;
                }
            }

            // Type check case body
            let mut result = Ok(());
            for stmt in &case.body {
                if let Err(e) = self.check(stmt) {
                    result = Err(e);
                    break;
                }
            }
            self.symbol_table.exit_scope();
            result?;
        }

        // Type check the timeout case body (if any)
        if let Some(tc) = &select_expr.timeout_case {
            if let crate::parser::ast::SelectCaseKind::Timeout { ms } = &tc.kind {
                self.check(ms)?;
            }
            for stmt in &tc.body {
                self.check(stmt)?;
            }
        }

        // Type check the default case body (if any)
        if let Some(dc) = &select_expr.default_case {
            for stmt in &dc.body {
                self.check(stmt)?;
            }
        }

        // Select statements return void
        Ok(TypeNode::BasicType(BasicType::Void))
    }

    fn check_address_of(
        &mut self,
        addr_of_expr: &crate::parser::ast::AddressOfExpression,
    ) -> Result<TypeNode, TypeError> {
        // Type check the inner expression
        let inner_type = self.check(&addr_of_expr.expression)?;

        // Return a pointer type to the inner type
        Ok(TypeNode::PointerType(crate::parser::ast::PointerType {
            target_type: Box::new(inner_type),
        }))
    }

    fn check_dereference(
        &mut self,
        deref_expr: &crate::parser::ast::DereferenceExpression,
    ) -> Result<TypeNode, TypeError> {
        // Type check the pointer expression
        let ptr_type = self.check(&deref_expr.expression)?;

        // If it's a pointer type, return the target type
        if let TypeNode::PointerType(ptr) = ptr_type {
            Ok(*ptr.target_type)
        } else {
            // For now, allow dereferencing any type (will be refined later)
            // This is because variables are internally pointers in LLVM
            Ok(TypeNode::BasicType(BasicType::Int))
        }
    }
}

impl Default for TypeChecker {
    fn default() -> Self {
        Self::new()
    }
}
