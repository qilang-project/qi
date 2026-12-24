//! Compile-time LLM / tool / prompt sugar code generation (`工具模式`, `工具描述`, `工具风险`, `工具适配`, `询问`, `解码为`, `尝试询问`, `异步询问`, `填充模板`).

use super::super::types::QiType;
use super::super::CodegenBackend;
use crate::parser::ast::{AstNode, BinaryOperator, LiteralValue};
use inkwell::values::BasicValueEnum;

// ───── 询问/工具 脱糖用的 AST 构造小工具（模块级自由函数，供递归 helper 复用）─────
fn ask_id_node(name: &str) -> AstNode {
    AstNode::IdentExpr(crate::parser::ast::IdentifierExpression {
        name: name.to_string(),
        span: Default::default(),
    })
}
fn ask_str_node(s: &str) -> AstNode {
    AstNode::LiteralExpr(crate::parser::ast::LiteralExpression {
        value: LiteralValue::String(s.to_string()),
        span: Default::default(),
    })
}
fn ask_mcall_node(obj: AstNode, m: &str, args: Vec<AstNode>) -> AstNode {
    AstNode::MethodCallExpr(crate::parser::ast::MethodCallExpression {
        object: Box::new(obj),
        method_name: m.to_string(),
        arguments: args,
        span: Default::default(),
    })
}

impl<'ctx> CodegenBackend<'ctx> {
    /// `工具模式(函数名)` —— 编译期从函数签名生成 OpenAI tool 的 parameters JSON schema。
    /// 参数（标量）→ JSON 类型：整数/浮点数→number、字符串→string、布尔→boolean。
    /// 返回该 schema 字符串常量（复用字符串字面量 codegen）。非「工具模式(标识符)」→ Ok(None)。
    pub(in crate::codegen::inkwell_gen) fn emit_tool_schema(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        use crate::parser::ast::LiteralExpression;
        let fn_name = match &call.arguments[0] {
            AstNode::IdentExpr(id) => id.name.clone(),
            _ => return Ok(None),
        };
        let param_name = self
            .symbol
            .fn_param_names
            .get(&fn_name)
            .cloned()
            .ok_or_else(|| format!("工具模式：找不到函数「{}」的形参信息", fn_name))?;
        let sig = self
            .symbol
            .resolve_fn(&fn_name)
            .cloned()
            .ok_or_else(|| format!("工具模式：找不到函数「{}」的签名", fn_name))?;

        let meta = self
            .symbol
            .fn_annotations
            .get(&fn_name)
            .cloned()
            .unwrap_or_default();

        let mut prop_items: Vec<String> = Vec::new();
        let mut req_items: Vec<String> = Vec::new();
        for (i, nm) in param_name.iter().enumerate() {
            let t = sig.params.get(i).copied().unwrap_or(QiType::String);
            let mut base = match t {
                QiType::Int => "{\"type\":\"integer\"}".to_string(),
                QiType::Float => "{\"type\":\"number\"}".to_string(),
                QiType::String => "{\"type\":\"string\"}".to_string(),
                QiType::Bool => "{\"type\":\"boolean\"}".to_string(),
                QiType::Struct(sidx) => self.ask_schema(sidx, 0)?,
                QiType::Array(elem) => {
                    use super::super::types::ElemType;
                    let item = match elem {
                        ElemType::Int => "{\"type\":\"integer\"}".to_string(),
                        ElemType::Float => "{\"type\":\"number\"}".to_string(),
                        ElemType::Bool => "{\"type\":\"boolean\"}".to_string(),
                        ElemType::Pointer => "{\"type\":\"string\"}".to_string(),
                        ElemType::Struct(sidx) => self.ask_schema(sidx, 0)?,
                        _ => {
                            return Err(format!(
                                "工具模式：函数「{}」数组参数「{}」元素暂不支持 schema 生成",
                                fn_name, nm
                            ))
                        }
                    };
                    format!("{{\"type\":\"array\",\"items\":{}}}", item)
                }
                _ => {
                    return Err(format!(
                        "工具模式：函数「{}」参数「{}」类型 {:?} 暂不支持 schema 生成",
                        fn_name, nm, t
                    ))
                }
            };
            if let Some(Some(desc)) = meta.param_descs.get(i) {
                let esc = serde_json::to_string(desc).unwrap_or_else(|_| format!("\"{}\"", desc));
                if base.ends_with('}') {
                    base.pop();
                    base.push_str(&format!(",\"description\":{}}}", esc));
                }
            }
            prop_items.push(format!("\"{}\":{}", nm, base));
            let is_optional = meta.param_optional.get(i).copied().unwrap_or(false);
            if !is_optional {
                req_items.push(format!("\"{}\"", nm));
            }
        }
        let schema = format!(
            "{{\"type\":\"object\",\"properties\":{{{}}},\"required\":[{}]}}",
            prop_items.join(","),
            req_items.join(",")
        );

        // 复用字符串字面量 codegen（得到 RC 字符串值）
        let lit = AstNode::LiteralExpr(LiteralExpression {
            value: LiteralValue::String(schema),
            span: Default::default(),
        });
        self.emit_expr(&lit)
    }

    /// `工具描述(函数名)` —— 编译期读取函数上的 `@工具("...")` 或 `@描述("...")` 注解文案。
    pub(in crate::codegen::inkwell_gen) fn emit_tool_desc(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        use crate::parser::ast::LiteralExpression;
        let fn_name = match &call.arguments[0] {
            AstNode::IdentExpr(id) => id.name.clone(),
            _ => return Ok(None),
        };
        if self.symbol.resolve_fn(&fn_name).is_none() {
            return Err(format!("工具描述：找不到函数「{}」", fn_name));
        }
        let desc = self
            .symbol
            .fn_annotations
            .get(&fn_name)
            .and_then(|m| m.desc.clone())
            .unwrap_or_default();
        let lit = AstNode::LiteralExpr(LiteralExpression {
            value: LiteralValue::String(desc),
            span: Default::default(),
        });
        self.emit_expr(&lit)
    }

    /// `工具风险(函数名)` —— 编译期读取工具风险等级：0=只读(@只读/默认), 1=需审批(@需审批), 2=禁止(@禁止)。
    pub(in crate::codegen::inkwell_gen) fn emit_tool_risk(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        let fn_name = match &call.arguments[0] {
            AstNode::IdentExpr(id) => id.name.clone(),
            _ => return Ok(None),
        };
        if self.symbol.resolve_fn(&fn_name).is_none() {
            return Err(format!("工具风险：找不到函数「{}」", fn_name));
        }
        let risk = self
            .symbol
            .fn_annotations
            .get(&fn_name)
            .map(|m| m.risk)
            .unwrap_or(0);
        let v = self.ctx.i64_type().const_int(risk as u64, true);
        Ok(Some((v.into(), QiType::Int)))
    }

    /// `工具适配(函数名)` —— 合成一个 `函数(字符串): 字符串` 适配器闭包：
    /// 收到模型的 JSON args → JSON.解码 → 逐参数 JSON.获取X 拆成类型化实参 → 调原函数。
    /// 复用闭包 codegen 生成函数值。要求原函数返回 字符串（工具处理约定）、参数为标量。
    pub(in crate::codegen::inkwell_gen) fn emit_tool_adapter(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        use crate::parser::ast::{
            BasicType, ClosureExpression, FunctionCallExpression, IdentifierExpression,
            LiteralExpression, MethodCallExpression, Parameter, ReturnStatement, TypeNode,
            VariableDeclaration,
        };
        let fn_name = match &call.arguments[0] {
            AstNode::IdentExpr(id) => id.name.clone(),
            _ => return Ok(None),
        };
        let param_name = self
            .symbol
            .fn_param_names
            .get(&fn_name)
            .cloned()
            .ok_or_else(|| format!("工具适配：找不到函数「{}」的形参信息", fn_name))?;
        let sig = self
            .symbol
            .resolve_fn(&fn_name)
            .cloned()
            .ok_or_else(|| format!("工具适配：找不到函数「{}」的签名", fn_name))?;
        if sig.ret != QiType::String {
            return Err(format!(
                "工具适配：工具函数「{}」必须返回 字符串（工具结果约定）",
                fn_name
            ));
        }

        let id = |name: &str| {
            AstNode::IdentExpr(IdentifierExpression {
                name: name.to_string(),
                span: Default::default(),
            })
        };
        let strlit = |s: &str| {
            AstNode::LiteralExpr(LiteralExpression {
                value: LiteralValue::String(s.to_string()),
                span: Default::default(),
            })
        };
        let mcall = |obj: AstNode, m: &str, args: Vec<AstNode>| {
            AstNode::MethodCallExpr(MethodCallExpression {
                object: Box::new(obj),
                method_name: m.to_string(),
                arguments: args,
                span: Default::default(),
            })
        };

        // 每个参数：J.获取X(__args_j, "参数名")
        let mut args: Vec<AstNode> = Vec::new();
        for (i, nm) in param_name.iter().enumerate() {
            let getter = match sig.params.get(i).copied().unwrap_or(QiType::String) {
                QiType::Int => "获取整数",
                QiType::Float => "获取浮点数",
                QiType::String => "获取字符串",
                QiType::Bool => "获取布尔",
                _ => {
                    return Err(format!(
                        "工具适配：函数「{}」含非标量参数，v1 仅支持标量",
                        fn_name
                    ))
                }
            };
            args.push(mcall(id("JSON"), getter, vec![id("__args_j"), strlit(nm)]));
        }

        // 闭包体：变量 __args_j = JSON.解码(参数JSON); 返回 原函数(实参...);
        let decode_stmts = AstNode::VarDecl(VariableDeclaration {
            name: "__args_j".to_string(),
            type_annotation: Some(TypeNode::BasicType(BasicType::Int)),
            initializer: Some(Box::new(mcall(id("JSON"), "解码", vec![id("参数JSON")]))),
            is_mutable: false,
            span: Default::default(),
        });
        let ret_stmt = AstNode::ReturnStmt(ReturnStatement {
            value: Some(Box::new(AstNode::CallExpr(FunctionCallExpression {
                module_qualifier: None,
                callee: fn_name.clone(),
                type_arguments: vec![],
                arguments: args,
                span: Default::default(),
            }))),
            span: Default::default(),
        });

        let closure = ClosureExpression {
            parameters: vec![Parameter {
                name: "参数JSON".to_string(),
                type_annotation: Some(TypeNode::BasicType(BasicType::String)),
                default_value: None,
                is_variadic: false,
                annotations: vec![],
                span: Default::default(),
            }],
            return_type: Some(TypeNode::BasicType(BasicType::String)),
            body: vec![decode_stmts, ret_stmt],
            captures: vec![],
            weak_captures: vec![],
            span: Default::default(),
        };
        self.emit_closure_expr(&closure).map(Some)
    }

