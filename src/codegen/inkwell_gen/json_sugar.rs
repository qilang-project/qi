//! 编译期类型定向 JSON 序列化/反序列化内建糖：
//! - `JSON编码(值) -> 字符串`：支持结构体（含嵌套结构体、标量、布尔、无载荷枚举、
//!   `选项<T>`、`数组<整数/浮点数/字符串/布尔/结构体>`）、顶层 `数组<T>`、标量与无载荷枚举。
//! - `JSON解码::<T>(文本) -> T`：支持结构体与 `数组<T>`，自动 `JSON.解码` + `JSON.删除`，
//!   零句柄泄漏、零 RC 泄漏。
//!
//! 实现复用与 `询问::<T>` / `解码为::<T>` 相同的「延迟合成辅助函数（待合成询问 队列）」机制。

use super::type_check::infer_expr_type;
use super::types::{ElemType, QiType};
use super::CodegenBackend;
use crate::parser::ast::{
    ArrayAccessExpression, ArrayCreateExpression, ArrayType, AssignmentExpression, AstNode,
    BasicType, BinaryExpression, BinaryOperator, ExpressionStatement, FieldAccessExpression,
    FunctionCallExpression, FunctionDeclaration, IdentifierExpression, IfStatement,
    LiteralExpression, LiteralValue, MatchArm, MatchExpression, MatchPattern, MethodCallExpression,
    Parameter, ReturnStatement, TypeNode, VariableDeclaration, Visibility, WhileStatement,
};

fn id(name: &str) -> AstNode {
    AstNode::标识符表达式(IdentifierExpression {
        name: name.to_string(),
        span: Default::default(),
    })
}

fn str_lit(s: &str) -> AstNode {
    AstNode::字面量表达式(LiteralExpression {
        value: LiteralValue::字符串(s.to_string()),
        span: Default::default(),
    })
}

fn int_lit(n: i64) -> AstNode {
    AstNode::字面量表达式(LiteralExpression {
        value: LiteralValue::整数(n),
        span: Default::default(),
    })
}

fn mcall(obj: AstNode, method: &str, args: Vec<AstNode>) -> AstNode {
    AstNode::方法调用表达式(MethodCallExpression {
        object: Box::new(obj),
        method_name: method.to_string(),
        arguments: args,
        span: Default::default(),
    })
}

fn fcall(callee: &str, args: Vec<AstNode>) -> AstNode {
    AstNode::函数调用表达式(FunctionCallExpression {
        module_qualifier: None,
        callee: callee.to_string(),
        type_arguments: vec![],
        arguments: args,
        span: Default::default(),
    })
}

fn stmt(expr: AstNode) -> AstNode {
    AstNode::表达式语句(ExpressionStatement {
        expression: Box::new(expr),
        span: Default::default(),
    })
}

fn field_acc(obj: AstNode, field: &str) -> AstNode {
    AstNode::字段访问表达式(FieldAccessExpression {
        object: Box::new(obj),
        field: field.to_string(),
        span: Default::default(),
    })
}

fn binop(left: AstNode, op: BinaryOperator, right: AstNode) -> AstNode {
    AstNode::二元操作表达式(BinaryExpression {
        left: Box::new(left),
        operator: op,
        right: Box::new(right),
        span: Default::default(),
    })
}

