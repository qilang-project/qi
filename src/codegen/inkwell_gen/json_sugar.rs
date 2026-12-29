//! 编译期类型定向 JSON 序列化/反序列化内建糖：
//! - `JSON编码(值) -> 字符串`：支持结构体（含嵌套结构体、标量、布尔、无载荷枚举、
//!   `选项<T>`、`数组<整数/浮点数/字符串/布尔/结构体>`）、顶层 `数组<T>`、标量与无载荷枚举。
//! - `JSON解码::<T>(文本) -> T`：支持结构体与 `数组<T>`，自动 `JSON.解码` + `JSON.删除`，
//!   零句柄泄漏、零 RC 泄漏。
//! - `尝试JSON解码::<T>(文本) -> 结果<T, 字符串>`：缺字段、类型不符、非法 JSON 都走 `败(原因)`。
//!
//! 实现复用与 `询问::<T>` / `解码为::<T>` 相同的「延迟合成辅助函数（待合成询问 队列）」机制。

use super::type_check::infer_expr_type;
use super::types::{ElemType, QiType};
use super::CodegenBackend;
use crate::parser::ast::{
    ArrayAccessExpression, ArrayCreateExpression, ArrayType, AssignmentExpression, AstNode,
    BasicType, BinaryExpression, BinaryOperator, DictCreateExpression, DictionaryType,
    ExpressionStatement, FieldAccessExpression, ForStatement, FunctionCallExpression,
    FunctionDeclaration, IdentifierExpression, IfStatement, LiteralExpression, LiteralValue,
    MatchArm, MatchExpression, MatchPattern, MethodCallExpression, Parameter, ResultType,
    ReturnStatement, TypeNode, VariableDeclaration, Visibility, WhileStatement,
};

fn id(name: &str) -> AstNode {
    AstNode::IdentExpr(IdentifierExpression {
        name: name.to_string(),
        span: Default::default(),
    })
}

fn str_lit(s: &str) -> AstNode {
    AstNode::LiteralExpr(LiteralExpression {
        value: LiteralValue::String(s.to_string()),
        span: Default::default(),
    })
}

fn int_lit(n: i64) -> AstNode {
    AstNode::LiteralExpr(LiteralExpression {
        value: LiteralValue::Int(n),
        span: Default::default(),
    })
}

fn mcall(obj: AstNode, method: &str, args: Vec<AstNode>) -> AstNode {
    AstNode::MethodCallExpr(MethodCallExpression {
        object: Box::new(obj),
        method_name: method.to_string(),
        arguments: args,
        span: Default::default(),
    })
}

fn fcall(callee: &str, args: Vec<AstNode>) -> AstNode {
    AstNode::CallExpr(FunctionCallExpression {
        module_qualifier: None,
        callee: callee.to_string(),
        type_arguments: vec![],
        arguments: args,
        span: Default::default(),
    })
}

fn stmt(expr: AstNode) -> AstNode {
    AstNode::ExprStmt(ExpressionStatement {
        expression: Box::new(expr),
        span: Default::default(),
    })
}

fn field_acc(obj: AstNode, field: &str) -> AstNode {
    AstNode::FieldAccessExpr(FieldAccessExpression {
        object: Box::new(obj),
        field: field.to_string(),
        span: Default::default(),
    })
}

fn binop(left: AstNode, op: BinaryOperator, right: AstNode) -> AstNode {
    AstNode::BinaryExpr(BinaryExpression {
        left: Box::new(left),
        operator: op,
        right: Box::new(right),
        span: Default::default(),
    })
}

fn var_decl(name: &str, ty: TypeNode, init: AstNode, is_mutable: bool) -> AstNode {
    AstNode::VarDecl(VariableDeclaration {
        name: name.to_string(),
        type_annotation: Some(ty),
        initializer: Some(Box::new(init)),
        is_mutable,
        span: Default::default(),
    })
}

fn param(name: &str, ty: TypeNode) -> Parameter {
    Parameter {
        name: name.to_string(),
        type_annotation: Some(ty),
        default_value: None,
        is_variadic: false,
        annotations: vec![],
        span: Default::default(),
    }
}

fn assign_stmt(name: &str, value: AstNode) -> AstNode {
    stmt(AstNode::AssignExpr(AssignmentExpression {
        target: Box::new(id(name)),
        value: Box::new(value),
        span: Default::default(),
    }))
}

impl<'ctx> CodegenBackend<'ctx> {
    /// 元素类型 → TypeNode（用于合成数组编解码函数签名）。
    fn elem_to_type_node(&self, e: ElemType) -> Result<(String, TypeNode), String> {
        match e {
            ElemType::Int => Ok(("i".to_string(), TypeNode::BasicType(BasicType::Int))),
            ElemType::Float => Ok(("f".to_string(), TypeNode::BasicType(BasicType::Float))),
            ElemType::Bool => Ok(("b".to_string(), TypeNode::BasicType(BasicType::Bool))),
            ElemType::Pointer => Ok(("s".to_string(), TypeNode::BasicType(BasicType::String))),
            ElemType::Struct(idx) => {
                let name = self
                    .symbol
                    .struct_def
                    .get(idx as usize)
                    .ok_or_else(|| "JSON编解码：结构体未登记".to_string())?
                    .name
                    .clone();
                Ok((format!("st{}", idx), TypeNode::CustomType(name)))
            }
            _ => Err(format!("JSON编解码：暂不支持数组元素类型 {:?}", e)),
        }
    }