    /// 递归构造「从 JSON 句柄反序列化出结构体」的 AST（结构体实例化表达式）。
    /// 标量→JSON.获取X；无载荷枚举→枚举序号；**嵌套结构体→递归**（句柄换成 JSON.获取对象）。
    /// 句柄 是产出该 JSON 对象的表达式（顶层 = id(临时j)，嵌套 = 获取对象(父句柄,字段)）。
    pub(in crate::codegen::inkwell_gen) fn ask_build_struct(
        &mut self,
        idx: u32,
        handle: crate::parser::ast::AstNode,
    ) -> Result<crate::parser::ast::StructLiteralExpression, String> {
        use crate::parser::ast::{StructFieldValue, StructLiteralExpression};
        let info = self
            .symbol
            .struct_def
            .get(idx as usize)
            .ok_or_else(|| "询问：结构体未登记".to_string())?
            .clone();
        let mut field_val: Vec<StructFieldValue> = Vec::new();
        for (nm, ty) in info.field_name.iter().zip(info.field_types.iter()) {
            let val = match ty {
                QiType::Int => ask_mcall_node(
                    ask_id_node("JSON"),
                    "获取整数",
                    vec![handle.clone(), ask_str_node(nm)],
                ),
                QiType::Float => ask_mcall_node(
                    ask_id_node("JSON"),
                    "获取浮点数",
                    vec![handle.clone(), ask_str_node(nm)],
                ),
                QiType::String => ask_mcall_node(
                    ask_id_node("JSON"),
                    "获取字符串",
                    vec![handle.clone(), ask_str_node(nm)],
                ),
                QiType::Bool => {
                    crate::parser::ast::AstNode::BinaryExpr(crate::parser::ast::BinaryExpression {
                        left: Box::new(ask_mcall_node(
                            ask_id_node("JSON"),
                            "获取布尔",
                            vec![handle.clone(), ask_str_node(nm)],
                        )),
                        operator: BinaryOperator::Ne,
                        right: Box::new(crate::parser::ast::AstNode::LiteralExpr(
                            crate::parser::ast::LiteralExpression {
                                value: LiteralValue::Int(0),
                                span: Default::default(),
                            },
                        )),
                        span: Default::default(),
                    })
                }
                QiType::Enum(eidx) | QiType::BoxedEnum(eidx) => {
                    let boxed = self
                        .symbol
                        .enum_def
                        .get(*eidx as usize)
                        .ok_or_else(|| format!("询问：字段「{}」枚举未登记", nm))?
                        .boxed;
                    if let Some(inner) = self.option_inner_type(*eidx) {
                        // 选项<T> 可选字段：缺键/null → 无，存在 → 有(值)。
                        // 辅助函数按内类型复用（键名作参数）：__询问选项$字符串(句柄, 键)
                        let fn_name = self
                            .register_ask_option(inner)
                            .map_err(|e| format!("询问：字段「{}」：{}", nm, e))?;
                        crate::parser::ast::AstNode::CallExpr(
                            crate::parser::ast::FunctionCallExpression {
                                module_qualifier: None,
                                callee: fn_name,
                                type_arguments: vec![],
                                arguments: vec![handle.clone(), ask_str_node(nm)],
                                span: Default::default(),
                            },
                        )
                    } else if boxed {
                        // 带载荷枚举：合成一个 if 链辅助函数按判别键构造对应变体，
                        // 字段值 = 辅助函数(获取该字段对应的 JSON 子对象)
                        let fn_name = self.register_ask_enum(*eidx)?;
                        let sub_obj = ask_mcall_node(
                            ask_id_node("JSON"),
                            "获取对象",
                            vec![handle.clone(), ask_str_node(nm)],
                        );
                        crate::parser::ast::AstNode::CallExpr(
                            crate::parser::ast::FunctionCallExpression {
                                module_qualifier: None,
                                callee: fn_name,
                                type_arguments: vec![],
                                arguments: vec![sub_obj],
                                span: Default::default(),
                            },
                        )
                    } else {
                        // 无载荷枚举：变体名 CSV → tag（i64）
                        let ei = &self.symbol.enum_def[*eidx as usize];
                        let csv: String = ei
                            .variant
                            .iter()
                            .map(|v| v.name.clone())
                            .collect::<Vec<_>>()
                            .join(",");
                        ask_mcall_node(
                            ask_id_node("JSON"),
                            "枚举序号",
                            vec![
                                ask_str_node(&csv),
                                ask_mcall_node(
                                    ask_id_node("JSON"),
                                    "获取字符串",
                                    vec![handle.clone(), ask_str_node(nm)],
                                ),
                            ],
                        )
                    }
                }
                QiType::Struct(child_idx) => {
                    // 嵌套：递归从子对象句柄建子结构体
                    let sub_handle = ask_mcall_node(
                        ask_id_node("JSON"),
                        "获取对象",
                        vec![handle.clone(), ask_str_node(nm)],
                    );
                    crate::parser::ast::AstNode::StructInitExpr(
                        self.ask_build_struct(*child_idx, sub_handle)?,
                    )
                }
                QiType::Array(elem) => {
                    use super::super::types::ElemType;
                    if let ElemType::Struct(child_idx) = elem {
                        // 数组of结构体：合成 __询问数组$ 辅助函数，逐元素递归建结构体。
                        // 字段值 = 辅助函数(该字段对应的 JSON 子数组句柄)
                        let fn_name = self.register_ask_array(*child_idx)?;
                        let sub_arr = ask_mcall_node(
                            ask_id_node("JSON"),
                            "获取数组",
                            vec![handle.clone(), ask_str_node(nm)],
                        );
                        crate::parser::ast::AstNode::CallExpr(
                            crate::parser::ast::FunctionCallExpression {
                                module_qualifier: None,
                                callee: fn_name,
                                type_arguments: vec![],
                                arguments: vec![sub_arr],
                                span: Default::default(),
                            },
                        )
                    } else {
                        // 标量数组字段：runtime 一步转成 Qi 原生数组（rc=1 交出）
                        let getter = match elem {
                            ElemType::Int => "字段整数数组",
                            ElemType::Float => "字段浮点数组",
                            ElemType::Pointer => "字段字符串数组",
                            _ => {
                                return Err(format!(
                                    "询问：数组字段「{}」元素仅支持 整数/浮点数/字符串/结构体",
                                    nm
                                ))
                            }
                        };
                        ask_mcall_node(
                            ask_id_node("JSON"),
                            getter,
                            vec![handle.clone(), ask_str_node(nm)],
                        )
                    }
                }
                QiType::Dict(_) => {
                    use super::super::types::ElemType;
                    let Some((k_elem, v_elem)) = ty.dict_key_val() else {
                        return Err(format!("询问/JSON解码：字段「{}」字典类型未登记", nm));
                    };
                    if k_elem != ElemType::Pointer {
                        return Err(format!(
                            "询问/JSON解码：字段「{}」仅支持 字典<字符串, V>",
                            nm
                        ));
                    }
                    let fn_name = self.register_json_decode_dict_field(v_elem)?;
                    crate::parser::ast::AstNode::CallExpr(
                        crate::parser::ast::FunctionCallExpression {
                            module_qualifier: None,
                            callee: fn_name,
                            type_arguments: vec![],
                            arguments: vec![handle.clone(), ask_str_node(nm)],
                            span: Default::default(),
                        },
                    )
                }
                _ => {
                    return Err(format!(
                        "询问：字段「{}」类型不支持（v1：标量/无载荷枚举/嵌套结构体/标量数组/字典<字符串,V>）",
                        nm
                    ))
                }
            };
            field_val.push(StructFieldValue {
                name: nm.clone(),
                value: Box::new(val),
                span: Default::default(),
            });
        }
        Ok(StructLiteralExpression {
            struct_name: info.name.clone(),
            type_arguments: vec![],
            fields: field_val,
            spread_base: None,
            span: Default::default(),
        })
    }