fn var_decl(name: &str, ty: TypeNode, init: AstNode, is_mutable: bool) -> AstNode {
    AstNode::变量声明(VariableDeclaration {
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
    stmt(AstNode::赋值表达式(AssignmentExpression {
        target: Box::new(id(name)),
        value: Box::new(value),
        span: Default::default(),
    }))
}

impl<'ctx> CodegenBackend<'ctx> {
    /// 元素类型 → TypeNode（用于合成数组编解码函数签名）。
    fn elem_to_type_node(&self, e: ElemType) -> Result<(String, TypeNode), String> {
        match e {
            ElemType::整数 => Ok(("i".to_string(), TypeNode::基础类型(BasicType::整数))),
            ElemType::浮点数 => Ok(("f".to_string(), TypeNode::基础类型(BasicType::浮点数))),
            ElemType::布尔 => Ok(("b".to_string(), TypeNode::基础类型(BasicType::布尔))),
            ElemType::指针 => Ok(("s".to_string(), TypeNode::基础类型(BasicType::字符串))),
            ElemType::结构体(idx) => {
                let 名字 = self
                    .符号
                    .结构体
                    .get(idx as usize)
                    .ok_or_else(|| "JSON编解码：结构体未登记".to_string())?
                    .名字
                    .clone();
                Ok((format!("st{}", idx), TypeNode::自定义类型(名字)))
            }
            _ => Err(format!("JSON编解码：暂不支持数组元素类型 {:?}", e)),
        }
    }

    /// 合成 `__JSON构对象$s<idx>(__v: T): 整数`（返回新 JSON 对象句柄，调用方负责 `JSON.删除`）。
    fn register_json_build_obj(&mut self, idx: u32) -> Result<String, String> {
        let 函数名 = format!("__JSON构对象$s{}", idx);
        if self.已合成询问.contains(&函数名) {
            return Ok(函数名);
        }
        let 信息 = self
            .符号
            .结构体
            .get(idx as usize)
            .ok_or_else(|| "JSON编码：结构体未登记".to_string())?
            .clone();
        self.已合成询问.insert(函数名.clone());

        let res = (|| -> Result<(), String> {
            let mut body: Vec<AstNode> = Vec::new();
            body.push(var_decl(
                "__j",
                TypeNode::基础类型(BasicType::整数),
                mcall(id("JSON"), "创建对象", vec![]),
                false,
            ));

            for (fi, (名, ty)) in 信息.字段名.iter().zip(信息.字段类型.iter()).enumerate()
            {
                let fval = field_acc(id("__v"), 名);
                match *ty {
                    QiType::整数 => {
                        body.push(stmt(mcall(
                            id("JSON"),
                            "设置整数",
                            vec![id("__j"), str_lit(名), fval],
                        )));
                    }
                    QiType::浮点数 => {
                        body.push(stmt(mcall(
                            id("JSON"),
                            "设置浮点数",
                            vec![id("__j"), str_lit(名), fval],
                        )));
                    }
                    QiType::字符串 => {
                        body.push(stmt(mcall(
                            id("JSON"),
                            "设置字符串",
                            vec![id("__j"), str_lit(名), fval],
                        )));
                    }
                    QiType::布尔 => {
                        body.push(stmt(mcall(
                            id("JSON"),
                            "设置布尔",
                            vec![id("__j"), str_lit(名), fval],
                        )));
                    }
                    QiType::结构体(子idx) => {
                        let 子函数 = self.register_json_build_obj(子idx)?;
                        let 临时 = format!("__sub_{}", fi);
                        body.push(var_decl(
                            &临时,
                            TypeNode::基础类型(BasicType::整数),
                            fcall(&子函数, vec![fval]),
                            false,
                        ));
                        body.push(stmt(mcall(
                            id("JSON"),
                            "设置对象",
                            vec![id("__j"), str_lit(名), id(&临时)],
                        )));
                        body.push(stmt(mcall(id("JSON"), "删除", vec![id(&临时)])));
                    }
                    QiType::数组(元素) => {
                        let 数组函数 = self.register_json_build_arr(元素)?;
                        let 临时 = format!("__arr_{}", fi);
                        body.push(var_decl(
                            &临时,
                            TypeNode::基础类型(BasicType::整数),
                            fcall(&数组函数, vec![fval]),
                            false,
                        ));
                        body.push(stmt(mcall(
                            id("JSON"),
                            "设置数组",
                            vec![id("__j"), str_lit(名), id(&临时)],
                        )));
                        body.push(stmt(mcall(id("JSON"), "删除", vec![id(&临时)])));
                    }
                    QiType::枚举(eidx) => {
                        let ei = self
                            .符号
                            .枚举
                            .get(eidx as usize)
                            .ok_or_else(|| format!("JSON编码：字段「{}」枚举未登记", 名))?
                            .clone();
                        let mut arms: Vec<MatchArm> = Vec::new();
                        for v in &ei.变体 {
                            arms.push(MatchArm {
                                pattern: MatchPattern::变量绑定(v.名字.clone()),
                                guard: None,
                                body: vec![stmt(mcall(
                                    id("JSON"),
                                    "设置字符串",
                                    vec![id("__j"), str_lit(名), str_lit(&v.名字)],
                                ))],
                                span: Default::default(),
                            });
                        }
                        body.push(AstNode::匹配表达式(MatchExpression {
                            value: Box::new(fval),
                            arms,
                            span: Default::default(),
                        }));
                    }
                    QiType::装箱枚举(eidx) => {
                        if let Some(内) = self.option_inner_type(eidx) {
                            let setter = match 内 {
                                QiType::字符串 => "设置字符串",
                                QiType::整数 => "设置整数",
                                QiType::浮点数 => "设置浮点数",
                                QiType::布尔 => "设置布尔",
                                _ => {
                                    return Err(format!(
                                    "JSON编码：选项字段「{}」内类型仅支持 字符串/整数/浮点数/布尔",
                                    名
                                ))
                                }
                            };
                            body.push(AstNode::匹配表达式(MatchExpression {
                                value: Box::new(fval),
                                arms: vec![
                                    MatchArm {
                                        pattern: MatchPattern::枚举变体模式 {
                                            enum_name: None,
                                            variant_name: "有".to_string(),
                                            bindings: vec![MatchPattern::变量绑定(
                                                "__ov".to_string(),
                                            )],
                                        },
                                        guard: None,
                                        body: vec![stmt(mcall(
                                            id("JSON"),
                                            setter,
                                            vec![id("__j"), str_lit(名), id("__ov")],
                                        ))],
                                        span: Default::default(),
                                    },
                                    MatchArm {
                                        pattern: MatchPattern::通配符,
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
                                名
                            ));
                        }
                    }
                    _ => {
                        return Err(format!(
                            "JSON编码：结构体「{}」字段「{}」类型 {:?} 暂不支持",
                            信息.名字, 名, ty
                        ));
                    }
                }
            }

            body.push(AstNode::返回语句(ReturnStatement {
                value: Some(Box::new(id("__j"))),
                span: Default::default(),
            }));

            let f = FunctionDeclaration {
                name: 函数名.clone(),
                type_params: vec![],
                parameters: vec![param("__v", TypeNode::自定义类型(信息.名字.clone()))],
                return_type: Some(TypeNode::基础类型(BasicType::整数)),
                body,
                visibility: Visibility::私有,
                is_inline: false,
                is_async: false,
                annotations: vec![],
                span: Default::default(),
            };
            let 归属包 = 信息.包.clone().or_else(|| self.当前包.clone());
            let 旧包 = self.当前包.clone();
            let 旧符号包 = self.符号.当前包.clone();
            self.当前包 = 归属包.clone();
            self.符号.当前包 = 归属包.clone();
            let decl_res = self.declare_fn_proto(&f);
            self.当前包 = 旧包;
            self.符号.当前包 = 旧符号包;
            decl_res?;
            self.待合成询问.push((f, 归属包));
            Ok(())
        })();

        if let Err(e) = res {
            self.已合成询问.remove(&函数名);
            return Err(e);
        }
        Ok(函数名)
    }

    /// 合成 `__JSON构数组$<tag>(__xs: 数组<E>): 整数`（返回新 JSON 数组句柄）。
    fn register_json_build_arr(&mut self, elem: ElemType) -> Result<String, String> {
        let (tag, elem_ty) = self.elem_to_type_node(elem)?;
        let 函数名 = format!("__JSON构数组${}", tag);
        if self.已合成询问.contains(&函数名) {
            return Ok(函数名);
        }
        self.已合成询问.insert(函数名.clone());

        let res = (|| -> Result<(), String> {
            let mut loop_body: Vec<AstNode> = Vec::new();
            let item_expr = AstNode::数组访问表达式(ArrayAccessExpression {
                array: Box::new(id("__xs")),
                index: Box::new(id("__i")),
                span: Default::default(),
            });
            match elem {
                ElemType::整数 => {
                    loop_body.push(stmt(mcall(
                        id("JSON"),
                        "数组添加整数",
                        vec![id("__a"), item_expr],
                    )));
                }
                ElemType::浮点数 => {
                    loop_body.push(stmt(mcall(
                        id("JSON"),
                        "数组添加浮点数",
                        vec![id("__a"), item_expr],
                    )));
                }
                ElemType::布尔 => {
                    loop_body.push(stmt(mcall(
                        id("JSON"),
                        "数组添加布尔",
                        vec![id("__a"), item_expr],
                    )));
                }
                ElemType::指针 => {
                    loop_body.push(stmt(mcall(
                        id("JSON"),
                        "数组添加字符串",
                        vec![id("__a"), item_expr],
                    )));
                }
                ElemType::结构体(sub_idx) => {
                    let sub_fn = self.register_json_build_obj(sub_idx)?;
                    loop_body.push(var_decl(
                        "__sub",
                        TypeNode::基础类型(BasicType::整数),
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
                binop(id("__i"), BinaryOperator::加, int_lit(1)),
            ));

            let body = vec![
                var_decl(
                    "__a",
                    TypeNode::基础类型(BasicType::整数),
                    mcall(id("JSON"), "创建数组", vec![]),
                    false,
                ),
                var_decl(
                    "__n",
                    TypeNode::基础类型(BasicType::整数),
                    field_acc(id("__xs"), "长度"),
                    false,
                ),
                var_decl("__i", TypeNode::基础类型(BasicType::整数), int_lit(0), true),
                AstNode::当语句(WhileStatement {
                    condition: Box::new(binop(id("__i"), BinaryOperator::小于, id("__n"))),
                    body: loop_body,
                    span: Default::default(),
                }),
                AstNode::返回语句(ReturnStatement {
                    value: Some(Box::new(id("__a"))),
                    span: Default::default(),
                }),
            ];

            let f = FunctionDeclaration {
                name: 函数名.clone(),
                type_params: vec![],
                parameters: vec![param(
                    "__xs",
                    TypeNode::数组类型(ArrayType {
                        element_type: Box::new(elem_ty),
                        size: None,
                    }),
                )],
                return_type: Some(TypeNode::基础类型(BasicType::整数)),
                body,
                visibility: Visibility::私有,
                is_inline: false,
                is_async: false,
                annotations: vec![],
                span: Default::default(),
            };
            let 归属包 = match elem {
                ElemType::结构体(sub_idx) => self
                    .符号
                    .结构体
                    .get(sub_idx as usize)
                    .and_then(|s| s.包.clone())
                    .or_else(|| self.当前包.clone()),
                _ => self.当前包.clone(),
            };
            let 旧包 = self.当前包.clone();
            let 旧符号包 = self.符号.当前包.clone();
            self.当前包 = 归属包.clone();
            self.符号.当前包 = 归属包.clone();
            let decl_res = self.declare_fn_proto(&f);
            self.当前包 = 旧包;
            self.符号.当前包 = 旧符号包;
            decl_res?;
            self.待合成询问.push((f, 归属包));
            Ok(())
        })();

        if let Err(e) = res {
            self.已合成询问.remove(&函数名);
            return Err(e);
        }
        Ok(函数名)
    }

    /// `JSON编码(值) -> 字符串`：编译期按值的静态类型合成序列化辅助函数，自动释放 JSON 句柄。
    pub(super) fn register_json_encode(
        &mut self,
        call: &FunctionCallExpression,
    ) -> Result<FunctionCallExpression, String> {
        if call.arguments.len() != 1 {
            return Err("JSON编码(值) 需要正好 1 个实参".to_string());
        }
        let ty = infer_expr_type(&call.arguments[0], &self.符号);
        match ty {
            QiType::结构体(idx) => {
                let 函数名 = format!("__JSON编码$s{}", idx);
                let 改写 = FunctionCallExpression {
                    module_qualifier: None,
                    callee: 函数名.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span.clone(),
                };
                if self.已合成询问.contains(&函数名) {
                    return Ok(改写);
                }
                let 构函数 = self.register_json_build_obj(idx)?;
                let 信息 = self.符号.结构体[idx as usize].clone();
                let body = vec![
                    var_decl(
                        "__h",
                        TypeNode::基础类型(BasicType::整数),
                        fcall(&构函数, vec![id("__v")]),
                        false,
                    ),
                    var_decl(
                        "__s",
                        TypeNode::基础类型(BasicType::字符串),
                        mcall(id("JSON"), "转字符串", vec![id("__h")]),
                        false,
                    ),
                    stmt(mcall(id("JSON"), "删除", vec![id("__h")])),
                    AstNode::返回语句(ReturnStatement {
                        value: Some(Box::new(id("__s"))),
                        span: Default::default(),
                    }),
                ];
                let f = FunctionDeclaration {
                    name: 函数名.clone(),
                    type_params: vec![],
                    parameters: vec![param("__v", TypeNode::自定义类型(信息.名字.clone()))],
                    return_type: Some(TypeNode::基础类型(BasicType::字符串)),
                    body,
                    visibility: Visibility::私有,
                    is_inline: false,
                    is_async: false,
                    annotations: vec![],
                    span: Default::default(),
                };
                let 归属包 = 信息.包.clone().or_else(|| self.当前包.clone());
                let 旧包 = self.当前包.clone();
                let 旧符号包 = self.符号.当前包.clone();
                self.当前包 = 归属包.clone();
                self.符号.当前包 = 归属包.clone();
                let decl_res = self.declare_fn_proto(&f);
                self.当前包 = 旧包;
                self.符号.当前包 = 旧符号包;
                decl_res?;
                self.待合成询问.push((f, 归属包));
                self.已合成询问.insert(函数名);
                Ok(改写)
            }
            QiType::数组(elem) => {
                let (tag, elem_ty) = self.elem_to_type_node(elem)?;
                let 函数名 = format!("__JSON编码$arr_{}", tag);
                let 改写 = FunctionCallExpression {
                    module_qualifier: None,
                    callee: 函数名.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span.clone(),
                };
                if self.已合成询问.contains(&函数名) {
                    return Ok(改写);
                }
                let 构函数 = self.register_json_build_arr(elem)?;
                let body = vec![
                    var_decl(
                        "__h",
                        TypeNode::基础类型(BasicType::整数),
                        fcall(&构函数, vec![id("__xs")]),
                        false,
                    ),
                    var_decl(
                        "__s",
                        TypeNode::基础类型(BasicType::字符串),
                        mcall(id("JSON"), "转字符串", vec![id("__h")]),
                        false,
                    ),
                    stmt(mcall(id("JSON"), "删除", vec![id("__h")])),
                    AstNode::返回语句(ReturnStatement {
                        value: Some(Box::new(id("__s"))),
                        span: Default::default(),
                    }),
                ];
                let f = FunctionDeclaration {
                    name: 函数名.clone(),
                    type_params: vec![],
                    parameters: vec![param(
                        "__xs",
                        TypeNode::数组类型(ArrayType {
                            element_type: Box::new(elem_ty),
                            size: None,
                        }),
                    )],
                    return_type: Some(TypeNode::基础类型(BasicType::字符串)),
                    body,
                    visibility: Visibility::私有,
                    is_inline: false,
                    is_async: false,
                    annotations: vec![],
                    span: Default::default(),
                };
                let 归属包 = match elem {
                    ElemType::结构体(sub_idx) => self
                        .符号
                        .结构体
                        .get(sub_idx as usize)
                        .and_then(|s| s.包.clone())
                        .or_else(|| self.当前包.clone()),
                    _ => self.当前包.clone(),
                };
                let 旧包 = self.当前包.clone();
                let 旧符号包 = self.符号.当前包.clone();
                self.当前包 = 归属包.clone();
                self.符号.当前包 = 归属包.clone();
                let decl_res = self.declare_fn_proto(&f);
                self.当前包 = 旧包;
                self.符号.当前包 = 旧符号包;
                decl_res?;
                self.待合成询问.push((f, 归属包));
                self.已合成询问.insert(函数名);
                Ok(改写)
            }
            QiType::整数 => Ok(FunctionCallExpression {
                module_qualifier: None,
                callee: "整数转字符串".to_string(),
                type_arguments: vec![],
                arguments: call.arguments.clone(),
                span: call.span.clone(),
            }),
            QiType::浮点数 => Ok(FunctionCallExpression {
                module_qualifier: None,
                callee: "浮点数转字符串".to_string(),
                type_arguments: vec![],
                arguments: call.arguments.clone(),
                span: call.span.clone(),
            }),
            QiType::布尔 => {
                let 函数名 = "__JSON编码$布尔".to_string();
                let 改写 = FunctionCallExpression {
                    module_qualifier: None,
                    callee: 函数名.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span.clone(),
                };
                if !self.已合成询问.contains(&函数名) {
                    let body = vec![
                        AstNode::如果语句(IfStatement {
                            condition: Box::new(id("__b")),
                            then_branch: vec![AstNode::返回语句(ReturnStatement {
                                value: Some(Box::new(str_lit("true"))),
                                span: Default::default(),
                            })],
                            else_branch: None,
                            span: Default::default(),
                        }),
                        AstNode::返回语句(ReturnStatement {
                            value: Some(Box::new(str_lit("false"))),
                            span: Default::default(),
                        }),
                    ];
                    let f = FunctionDeclaration {
                        name: 函数名.clone(),
                        type_params: vec![],
                        parameters: vec![param("__b", TypeNode::基础类型(BasicType::布尔))],
                        return_type: Some(TypeNode::基础类型(BasicType::字符串)),
                        body,
                        visibility: Visibility::私有,
                        is_inline: false,
                        is_async: false,
                        annotations: vec![],
                        span: Default::default(),
                    };
                    self.declare_fn_proto(&f)?;
                    self.待合成询问.push((f, self.当前包.clone()));
                    self.已合成询问.insert(函数名);
                }
                Ok(改写)
            }
            QiType::字符串 => {
                let 函数名 = "__JSON编码$字符串".to_string();
                let 改写 = FunctionCallExpression {
                    module_qualifier: None,
                    callee: 函数名.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span.clone(),
                };
                if !self.已合成询问.contains(&函数名) {
                    let body = vec![
                        var_decl(
                            "__a",
                            TypeNode::基础类型(BasicType::整数),
                            mcall(id("JSON"), "创建数组", vec![]),
                            false,
                        ),
                        stmt(mcall(id("JSON"), "数组添加字符串", vec![id("__a"), id("__s")])),
                        var_decl(
                            "__raw",
                            TypeNode::基础类型(BasicType::字符串),
                            mcall(id("JSON"), "转字符串", vec![id("__a")]),
                            false,
                        ),
                        stmt(mcall(id("JSON"), "删除", vec![id("__a")])),
                        var_decl(
                            "__n",
                            TypeNode::基础类型(BasicType::整数),
                            mcall(id("字符串"), "字节长度", vec![id("__raw")]),
                            false,
                        ),
                        AstNode::返回语句(ReturnStatement {
                            value: Some(Box::new(mcall(
                                id("字符串"),
                                "子串",
                                vec![
                                    id("__raw"),
                                    int_lit(1),
                                    binop(id("__n"), BinaryOperator::减, int_lit(2)),
                                ],
                            ))),
                            span: Default::default(),
                        }),
                    ];
                    let f = FunctionDeclaration {
                        name: 函数名.clone(),
                        type_params: vec![],
                        parameters: vec![param("__s", TypeNode::基础类型(BasicType::字符串))],
                        return_type: Some(TypeNode::基础类型(BasicType::字符串)),
                        body,
                        visibility: Visibility::私有,
                        is_inline: false,
                        is_async: false,
                        annotations: vec![],
                        span: Default::default(),
                    };
                    self.declare_fn_proto(&f)?;
                    self.待合成询问.push((f, self.当前包.clone()));
                    self.已合成询问.insert(函数名);
                }
                Ok(改写)
            }
            QiType::枚举(eidx) => {
                let ei = self
                    .符号
                    .枚举
                    .get(eidx as usize)
                    .ok_or_else(|| "JSON编码：枚举未登记".to_string())?
                    .clone();
                let 函数名 = format!("__JSON编码$e{}", eidx);
                let 改写 = FunctionCallExpression {
                    module_qualifier: None,
                    callee: 函数名.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span.clone(),
                };
                if !self.已合成询问.contains(&函数名) {
                    let mut arms: Vec<MatchArm> = Vec::new();
                    for v in &ei.变体 {
                        arms.push(MatchArm {
                            pattern: MatchPattern::变量绑定(v.名字.clone()),
                            guard: None,
                            body: vec![AstNode::返回语句(ReturnStatement {
                                value: Some(Box::new(str_lit(&format!("\"{}\"", v.名字)))),
                                span: Default::default(),
                            })],
                            span: Default::default(),
                        });
                    }
                    let body = vec![
                        AstNode::匹配表达式(MatchExpression {
                            value: Box::new(id("__e")),
                            arms,
                            span: Default::default(),
                        }),
                        AstNode::返回语句(ReturnStatement {
                            value: Some(Box::new(str_lit("\"\""))),
                            span: Default::default(),
                        }),
                    ];
                    let f = FunctionDeclaration {
                        name: 函数名.clone(),
                        type_params: vec![],
                        parameters: vec![param("__e", TypeNode::自定义类型(ei.名字.clone()))],
                        return_type: Some(TypeNode::基础类型(BasicType::字符串)),
                        body,
                        visibility: Visibility::私有,
                        is_inline: false,
                        is_async: false,
                        annotations: vec![],
                        span: Default::default(),
                    };
                    self.declare_fn_proto(&f)?;
                    self.待合成询问.push((f, self.当前包.clone()));
                    self.已合成询问.insert(函数名);
                }
                Ok(改写)
            }
            other => Err(format!(
                "JSON编码：暂不支持类型 {:?}（支持 结构体/数组/无载荷枚举/整数/浮点数/布尔/字符串）",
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
        let target_ty = self.符号.resolve_type(&call.type_arguments[0]);
        match target_ty {
            QiType::结构体(idx) => {
                let 信息 = self
                    .符号
                    .结构体
                    .get(idx as usize)
                    .ok_or_else(|| "JSON解码：结构体未登记".to_string())?
                    .clone();
                let 函数名 = format!("__JSON解码$s{}", idx);
                let 改写 = FunctionCallExpression {
                    module_qualifier: None,
                    callee: 函数名.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span.clone(),
                };
                if self.已合成询问.contains(&函数名) {
                    return Ok(改写);
                }
                let body = vec![
                    var_decl(
                        "__j",
                        TypeNode::基础类型(BasicType::整数),
                        mcall(id("JSON"), "解码", vec![id("__文本")]),
                        false,
                    ),
                    var_decl(
                        "__出",
                        TypeNode::自定义类型(信息.名字.clone()),
                        AstNode::结构体实例化表达式(
                            self.ask_build_struct(idx, id("__j"))?,
                        ),
                        false,
                    ),
                    stmt(mcall(id("JSON"), "删除", vec![id("__j")])),
                    AstNode::返回语句(ReturnStatement {
                        value: Some(Box::new(id("__出"))),
                        span: Default::default(),
                    }),
                ];
                let f = FunctionDeclaration {
                    name: 函数名.clone(),
                    type_params: vec![],
                    parameters: vec![param("__文本", TypeNode::基础类型(BasicType::字符串))],
                    return_type: Some(TypeNode::自定义类型(信息.名字.clone())),
                    body,
                    visibility: Visibility::私有,
                    is_inline: false,
                    is_async: false,
                    annotations: vec![],
                    span: Default::default(),
                };
                let 归属包 = 信息.包.clone().or_else(|| self.当前包.clone());
                let 旧包 = self.当前包.clone();
                let 旧符号包 = self.符号.当前包.clone();
                self.当前包 = 归属包.clone();
                self.符号.当前包 = 归属包.clone();
                let decl_res = self.declare_fn_proto(&f);
                self.当前包 = 旧包;
                self.符号.当前包 = 旧符号包;
                decl_res?;
                self.待合成询问.push((f, 归属包));
                self.已合成询问.insert(函数名);
                Ok(改写)
            }
            QiType::数组(elem) => {
                let (tag, elem_ty) = self.elem_to_type_node(elem)?;
                let 函数名 = format!("__JSON解码$arr_{}", tag);
                let 改写 = FunctionCallExpression {
                    module_qualifier: None,
                    callee: 函数名.clone(),
                    type_arguments: vec![],
                    arguments: call.arguments.clone(),
                    span: call.span.clone(),
                };
                if self.已合成询问.contains(&函数名) {
                    return Ok(改写);
                }
                let arr_ty = TypeNode::数组类型(ArrayType {
                    element_type: Box::new(elem_ty.clone()),
                    size: None,
                });
                let body = if let ElemType::结构体(sub_idx) = elem {
                    let sub_arr_fn = self.register_ask_array(sub_idx)?;
                    vec![
                        var_decl(
                            "__a",
                            TypeNode::基础类型(BasicType::整数),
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
                        AstNode::返回语句(ReturnStatement {
                            value: Some(Box::new(id("__出"))),
                            span: Default::default(),
                        }),
                    ]
                } else {
                    let item_get = match elem {
                        ElemType::整数 => {
                            mcall(id("JSON"), "数组获取整数", vec![id("__a"), id("__i")])
                        }
                        ElemType::浮点数 => {
                            mcall(id("JSON"), "数组获取浮点数", vec![id("__a"), id("__i")])
                        }
                        ElemType::指针 => {
                            mcall(id("JSON"), "数组获取字符串", vec![id("__a"), id("__i")])
                        }
                        ElemType::布尔 => binop(
                            mcall(id("JSON"), "数组获取布尔", vec![id("__a"), id("__i")]),
                            BinaryOperator::不等于,
                            int_lit(0),
                        ),
                        _ => return Err(format!("JSON解码：暂不支持数组元素类型 {:?}", elem)),
                    };
                    vec![
                        var_decl(
                            "__a",
                            TypeNode::基础类型(BasicType::整数),
                            mcall(id("JSON"), "解码", vec![id("__文本")]),
                            false,
                        ),
                        var_decl(
                            "__n",
                            TypeNode::基础类型(BasicType::整数),
                            mcall(id("JSON"), "数组长度", vec![id("__a")]),
                            false,
                        ),
                        var_decl(
                            "__出",
                            arr_ty.clone(),
                            AstNode::数组创建表达式(ArrayCreateExpression {
                                element_type: arr_ty.clone(),
                                length: Box::new(id("__n")),
                                span: Default::default(),
                            }),
                            false,
                        ),
                        var_decl("__i", TypeNode::基础类型(BasicType::整数), int_lit(0), true),
                        AstNode::当语句(WhileStatement {
                            condition: Box::new(binop(id("__i"), BinaryOperator::小于, id("__n"))),
                            body: vec![
                                stmt(AstNode::赋值表达式(AssignmentExpression {
                                    target: Box::new(AstNode::数组访问表达式(
                                        ArrayAccessExpression {
                                            array: Box::new(id("__出")),
                                            index: Box::new(id("__i")),
                                            span: Default::default(),
                                        },
                                    )),
                                    value: Box::new(item_get),
                                    span: Default::default(),
                                })),
                                assign_stmt(
                                    "__i",
                                    binop(id("__i"), BinaryOperator::加, int_lit(1)),
                                ),
                            ],
                            span: Default::default(),
                        }),
                        stmt(mcall(id("JSON"), "删除", vec![id("__a")])),
                        AstNode::返回语句(ReturnStatement {
                            value: Some(Box::new(id("__出"))),
                            span: Default::default(),
                        }),
                    ]
                };
                let f = FunctionDeclaration {
                    name: 函数名.clone(),
                    type_params: vec![],
                    parameters: vec![param("__文本", TypeNode::基础类型(BasicType::字符串))],
                    return_type: Some(arr_ty),
                    body,
                    visibility: Visibility::私有,
                    is_inline: false,
                    is_async: false,
                    annotations: vec![],
                    span: Default::default(),
                };
                let 归属包 = match elem {
                    ElemType::结构体(sub_idx) => self
                        .符号
                        .结构体
                        .get(sub_idx as usize)
                        .and_then(|s| s.包.clone())
                        .or_else(|| self.当前包.clone()),
                    _ => self.当前包.clone(),
                };
                let 旧包 = self.当前包.clone();
                let 旧符号包 = self.符号.当前包.clone();
                self.当前包 = 归属包.clone();
                self.符号.当前包 = 归属包.clone();
                let decl_res = self.declare_fn_proto(&f);
                self.当前包 = 旧包;
                self.符号.当前包 = 旧符号包;
                decl_res?;
                self.待合成询问.push((f, 归属包));
                self.已合成询问.insert(函数名);
                Ok(改写)
            }
            other => Err(format!(
                "JSON解码::<T> 的 T 必须是结构体或数组类型（当前为 {:?}）",
                other
            )),
        }
    }
}