    /// 合成 `__JSON构对象$s<idx>(__v: T): 整数`（返回新 JSON 对象句柄，调用方负责 `JSON.删除`）。
    fn register_json_build_obj(&mut self, idx: u32) -> Result<String, String> {
        let fn_name = format!("__JSON构对象$s{}", idx);
        if self.synthesized_asks.contains(&fn_name) {
            return Ok(fn_name);
        }
        let info = self
            .symbol
            .struct_def
            .get(idx as usize)
            .ok_or_else(|| "JSON编码：结构体未登记".to_string())?
            .clone();
        self.synthesized_asks.insert(fn_name.clone());

        let res = (|| -> Result<(), String> {
            let mut body: Vec<AstNode> = Vec::new();
            body.push(var_decl(
                "__j",
                TypeNode::BasicType(BasicType::Int),
                mcall(id("JSON"), "创建对象", vec![]),
                false,
            ));

            for (fi, (nm, ty)) in info
                .field_name
                .iter()
                .zip(info.field_types.iter())
                .enumerate()
            {
                let fval = field_acc(id("__v"), nm);
                match *ty {
                    QiType::Int => {
                        body.push(stmt(mcall(
                            id("JSON"),
                            "设置整数",
                            vec![id("__j"), str_lit(nm), fval],
                        )));
                    }
                    QiType::Float => {
                        body.push(stmt(mcall(
                            id("JSON"),
                            "设置浮点数",
                            vec![id("__j"), str_lit(nm), fval],
                        )));
                    }
                    QiType::String => {
                        body.push(stmt(mcall(
                            id("JSON"),
                            "设置字符串",
                            vec![id("__j"), str_lit(nm), fval],
                        )));
                    }
                    QiType::Bool => {
                        body.push(stmt(mcall(
                            id("JSON"),
                            "设置布尔",
                            vec![id("__j"), str_lit(nm), fval],
                        )));
                    }
                    QiType::Struct(child_idx) => {
                        let sub_fn = self.register_json_build_obj(child_idx)?;
                        let tmp = format!("__sub_{}", fi);
                        body.push(var_decl(
                            &tmp,
                            TypeNode::BasicType(BasicType::Int),
                            fcall(&sub_fn, vec![fval]),
                            false,
                        ));
                        body.push(stmt(mcall(
                            id("JSON"),
                            "设置对象",
                            vec![id("__j"), str_lit(nm), id(&tmp)],
                        )));
                        body.push(stmt(mcall(id("JSON"), "删除", vec![id(&tmp)])));
                    }
                    QiType::Array(elem) => {
                        let arr_fn = self.register_json_build_arr(elem)?;
                        let tmp = format!("__arr_{}", fi);
                        body.push(var_decl(
                            &tmp,
                            TypeNode::BasicType(BasicType::Int),
                            fcall(&arr_fn, vec![fval]),
                            false,
                        ));
                        body.push(stmt(mcall(
                            id("JSON"),
                            "设置数组",
                            vec![id("__j"), str_lit(nm), id(&tmp)],
                        )));
                        body.push(stmt(mcall(id("JSON"), "删除", vec![id(&tmp)])));
                    }
                    QiType::Enum(eidx) => {
                        let ei = self
                            .symbol
                            .enum_def
                            .get(eidx as usize)
                            .ok_or_else(|| format!("JSON编码：字段「{}」枚举未登记", nm))?
                            .clone();
                        let mut arms: Vec<MatchArm> = Vec::new();
                        for v in &ei.variant {
                            arms.push(MatchArm {
                                pattern: MatchPattern::Binding(v.name.clone()),
                                guard: None,
                                body: vec![stmt(mcall(
                                    id("JSON"),
                                    "设置字符串",
                                    vec![id("__j"), str_lit(nm), str_lit(&v.name)],
                                ))],
                                span: Default::default(),
                            });
                        }
                        body.push(AstNode::MatchExpr(MatchExpression {
                            value: Box::new(fval),
                            arms,
                            span: Default::default(),
                        }));
                    }
                    QiType::BoxedEnum(eidx) => {
                        if let Some(inner) = self.option_inner_type(eidx) {
                            let setter = match inner {
                                QiType::String => "设置字符串",
                                QiType::Int => "设置整数",
                                QiType::Float => "设置浮点数",
                                QiType::Bool => "设置布尔",
                                _ => {
                                    return Err(format!(
                                    "JSON编码：选项字段「{}」内类型仅支持 字符串/整数/浮点数/布尔",
                                    nm
                                ))
                                }
                            };
                            body.push(AstNode::MatchExpr(MatchExpression {
                                value: Box::new(fval),
                                arms: vec![
                                    MatchArm {
                                        pattern: MatchPattern::EnumVariantPattern {
                                            enum_name: None,
                                            variant_name: "有".to_string(),
                                            bindings: vec![MatchPattern::Binding(
                                                "__ov".to_string(),
                                            )],
                                        },
                                        guard: None,
                                        body: vec![stmt(mcall(
                                            id("JSON"),
                                            setter,
                                            vec![id("__j"), str_lit(nm), id("__ov")],
                                        ))],
                                        span: Default::default(),
                                    },
                                    MatchArm {
                                        pattern: MatchPattern::Wildcard,
                                        guard: None,
                                        body: vec![],
                                        span: Default::default(),
                                    },
                                ],
                                span: Default::default(),
                            }));
                        } else {
                            return Err(format!(
                                "JSON编码：字段「{}」暂不支持非 选项<T> 的带载荷枚举",
                                nm
                            ));
                        }
                    }
                    QiType::Dict(_) => {
                        let Some((k_elem, v_elem)) = ty.dict_key_val() else {
                            return Err(format!("JSON编码：字段「{}」字典类型未登记", nm));
                        };
                        if k_elem != ElemType::Pointer {
                            return Err(format!(
                                "JSON编码：字段「{}」仅支持 字典<字符串, V>（JSON 对象键必须为字符串）",
                                nm
                            ));
                        }
                        let dict_fn = self.register_json_build_dict(v_elem)?;
                        let tmp = format!("__sub_{}", nm);
                        body.push(var_decl(
                            &tmp,
                            TypeNode::BasicType(BasicType::Int),
                            fcall(&dict_fn, vec![fval]),
                            false,
                        ));
                        body.push(stmt(mcall(
                            id("JSON"),
                            "设置对象",
                            vec![id("__j"), str_lit(nm), id(&tmp)],
                        )));
                        body.push(stmt(mcall(id("JSON"), "删除", vec![id(&tmp)])));
                    }
                    _ => {
                        return Err(format!(
                            "JSON编码：结构体「{}」字段「{}」类型 {:?} 暂不支持",
                            info.name, nm, ty
                        ));
                    }
                }
            }

            body.push(AstNode::ReturnStmt(ReturnStatement {
                value: Some(Box::new(id("__j"))),
                span: Default::default(),
            }));

            let f = FunctionDeclaration {
                name: fn_name.clone(),
                type_params: vec![],
                parameters: vec![param("__v", TypeNode::CustomType(info.name.clone()))],
                return_type: Some(TypeNode::BasicType(BasicType::Int)),
                body,
                visibility: Visibility::Private,
                is_inline: false,
                is_async: false,
                annotations: vec![],
                span: Default::default(),
            };
            let owner_pkg = info.pkg.clone().or_else(|| self.current_pkg.clone());
            let old_pkg = self.current_pkg.clone();
            let old_sym_pkg = self.symbol.current_pkg.clone();
            self.current_pkg = owner_pkg.clone();
            self.symbol.current_pkg = owner_pkg.clone();
            let decl_res = self.declare_fn_proto(&f);
            self.current_pkg = old_pkg;
            self.symbol.current_pkg = old_sym_pkg;
            decl_res?;
            self.pending_asks.push((f, owner_pkg));
            Ok(())
        })();

        if let Err(e) = res {
            self.synthesized_asks.remove(&fn_name);
            return Err(e);
        }
        Ok(fn_name)
    }

    /// 合成 `__JSON构数组$<tag>(__xs: 数组<E>): 整数`（返回新 JSON 数组句柄）。
    fn register_json_build_arr(&mut self, elem: ElemType) -> Result<String, String> {
        let (tag, elem_ty) = self.elem_to_type_node(elem)?;
        let fn_name = format!("__JSON构数组${}", tag);
        if self.synthesized_asks.contains(&fn_name) {
            return Ok(fn_name);
        }
        self.synthesized_asks.insert(fn_name.clone());

        let res = (|| -> Result<(), String> {
            let mut loop_body: Vec<AstNode> = Vec::new();
            let item_expr = AstNode::IndexExpr(ArrayAccessExpression {
                array: Box::new(id("__xs")),
                index: Box::new(id("__i")),
                span: Default::default(),
            });
            match elem {
                ElemType::Int => {
                    loop_body.push(stmt(mcall(
                        id("JSON"),
                        "数组添加整数",
                        vec![id("__a"), item_expr],
                    )));
                }
                ElemType::Float => {
                    loop_body.push(stmt(mcall(
                        id("JSON"),
                        "数组添加浮点数",
                        vec![id("__a"), item_expr],
                    )));
                }
                ElemType::Bool => {
                    loop_body.push(stmt(mcall(
                        id("JSON"),
                        "数组添加布尔",
                        vec![id("__a"), item_expr],
                    )));
                }
                ElemType::Pointer => {
                    loop_body.push(stmt(mcall(
                        id("JSON"),
                        "数组添加字符串",
                        vec![id("__a"), item_expr],
                    )));
                }
                ElemType::Struct(sub_idx) => {
                    let sub_fn = self.register_json_build_obj(sub_idx)?;
                    loop_body.push(var_decl(
                        "__sub",
                        TypeNode::BasicType(BasicType::Int),
                        fcall(&sub_fn, vec![item_expr]),
                        false,
                    ));
                    loop_body.push(stmt(mcall(
                        id("JSON"),
                        "数组添加对象",
                        vec![id("__a"), id("__sub")],
                    )));
                    loop_body.push(stmt(mcall(id("JSON"), "删除", vec![id("__sub")])));
                }
                _ => return Err(format!("JSON编码：暂不支持数组元素类型 {:?}", elem)),
            }
            loop_body.push(assign_stmt(
                "__i",
                binop(id("__i"), BinaryOperator::Add, int_lit(1)),
            ));

            let body = vec![
                var_decl(
                    "__a",
                    TypeNode::BasicType(BasicType::Int),
                    mcall(id("JSON"), "创建数组", vec![]),
                    false,
                ),
                var_decl(
                    "__n",
                    TypeNode::BasicType(BasicType::Int),
                    field_acc(id("__xs"), "长度"),
                    false,
                ),
                var_decl("__i", TypeNode::BasicType(BasicType::Int), int_lit(0), true),
                AstNode::WhileStmt(WhileStatement {
                    condition: Box::new(binop(id("__i"), BinaryOperator::Lt, id("__n"))),
                    body: loop_body,
                    span: Default::default(),
                }),
                AstNode::ReturnStmt(ReturnStatement {
                    value: Some(Box::new(id("__a"))),
                    span: Default::default(),
                }),
            ];

            let f = FunctionDeclaration {
                name: fn_name.clone(),
                type_params: vec![],
                parameters: vec![param(
                    "__xs",
                    TypeNode::ArrayType(ArrayType {
                        element_type: Box::new(elem_ty),
                        size: None,
                    }),
                )],
                return_type: Some(TypeNode::BasicType(BasicType::Int)),
                body,
                visibility: Visibility::Private,
                is_inline: false,
                is_async: false,
                annotations: vec![],
                span: Default::default(),
            };
            let owner_pkg = match elem {
                ElemType::Struct(sub_idx) => self
                    .symbol
                    .struct_def
                    .get(sub_idx as usize)
                    .and_then(|s| s.pkg.clone())
                    .or_else(|| self.current_pkg.clone()),
                _ => self.current_pkg.clone(),
            };
            let old_pkg = self.current_pkg.clone();
            let old_sym_pkg = self.symbol.current_pkg.clone();
            self.current_pkg = owner_pkg.clone();
            self.symbol.current_pkg = owner_pkg.clone();
            let decl_res = self.declare_fn_proto(&f);
            self.current_pkg = old_pkg;
            self.symbol.current_pkg = old_sym_pkg;
            decl_res?;
            self.pending_asks.push((f, owner_pkg));
            Ok(())
        })();

        if let Err(e) = res {
            self.synthesized_asks.remove(&fn_name);
            return Err(e);
        }
        Ok(fn_name)
    }