    /// 结构体是否（递归）含数组字段。含则不宜用 json_schema strict：实测部分 provider
    /// （qwen3.7-plus）在 strict 下对**中文字符串数组**输出乱码空串，而 json_object 模式
    /// 靠文字 hint 反而正常。→ 含数组时退回 json_object。
    pub(in crate::codegen::inkwell_gen) fn ask_contains_array(&self, idx: u32, depth: u32) -> bool {
        if depth > 5 {
            return false;
        }
        let info = match self.symbol.struct_def.get(idx as usize) {
            Some(s) => s.clone(),
            None => return false,
        };
        for ty in info.field_types.iter() {
            match ty {
                QiType::Array(_) => return true,
                // 带载荷枚举：oneOf/判别在 strict 下 provider 支持不一，退 json_object+hint。
                // 选项<T> 可选字段也走这条：OpenAI 系 strict 要求 required 列全字段、
                // 可选性只能用 type:[X,"null"] 表达，而缺键语义靠 json_object+hint
                // （「不知道就省略这个键」）实测最稳，故统一退 json_object。
                QiType::Enum(eidx) | QiType::BoxedEnum(eidx) => {
                    if self
                        .symbol
                        .enum_def
                        .get(*eidx as usize)
                        .map(|e| e.boxed)
                        .unwrap_or(false)
                    {
                        return true;
                    }
                }
                QiType::Struct(child) => {
                    if self.ask_contains_array(*child, depth + 1) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// 结构化输出的 response_format 配置值：含数组 → "json_object"（hint 兜底，兼容性好）；
    /// 否则 → 完整 json_schema strict 对象（服务端语法级保证）。
    pub(in crate::codegen::inkwell_gen) fn ask_response_format(
        &self,
        idx: u32,
    ) -> Result<String, String> {
        if self.ask_contains_array(idx, 0) {
            Ok("json_object".to_string())
        } else {
            Ok(format!(
                "{{\"type\":\"json_schema\",\"json_schema\":{{\"name\":\"resp\",\"strict\":true,\"schema\":{}}}}}",
                self.ask_schema(idx, 0)?
            ))
        }
    }

    /// 递归生成结构体的 **JSON Schema**（strict 模式用）：标量映射 string/integer/number/boolean，
    /// 无载荷枚举 → {"type":"string","enum":[...变体名]}，嵌套结构体递归；
    /// 每层都 required 全字段 + additionalProperties:false（OpenAI strict 要求）。
    pub(in crate::codegen::inkwell_gen) fn ask_schema(
        &self,
        idx: u32,
        depth: u32,
    ) -> Result<String, String> {
        if depth > 5 {
            return Err("询问：结构体嵌套超过 5 层（疑似自引用）".to_string());
        }
        let info = self
            .symbol
            .struct_def
            .get(idx as usize)
            .ok_or_else(|| "询问：结构体未登记".to_string())?
            .clone();
        let mut props: Vec<String> = Vec::new();
        let mut req: Vec<String> = Vec::new();
        for (i, (nm, ty)) in info
            .field_name
            .iter()
            .zip(info.field_types.iter())
            .enumerate()
        {
            let mut child = match ty {
                QiType::Int => "{\"type\":\"integer\"}".to_string(),
                QiType::Float => "{\"type\":\"number\"}".to_string(),
                QiType::String => "{\"type\":\"string\"}".to_string(),
                QiType::Bool => "{\"type\":\"boolean\"}".to_string(),
                QiType::Enum(eidx) => {
                    let ei = self
                        .symbol
                        .enum_def
                        .get(*eidx as usize)
                        .ok_or_else(|| format!("询问：字段「{}」枚举未登记", nm))?;
                    let candidate: Vec<String> = ei
                        .variant
                        .iter()
                        .map(|v| format!("\"{}\"", v.name))
                        .collect();
                    format!("{{\"type\":\"string\",\"enum\":[{}]}}", candidate.join(","))
                }
                QiType::Struct(child_idx) => self.ask_schema(*child_idx, depth + 1)?,
                QiType::Array(elem) => {
                    use super::super::types::ElemType;
                    let item = match elem {
                        ElemType::Int => "{\"type\":\"integer\"}".to_string(),
                        ElemType::Float => "{\"type\":\"number\"}".to_string(),
                        ElemType::Bool => "{\"type\":\"boolean\"}".to_string(),
                        ElemType::Pointer => "{\"type\":\"string\"}".to_string(),
                        ElemType::Struct(child_idx) => self.ask_schema(*child_idx, depth + 1)?,
                        _ => {
                            return Err(format!(
                                "询问：数组字段「{}」元素仅支持 整数/浮点数/布尔/字符串/结构体",
                                nm
                            ))
                        }
                    };
                    format!("{{\"type\":\"array\",\"items\":{}}}", item)
                }
                _ => return Err(format!("询问：字段「{}」类型不支持 schema 生成", nm)),
            };
            if let Some(Some(desc)) = info.field_descs.get(i) {
                let esc = serde_json::to_string(desc).unwrap_or_else(|_| format!("\"{}\"", desc));
                if child.ends_with('}') {
                    child.pop();
                    child.push_str(&format!(",\"description\":{}}}", esc));
                }
            }
            props.push(format!("\"{}\":{}", nm, child));
            let is_optional = info.field_optional.get(i).copied().unwrap_or(false);
            if !is_optional {
                req.push(format!("\"{}\"", nm));
            }
        }
        Ok(format!(
            "{{\"type\":\"object\",\"properties\":{{{}}},\"required\":[{}],\"additionalProperties\":false}}",
            props.join(","),
            req.join(",")
        ))
    }

    /// 递归生成给模型看的字段结构说明（嵌套结构体展开成「(含：…)」，枚举列出候选）。
    pub(in crate::codegen::inkwell_gen) fn ask_field_desc(
        &self,
        idx: u32,
        depth: u32,
    ) -> Result<String, String> {
        if depth > 5 {
            return Ok(String::new()); // 防病态递归/自引用类型
        }
        let info = self
            .symbol
            .struct_def
            .get(idx as usize)
            .ok_or_else(|| "询问：结构体未登记".to_string())?
            .clone();
        let mut part: Vec<String> = Vec::new();
        for (i, (nm, ty)) in info
            .field_name
            .iter()
            .zip(info.field_types.iter())
            .enumerate()
        {
            let mut desc = match ty {
                // 选项<T> 可选字段：明示「可省略」——不知道就整个键不输出（也别写 null）
                QiType::Enum(eidx) | QiType::BoxedEnum(eidx)
                    if self.option_inner_type(*eidx).is_some() =>
                {
                    let inner_name = match self.option_inner_type(*eidx).unwrap() {
                        QiType::String => "字符串",
                        QiType::Int => "整数",
                        QiType::Float => "数字",
                        QiType::Bool => "布尔(true/false)",
                        _ => "值",
                    };
                    format!(
                        "\"{}\"(可选，值为{}；不知道或不适用就**完全省略这个键**，不要输出 null，不要编造)",
                        nm, inner_name
                    )
                }
                QiType::Enum(eidx) | QiType::BoxedEnum(eidx) => {
                    let ei = self.symbol.enum_def.get(*eidx as usize);
                    match ei {
                        // 带载荷枚举：字段是对象 {变体, 参数1, ...}。候选名保持**裸名**
                        // （实测把「(需 参数1)」等装饰混进候选列表，模型会原样抄进
                        // "变体" 值），带参变体的参数键单独说明。
                        Some(e) if e.boxed => {
                            let names_map: Vec<String> =
                                e.variant.iter().map(|v| v.name.clone()).collect();
                            let param_doc: Vec<String> = e
                                .variant
                                .iter()
                                .filter(|v| !v.payload.is_empty())
                                .map(|v| {
                                    let arg: Vec<String> = (1..=v.payload.len())
                                        .map(|i| format!("\"参数{}\"", i))
                                        .collect();
                                    format!("选 {} 时另加 {}", v.name, arg.join("、"))
                                })
                                .collect();
                            format!(
                                "\"{}\"(对象，其 \"变体\" 字段只能原样填以下之一（只写名字本身，不加括号或其它字）: {}；{})",
                                nm,
                                names_map.join("/"),
                                param_doc.join("；")
                            )
                        }
                        Some(e) => {
                            let candidate = e
                                .variant
                                .iter()
                                .map(|v| v.name.clone())
                                .collect::<Vec<_>>()
                                .join("/");
                            format!("\"{}\"(必须是: {})", nm, candidate)
                        }
                        None => format!("\"{}\"", nm),
                    }
                }
                QiType::Struct(child_idx) => {
                    format!(
                        "\"{}\"(对象，含 {})",
                        nm,
                        self.ask_field_desc(*child_idx, depth + 1)?
                    )
                }
                // 数组of结构体：说明每项的对象结构（递归展开）
                QiType::Array(super::super::types::ElemType::Struct(child_idx)) => {
                    format!(
                        "\"{}\"(数组，每项是对象，含 {})",
                        nm,
                        self.ask_field_desc(*child_idx, depth + 1)?
                    )
                }
                _ => format!("\"{}\"", nm),
            };
            if let Some(Some(field_desc)) = info.field_descs.get(i) {
                desc.push_str(&format!("（{}）", field_desc));
            }
            if info.field_optional.get(i).copied().unwrap_or(false) && !desc.contains("可选") {
                desc.push_str("（可选）");
            }
            part.push(desc);
        }
        Ok(part.join("、"))
    }

    /// `询问<结构体>(会话, 提示)` 脱糖 —— 类型定向结构化输出。
    /// 编译期从结构体字段生成结构说明提示 + 开 provider JSON 模式(response_format)，
    /// 调 `大模型.对话`，`JSON.解码` 后**递归**反序列化回强类型结构体（支持嵌套结构体、
    /// 无载荷枚举字段）。全部复用现成 codegen（stdlib 方法调用 + 结构体字面量）。
    /// v1：T 必须是结构体；字段支持 标量/无载荷枚举/嵌套结构体；数组字段暂不支持。
    /// 询问 / 尝试询问 共用：构造「首问 → 解码失败则带反馈追问（≤2 次）」的前缀语句
    /// （Instructor / instructor-py 式的校验反馈重试）。产出：
    ///   设 response_format → 首问 → 解码 → `当(解码失败 且 已重试<2)` 追问 → 复原 format。
    /// 追问提示把上次原始回复截断（文本.子串 0..200，字节安全）拼进反馈，诱导模型只出 JSON。
    /// 局部：`__提示`(mut) / `__r`(mut 最近回复) / `__j`(mut 解码句柄，≤0 视为失败) / `__次`(mut 已重试)。
    /// 尾部（成功建结构体 / 失败返回）由各调用方追加。裸赋值一律包 表达式语句（否则被静默跳过）。
    fn ask_retry_prefix(strict: &str, hint: &str) -> Vec<AstNode> {
        use crate::parser::ast::{
            AssignmentExpression, BasicType, BinaryExpression, ExpressionStatement,
            LiteralExpression, TypeNode, VariableDeclaration, WhileStatement,
        };
        let stmt = |e: AstNode| {
            AstNode::ExprStmt(ExpressionStatement {
                expression: Box::new(e),
                span: Default::default(),
            })
        };
        let add_op = |a: AstNode, b: AstNode| {
            AstNode::BinaryExpr(BinaryExpression {
                left: Box::new(a),
                operator: BinaryOperator::Add,
                right: Box::new(b),
                span: Default::default(),
            })
        };
        let int_lit = |n: i64| {
            AstNode::LiteralExpr(LiteralExpression {
                value: LiteralValue::Int(n),
                span: Default::default(),
            })
        };
        let cmp = |a: AstNode, op: BinaryOperator, b: AstNode| {
            AstNode::BinaryExpr(BinaryExpression {
                left: Box::new(a),
                operator: op,
                right: Box::new(b),
                span: Default::default(),
            })
        };
        let mut_decl = |nm: &str, t: BasicType, init_expr: AstNode| {
            AstNode::VarDecl(VariableDeclaration {
                name: nm.to_string(),
                type_annotation: Some(TypeNode::BasicType(t)),
                initializer: Some(Box::new(init_expr)),
                is_mutable: true,
                span: Default::default(),
            })
        };
        let assigned = |nm: &str, v: AstNode| {
            stmt(AstNode::AssignExpr(AssignmentExpression {
                target: Box::new(ask_id_node(nm)),
                value: Box::new(v),
                span: Default::default(),
            }))
        };
        let dialog = || {
            ask_mcall_node(
                ask_id_node("大模型"),
                "对话",
                vec![ask_id_node("会话"), ask_id_node("__提示")],
            )
        };
        let decoded = || ask_mcall_node(ask_id_node("JSON"), "解码", vec![ask_id_node("__r")]);
        let set_fmt = |v: &str| {
            stmt(ask_mcall_node(
                ask_id_node("大模型"),
                "设置配置",
                vec![
                    ask_id_node("会话"),
                    ask_str_node("response_format"),
                    ask_str_node(v),
                ],
            ))
        };

        // 首问提示 = 提示 + hint
        let first_ask_prompt = add_op(ask_id_node("提示"), ask_str_node(hint));
        // 追问提示 = 提示 + hint + 反馈前缀 + 文本.子串(__r,0,200) + 反馈后缀
        let followup_ask_prompt = add_op(
            add_op(
                add_op(
                    add_op(ask_id_node("提示"), ask_str_node(hint)),
                    ask_str_node("\n\n注意：你上次的输出无法解析为 JSON（片段："),
                ),
                ask_mcall_node(
                    ask_id_node("文本"),
                    "子串",
                    vec![ask_id_node("__r"), int_lit(0), int_lit(200)],
                ),
            ),
            ask_str_node("）。请严格只输出一个合法 JSON 对象。"),
        );

        let loop_val = AstNode::WhileStmt(WhileStatement {
            condition: Box::new(cmp(
                cmp(ask_id_node("__j"), BinaryOperator::Lt, int_lit(1)),
                BinaryOperator::And,
                cmp(ask_id_node("__次"), BinaryOperator::Lt, int_lit(2)),
            )),
            body: vec![
                assigned("__提示", followup_ask_prompt),
                assigned("__r", dialog()),
                assigned("__j", decoded()),
                assigned("__次", add_op(ask_id_node("__次"), int_lit(1))),
            ],
            span: Default::default(),
        });

        vec![
            set_fmt(strict),
            mut_decl("__提示", BasicType::String, first_ask_prompt),
            mut_decl("__r", BasicType::String, dialog()),
            mut_decl("__j", BasicType::Int, decoded()),
            mut_decl("__次", BasicType::Int, int_lit(0)),
            loop_val,
            set_fmt(""),
        ]
    }

    /// `询问::<T>(会话, 提示)` —— 合成包装函数 `__询问$T(会话:整数,提示:字符串): T`，
    /// 体走 询问重试前缀（校验反馈重试 ≤2 次），末尾 `返回 T{…递归反序列化…}`。
    /// 与 尝试询问 对称（都走 待合成询问 队列延迟生成体），调用点改写成普通函数调用。
    /// 最终仍失败 → 用 ≤0 句柄建空结构体（getter 取默认值），保持既有兜底行为。
    pub(in crate::codegen::inkwell_gen) fn register_ask(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<crate::parser::ast::FunctionCallExpression, String> {
        use crate::parser::ast::{
            BasicType, FunctionCallExpression, FunctionDeclaration, Parameter, ReturnStatement,
            TypeNode, Visibility,
        };
        if call.arguments.len() != 2 {
            return Err("询问<T>(会话, 提示) 需要正好 2 个实参（会话句柄, 提示）".to_string());
        }
        let idx = match self.symbol.resolve_type(&call.type_arguments[0]) {
            QiType::Struct(i) => i,
            _ => return Err("询问<T> 的 T 必须是结构体类型".to_string()),
        };
        let t_name = self
            .symbol
            .struct_def
            .get(idx as usize)
            .map(|s| s.name.clone())
            .ok_or_else(|| "询问：结构体未登记".to_string())?;
        let fn_name = format!("__询问${}", t_name);
        let rewritten = FunctionCallExpression {
            module_qualifier: None,
            callee: fn_name.clone(),
            type_arguments: vec![],
            arguments: call.arguments.clone(),
            span: call.span.clone(),
        };
        if self.synthesized_asks.contains(&fn_name) {
            return Ok(rewritten);
        }

        // 结构化输出格式 + 递归结构说明 hint（含嵌套结构体展开 + 枚举候选）
        let strict = self.ask_response_format(idx)?;
        let hint = format!(
            "\n\n严格要求：只输出一个 JSON 对象，含字段：{}。不要任何解释、不要代码块标记。",
            self.ask_field_desc(idx, 0)?
        );
        let mut body = Self::ask_retry_prefix(&strict, &hint);
        // 返回 T{…递归反序列化（嵌套结构体自动递归）…}
        body.push(AstNode::ReturnStmt(ReturnStatement {
            value: Some(Box::new(AstNode::StructInitExpr(
                self.ask_build_struct(idx, ask_id_node("__j"))?,
            ))),
            span: Default::default(),
        }));
        let arg = |n: &str, t: BasicType| Parameter {
            name: n.to_string(),
            type_annotation: Some(TypeNode::BasicType(t)),
            default_value: None,
            is_variadic: false,
            annotations: vec![],
            span: Default::default(),
        };
        let f = FunctionDeclaration {
            name: fn_name.clone(),
            type_params: vec![],
            parameters: vec![arg("会话", BasicType::Int), arg("提示", BasicType::String)],
            return_type: Some(TypeNode::CustomType(t_name)),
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

    /// `解码为::<T>(JSON对象句柄)` → T —— 通用的「JSON 对象 → 结构体」。
    ///
    /// 复用 询问建结构体：整数/浮点/字符串/布尔/嵌套结构体/枚举/选项<T> 都按字段名
    /// 递归取。合成 `__解码为$T(句柄: 整数) : T`，调用点改写成普通调用。
    pub(in crate::codegen::inkwell_gen) fn register_decode_as(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<crate::parser::ast::FunctionCallExpression, String> {
        use crate::parser::ast::{
            BasicType, FunctionCallExpression, FunctionDeclaration, Parameter, ReturnStatement,
            TypeNode, Visibility,
        };
        if call.arguments.len() != 1 {
            return Err("解码为<T>(JSON对象句柄) 需要正好 1 个实参".to_string());
        }
        let idx = match self.symbol.resolve_type(&call.type_arguments[0]) {
            QiType::Struct(i) => i,
            _ => return Err("解码为<T> 的 T 必须是结构体类型".to_string()),
        };
        let t_name = self
            .symbol
            .struct_def
            .get(idx as usize)
            .map(|s| s.name.clone())
            .ok_or_else(|| "解码为：结构体未登记".to_string())?;
        let fn_name = format!("__解码为${}", t_name);
        let rewritten = FunctionCallExpression {
            module_qualifier: None,
            callee: fn_name.clone(),
            type_arguments: vec![],
            arguments: call.arguments.clone(),
            span: call.span.clone(),
        };
        if self.synthesized_asks.contains(&fn_name) {
            return Ok(rewritten);
        }
        let body = vec![AstNode::ReturnStmt(ReturnStatement {
            value: Some(Box::new(AstNode::StructInitExpr(
                self.ask_build_struct(idx, ask_id_node("__j"))?,
            ))),
            span: Default::default(),
        })];
        let f = FunctionDeclaration {
            name: fn_name.clone(),
            type_params: vec![],
            parameters: vec![Parameter {
                name: "__j".to_string(),
                type_annotation: Some(TypeNode::BasicType(BasicType::Int)),
                default_value: None,
                is_variadic: false,
                annotations: vec![],
                span: Default::default(),
            }],
            return_type: Some(TypeNode::CustomType(t_name)),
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

    /// `异步询问::<T>(会话, 提示)` → `未来<T>` —— 语言级并行结构化输出（延迟解码 future）。
    ///
    /// 实现路径（真并行，不是 eager）：调用点内联
    ///   设 response_format → `大模型.异步对话`（qi_llm_chat_async **同步克隆会话**后
    ///   spawn HTTP 线程，立即返回在飞 future）→ 复原 response_format，
    /// 把该 未来<字符串> **重新定型为 未来<结构体 T>** 交出。JSON→T 的解码推迟到
    /// `等待`：await 拿到 payload 后按 RC header magic 区分（qi_rc_is_string）——
    /// 字符串（本糖产物）→ 调 `__异步询问收$T` 解码建 T；结构体指针（普通 eager
    /// future）→ 原样返回。见 异步.rs 生成等待。
    ///
    /// 取舍（如实记录）：
    /// - N 个 异步询问 = N 条并发 HTTP 线程，await 时才收割 —— 真并行；
    /// - v1 无「校验反馈重试」（同步 询问 有）：重试需在 await 后串行追问，
    ///   会把并行收割点变成阻塞重问；解码失败按 询问 兜底语义给空结构体；
    /// - API 失败的 future 被 等待 时沿既有语义抛 Qi 异常（尝试 可捕获），
    ///   与 大模型.异步对话 行为一致。
    pub(in crate::codegen::inkwell_gen) fn emit_async_ask(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        use crate::parser::ast::BinaryExpression;
        if call.arguments.len() != 2 {
            return Err("异步询问<T>(会话, 提示) 需要正好 2 个实参（会话句柄, 提示）".to_string());
        }
        let idx = match self.symbol.resolve_type(&call.type_arguments[0]) {
            QiType::Struct(i) => i,
            _ => return Err("异步询问<T> 的 T 必须是结构体类型".to_string()),
        };
        let strict = self.ask_response_format(idx)?;
        let hint = format!(
            "\n\n严格要求：只输出一个 JSON 对象，含字段：{}。不要任何解释、不要代码块标记。",
            self.ask_field_desc(idx, 0)?
        );

        // 会话落 i64 临时（多处引用不重复求值）
        let n = self.ask_count;
        self.ask_count += 1;
        let session_name = format!("__aw_s{}", n);
        let (sess_v, _) = self
            .emit_expr(&call.arguments[0])?
            .ok_or_else(|| "异步询问：会话参数无值".to_string())?;
        let s_ptr = self
            .builder
            .build_alloca(self.ctx.i64_type(), &session_name)
            .map_err(|e| e.to_string())?;
        self.builder
            .build_store(s_ptr, sess_v)
            .map_err(|e| e.to_string())?;
        self.var_table
            .insert(session_name.clone(), (s_ptr, QiType::Int));

        // 开结构化输出 → 异步对话（同步克隆会话配置后 spawn，立即返回）→ 复原
        let opened = ask_mcall_node(
            ask_id_node("大模型"),
            "设置配置",
            vec![
                ask_id_node(&session_name),
                ask_str_node("response_format"),
                ask_str_node(&strict),
            ],
        );
        self.emit_expr(&opened)?;
        let combined_prompt = AstNode::BinaryExpr(BinaryExpression {
            left: Box::new(call.arguments[1].clone()),
            operator: BinaryOperator::Add,
            right: Box::new(ask_str_node(&hint)),
            span: Default::default(),
        });
        let sent = ask_mcall_node(
            ask_id_node("大模型"),
            "异步对话",
            vec![ask_id_node(&session_name), combined_prompt],
        );
        let (fut_v, _) = self
            .emit_expr(&sent)?
            .ok_or_else(|| "异步询问：异步对话无值".to_string())?;
        let closed = ask_mcall_node(
            ask_id_node("大模型"),
            "设置配置",
            vec![
                ask_id_node(&session_name),
                ask_str_node("response_format"),
                ask_str_node(""),
            ],
        );
        self.emit_expr(&closed)?;

        // 预登记解码接收器（幂等）—— 等待 处也会登记；这里先登记保证 T 的
        // 嵌套辅助（枚举/数组/选项）在 ask 编译单元内就绪。
        self.register_async_ask_recv(idx)?;

        Ok((
            fut_v,
            QiType::Future(super::super::types::ElemType::Struct(idx)),
        ))
    }

    /// 异步询问 的延迟解码接收器：合成 `__异步询问收$T(__r: 字符串) : T`
    ///   变量 __j = JSON.解码(__r); 返回 T{…递归反序列化…};
    /// `等待 未来<T>` 的 IR 在 payload 是字符串时调它。幂等，入 待合成询问 队列。
    pub(in crate::codegen::inkwell_gen) fn register_async_ask_recv(
        &mut self,
        idx: u32,
    ) -> Result<String, String> {
        use crate::parser::ast::{
            BasicType, FunctionDeclaration, Parameter, ReturnStatement, TypeNode,
            VariableDeclaration, Visibility,
        };
        let t_name = self
            .symbol
            .struct_def
            .get(idx as usize)
            .map(|s| s.name.clone())
            .ok_or_else(|| "异步询问：结构体未登记".to_string())?;
        let fn_name = format!("__异步询问收${}", t_name);
        if self.synthesized_asks.contains(&fn_name) {
            return Ok(fn_name);
        }
        let decoded = AstNode::VarDecl(VariableDeclaration {
            name: "__j".to_string(),
            type_annotation: Some(TypeNode::BasicType(BasicType::Int)),
            initializer: Some(Box::new(ask_mcall_node(
                ask_id_node("JSON"),
                "解码",
                vec![ask_id_node("__r")],
            ))),
            is_mutable: false,
            span: Default::default(),
        });
        let ret = AstNode::ReturnStmt(ReturnStatement {
            value: Some(Box::new(AstNode::StructInitExpr(
                self.ask_build_struct(idx, ask_id_node("__j"))?,
            ))),
            span: Default::default(),
        });
        let f = FunctionDeclaration {
            name: fn_name.clone(),
            type_params: vec![],
            parameters: vec![Parameter {
                name: "__r".to_string(),
                type_annotation: Some(TypeNode::BasicType(BasicType::String)),
                default_value: None,
                is_variadic: false,
                annotations: vec![],
                span: Default::default(),
            }],
            return_type: Some(TypeNode::CustomType(t_name)),
            body: vec![decoded, ret],
            visibility: Visibility::Private,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        self.declare_fn_proto(&f)?;
        self.pending_asks.push((f, self.current_pkg.clone()));
        self.synthesized_asks.insert(fn_name.clone());
        Ok(fn_name)
    }

    /// 判定枚举实例是否为内建 选项<T>（实例名 `选项$…`、无包、有/无 双变体），
    /// 是则返回内类型 T。用户枚举不可能撞名（标识符里不含 `$`）。
    pub(in crate::codegen::inkwell_gen) fn option_inner_type(&self, eidx: u32) -> Option<QiType> {
        let ei = self.symbol.enum_def.get(eidx as usize)?;
        if ei.pkg.is_none()
            && ei.name.starts_with("选项$")
            && ei.variant.len() == 2
            && ei.variant[0].name == "有"
            && ei.variant[1].name == "无"
        {
            ei.variant[0].payload.first().copied()
        } else {
            None
        }
    }

    /// 选项<T> 可选字段反序列化：合成
    /// `__询问选项$<内类型>(__句柄:整数, __键:字符串): 选项<内T>`
    ///   如果 JSON.是否包含键(__句柄, __键) == 0 { 返回 无; }   // 缺键或值为 null
    ///   返回 有(<按内类型 getter>);
    /// 键名作参数 ⇒ 同内类型全局复用同一个辅助函数。v1 内类型仅标量
    /// （字符串/整数/浮点数/布尔）；选项<结构体>/选项<数组>/选项<枚举> 留 v2。
    /// 函数体入 待合成询问 队列延迟生成（与 登记询问枚举 同款）。
    pub(in crate::codegen::inkwell_gen) fn register_ask_option(
        &mut self,
        inner: QiType,
    ) -> Result<String, String> {
        use crate::parser::ast::{
            AstNode, BasicType, BinaryExpression, FunctionDeclaration, IfStatement,
            LiteralExpression, OptionType, Parameter, ReturnStatement, TypeNode, Visibility,
        };
        let (tag_val, inner_node, getter) = match inner {
            QiType::String => ("字符串", BasicType::String, "获取字符串"),
            QiType::Int => ("整数", BasicType::Int, "获取整数"),
            QiType::Float => ("浮点数", BasicType::Float, "获取浮点数"),
            QiType::Bool => ("布尔", BasicType::Bool, "获取布尔"),
            _ => return Err(
                "选项字段 v1 仅支持 选项<字符串/整数/浮点数/布尔>（选项<结构体>/选项<数组> 留 v2）"
                    .to_string(),
            ),
        };
        let fn_name = format!("__询问选项${}", tag_val);
        if self.synthesized_asks.contains(&fn_name) {
            return Ok(fn_name);
        }
        let int_lit = |n: i64| {
            AstNode::LiteralExpr(LiteralExpression {
                value: LiteralValue::Int(n),
                span: Default::default(),
            })
        };
        // 如果 (JSON.是否包含键(__句柄, __键) == 0) { 返回 无; }
        let missing_key_bb = AstNode::IfStmt(IfStatement {
            condition: Box::new(AstNode::BinaryExpr(BinaryExpression {
                left: Box::new(ask_mcall_node(
                    ask_id_node("JSON"),
                    "是否包含键",
                    vec![ask_id_node("__句柄"), ask_id_node("__键")],
                )),
                operator: BinaryOperator::Eq,
                right: Box::new(int_lit(0)),
                span: Default::default(),
            })),
            then_branch: vec![AstNode::ReturnStmt(ReturnStatement {
                value: Some(Box::new(ask_id_node("无"))),
                span: Default::default(),
            })],
            else_branch: None,
            span: Default::default(),
        });
        // 取值：布尔 getter 返回 整数(0/1)，比较成真布尔再进 有()
        let fetched_val = {
            let g = ask_mcall_node(
                ask_id_node("JSON"),
                getter,
                vec![ask_id_node("__句柄"), ask_id_node("__键")],
            );
            if matches!(inner, QiType::Bool) {
                AstNode::BinaryExpr(BinaryExpression {
                    left: Box::new(g),
                    operator: BinaryOperator::Eq,
                    right: Box::new(int_lit(1)),
                    span: Default::default(),
                })
            } else {
                g
            }
        };
        // 返回 有(取值); —— 有/无 是内置裸名构造子，由返回类型 选项<内T> 定型（规则①）
        let has_ret = AstNode::ReturnStmt(ReturnStatement {
            value: Some(Box::new(AstNode::CallExpr(
                crate::parser::ast::FunctionCallExpression {
                    module_qualifier: None,
                    callee: "有".to_string(),
                    type_arguments: vec![],
                    arguments: vec![fetched_val],
                    span: Default::default(),
                },
            ))),
            span: Default::default(),
        });
        let arg = |nm: &str, t: BasicType| Parameter {
            name: nm.to_string(),
            type_annotation: Some(TypeNode::BasicType(t)),
            default_value: None,
            is_variadic: false,
            annotations: vec![],
            span: Default::default(),
        };
        let f = FunctionDeclaration {
            name: fn_name.clone(),
            type_params: vec![],
            parameters: vec![
                arg("__句柄", BasicType::Int),
                arg("__键", BasicType::String),
            ],
            return_type: Some(TypeNode::OptionType(OptionType {
                inner_type: Box::new(TypeNode::BasicType(inner_node)),
            })),
            body: vec![missing_key_bb, has_ret],
            visibility: Visibility::Private,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        self.declare_fn_proto(&f)?;
        self.pending_asks.push((f, self.current_pkg.clone()));
        self.synthesized_asks.insert(fn_name.clone());
        Ok(fn_name)
    }

    /// `尝试询问::<T>(会话, 提示)` 登记：合成 `__尝试询问$T名(会话,提示): 结果<T,字符串>`
    /// 包装函数（声明原型 + 入待合成队列，体稍后统一生成——成/败 靠函数返回类型标注
    /// 统一为 结果<T,字符串>），返回改写后的普通调用 AST。幂等（同 T 只合成一次）。
    /// 带载荷枚举字段反序列化：合成 `__询问枚举$枚举名(子对象): 枚举` 辅助函数——
    /// 按判别键 "变体"→tag 走 if 链，构造对应变体（带载荷调 变体名(载荷getter)，
    /// 无载荷用 枚举名.变体）。位置载荷在 JSON 里用键「参数1/参数2/…」。
    /// 兜底走第一个无载荷变体（要求枚举至少有一个无载荷变体）。函数体入
    /// 待合成询问 队列，与 尝试询问 同款延迟合成。返回辅助函数名。
    pub(in crate::codegen::inkwell_gen) fn register_ask_enum(
        &mut self,
        eidx: u32,
    ) -> Result<String, String> {
        use super::super::types::ElemType;
        use crate::parser::ast::{
            AstNode, BasicType, BinaryExpression, FunctionDeclaration, IfStatement,
            LiteralExpression, Parameter, ReturnStatement, TypeNode, VariableDeclaration,
            Visibility,
        };
        let ei = self
            .symbol
            .enum_def
            .get(eidx as usize)
            .ok_or_else(|| "询问：枚举未登记".to_string())?
            .clone();
        let fn_name = format!("__询问枚举${}", ei.name);
        if self.synthesized_asks.contains(&fn_name) {
            return Ok(fn_name);
        }
        // 兜底：第一个无载荷变体
        let fallback = ei
            .variant
            .iter()
            .find(|v| v.payload.is_empty())
            .ok_or_else(|| {
                format!(
                    "询问：带载荷枚举「{}」需至少一个无载荷变体作兜底（如 未知）",
                    ei.name
                )
            })?
            .name
            .clone();
        let csv: String = ei
            .variant
            .iter()
            .map(|v| v.name.clone())
            .collect::<Vec<_>>()
            .join(",");
        // 变体构造 AST：无载荷 → 枚举名.变体（字段访问）；带载荷 → 变体名(载荷getter…)
        let enum_name = ei.name.clone();
        let build_variant =
            |v: &super::super::type_check::EnumVariantInfo| -> Result<AstNode, String> {
                if v.payload.is_empty() {
                    Ok(AstNode::FieldAccessExpr(
                        crate::parser::ast::FieldAccessExpression {
                            object: Box::new(ask_id_node(&enum_name)),
                            field: v.name.clone(),
                            span: Default::default(),
                        },
                    ))
                } else {
                    let mut args: Vec<AstNode> = Vec::new();
                    for (i, ty) in v.payload.iter().enumerate() {
                        let key = format!("参数{}", i + 1);
                        let val = match ty {
                        QiType::Int => {
                            ask_mcall_node(ask_id_node("JSON"), "获取整数", vec![ask_id_node("__对象"), ask_str_node(&key)])
                        }
                        QiType::Float => ask_mcall_node(
                            ask_id_node("JSON"),
                            "获取浮点数",
                            vec![ask_id_node("__对象"), ask_str_node(&key)],
                        ),
                        QiType::String => ask_mcall_node(
                            ask_id_node("JSON"),
                            "获取字符串",
                            vec![ask_id_node("__对象"), ask_str_node(&key)],
                        ),
                        QiType::Bool => {
                            ask_mcall_node(ask_id_node("JSON"), "获取布尔", vec![ask_id_node("__对象"), ask_str_node(&key)])
                        }
                        QiType::Array(ElemType::Pointer) => ask_mcall_node(
                            ask_id_node("JSON"),
                            "字段字符串数组",
                            vec![ask_id_node("__对象"), ask_str_node(&key)],
                        ),
                        QiType::Array(ElemType::Int) => ask_mcall_node(
                            ask_id_node("JSON"),
                            "字段整数数组",
                            vec![ask_id_node("__对象"), ask_str_node(&key)],
                        ),
                        _ => {
                            return Err(format!(
                                "询问：带载荷枚举「{}」变体「{}」的载荷类型暂不支持（v1：标量/字符串数组/整数数组）",
                                enum_name, v.name
                            ))
                        }
                    };
                        args.push(val);
                    }
                    // 自定义带载荷变体构造是 枚举名.变体名(载荷)（裸名仅内置 成/败/有 特例）。
                    // 用「方法调用表达式」表达 枚举名.变体名(...)。
                    Ok(AstNode::MethodCallExpr(
                        crate::parser::ast::MethodCallExpression {
                            object: Box::new(ask_id_node(&enum_name)),
                            method_name: v.name.clone(),
                            arguments: args,
                            span: Default::default(),
                        },
                    ))
                }
            };
        // body：变量 __t = 枚举序号(csv, 获取字符串(__对象,"变体")); if 链; 兜底 return
        let mut body: Vec<AstNode> = Vec::new();
        body.push(AstNode::VarDecl(VariableDeclaration {
            name: "__t".to_string(),
            type_annotation: Some(TypeNode::BasicType(BasicType::Int)),
            initializer: Some(Box::new(ask_mcall_node(
                ask_id_node("JSON"),
                "枚举序号",
                vec![
                    ask_str_node(&csv),
                    ask_mcall_node(
                        ask_id_node("JSON"),
                        "获取字符串",
                        vec![ask_id_node("__对象"), ask_str_node("变体")],
                    ),
                ],
            ))),
            is_mutable: false,
            span: Default::default(),
        }));
        for v in ei.variant.iter() {
            body.push(AstNode::IfStmt(IfStatement {
                condition: Box::new(AstNode::BinaryExpr(BinaryExpression {
                    left: Box::new(ask_id_node("__t")),
                    operator: BinaryOperator::Eq,
                    right: Box::new(AstNode::LiteralExpr(LiteralExpression {
                        value: LiteralValue::Int(v.tag),
                        span: Default::default(),
                    })),
                    span: Default::default(),
                })),
                then_branch: vec![AstNode::ReturnStmt(ReturnStatement {
                    value: Some(Box::new(build_variant(v)?)),
                    span: Default::default(),
                })],
                else_branch: None,
                span: Default::default(),
            }));
        }
        // 兜底
        let fallback_variant = ei.variant.iter().find(|v| v.name == fallback).unwrap();
        body.push(AstNode::ReturnStmt(ReturnStatement {
            value: Some(Box::new(build_variant(fallback_variant)?)),
            span: Default::default(),
        }));

        let f = FunctionDeclaration {
            name: fn_name.clone(),
            type_params: vec![],
            parameters: vec![Parameter {
                name: "__对象".to_string(),
                type_annotation: Some(TypeNode::BasicType(BasicType::Int)),
                default_value: None,
                is_variadic: false,
                annotations: vec![],
                span: Default::default(),
            }],
            return_type: Some(TypeNode::CustomType(enum_name.clone())),
            body,
            visibility: Visibility::Private,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        self.declare_fn_proto(&f)?;
        self.pending_asks.push((f, self.current_pkg.clone()));
        self.synthesized_asks.insert(fn_name.clone());
        Ok(fn_name)
    }

    /// 数组of结构体字段反序列化：合成 `__询问数组$<idx>_<结构体名>(JSON数组句柄:整数):
    /// 数组<结构体>` 辅助函数 —— n=JSON.数组长度 → out=JSON.分配对象数组(n)
    /// （槽零初始化 rc=1）→ 当 循环逐元素 JSON.数组获取对象 + 递归 询问建结构体
    /// 构造结构体字面量存槽（rc=1 转移进槽）→ 返回 out（返回约定 +1，转移给
    /// 字段槽；数组释放走类型化 qi.release.arr.s<idx> 级联）。函数体入
    /// 待合成询问 队列延迟合成。幂等；先占坑再建体防自引用无限递归。
    pub(in crate::codegen::inkwell_gen) fn register_ask_array(
        &mut self,
        idx: u32,
    ) -> Result<String, String> {
        let struct_name = self
            .symbol
            .struct_def
            .get(idx as usize)
            .ok_or_else(|| "询问：数组元素结构体未登记".to_string())?
            .name
            .clone();
        let fn_name = format!("__询问数组${}_{}", idx, struct_name);
        if self.synthesized_asks.contains(&fn_name) {
            return Ok(fn_name);
        }
        // 先占坑：元素结构体里再嵌 数组<同结构体>（自引用）时直接复用名字，不无限递归
        self.synthesized_asks.insert(fn_name.clone());
        match self.register_ask_array_body(idx, &struct_name, &fn_name) {
            Ok(()) => Ok(fn_name),
            Err(e) => {
                self.synthesized_asks.remove(&fn_name);
                Err(e)
            }
        }
    }

    /// 登记询问数组 的函数体构造（拆出来便于失败时回滚占坑）。
    fn register_ask_array_body(
        &mut self,
        idx: u32,
        struct_name: &str,
        fn_name: &str,
    ) -> Result<(), String> {
        use crate::parser::ast::{
            ArrayAccessExpression, ArrayType, AssignmentExpression, AstNode, BasicType,
            BinaryExpression, ExpressionStatement, FunctionDeclaration, LiteralExpression,
            Parameter, ReturnStatement, TypeNode, VariableDeclaration, Visibility, WhileStatement,
        };
        // 赋值当语句用必须包 表达式语句 —— 生成语句 对裸 赋值表达式 走 `_ => Ok(())`
        // 静默跳过（血泪：漏包时 __i 永不自增 → 死循环）
        let stmt = |e: AstNode| {
            AstNode::ExprStmt(ExpressionStatement {
                expression: Box::new(e),
                span: Default::default(),
            })
        };
        let int_node = || TypeNode::BasicType(BasicType::Int);
        let arr_type_node = || {
            TypeNode::ArrayType(ArrayType {
                element_type: Box::new(TypeNode::CustomType(struct_name.to_string())),
                size: None,
            })
        };
        let zero = AstNode::LiteralExpr(LiteralExpression {
            value: LiteralValue::Int(0),
            span: Default::default(),
        });
        let one = AstNode::LiteralExpr(LiteralExpression {
            value: LiteralValue::Int(1),
            span: Default::default(),
        });

        // 元素结构体字面量（句柄 = __元素）——递归支持嵌套结构体/枚举/数组字段
        let elem_lit = AstNode::StructInitExpr(self.ask_build_struct(idx, ask_id_node("__元素"))?);

        let mut body: Vec<AstNode> = Vec::new();
        // 变量 __n: 整数 = JSON.数组长度(__数组)
        body.push(AstNode::VarDecl(VariableDeclaration {
            name: "__n".to_string(),
            type_annotation: Some(int_node()),
            initializer: Some(Box::new(ask_mcall_node(
                ask_id_node("JSON"),
                "数组长度",
                vec![ask_id_node("__数组")],
            ))),
            is_mutable: false,
            span: Default::default(),
        }));
        // 变量 __出: 数组<结构体> = JSON.分配对象数组(__n)
        body.push(AstNode::VarDecl(VariableDeclaration {
            name: "__出".to_string(),
            type_annotation: Some(arr_type_node()),
            initializer: Some(Box::new(ask_mcall_node(
                ask_id_node("JSON"),
                "分配对象数组",
                vec![ask_id_node("__n")],
            ))),
            is_mutable: true,
            span: Default::default(),
        }));
        // 变量 __i: 整数 = 0
        body.push(AstNode::VarDecl(VariableDeclaration {
            name: "__i".to_string(),
            type_annotation: Some(int_node()),
            initializer: Some(Box::new(zero)),
            is_mutable: true,
            span: Default::default(),
        }));
        // 当 (__i < __n) { 变量 __元素 = JSON.数组获取对象(__数组, __i);
        //                  __出[__i] = 元素字面量; __i = __i + 1; }
        let loop_body: Vec<AstNode> = vec![
            AstNode::VarDecl(VariableDeclaration {
                name: "__元素".to_string(),
                type_annotation: Some(int_node()),
                initializer: Some(Box::new(ask_mcall_node(
                    ask_id_node("JSON"),
                    "数组获取对象",
                    vec![ask_id_node("__数组"), ask_id_node("__i")],
                ))),
                is_mutable: false,
                span: Default::default(),
            }),
            stmt(AstNode::AssignExpr(AssignmentExpression {
                target: Box::new(AstNode::IndexExpr(ArrayAccessExpression {
                    array: Box::new(ask_id_node("__出")),
                    index: Box::new(ask_id_node("__i")),
                    span: Default::default(),
                })),
                value: Box::new(elem_lit),
                span: Default::default(),
            })),
            stmt(AstNode::AssignExpr(AssignmentExpression {
                target: Box::new(ask_id_node("__i")),
                value: Box::new(AstNode::BinaryExpr(BinaryExpression {
                    left: Box::new(ask_id_node("__i")),
                    operator: BinaryOperator::Add,
                    right: Box::new(one),
                    span: Default::default(),
                })),
                span: Default::default(),
            })),
        ];
        body.push(AstNode::WhileStmt(WhileStatement {
            condition: Box::new(AstNode::BinaryExpr(BinaryExpression {
                left: Box::new(ask_id_node("__i")),
                operator: BinaryOperator::Lt,
                right: Box::new(ask_id_node("__n")),
                span: Default::default(),
            })),
            body: loop_body,
            span: Default::default(),
        }));
        // 返回 __出
        body.push(AstNode::ReturnStmt(ReturnStatement {
            value: Some(Box::new(ask_id_node("__出"))),
            span: Default::default(),
        }));

        let f = FunctionDeclaration {
            name: fn_name.to_string(),
            type_params: vec![],
            parameters: vec![Parameter {
                name: "__数组".to_string(),
                type_annotation: Some(int_node()),
                default_value: None,
                is_variadic: false,
                annotations: vec![],
                span: Default::default(),
            }],
            return_type: Some(arr_type_node()),
            body,
            visibility: Visibility::Private,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        self.declare_fn_proto(&f)?;
        self.pending_asks.push((f, self.current_pkg.clone()));
        Ok(())
    }

    pub(in crate::codegen::inkwell_gen) fn register_try_ask(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<crate::parser::ast::FunctionCallExpression, String> {
        use crate::parser::ast::{
            AstNode, BasicType, BinaryExpression, FunctionCallExpression, FunctionDeclaration,
            IfStatement, Parameter, ResultType, ReturnStatement, TypeNode, Visibility,
        };
        if call.arguments.len() != 2 {
            return Err("尝试询问<T>(会话, 提示) 需要正好 2 个实参".to_string());
        }
        let idx = match self.symbol.resolve_type(&call.type_arguments[0]) {
            QiType::Struct(i) => i,
            _ => return Err("尝试询问<T> 的 T 必须是结构体类型".to_string()),
        };
        let t_name = self
            .symbol
            .struct_def
            .get(idx as usize)
            .map(|s| s.name.clone())
            .ok_or_else(|| "尝试询问：结构体未登记".to_string())?;
        let fn_name = format!("__尝试询问${}", t_name);

        // 改写后的调用（无论是否已合成都一样）
        let rewritten = FunctionCallExpression {
            module_qualifier: None,
            callee: fn_name.clone(),
            type_arguments: vec![],
            arguments: call.arguments.clone(),
            span: call.span.clone(),
        };
        if self.synthesized_asks.contains(&fn_name) {
            return Ok(rewritten);
        }

        // ── 构造包装函数 AST ──
        // 前缀（首问 + 校验反馈重试 ≤2 次）与 询问 完全共用；本函数只追加成/败尾部。
        let strict = self.ask_response_format(idx)?;
        let hint = format!(
            "\n\n严格要求：只输出一个 JSON 对象，含字段：{}。不要任何解释、不要代码块标记。",
            self.ask_field_desc(idx, 0)?
        );
        let arg = |n: &str, t: BasicType| Parameter {
            name: n.to_string(),
            type_annotation: Some(TypeNode::BasicType(t)),
            default_value: None,
            is_variadic: false,
            annotations: vec![],
            span: Default::default(),
        };
        let prefix = Self::ask_retry_prefix(&strict, &hint);
        let ctor = |nm: &str, args: AstNode| {
            AstNode::CallExpr(FunctionCallExpression {
                module_qualifier: None,
                callee: nm.to_string(),
                type_arguments: vec![],
                arguments: vec![args],
                span: Default::default(),
            })
        };
        // 如果 (__j < 1) { 返回 败(__r); }
        let fail_bb = AstNode::IfStmt(IfStatement {
            condition: Box::new(AstNode::BinaryExpr(BinaryExpression {
                left: Box::new(ask_id_node("__j")),
                operator: BinaryOperator::Lt,
                right: Box::new(AstNode::LiteralExpr(
                    crate::parser::ast::LiteralExpression {
                        value: LiteralValue::Int(1),
                        span: Default::default(),
                    },
                )),
                span: Default::default(),
            })),
            then_branch: vec![AstNode::ReturnStmt(ReturnStatement {
                value: Some(Box::new(ctor("败", ask_id_node("__r")))),
                span: Default::default(),
            })],
            else_branch: None,
            span: Default::default(),
        });
        // 返回 成(T{…递归反序列化…});
        let ok_ret = AstNode::ReturnStmt(ReturnStatement {
            value: Some(Box::new(ctor(
                "成",
                AstNode::StructInitExpr(self.ask_build_struct(idx, ask_id_node("__j"))?),
            ))),
            span: Default::default(),
        });

        // body = 重试前缀（设格式/首问/解码/重试循环/复原格式）+ 失败分支 + 成功返回
        let mut body = prefix;
        body.push(fail_bb);
        body.push(ok_ret);

        let f = FunctionDeclaration {
            name: fn_name.clone(),
            type_params: vec![],
            parameters: vec![arg("会话", BasicType::Int), arg("提示", BasicType::String)],
            return_type: Some(TypeNode::ResultType(ResultType {
                ok_type: Box::new(TypeNode::CustomType(t_name)),
                err_type: Box::new(TypeNode::BasicType(BasicType::String)),
            })),
            body,
            visibility: Visibility::Private,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        // 声明原型（签名进符号表 + LLVM 原型，供本次调用点解析）；体入队稍后统一生成
        self.declare_fn_proto(&f)?;
        self.pending_asks.push((f, self.current_pkg.clone()));
        self.synthesized_asks.insert(fn_name);
        Ok(rewritten)
    }

    /// `填充模板(模板字面量, 实参...)` —— 编译期类型安全插值。
    /// 模板必须是字符串**字面量**（编译期能看见才能查洞）；`{洞名}` 按出现序对应
    /// 后续实参；洞数≠实参数 → **编译错误**（报出洞清单）。脱糖成 段+实参+段… 拼接。
    pub(in crate::codegen::inkwell_gen) fn emit_fill_template(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let template = match &call.arguments[0] {
            AstNode::LiteralExpr(l) => match &l.value {
                LiteralValue::String(s) => s.clone(),
                _ => return Err("填充模板：第 1 个实参必须是字符串字面量".to_string()),
            },
            _ => {
                return Err(
                    "填充模板：模板必须是字符串**字面量**（编译期查洞需要在编译期看见它）；\
                     运行时模板请用 Harness.提示模板.填充"
                        .to_string(),
                )
            }
        };
        // 拆模板：段/洞交替
        let mut segment: Vec<String> = Vec::new();
        let mut hole: Vec<String> = Vec::new();
        let mut curr = String::new();
        let mut in_hole = false;
        for c in template.chars() {
            match c {
                '{' => {
                    segment.push(std::mem::take(&mut curr));
                    in_hole = true;
                }
                '}' if in_hole => {
                    hole.push(std::mem::take(&mut curr));
                    in_hole = false;
                }
                _ => curr.push(c),
            }
        }
        if in_hole {
            return Err("填充模板：模板有未闭合的 `{`".to_string());
        }
        segment.push(curr);

        let arg_count = call.arguments.len() - 1;
        if hole.len() != arg_count {
            return Err(format!(
                "填充模板：模板有 {} 个洞（{}），但给了 {} 个实参。洞与实参必须一一对应。",
                hole.len(),
                hole.iter()
                    .map(|h| format!("{{{}}}", h))
                    .collect::<Vec<_>>()
                    .join("、"),
                arg_count
            ));
        }

        // 段0 实参1 段1 实参2 … 段n —— 与格式字符串同一条路：一次 qi_string_format_parts
        let mut pieces: Vec<super::super::format_string::InterpPart> =
            Vec::with_capacity(segment.len() * 2);
        for (i, t) in segment.iter().enumerate() {
            pieces.push(super::super::format_string::InterpPart::Text(t));
            if let Some(a) = call.arguments.get(i + 1) {
                pieces.push(super::super::format_string::InterpPart::Expr(a.clone()));
            }
        }
        self.gen_interpolation(&pieces)
    }

    /// 生成所有待合成 `尝试询问` 包装函数的函数体（循环到清空；体内的结构体字面量
    /// 不会再产生新的 询问，但保持与闭包/泛型同款的循环调用习惯）。
    pub(in crate::codegen::inkwell_gen) fn synth_pending_asks(&mut self) -> Result<(), String> {
        while let Some((f, pkg)) = self.pending_asks.pop() {
            let orig_pkg = self.current_pkg.clone();
            self.set_current_pkg(pkg);
            let r = self.emit_fn_body(&f);
            self.set_current_pkg(orig_pkg);
            r?;
        }
        Ok(())
    }
}