    /// 合成 `__JSON构字典$<tag>(__d: 字典<字符串, V>): 整数`（返回新 JSON 对象句柄，调用方负责 `JSON.删除`）。
    fn register_json_build_dict(&mut self, v_elem: ElemType) -> Result<String, String> {
        let (tag, v_ty_node) = self.elem_to_type_node(v_elem)?;
        let fn_name = format!("__JSON构字典${}", tag);
        if self.synthesized_asks.contains(&fn_name) {
            return Ok(fn_name);
        }
        self.synthesized_asks.insert(fn_name.clone());

        let res = (|| -> Result<(), String> {
            let mut loop_body: Vec<AstNode> = Vec::new();
            match v_elem {
                ElemType::Int => {
                    loop_body.push(stmt(mcall(
                        id("JSON"),
                        "设置整数",
                        vec![id("__j"), id("__k"), id("__v")],
                    )));
                }
                ElemType::Float => {
                    loop_body.push(stmt(mcall(
                        id("JSON"),
                        "设置浮点数",
                        vec![id("__j"), id("__k"), id("__v")],
                    )));
                }
                ElemType::Pointer => {
                    loop_body.push(stmt(mcall(
                        id("JSON"),
                        "设置字符串",
                        vec![id("__j"), id("__k"), id("__v")],
                    )));
                }
                ElemType::Bool => {
                    loop_body.push(stmt(mcall(
                        id("JSON"),
                        "设置布尔",
                        vec![id("__j"), id("__k"), id("__v")],
                    )));
                }
                ElemType::Struct(sub_idx) => {
                    let sub_fn = self.register_json_build_obj(sub_idx)?;
                    loop_body.push(var_decl(
                        "__sub",
                        TypeNode::BasicType(BasicType::Int),
                        fcall(&sub_fn, vec![id("__v")]),
                        false,
                    ));
                    loop_body.push(stmt(mcall(
                        id("JSON"),
                        "设置对象",
                        vec![id("__j"), id("__k"), id("__sub")],
                    )));
                    loop_body.push(stmt(mcall(id("JSON"), "删除", vec![id("__sub")])));
                }
                _ => return Err(format!("JSON编码：暂不支持字典值类型 {:?}", v_elem)),
            }

            let dict_ty = TypeNode::DictType(DictionaryType {
                key_type: Box::new(TypeNode::BasicType(BasicType::String)),
                value_type: Box::new(v_ty_node),
            });
            let body = vec![
                var_decl(
                    "__j",
                    TypeNode::BasicType(BasicType::Int),
                    mcall(id("JSON"), "创建对象", vec![]),
                    false,
                ),
                AstNode::ForStmt(ForStatement {
                    variable: "__k".to_string(),
                    value_variable: Some("__v".to_string()),
                    range: Box::new(id("__d")),
                    body: loop_body,
                    span: Default::default(),
                }),
                AstNode::ReturnStmt(ReturnStatement {
                    value: Some(Box::new(id("__j"))),
                    span: Default::default(),
                }),
            ];
            let f = FunctionDeclaration {
                name: fn_name.clone(),
                type_params: vec![],
                parameters: vec![param("__d", dict_ty)],
                return_type: Some(TypeNode::BasicType(BasicType::Int)),
                body,
                visibility: Visibility::Private,
                is_inline: false,
                is_async: false,
                annotations: vec![],
                span: Default::default(),
            };
            let owner_pkg = match v_elem {
                ElemType::Struct(sub_idx) => self
                    .symbol
                    .struct_def
                    .get(sub_idx as usize)
                    .and_then(|s| s.pkg.clone())
                    .or_else(|| self.current_pkg.clone()),
                _ => self.current_pkg.clone(),
            };
            let old_pkg = self.current_pkg.clone();
            let old_sym_pkg = self.symbol.current_pkg.clone();
            self.current_pkg = owner_pkg.clone();
            self.symbol.current_pkg = owner_pkg.clone();
            let decl_res = self.declare_fn_proto(&f);
            self.current_pkg = old_pkg;
            self.symbol.current_pkg = old_sym_pkg;
            decl_res?;
            self.pending_asks.push((f, owner_pkg));
            Ok(())
        })();

        if let Err(e) = res {
            self.synthesized_asks.remove(&fn_name);
            return Err(e);
        }
        Ok(fn_name)
    }

    /// 合成 `__JSON解字典句柄$<tag>(__o: 整数): 字典<字符串, V>`（不删除 `__o`，由调用方管理）。
    pub(super) fn register_json_decode_dict_handle(
        &mut self,
        v_elem: ElemType,
    ) -> Result<String, String> {
        let (tag, v_ty_node) = self.elem_to_type_node(v_elem)?;
        let fn_name = format!("__JSON解字典句柄${}", tag);
        if self.synthesized_asks.contains(&fn_name) {
            return Ok(fn_name);
        }
        self.synthesized_asks.insert(fn_name.clone());

        let res = (|| -> Result<(), String> {
            let dict_ty = TypeNode::DictType(DictionaryType {
                key_type: Box::new(TypeNode::BasicType(BasicType::String)),
                value_type: Box::new(v_ty_node.clone()),
            });
            let mut item_stmts: Vec<AstNode> = vec![var_decl(
                "__k",
                TypeNode::BasicType(BasicType::String),
                AstNode::IndexExpr(ArrayAccessExpression {
                    array: Box::new(id("__键表")),
                    index: Box::new(id("__i")),
                    span: Default::default(),
                }),
                false,
            )];
            let assign_entry = |val_expr: AstNode| {
                stmt(AstNode::AssignExpr(AssignmentExpression {
                    target: Box::new(AstNode::IndexExpr(ArrayAccessExpression {
                        array: Box::new(id("__出")),
                        index: Box::new(id("__k")),
                        span: Default::default(),
                    })),
                    value: Box::new(val_expr),
                    span: Default::default(),
                }))
            };
            match v_elem {
                ElemType::Int => {
                    item_stmts.push(assign_entry(mcall(
                        id("JSON"),
                        "获取整数",
                        vec![id("__o"), id("__k")],
                    )));
                }
                ElemType::Float => {
                    item_stmts.push(assign_entry(mcall(
                        id("JSON"),
                        "获取浮点数",
                        vec![id("__o"), id("__k")],
                    )));
                }
                ElemType::Pointer => {
                    item_stmts.push(assign_entry(mcall(
                        id("JSON"),
                        "获取字符串",
                        vec![id("__o"), id("__k")],
                    )));
                }
                ElemType::Bool => {
                    item_stmts.push(assign_entry(binop(
                        mcall(id("JSON"), "获取布尔", vec![id("__o"), id("__k")]),
                        BinaryOperator::Ne,
                        int_lit(0),
                    )));
                }
                ElemType::Struct(sub_idx) => {
                    item_stmts.push(var_decl(
                        "__sub",
                        TypeNode::BasicType(BasicType::Int),
                        mcall(id("JSON"), "获取对象", vec![id("__o"), id("__k")]),
                        false,
                    ));
                    item_stmts.push(assign_entry(AstNode::StructInitExpr(
                        self.ask_build_struct(sub_idx, id("__sub"))?,
                    )));
                    item_stmts.push(AstNode::IfStmt(IfStatement {
                        condition: Box::new(binop(id("__sub"), BinaryOperator::Gt, int_lit(0))),
                        then_branch: vec![stmt(mcall(id("JSON"), "删除", vec![id("__sub")]))],
                        else_branch: None,
                        span: Default::default(),
                    }));
                }
                _ => return Err(format!("JSON解码：暂不支持字典值类型 {:?}", v_elem)),
            }
            item_stmts.push(assign_stmt(
                "__i",
                binop(id("__i"), BinaryOperator::Add, int_lit(1)),
            ));

            let body = vec![
                var_decl(
                    "__出",
                    dict_ty.clone(),
                    AstNode::DictNewExpr(DictCreateExpression {
                        key_type: TypeNode::BasicType(BasicType::String),
                        value_type: v_ty_node,
                        entries: vec![],
                        span: Default::default(),
                    }),
                    true,
                ),
                AstNode::IfStmt(IfStatement {
                    condition: Box::new(binop(id("__o"), BinaryOperator::Gt, int_lit(0))),
                    then_branch: vec![
                        var_decl(
                            "__键表",
                            TypeNode::ArrayType(ArrayType {
                                element_type: Box::new(TypeNode::BasicType(BasicType::String)),
                                size: None,
                            }),
                            mcall(id("JSON"), "键列表", vec![id("__o")]),
                            false,
                        ),
                        var_decl(
                            "__n",
                            TypeNode::BasicType(BasicType::Int),
                            fcall("长度", vec![id("__键表")]),
                            false,
                        ),
                        var_decl("__i", TypeNode::BasicType(BasicType::Int), int_lit(0), true),
                        AstNode::WhileStmt(WhileStatement {
                            condition: Box::new(binop(id("__i"), BinaryOperator::Lt, id("__n"))),
                            body: item_stmts,
                            span: Default::default(),
                        }),
                    ],
                    else_branch: None,
                    span: Default::default(),
                }),
                AstNode::ReturnStmt(ReturnStatement {
                    value: Some(Box::new(id("__出"))),
                    span: Default::default(),
                }),
            ];
            let f = FunctionDeclaration {
                name: fn_name.clone(),
                type_params: vec![],
                parameters: vec![param("__o", TypeNode::BasicType(BasicType::Int))],
                return_type: Some(dict_ty),
                body,
                visibility: Visibility::Private,
                is_inline: false,
                is_async: false,
                annotations: vec![],
                span: Default::default(),
            };
            let owner_pkg = match v_elem {
                ElemType::Struct(sub_idx) => self
                    .symbol
                    .struct_def
                    .get(sub_idx as usize)
                    .and_then(|s| s.pkg.clone())
                    .or_else(|| self.current_pkg.clone()),
                _ => self.current_pkg.clone(),
            };
            let old_pkg = self.current_pkg.clone();
            let old_sym_pkg = self.symbol.current_pkg.clone();
            self.current_pkg = owner_pkg.clone();
            self.symbol.current_pkg = owner_pkg.clone();
            let decl_res = self.declare_fn_proto(&f);
            self.current_pkg = old_pkg;
            self.symbol.current_pkg = old_sym_pkg;
            decl_res?;
            self.pending_asks.push((f, owner_pkg));
            Ok(())
        })();

        if let Err(e) = res {
            self.synthesized_asks.remove(&fn_name);
            return Err(e);
        }
        Ok(fn_name)
    }

    /// 合成 `__JSON解字典字段$<tag>(__父: 整数, __键: 字符串): 字典<字符串, V>`（自动释放子对象句柄）。
    pub(super) fn register_json_decode_dict_field(
        &mut self,
        v_elem: ElemType,
    ) -> Result<String, String> {
        let (tag, v_ty_node) = self.elem_to_type_node(v_elem)?;
        let fn_name = format!("__JSON解字典字段${}", tag);
        if self.synthesized_asks.contains(&fn_name) {
            return Ok(fn_name);
        }
        let decode_fn = self.register_json_decode_dict_handle(v_elem)?;
        let dict_ty = TypeNode::DictType(DictionaryType {
            key_type: Box::new(TypeNode::BasicType(BasicType::String)),
            value_type: Box::new(v_ty_node),
        });
        let body = vec![
            var_decl(
                "__sub",
                TypeNode::BasicType(BasicType::Int),
                mcall(id("JSON"), "获取对象", vec![id("__父"), id("__键")]),
                false,
            ),
            var_decl(
                "__出",
                dict_ty.clone(),
                fcall(&decode_fn, vec![id("__sub")]),
                false,
            ),
            AstNode::IfStmt(IfStatement {
                condition: Box::new(binop(id("__sub"), BinaryOperator::Gt, int_lit(0))),
                then_branch: vec![stmt(mcall(id("JSON"), "删除", vec![id("__sub")]))],
                else_branch: None,
                span: Default::default(),
            }),
            AstNode::ReturnStmt(ReturnStatement {
                value: Some(Box::new(id("__出"))),
                span: Default::default(),
            }),
        ];
        let f = FunctionDeclaration {
            name: fn_name.clone(),
            type_params: vec![],
            parameters: vec![
                param("__父", TypeNode::BasicType(BasicType::Int)),
                param("__键", TypeNode::BasicType(BasicType::String)),
            ],
            return_type: Some(dict_ty),
            body,
            visibility: Visibility::Private,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        let owner_pkg = match v_elem {
            ElemType::Struct(sub_idx) => self
                .symbol
                .struct_def
                .get(sub_idx as usize)
                .and_then(|s| s.pkg.clone())
                .or_else(|| self.current_pkg.clone()),
            _ => self.current_pkg.clone(),
        };
        let old_pkg = self.current_pkg.clone();
        let old_sym_pkg = self.symbol.current_pkg.clone();
        self.current_pkg = owner_pkg.clone();
        self.symbol.current_pkg = owner_pkg.clone();
        let decl_res = self.declare_fn_proto(&f);
        self.current_pkg = old_pkg;
        self.symbol.current_pkg = old_sym_pkg;
        decl_res?;
        self.pending_asks.push((f, owner_pkg));
        self.synthesized_asks.insert(fn_name.clone());
        Ok(fn_name)
    }

    /// `JSON编码(值) -> 字符串`：编译期按值的静态类型合成序列化辅助函数，自动释放 JSON 句柄。
    pub(super) fn register_json_encode(
        &mut self,
        call: &FunctionCallExpression,
    ) -> Result<FunctionCallExpression, String> {
        if call.arguments.len() != 1 {
            return Err("JSON编码(值) 需要正好 1 个实参".to_string());
        }
        let ty = infer_expr_type(&call.arguments[0], &self.symbol);
        match ty {
            QiType::Struct(idx) => {
                let fn_name = format!("__JSON编码$s{}", idx);
                let rewritten = FunctionCallExpression {
                    module_qualifier: None,
                    callee: fn_name.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span,
                };
                if self.synthesized_asks.contains(&fn_name) {
                    return Ok(rewritten);
                }
                let ctor_fn = self.register_json_build_obj(idx)?;
                let info = self.symbol.struct_def[idx as usize].clone();
                let body = vec![
                    var_decl(
                        "__h",
                        TypeNode::BasicType(BasicType::Int),
                        fcall(&ctor_fn, vec![id("__v")]),
                        false,
                    ),
                    var_decl(
                        "__s",
                        TypeNode::BasicType(BasicType::String),
                        mcall(id("JSON"), "转字符串", vec![id("__h")]),
                        false,
                    ),
                    stmt(mcall(id("JSON"), "删除", vec![id("__h")])),
                    AstNode::ReturnStmt(ReturnStatement {
                        value: Some(Box::new(id("__s"))),
                        span: Default::default(),
                    }),
                ];
                let f = FunctionDeclaration {
                    name: fn_name.clone(),
                    type_params: vec![],
                    parameters: vec![param("__v", TypeNode::CustomType(info.name.clone()))],
                    return_type: Some(TypeNode::BasicType(BasicType::String)),
                    body,
                    visibility: Visibility::Private,
                    is_inline: false,
                    is_async: false,
                    annotations: vec![],
                    span: Default::default(),
                };
                let owner_pkg = info.pkg.clone().or_else(|| self.current_pkg.clone());
                let old_pkg = self.current_pkg.clone();
                let old_sym_pkg = self.symbol.current_pkg.clone();
                self.current_pkg = owner_pkg.clone();
                self.symbol.current_pkg = owner_pkg.clone();
                let decl_res = self.declare_fn_proto(&f);
                self.current_pkg = old_pkg;
                self.symbol.current_pkg = old_sym_pkg;
                decl_res?;
                self.pending_asks.push((f, owner_pkg));
                self.synthesized_asks.insert(fn_name);
                Ok(rewritten)
            }
            QiType::Array(elem) => {
                let (tag, elem_ty) = self.elem_to_type_node(elem)?;
                let fn_name = format!("__JSON编码$arr_{}", tag);
                let rewritten = FunctionCallExpression {
                    module_qualifier: None,
                    callee: fn_name.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span,
                };
                if self.synthesized_asks.contains(&fn_name) {
                    return Ok(rewritten);
                }
                let ctor_fn = self.register_json_build_arr(elem)?;
                let body = vec![
                    var_decl(
                        "__h",
                        TypeNode::BasicType(BasicType::Int),
                        fcall(&ctor_fn, vec![id("__xs")]),
                        false,
                    ),
                    var_decl(
                        "__s",
                        TypeNode::BasicType(BasicType::String),
                        mcall(id("JSON"), "转字符串", vec![id("__h")]),
                        false,
                    ),
                    stmt(mcall(id("JSON"), "删除", vec![id("__h")])),
                    AstNode::ReturnStmt(ReturnStatement {
                        value: Some(Box::new(id("__s"))),
                        span: Default::default(),
                    }),
                ];
                let f = FunctionDeclaration {
                    name: fn_name.clone(),
                    type_params: vec![],
                    parameters: vec![param(
                        "__xs",
                        TypeNode::ArrayType(ArrayType {
                            element_type: Box::new(elem_ty),
                            size: None,
                        }),
                    )],
                    return_type: Some(TypeNode::BasicType(BasicType::String)),
                    body,
                    visibility: Visibility::Private,
                    is_inline: false,
                    is_async: false,
                    annotations: vec![],
                    span: Default::default(),
                };
                let owner_pkg = match elem {
                    ElemType::Struct(sub_idx) => self
                        .symbol
                        .struct_def
                        .get(sub_idx as usize)
                        .and_then(|s| s.pkg.clone())
                        .or_else(|| self.current_pkg.clone()),
                    _ => self.current_pkg.clone(),
                };
                let old_pkg = self.current_pkg.clone();
                let old_sym_pkg = self.symbol.current_pkg.clone();
                self.current_pkg = owner_pkg.clone();
                self.symbol.current_pkg = owner_pkg.clone();
                let decl_res = self.declare_fn_proto(&f);
                self.current_pkg = old_pkg;
                self.symbol.current_pkg = old_sym_pkg;
                decl_res?;
                self.pending_asks.push((f, owner_pkg));
                self.synthesized_asks.insert(fn_name);
                Ok(rewritten)
            }
            QiType::Int => Ok(FunctionCallExpression {
                module_qualifier: None,
                callee: "整数转字符串".to_string(),
                type_arguments: vec![],
                arguments: call.arguments.clone(),
                span: call.span,
            }),
            QiType::Float => Ok(FunctionCallExpression {
                module_qualifier: None,
                callee: "浮点数转字符串".to_string(),
                type_arguments: vec![],
                arguments: call.arguments.clone(),
                span: call.span,
            }),
            QiType::Bool => {
                let fn_name = "__JSON编码$布尔".to_string();
                let rewritten = FunctionCallExpression {
                    module_qualifier: None,
                    callee: fn_name.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span,
                };
                if !self.synthesized_asks.contains(&fn_name) {
                    let body = vec![
                        AstNode::IfStmt(IfStatement {
                            condition: Box::new(id("__b")),
                            then_branch: vec![AstNode::ReturnStmt(ReturnStatement {
                                value: Some(Box::new(str_lit("true"))),
                                span: Default::default(),
                            })],
                            else_branch: None,
                            span: Default::default(),
                        }),
                        AstNode::ReturnStmt(ReturnStatement {
                            value: Some(Box::new(str_lit("false"))),
                            span: Default::default(),
                        }),
                    ];
                    let f = FunctionDeclaration {
                        name: fn_name.clone(),
                        type_params: vec![],
                        parameters: vec![param("__b", TypeNode::BasicType(BasicType::Bool))],
                        return_type: Some(TypeNode::BasicType(BasicType::String)),
                        body,
                        visibility: Visibility::Private,
                        is_inline: false,
                        is_async: false,
                        annotations: vec![],
                        span: Default::default(),
                    };
                    self.declare_fn_proto(&f)?;
                    self.pending_asks.push((f, self.current_pkg.clone()));
                    self.synthesized_asks.insert(fn_name);
                }
                Ok(rewritten)
            }
            QiType::String => {
                let fn_name = "__JSON编码$字符串".to_string();
                let rewritten = FunctionCallExpression {
                    module_qualifier: None,
                    callee: fn_name.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span,
                };
                if !self.synthesized_asks.contains(&fn_name) {
                    let body = vec![
                        var_decl(
                            "__a",
                            TypeNode::BasicType(BasicType::Int),
                            mcall(id("JSON"), "创建数组", vec![]),
                            false,
                        ),
                        stmt(mcall(id("JSON"), "数组添加字符串", vec![id("__a"), id("__s")])),
                        var_decl(
                            "__raw",
                            TypeNode::BasicType(BasicType::String),
                            mcall(id("JSON"), "转字符串", vec![id("__a")]),
                            false,
                        ),
                        stmt(mcall(id("JSON"), "删除", vec![id("__a")])),
                        var_decl(
                            "__n",
                            TypeNode::BasicType(BasicType::Int),
                            mcall(id("字符串"), "字节长度", vec![id("__raw")]),
                            false,
                        ),
                        AstNode::ReturnStmt(ReturnStatement {
                            value: Some(Box::new(mcall(
                                id("字符串"),
                                "子串",
                                vec![
                                    id("__raw"),
                                    int_lit(1),
                                    binop(id("__n"), BinaryOperator::Sub, int_lit(2)),
                                ],
                            ))),
                            span: Default::default(),
                        }),
                    ];
                    let f = FunctionDeclaration {
                        name: fn_name.clone(),
                        type_params: vec![],
                        parameters: vec![param("__s", TypeNode::BasicType(BasicType::String))],
                        return_type: Some(TypeNode::BasicType(BasicType::String)),
                        body,
                        visibility: Visibility::Private,
                        is_inline: false,
                        is_async: false,
                        annotations: vec![],
                        span: Default::default(),
                    };
                    self.declare_fn_proto(&f)?;
                    self.pending_asks.push((f, self.current_pkg.clone()));
                    self.synthesized_asks.insert(fn_name);
                }
                Ok(rewritten)
            }
            QiType::Enum(eidx) => {
                let ei = self
                    .symbol
                    .enum_def
                    .get(eidx as usize)
                    .ok_or_else(|| "JSON编码：枚举未登记".to_string())?
                    .clone();
                let fn_name = format!("__JSON编码$e{}", eidx);
                let rewritten = FunctionCallExpression {
                    module_qualifier: None,
                    callee: fn_name.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span,
                };
                if !self.synthesized_asks.contains(&fn_name) {
                    let mut arms: Vec<MatchArm> = Vec::new();
                    for v in &ei.variant {
                        arms.push(MatchArm {
                            pattern: MatchPattern::Binding(v.name.clone()),
                            guard: None,
                            body: vec![AstNode::ReturnStmt(ReturnStatement {
                                value: Some(Box::new(str_lit(&format!("\"{}\"", v.name)))),
                                span: Default::default(),
                            })],
                            span: Default::default(),
                        });
                    }
                    let body = vec![
                        AstNode::MatchExpr(MatchExpression {
                            value: Box::new(id("__e")),
                            arms,
                            span: Default::default(),
                        }),
                        AstNode::ReturnStmt(ReturnStatement {
                            value: Some(Box::new(str_lit("\"\""))),
                            span: Default::default(),
                        }),
                    ];
                    let f = FunctionDeclaration {
                        name: fn_name.clone(),
                        type_params: vec![],
                        parameters: vec![param("__e", TypeNode::CustomType(ei.name.clone()))],
                        return_type: Some(TypeNode::BasicType(BasicType::String)),
                        body,
                        visibility: Visibility::Private,
                        is_inline: false,
                        is_async: false,
                        annotations: vec![],
                        span: Default::default(),
                    };
                    self.declare_fn_proto(&f)?;
                    self.pending_asks.push((f, self.current_pkg.clone()));
                    self.synthesized_asks.insert(fn_name);
                }
                Ok(rewritten)
            }
            QiType::Dict(_) => {
                let Some((k_elem, v_elem)) = ty.dict_key_val() else {
                    return Err("JSON编码：字典类型未登记".to_string());
                };
                if k_elem != ElemType::Pointer {
                    return Err(
                        "JSON编码：仅支持 字典<字符串, V>（JSON 对象键必须为字符串）".to_string(),
                    );
                }
                let (tag, v_ty_node) = self.elem_to_type_node(v_elem)?;
                let fn_name = format!("__JSON编码$dict_{}", tag);
                let rewritten = FunctionCallExpression {
                    module_qualifier: None,
                    callee: fn_name.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span,
                };
                if self.synthesized_asks.contains(&fn_name) {
                    return Ok(rewritten);
                }
                let build_fn = self.register_json_build_dict(v_elem)?;
                let dict_ty = TypeNode::DictType(DictionaryType {
                    key_type: Box::new(TypeNode::BasicType(BasicType::String)),
                    value_type: Box::new(v_ty_node),
                });
                let body = vec![
                    var_decl(
                        "__j",
                        TypeNode::BasicType(BasicType::Int),
                        fcall(&build_fn, vec![id("__d")]),
                        false,
                    ),
                    var_decl(
                        "__出",
                        TypeNode::BasicType(BasicType::String),
                        mcall(id("JSON"), "转字符串", vec![id("__j")]),
                        false,
                    ),
                    stmt(mcall(id("JSON"), "删除", vec![id("__j")])),
                    AstNode::ReturnStmt(ReturnStatement {
                        value: Some(Box::new(id("__出"))),
                        span: Default::default(),
                    }),
                ];
                let f = FunctionDeclaration {
                    name: fn_name.clone(),
                    type_params: vec![],
                    parameters: vec![param("__d", dict_ty)],
                    return_type: Some(TypeNode::BasicType(BasicType::String)),
                    body,
                    visibility: Visibility::Private,
                    is_inline: false,
                    is_async: false,
                    annotations: vec![],
                    span: Default::default(),
                };
                let owner_pkg = match v_elem {
                    ElemType::Struct(sub_idx) => self
                        .symbol
                        .struct_def
                        .get(sub_idx as usize)
                        .and_then(|s| s.pkg.clone())
                        .or_else(|| self.current_pkg.clone()),
                    _ => self.current_pkg.clone(),
                };
                let old_pkg = self.current_pkg.clone();
                let old_sym_pkg = self.symbol.current_pkg.clone();
                self.current_pkg = owner_pkg.clone();
                self.symbol.current_pkg = owner_pkg.clone();
                let decl_res = self.declare_fn_proto(&f);
                self.current_pkg = old_pkg;
                self.symbol.current_pkg = old_sym_pkg;
                decl_res?;
                self.pending_asks.push((f, owner_pkg));
                self.synthesized_asks.insert(fn_name);
                Ok(rewritten)
            }
            other => Err(format!(
                "JSON编码：暂不支持类型 {:?}（支持 结构体/数组/字典<字符串,V>/无载荷枚举/整数/浮点数/布尔/字符串）",
                other
            )),
        }
    }

    /// `JSON解码::<T>(文本: 字符串) -> T`：从 JSON 字符串直接反序列化为强类型结构体或数组，
    /// 并自动 `JSON.删除` 内部临时句柄，零句柄泄漏。
    pub(super) fn register_json_decode(
        &mut self,
        call: &FunctionCallExpression,
    ) -> Result<FunctionCallExpression, String> {
        if call.arguments.len() != 1 {
            return Err("JSON解码::<T>(文本) 需要正好 1 个字符串实参".to_string());
        }
        let target_ty = self.symbol.resolve_type(&call.type_arguments[0]);
        match target_ty {
            QiType::Struct(idx) => {
                let info = self
                    .symbol
                    .struct_def
                    .get(idx as usize)
                    .ok_or_else(|| "JSON解码：结构体未登记".to_string())?
                    .clone();
                let fn_name = format!("__JSON解码$s{}", idx);
                let rewritten = FunctionCallExpression {
                    module_qualifier: None,
                    callee: fn_name.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span,
                };
                if self.synthesized_asks.contains(&fn_name) {
                    return Ok(rewritten);
                }
                let body = vec![
                    var_decl(
                        "__j",
                        TypeNode::BasicType(BasicType::Int),
                        mcall(id("JSON"), "解码", vec![id("__文本")]),
                        false,
                    ),
                    var_decl(
                        "__出",
                        TypeNode::CustomType(info.name.clone()),
                        AstNode::StructInitExpr(self.ask_build_struct(idx, id("__j"))?),
                        false,
                    ),
                    stmt(mcall(id("JSON"), "删除", vec![id("__j")])),
                    AstNode::ReturnStmt(ReturnStatement {
                        value: Some(Box::new(id("__出"))),
                        span: Default::default(),
                    }),
                ];
                let f = FunctionDeclaration {
                    name: fn_name.clone(),
                    type_params: vec![],
                    parameters: vec![param("__文本", TypeNode::BasicType(BasicType::String))],
                    return_type: Some(TypeNode::CustomType(info.name.clone())),
                    body,
                    visibility: Visibility::Private,
                    is_inline: false,
                    is_async: false,
                    annotations: vec![],
                    span: Default::default(),
                };
                let owner_pkg = info.pkg.clone().or_else(|| self.current_pkg.clone());
                let old_pkg = self.current_pkg.clone();
                let old_sym_pkg = self.symbol.current_pkg.clone();
                self.current_pkg = owner_pkg.clone();
                self.symbol.current_pkg = owner_pkg.clone();
                let decl_res = self.declare_fn_proto(&f);
                self.current_pkg = old_pkg;
                self.symbol.current_pkg = old_sym_pkg;
                decl_res?;
                self.pending_asks.push((f, owner_pkg));
                self.synthesized_asks.insert(fn_name);
                Ok(rewritten)
            }
            QiType::Array(elem) => {
                let (tag, elem_ty) = self.elem_to_type_node(elem)?;
                let fn_name = format!("__JSON解码$arr_{}", tag);
                let rewritten = FunctionCallExpression {
                    module_qualifier: None,
                    callee: fn_name.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span,
                };
                if self.synthesized_asks.contains(&fn_name) {
                    return Ok(rewritten);
                }
                let arr_ty = TypeNode::ArrayType(ArrayType {
                    element_type: Box::new(elem_ty.clone()),
                    size: None,
                });
                let body = if let ElemType::Struct(sub_idx) = elem {
                    let sub_arr_fn = self.register_ask_array(sub_idx)?;
                    vec![
                        var_decl(
                            "__a",
                            TypeNode::BasicType(BasicType::Int),
                            mcall(id("JSON"), "解码", vec![id("__文本")]),
                            false,
                        ),
                        var_decl(
                            "__出",
                            arr_ty.clone(),
                            fcall(&sub_arr_fn, vec![id("__a")]),
                            false,
                        ),
                        stmt(mcall(id("JSON"), "删除", vec![id("__a")])),
                        AstNode::ReturnStmt(ReturnStatement {
                            value: Some(Box::new(id("__出"))),
                            span: Default::default(),
                        }),
                    ]
                } else {
                    let item_get = match elem {
                        ElemType::Int => {
                            mcall(id("JSON"), "数组获取整数", vec![id("__a"), id("__i")])
                        }
                        ElemType::Float => {
                            mcall(id("JSON"), "数组获取浮点数", vec![id("__a"), id("__i")])
                        }
                        ElemType::Pointer => {
                            mcall(id("JSON"), "数组获取字符串", vec![id("__a"), id("__i")])
                        }
                        ElemType::Bool => binop(
                            mcall(id("JSON"), "数组获取布尔", vec![id("__a"), id("__i")]),
                            BinaryOperator::Ne,
                            int_lit(0),
                        ),
                        _ => return Err(format!("JSON解码：暂不支持数组元素类型 {:?}", elem)),
                    };
                    vec![
                        var_decl(
                            "__a",
                            TypeNode::BasicType(BasicType::Int),
                            mcall(id("JSON"), "解码", vec![id("__文本")]),
                            false,
                        ),
                        var_decl(
                            "__n",
                            TypeNode::BasicType(BasicType::Int),
                            mcall(id("JSON"), "数组长度", vec![id("__a")]),
                            false,
                        ),
                        var_decl(
                            "__出",
                            arr_ty.clone(),
                            AstNode::ArrayNewExpr(ArrayCreateExpression {
                                element_type: arr_ty.clone(),
                                length: Box::new(id("__n")),
                                span: Default::default(),
                            }),
                            false,
                        ),
                        var_decl("__i", TypeNode::BasicType(BasicType::Int), int_lit(0), true),
                        AstNode::WhileStmt(WhileStatement {
                            condition: Box::new(binop(id("__i"), BinaryOperator::Lt, id("__n"))),
                            body: vec![
                                stmt(AstNode::AssignExpr(AssignmentExpression {
                                    target: Box::new(AstNode::IndexExpr(ArrayAccessExpression {
                                        array: Box::new(id("__出")),
                                        index: Box::new(id("__i")),
                                        span: Default::default(),
                                    })),
                                    value: Box::new(item_get),
                                    span: Default::default(),
                                })),
                                assign_stmt(
                                    "__i",
                                    binop(id("__i"), BinaryOperator::Add, int_lit(1)),
                                ),
                            ],
                            span: Default::default(),
                        }),
                        stmt(mcall(id("JSON"), "删除", vec![id("__a")])),
                        AstNode::ReturnStmt(ReturnStatement {
                            value: Some(Box::new(id("__出"))),
                            span: Default::default(),
                        }),
                    ]
                };
                let f = FunctionDeclaration {
                    name: fn_name.clone(),
                    type_params: vec![],
                    parameters: vec![param("__文本", TypeNode::BasicType(BasicType::String))],
                    return_type: Some(arr_ty),
                    body,
                    visibility: Visibility::Private,
                    is_inline: false,
                    is_async: false,
                    annotations: vec![],
                    span: Default::default(),
                };
                let owner_pkg = match elem {
                    ElemType::Struct(sub_idx) => self
                        .symbol
                        .struct_def
                        .get(sub_idx as usize)
                        .and_then(|s| s.pkg.clone())
                        .or_else(|| self.current_pkg.clone()),
                    _ => self.current_pkg.clone(),
                };
                let old_pkg = self.current_pkg.clone();
                let old_sym_pkg = self.symbol.current_pkg.clone();
                self.current_pkg = owner_pkg.clone();
                self.symbol.current_pkg = owner_pkg.clone();
                let decl_res = self.declare_fn_proto(&f);
                self.current_pkg = old_pkg;
                self.symbol.current_pkg = old_sym_pkg;
                decl_res?;
                self.pending_asks.push((f, owner_pkg));
                self.synthesized_asks.insert(fn_name);
                Ok(rewritten)
            }
            QiType::Dict(_) => {
                let Some((k_elem, v_elem)) = target_ty.dict_key_val() else {
                    return Err("JSON解码：字典类型未登记".to_string());
                };
                if k_elem != ElemType::Pointer {
                    return Err(
                        "JSON解码：仅支持 字典<字符串, V>（JSON 对象键必须为字符串）".to_string(),
                    );
                }
                let (tag, v_ty_node) = self.elem_to_type_node(v_elem)?;
                let fn_name = format!("__JSON解码$dict_{}", tag);
                let rewritten = FunctionCallExpression {
                    module_qualifier: None,
                    callee: fn_name.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span,
                };
                if self.synthesized_asks.contains(&fn_name) {
                    return Ok(rewritten);
                }
                let decode_handle_fn = self.register_json_decode_dict_handle(v_elem)?;
                let dict_ty = TypeNode::DictType(DictionaryType {
                    key_type: Box::new(TypeNode::BasicType(BasicType::String)),
                    value_type: Box::new(v_ty_node),
                });
                let body = vec![
                    var_decl(
                        "__o",
                        TypeNode::BasicType(BasicType::Int),
                        mcall(id("JSON"), "解码", vec![id("__文本")]),
                        false,
                    ),
                    var_decl(
                        "__出",
                        dict_ty.clone(),
                        fcall(&decode_handle_fn, vec![id("__o")]),
                        false,
                    ),
                    AstNode::IfStmt(IfStatement {
                        condition: Box::new(binop(id("__o"), BinaryOperator::Gt, int_lit(0))),
                        then_branch: vec![stmt(mcall(id("JSON"), "删除", vec![id("__o")]))],
                        else_branch: None,
                        span: Default::default(),
                    }),
                    AstNode::ReturnStmt(ReturnStatement {
                        value: Some(Box::new(id("__出"))),
                        span: Default::default(),
                    }),
                ];
                let f = FunctionDeclaration {
                    name: fn_name.clone(),
                    type_params: vec![],
                    parameters: vec![param("__文本", TypeNode::BasicType(BasicType::String))],
                    return_type: Some(dict_ty),
                    body,
                    visibility: Visibility::Private,
                    is_inline: false,
                    is_async: false,
                    annotations: vec![],
                    span: Default::default(),
                };
                let owner_pkg = match v_elem {
                    ElemType::Struct(sub_idx) => self
                        .symbol
                        .struct_def
                        .get(sub_idx as usize)
                        .and_then(|s| s.pkg.clone())
                        .or_else(|| self.current_pkg.clone()),
                    _ => self.current_pkg.clone(),
                };
                let old_pkg = self.current_pkg.clone();
                let old_sym_pkg = self.symbol.current_pkg.clone();
                self.current_pkg = owner_pkg.clone();
                self.symbol.current_pkg = owner_pkg.clone();
                let decl_res = self.declare_fn_proto(&f);
                self.current_pkg = old_pkg;
                self.symbol.current_pkg = old_sym_pkg;
                decl_res?;
                self.pending_asks.push((f, owner_pkg));
                self.synthesized_asks.insert(fn_name);
                Ok(rewritten)
            }
            other => Err(format!(
                "JSON解码::<T> 的 T 必须是结构体、数组或 字典<字符串, V> 类型（当前为 {:?}）",
                other
            )),
        }
    }

    /// JSON Schema subset describing `ty`, consumed by the runtime's `JSON.校验`.
    fn json_shape_schema(&self, ty: QiType, depth: u32) -> Result<String, String> {
        if depth > 8 {
            return Err("尝试JSON解码：结构体嵌套超过 8 层（疑似自引用）".to_string());
        }
        let quote = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string());
        Ok(match ty {
            QiType::Int => "{\"type\":\"integer\"}".to_string(),
            QiType::Float => "{\"type\":\"number\"}".to_string(),
            QiType::String => "{\"type\":\"string\"}".to_string(),
            QiType::Bool => "{\"type\":\"boolean\"}".to_string(),
            QiType::Array(elem) => format!(
                "{{\"type\":\"array\",\"items\":{}}}",
                self.json_shape_schema(json_elem_type(elem)?, depth + 1)?
            ),
            QiType::Dict(_) => {
                let (_, value) = ty
                    .dict_key_val()
                    .ok_or_else(|| "尝试JSON解码：字典类型未登记".to_string())?;
                format!(
                    "{{\"type\":\"object\",\"additionalProperties\":{}}}",
                    self.json_shape_schema(json_elem_type(value)?, depth + 1)?
                )
            }
            QiType::Enum(idx) | QiType::BoxedEnum(idx) => {
                if let Some(inner) = self.option_inner_type(idx) {
                    return Ok(nullable(self.json_shape_schema(inner, depth + 1)?));
                }
                let info = self
                    .symbol
                    .enum_def
                    .get(idx as usize)
                    .ok_or_else(|| "尝试JSON解码：枚举未登记".to_string())?;
                if info.boxed {
                    return Err(format!(
                        "尝试JSON解码：暂不支持带载荷枚举「{}」，请改用 JSON解码",
                        info.name
                    ));
                }
                let names: Vec<String> = info.variant.iter().map(|v| quote(&v.name)).collect();
                format!("{{\"type\":\"string\",\"enum\":[{}]}}", names.join(","))
            }
            QiType::Struct(idx) => {
                let info = self
                    .symbol
                    .struct_def
                    .get(idx as usize)
                    .ok_or_else(|| "尝试JSON解码：结构体未登记".to_string())?;
                let mut properties = Vec::new();
                let mut required = Vec::new();
                for (i, (name, ty)) in info.field_name.iter().zip(&info.field_types).enumerate() {
                    let mut schema = self.json_shape_schema(*ty, depth + 1)?;
                    let is_option = matches!(ty, QiType::Enum(e) | QiType::BoxedEnum(e)
                        if self.option_inner_type(*e).is_some());
                    if is_option {
                        // already nullable, and may be absent
                    } else if info.field_optional.get(i).copied().unwrap_or(false) {
                        schema = nullable(schema);
                    } else {
                        required.push(quote(name));
                    }
                    properties.push(format!("{}:{}", quote(name), schema));
                }
                format!(
                    "{{\"type\":\"object\",\"properties\":{{{}}},\"required\":[{}]}}",
                    properties.join(","),
                    required.join(",")
                )
            }
            other => return Err(format!("尝试JSON解码：暂不支持类型 {:?}", other)),
        })
    }

    /// `尝试JSON解码::<T>(文本) -> 结果<T, 字符串>`: checks the text against T's shape first,
    /// so a missing or mistyped field is `败("字段：原因")` instead of a silent 0 / "".
    pub(super) fn register_try_json_decode(
        &mut self,
        call: &FunctionCallExpression,
    ) -> Result<FunctionCallExpression, String> {
        if call.arguments.len() != 1 {
            return Err("尝试JSON解码::<T>(文本) 需要正好 1 个字符串实参".to_string());
        }
        let target = self.symbol.resolve_type(&call.type_arguments[0]);
        let schema = self.json_shape_schema(target, 0)?;
        let decode = self.register_json_decode(&FunctionCallExpression {
            module_qualifier: None,
            callee: "JSON解码".to_string(),
            type_arguments: call.type_arguments.clone(),
            arguments: vec![id("__文本")],
            span: Default::default(),
        })?;
        let fn_name = decode.callee.replacen("__JSON解码", "__尝试JSON解码", 1);
        let rewritten = FunctionCallExpression {
            module_qualifier: None,
            callee: fn_name.clone(),
            type_arguments: vec![],
            arguments: call.arguments.clone(),
            span: call.span,
        };
        if self.synthesized_asks.contains(&fn_name) {
            return Ok(rewritten);
        }
        let return_value = |value: AstNode| {
            AstNode::ReturnStmt(ReturnStatement {
                value: Some(Box::new(value)),
                span: Default::default(),
            })
        };
        let string_ty = || TypeNode::BasicType(BasicType::String);
        let ok_type = self
            .qi_type_to_type_node(target)
            .ok_or_else(|| "尝试JSON解码：目标类型无法表示".to_string())?;
        let body = vec![
            var_decl(
                "__错",
                string_ty(),
                mcall(id("JSON"), "校验", vec![id("__文本"), str_lit(&schema)]),
                false,
            ),
            AstNode::IfStmt(IfStatement {
                condition: Box::new(binop(id("__错"), BinaryOperator::Ne, str_lit(""))),
                then_branch: vec![return_value(fcall("失败", vec![id("__错")]))],
                else_branch: None,
                span: Default::default(),
            }),
            return_value(fcall("成功", vec![AstNode::CallExpr(decode)])),
        ];
        let f = FunctionDeclaration {
            name: fn_name.clone(),
            type_params: vec![],
            parameters: vec![param("__文本", string_ty())],
            return_type: Some(TypeNode::ResultType(ResultType {
                ok_type: Box::new(ok_type),
                err_type: Box::new(string_ty()),
            })),
            body,
            visibility: Visibility::Private,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        self.declare_fn_proto(&f)?;
        self.pending_asks.push((f, self.current_pkg.clone()));
        self.synthesized_asks.insert(fn_name);
        Ok(rewritten)
    }
}

/// Marks a schema produced by `json_shape_schema` as accepting null.
fn nullable(mut schema: String) -> String {
    schema.pop();
    schema.push_str(",\"nullable\":true}");
    schema
}

fn json_elem_type(elem: ElemType) -> Result<QiType, String> {
    match elem {
        ElemType::Int => Ok(QiType::Int),
        ElemType::Float => Ok(QiType::Float),
        ElemType::Bool => Ok(QiType::Bool),
        ElemType::Pointer => Ok(QiType::String),
        ElemType::Struct(idx) => Ok(QiType::Struct(idx)),
        other => Err(format!("尝试JSON解码：暂不支持元素类型 {:?}", other)),
    }
}
