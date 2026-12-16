//! Compile-time LLM / tool / prompt sugar code generation (`工具模式`, `工具描述`, `工具风险`, `工具适配`, `询问`, `解码为`, `尝试询问`, `异步询问`, `填充模板`).

use super::super::types::QiType;
use super::super::CodegenBackend;
use crate::parser::ast::{AstNode, BinaryOperator, LiteralValue};
use inkwell::values::BasicValueEnum;

// ───── 询问/工具 脱糖用的 AST 构造小工具（模块级自由函数，供递归 helper 复用）─────
fn ask_id_node(name: &str) -> AstNode {
    AstNode::标识符表达式(crate::parser::ast::IdentifierExpression {
        name: name.to_string(),
        span: Default::default(),
    })
}
fn ask_str_node(s: &str) -> AstNode {
    AstNode::字面量表达式(crate::parser::ast::LiteralExpression {
        value: LiteralValue::字符串(s.to_string()),
        span: Default::default(),
    })
}
fn ask_mcall_node(obj: AstNode, m: &str, args: Vec<AstNode>) -> AstNode {
    AstNode::方法调用表达式(crate::parser::ast::MethodCallExpression {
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
        let 函数名 = match &call.arguments[0] {
            AstNode::标识符表达式(id) => id.name.clone(),
            _ => return Ok(None),
        };
        let 参数名 = self
            .符号
            .函数参数名
            .get(&函数名)
            .cloned()
            .ok_or_else(|| format!("工具模式：找不到函数「{}」的形参信息", 函数名))?;
        let sig = self
            .符号
            .resolve_fn(&函数名)
            .cloned()
            .ok_or_else(|| format!("工具模式：找不到函数「{}」的签名", 函数名))?;

        let 元 = self.符号.函数注解.get(&函数名).cloned().unwrap_or_default();

        let mut 属性项: Vec<String> = Vec::new();
        let mut 必需项: Vec<String> = Vec::new();
        for (i, 名) in 参数名.iter().enumerate() {
            let t = sig.参数.get(i).copied().unwrap_or(QiType::字符串);
            let mut 基础 = match t {
                QiType::整数 => "{\"type\":\"integer\"}".to_string(),
                QiType::浮点数 => "{\"type\":\"number\"}".to_string(),
                QiType::字符串 => "{\"type\":\"string\"}".to_string(),
                QiType::布尔 => "{\"type\":\"boolean\"}".to_string(),
                QiType::结构体(sidx) => self.ask_schema(sidx, 0)?,
                QiType::数组(元素) => {
                    use super::super::types::ElemType;
                    let item = match 元素 {
                        ElemType::整数 => "{\"type\":\"integer\"}".to_string(),
                        ElemType::浮点数 => "{\"type\":\"number\"}".to_string(),
                        ElemType::布尔 => "{\"type\":\"boolean\"}".to_string(),
                        ElemType::指针 => "{\"type\":\"string\"}".to_string(),
                        ElemType::结构体(sidx) => self.ask_schema(sidx, 0)?,
                        _ => {
                            return Err(format!(
                                "工具模式：函数「{}」数组参数「{}」元素暂不支持 schema 生成",
                                函数名, 名
                            ))
                        }
                    };
                    format!("{{\"type\":\"array\",\"items\":{}}}", item)
                }
                _ => {
                    return Err(format!(
                        "工具模式：函数「{}」参数「{}」类型 {:?} 暂不支持 schema 生成",
                        函数名, 名, t
                    ))
                }
            };
            if let Some(Some(desc)) = 元.参数描述.get(i) {
                let esc = serde_json::to_string(desc).unwrap_or_else(|_| format!("\"{}\"", desc));
                if 基础.ends_with('}') {
                    基础.pop();
                    基础.push_str(&format!(",\"description\":{}}}", esc));
                }
            }
            属性项.push(format!("\"{}\":{}", 名, 基础));
            let 是可选 = 元.参数可选.get(i).copied().unwrap_or(false);
            if !是可选 {
                必需项.push(format!("\"{}\"", 名));
            }
        }
        let schema = format!(
            "{{\"type\":\"object\",\"properties\":{{{}}},\"required\":[{}]}}",
            属性项.join(","),
            必需项.join(",")
        );

        // 复用字符串字面量 codegen（得到 RC 字符串值）
        let lit = AstNode::字面量表达式(LiteralExpression {
            value: LiteralValue::字符串(schema),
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
        let 函数名 = match &call.arguments[0] {
            AstNode::标识符表达式(id) => id.name.clone(),
            _ => return Ok(None),
        };
        if self.符号.resolve_fn(&函数名).is_none() {
            return Err(format!("工具描述：找不到函数「{}」", 函数名));
        }
        let desc = self
            .符号
            .函数注解
            .get(&函数名)
            .and_then(|m| m.描述.clone())
            .unwrap_or_default();
        let lit = AstNode::字面量表达式(LiteralExpression {
            value: LiteralValue::字符串(desc),
            span: Default::default(),
        });
        self.emit_expr(&lit)
    }

    /// `工具风险(函数名)` —— 编译期读取工具风险等级：0=只读(@只读/默认), 1=需审批(@需审批), 2=禁止(@禁止)。
    pub(in crate::codegen::inkwell_gen) fn emit_tool_risk(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        let 函数名 = match &call.arguments[0] {
            AstNode::标识符表达式(id) => id.name.clone(),
            _ => return Ok(None),
        };
        if self.符号.resolve_fn(&函数名).is_none() {
            return Err(format!("工具风险：找不到函数「{}」", 函数名));
        }
        let risk = self.符号.函数注解.get(&函数名).map(|m| m.风险).unwrap_or(0);
        let v = self.ctx.i64_type().const_int(risk as u64, true);
        Ok(Some((v.into(), QiType::整数)))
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
        let 函数名 = match &call.arguments[0] {
            AstNode::标识符表达式(id) => id.name.clone(),
            _ => return Ok(None),
        };
        let 参数名 = self
            .符号
            .函数参数名
            .get(&函数名)
            .cloned()
            .ok_or_else(|| format!("工具适配：找不到函数「{}」的形参信息", 函数名))?;
        let sig = self
            .符号
            .resolve_fn(&函数名)
            .cloned()
            .ok_or_else(|| format!("工具适配：找不到函数「{}」的签名", 函数名))?;
        if sig.返回 != QiType::字符串 {
            return Err(format!(
                "工具适配：工具函数「{}」必须返回 字符串（工具结果约定）",
                函数名
            ));
        }

        let id = |name: &str| {
            AstNode::标识符表达式(IdentifierExpression {
                name: name.to_string(),
                span: Default::default(),
            })
        };
        let strlit = |s: &str| {
            AstNode::字面量表达式(LiteralExpression {
                value: LiteralValue::字符串(s.to_string()),
                span: Default::default(),
            })
        };
        let mcall = |obj: AstNode, m: &str, args: Vec<AstNode>| {
            AstNode::方法调用表达式(MethodCallExpression {
                object: Box::new(obj),
                method_name: m.to_string(),
                arguments: args,
                span: Default::default(),
            })
        };

        // 每个参数：J.获取X(__args_j, "参数名")
        let mut 实参: Vec<AstNode> = Vec::new();
        for (i, 名) in 参数名.iter().enumerate() {
            let getter = match sig.参数.get(i).copied().unwrap_or(QiType::字符串) {
                QiType::整数 => "获取整数",
                QiType::浮点数 => "获取浮点数",
                QiType::字符串 => "获取字符串",
                QiType::布尔 => "获取布尔",
                _ => {
                    return Err(format!(
                        "工具适配：函数「{}」含非标量参数，v1 仅支持标量",
                        函数名
                    ))
                }
            };
            实参.push(mcall(id("JSON"), getter, vec![id("__args_j"), strlit(名)]));
        }

        // 闭包体：变量 __args_j = JSON.解码(参数JSON); 返回 原函数(实参...);
        let 解码语句 = AstNode::变量声明(VariableDeclaration {
            name: "__args_j".to_string(),
            type_annotation: Some(TypeNode::基础类型(BasicType::整数)),
            initializer: Some(Box::new(mcall(id("JSON"), "解码", vec![id("参数JSON")]))),
            is_mutable: false,
            span: Default::default(),
        });
        let 返回语句 = AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(AstNode::函数调用表达式(
                FunctionCallExpression {
                    module_qualifier: None,
                    callee: 函数名.clone(),
                    type_arguments: vec![],
                    arguments: 实参,
                    span: Default::default(),
                },
            ))),
            span: Default::default(),
        });

        let 闭包 = ClosureExpression {
            parameters: vec![Parameter {
                name: "参数JSON".to_string(),
                type_annotation: Some(TypeNode::基础类型(BasicType::字符串)),
                default_value: None,
                is_variadic: false,
                annotations: vec![],
                span: Default::default(),
            }],
            return_type: Some(TypeNode::基础类型(BasicType::字符串)),
            body: vec![解码语句, 返回语句],
            captures: vec![],
            weak_captures: vec![],
            span: Default::default(),
        };
        self.emit_closure_expr(&闭包).map(Some)
    }

    /// 递归构造「从 JSON 句柄反序列化出结构体」的 AST（结构体实例化表达式）。
    /// 标量→JSON.获取X；无载荷枚举→枚举序号；**嵌套结构体→递归**（句柄换成 JSON.获取对象）。
    /// 句柄 是产出该 JSON 对象的表达式（顶层 = id(临时j)，嵌套 = 获取对象(父句柄,字段)）。
    pub(in crate::codegen::inkwell_gen) fn ask_build_struct(
        &mut self,
        idx: u32,
        句柄: crate::parser::ast::AstNode,
    ) -> Result<crate::parser::ast::StructLiteralExpression, String> {
        use crate::parser::ast::{StructFieldValue, StructLiteralExpression};
        let 信息 = self
            .符号
            .结构体
            .get(idx as usize)
            .ok_or_else(|| "询问：结构体未登记".to_string())?
            .clone();
        let mut 字段值: Vec<StructFieldValue> = Vec::new();
        for (名, ty) in 信息.字段名.iter().zip(信息.字段类型.iter()) {
            let 值 = match ty {
                QiType::整数 => ask_mcall_node(
                    ask_id_node("JSON"),
                    "获取整数",
                    vec![句柄.clone(), ask_str_node(名)],
                ),
                QiType::浮点数 => ask_mcall_node(
                    ask_id_node("JSON"),
                    "获取浮点数",
                    vec![句柄.clone(), ask_str_node(名)],
                ),
                QiType::字符串 => ask_mcall_node(
                    ask_id_node("JSON"),
                    "获取字符串",
                    vec![句柄.clone(), ask_str_node(名)],
                ),
                QiType::布尔 => crate::parser::ast::AstNode::二元操作表达式(
                    crate::parser::ast::BinaryExpression {
                        left: Box::new(ask_mcall_node(
                            ask_id_node("JSON"),
                            "获取布尔",
                            vec![句柄.clone(), ask_str_node(名)],
                        )),
                        operator: BinaryOperator::不等于,
                        right: Box::new(crate::parser::ast::AstNode::字面量表达式(
                            crate::parser::ast::LiteralExpression {
                                value: LiteralValue::整数(0),
                                span: Default::default(),
                            },
                        )),
                        span: Default::default(),
                    },
                ),
                QiType::枚举(eidx) | QiType::装箱枚举(eidx) => {
                    let 装箱 = self
                        .符号
                        .枚举
                        .get(*eidx as usize)
                        .ok_or_else(|| format!("询问：字段「{}」枚举未登记", 名))?
                        .装箱;
                    if let Some(内) = self.option_inner_type(*eidx) {
                        // 选项<T> 可选字段：缺键/null → 无，存在 → 有(值)。
                        // 辅助函数按内类型复用（键名作参数）：__询问选项$字符串(句柄, 键)
                        let 函数名 = self
                            .register_ask_option(内)
                            .map_err(|e| format!("询问：字段「{}」：{}", 名, e))?;
                        crate::parser::ast::AstNode::函数调用表达式(
                            crate::parser::ast::FunctionCallExpression {
                                module_qualifier: None,
                                callee: 函数名,
                                type_arguments: vec![],
                                arguments: vec![句柄.clone(), ask_str_node(名)],
                                span: Default::default(),
                            },
                        )
                    } else if 装箱 {
                        // 带载荷枚举：合成一个 if 链辅助函数按判别键构造对应变体，
                        // 字段值 = 辅助函数(获取该字段对应的 JSON 子对象)
                        let 函数名 = self.register_ask_enum(*eidx)?;
                        let 子对象 = ask_mcall_node(
                            ask_id_node("JSON"),
                            "获取对象",
                            vec![句柄.clone(), ask_str_node(名)],
                        );
                        crate::parser::ast::AstNode::函数调用表达式(
                            crate::parser::ast::FunctionCallExpression {
                                module_qualifier: None,
                                callee: 函数名,
                                type_arguments: vec![],
                                arguments: vec![子对象],
                                span: Default::default(),
                            },
                        )
                    } else {
                        // 无载荷枚举：变体名 CSV → tag（i64）
                        let ei = &self.符号.枚举[*eidx as usize];
                        let csv: String = ei
                            .变体
                            .iter()
                            .map(|v| v.名字.clone())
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
                                    vec![句柄.clone(), ask_str_node(名)],
                                ),
                            ],
                        )
                    }
                }
                QiType::结构体(子idx) => {
                    // 嵌套：递归从子对象句柄建子结构体
                    let 子句柄 = ask_mcall_node(
                        ask_id_node("JSON"),
                        "获取对象",
                        vec![句柄.clone(), ask_str_node(名)],
                    );
                    crate::parser::ast::AstNode::结构体实例化表达式(
                        self.ask_build_struct(*子idx, 子句柄)?,
                    )
                }
                QiType::数组(元素) => {
                    use super::super::types::ElemType;
                    if let ElemType::结构体(子idx) = 元素 {
                        // 数组of结构体：合成 __询问数组$ 辅助函数，逐元素递归建结构体。
                        // 字段值 = 辅助函数(该字段对应的 JSON 子数组句柄)
                        let 函数名 = self.register_ask_array(*子idx)?;
                        let 子数组 = ask_mcall_node(
                            ask_id_node("JSON"),
                            "获取数组",
                            vec![句柄.clone(), ask_str_node(名)],
                        );
                        crate::parser::ast::AstNode::函数调用表达式(
                            crate::parser::ast::FunctionCallExpression {
                                module_qualifier: None,
                                callee: 函数名,
                                type_arguments: vec![],
                                arguments: vec![子数组],
                                span: Default::default(),
                            },
                        )
                    } else {
                        // 标量数组字段：runtime 一步转成 Qi 原生数组（rc=1 交出）
                        let getter = match 元素 {
                            ElemType::整数 => "字段整数数组",
                            ElemType::浮点数 => "字段浮点数组",
                            ElemType::指针 => "字段字符串数组",
                            _ => {
                                return Err(format!(
                                    "询问：数组字段「{}」元素仅支持 整数/浮点数/字符串/结构体",
                                    名
                                ))
                            }
                        };
                        ask_mcall_node(
                            ask_id_node("JSON"),
                            getter,
                            vec![句柄.clone(), ask_str_node(名)],
                        )
                    }
                }
                _ => {
                    return Err(format!(
                        "询问：字段「{}」类型不支持（v1：标量/无载荷枚举/嵌套结构体/标量数组）",
                        名
                    ))
                }
            };
            字段值.push(StructFieldValue {
                name: 名.clone(),
                value: Box::new(值),
                span: Default::default(),
            });
        }
        Ok(StructLiteralExpression {
            struct_name: 信息.名字.clone(),
            type_arguments: vec![],
            fields: 字段值,
            spread_base: None,
            span: Default::default(),
        })
    }

    /// 结构体是否（递归）含数组字段。含则不宜用 json_schema strict：实测部分 provider
    /// （qwen3.7-plus）在 strict 下对**中文字符串数组**输出乱码空串，而 json_object 模式
    /// 靠文字 hint 反而正常。→ 含数组时退回 json_object。
    pub(in crate::codegen::inkwell_gen) fn ask_contains_array(&self, idx: u32, 深: u32) -> bool {
        if 深 > 5 {
            return false;
        }
        let 信息 = match self.符号.结构体.get(idx as usize) {
            Some(s) => s.clone(),
            None => return false,
        };
        for ty in 信息.字段类型.iter() {
            match ty {
                QiType::数组(_) => return true,
                // 带载荷枚举：oneOf/判别在 strict 下 provider 支持不一，退 json_object+hint。
                // 选项<T> 可选字段也走这条：OpenAI 系 strict 要求 required 列全字段、
                // 可选性只能用 type:[X,"null"] 表达，而缺键语义靠 json_object+hint
                // （「不知道就省略这个键」）实测最稳，故统一退 json_object。
                QiType::枚举(eidx) | QiType::装箱枚举(eidx) => {
                    if self
                        .符号
                        .枚举
                        .get(*eidx as usize)
                        .map(|e| e.装箱)
                        .unwrap_or(false)
                    {
                        return true;
                    }
                }
                QiType::结构体(子) => {
                    if self.ask_contains_array(*子, 深 + 1) {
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
        深: u32,
    ) -> Result<String, String> {
        if 深 > 5 {
            return Err("询问：结构体嵌套超过 5 层（疑似自引用）".to_string());
        }
        let 信息 = self
            .符号
            .结构体
            .get(idx as usize)
            .ok_or_else(|| "询问：结构体未登记".to_string())?
            .clone();
        let mut props: Vec<String> = Vec::new();
        let mut req: Vec<String> = Vec::new();
        for (i, (名, ty)) in 信息.字段名.iter().zip(信息.字段类型.iter()).enumerate() {
            let mut 子 = match ty {
                QiType::整数 => "{\"type\":\"integer\"}".to_string(),
                QiType::浮点数 => "{\"type\":\"number\"}".to_string(),
                QiType::字符串 => "{\"type\":\"string\"}".to_string(),
                QiType::布尔 => "{\"type\":\"boolean\"}".to_string(),
                QiType::枚举(eidx) => {
                    let ei = self
                        .符号
                        .枚举
                        .get(*eidx as usize)
                        .ok_or_else(|| format!("询问：字段「{}」枚举未登记", 名))?;
                    let 候选: Vec<String> =
                        ei.变体.iter().map(|v| format!("\"{}\"", v.名字)).collect();
                    format!("{{\"type\":\"string\",\"enum\":[{}]}}", 候选.join(","))
                }
                QiType::结构体(子idx) => self.ask_schema(*子idx, 深 + 1)?,
                QiType::数组(元素) => {
                    use super::super::types::ElemType;
                    let item = match 元素 {
                        ElemType::整数 => "{\"type\":\"integer\"}".to_string(),
                        ElemType::浮点数 => "{\"type\":\"number\"}".to_string(),
                        ElemType::布尔 => "{\"type\":\"boolean\"}".to_string(),
                        ElemType::指针 => "{\"type\":\"string\"}".to_string(),
                        ElemType::结构体(子idx) => self.ask_schema(*子idx, 深 + 1)?,
                        _ => {
                            return Err(format!(
                                "询问：数组字段「{}」元素仅支持 整数/浮点数/布尔/字符串/结构体",
                                名
                            ))
                        }
                    };
                    format!("{{\"type\":\"array\",\"items\":{}}}", item)
                }
                _ => return Err(format!("询问：字段「{}」类型不支持 schema 生成", 名)),
            };
            if let Some(Some(desc)) = 信息.字段描述.get(i) {
                let esc = serde_json::to_string(desc).unwrap_or_else(|_| format!("\"{}\"", desc));
                if 子.ends_with('}') {
                    子.pop();
                    子.push_str(&format!(",\"description\":{}}}", esc));
                }
            }
            props.push(format!("\"{}\":{}", 名, 子));
            let 是可选 = 信息.字段可选.get(i).copied().unwrap_or(false);
            if !是可选 {
                req.push(format!("\"{}\"", 名));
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
        深: u32,
    ) -> Result<String, String> {
        if 深 > 5 {
            return Ok(String::new()); // 防病态递归/自引用类型
        }
        let 信息 = self
            .符号
            .结构体
            .get(idx as usize)
            .ok_or_else(|| "询问：结构体未登记".to_string())?
            .clone();
        let mut 部件: Vec<String> = Vec::new();
        for (i, (名, ty)) in 信息.字段名.iter().zip(信息.字段类型.iter()).enumerate() {
            let mut 描述 = match ty {
                // 选项<T> 可选字段：明示「可省略」——不知道就整个键不输出（也别写 null）
                QiType::枚举(eidx) | QiType::装箱枚举(eidx)
                    if self.option_inner_type(*eidx).is_some() =>
                {
                    let 内名 = match self.option_inner_type(*eidx).unwrap() {
                        QiType::字符串 => "字符串",
                        QiType::整数 => "整数",
                        QiType::浮点数 => "数字",
                        QiType::布尔 => "布尔(true/false)",
                        _ => "值",
                    };
                    format!(
                        "\"{}\"(可选，值为{}；不知道或不适用就**完全省略这个键**，不要输出 null，不要编造)",
                        名, 内名
                    )
                }
                QiType::枚举(eidx) | QiType::装箱枚举(eidx) => {
                    let ei = self.符号.枚举.get(*eidx as usize);
                    match ei {
                        // 带载荷枚举：字段是对象 {变体, 参数1, ...}。候选名保持**裸名**
                        // （实测把「(需 参数1)」等装饰混进候选列表，模型会原样抄进
                        // "变体" 值），带参变体的参数键单独说明。
                        Some(e) if e.装箱 => {
                            let 名字表: Vec<String> =
                                e.变体.iter().map(|v| v.名字.clone()).collect();
                            let 带参说明: Vec<String> = e
                                .变体
                                .iter()
                                .filter(|v| !v.载荷.is_empty())
                                .map(|v| {
                                    let 参: Vec<String> = (1..=v.载荷.len())
                                        .map(|i| format!("\"参数{}\"", i))
                                        .collect();
                                    format!("选 {} 时另加 {}", v.名字, 参.join("、"))
                                })
                                .collect();
                            format!(
                                "\"{}\"(对象，其 \"变体\" 字段只能原样填以下之一（只写名字本身，不加括号或其它字）: {}；{})",
                                名,
                                名字表.join("/"),
                                带参说明.join("；")
                            )
                        }
                        Some(e) => {
                            let 候选 = e
                                .变体
                                .iter()
                                .map(|v| v.名字.clone())
                                .collect::<Vec<_>>()
                                .join("/");
                            format!("\"{}\"(必须是: {})", 名, 候选)
                        }
                        None => format!("\"{}\"", 名),
                    }
                }
                QiType::结构体(子idx) => {
                    format!(
                        "\"{}\"(对象，含 {})",
                        名,
                        self.ask_field_desc(*子idx, 深 + 1)?
                    )
                }
                // 数组of结构体：说明每项的对象结构（递归展开）
                QiType::数组(super::super::types::ElemType::结构体(子idx)) => {
                    format!(
                        "\"{}\"(数组，每项是对象，含 {})",
                        名,
                        self.ask_field_desc(*子idx, 深 + 1)?
                    )
                }
                _ => format!("\"{}\"", 名),
            };
            if let Some(Some(desc)) = 信息.字段描述.get(i) {
                描述.push_str(&format!("（{}）", desc));
            }
            if 信息.字段可选.get(i).copied().unwrap_or(false) && !描述.contains("可选") {
                描述.push_str("（可选）");
            }
            部件.push(描述);
        }
        Ok(部件.join("、"))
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
        let 语句 = |e: AstNode| {
            AstNode::表达式语句(ExpressionStatement {
                expression: Box::new(e),
                span: Default::default(),
            })
        };
        let 加 = |a: AstNode, b: AstNode| {
            AstNode::二元操作表达式(BinaryExpression {
                left: Box::new(a),
                operator: BinaryOperator::加,
                right: Box::new(b),
                span: Default::default(),
            })
        };
        let 整数字面 = |n: i64| {
            AstNode::字面量表达式(LiteralExpression {
                value: LiteralValue::整数(n),
                span: Default::default(),
            })
        };
        let 比较 = |a: AstNode, op: BinaryOperator, b: AstNode| {
            AstNode::二元操作表达式(BinaryExpression {
                left: Box::new(a),
                operator: op,
                right: Box::new(b),
                span: Default::default(),
            })
        };
        let 变声明 = |名: &str, t: BasicType, 初: AstNode| {
            AstNode::变量声明(VariableDeclaration {
                name: 名.to_string(),
                type_annotation: Some(TypeNode::基础类型(t)),
                initializer: Some(Box::new(初)),
                is_mutable: true,
                span: Default::default(),
            })
        };
        let 赋 = |名: &str, v: AstNode| {
            语句(AstNode::赋值表达式(AssignmentExpression {
                target: Box::new(ask_id_node(名)),
                value: Box::new(v),
                span: Default::default(),
            }))
        };
        let 对话 = || {
            ask_mcall_node(
                ask_id_node("大模型"),
                "对话",
                vec![ask_id_node("会话"), ask_id_node("__提示")],
            )
        };
        let 解码 = || ask_mcall_node(ask_id_node("JSON"), "解码", vec![ask_id_node("__r")]);
        let 设格式 = |v: &str| {
            语句(ask_mcall_node(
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
        let 首问提示 = 加(ask_id_node("提示"), ask_str_node(hint));
        // 追问提示 = 提示 + hint + 反馈前缀 + 文本.子串(__r,0,200) + 反馈后缀
        let 追问提示 = 加(
            加(
                加(
                    加(ask_id_node("提示"), ask_str_node(hint)),
                    ask_str_node("\n\n注意：你上次的输出无法解析为 JSON（片段："),
                ),
                ask_mcall_node(
                    ask_id_node("文本"),
                    "子串",
                    vec![ask_id_node("__r"), 整数字面(0), 整数字面(200)],
                ),
            ),
            ask_str_node("）。请严格只输出一个合法 JSON 对象。"),
        );

        let 循环 = AstNode::当语句(WhileStatement {
            condition: Box::new(比较(
                比较(ask_id_node("__j"), BinaryOperator::小于, 整数字面(1)),
                BinaryOperator::与,
                比较(ask_id_node("__次"), BinaryOperator::小于, 整数字面(2)),
            )),
            body: vec![
                赋("__提示", 追问提示),
                赋("__r", 对话()),
                赋("__j", 解码()),
                赋("__次", 加(ask_id_node("__次"), 整数字面(1))),
            ],
            span: Default::default(),
        });

        vec![
            设格式(strict),
            变声明("__提示", BasicType::字符串, 首问提示),
            变声明("__r", BasicType::字符串, 对话()),
            变声明("__j", BasicType::整数, 解码()),
            变声明("__次", BasicType::整数, 整数字面(0)),
            循环,
            设格式(""),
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
        let idx = match self.符号.resolve_type(&call.type_arguments[0]) {
            QiType::结构体(i) => i,
            _ => return Err("询问<T> 的 T 必须是结构体类型".to_string()),
        };
        let t名 = self
            .符号
            .结构体
            .get(idx as usize)
            .map(|s| s.名字.clone())
            .ok_or_else(|| "询问：结构体未登记".to_string())?;
        let 函数名 = format!("__询问${}", t名);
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

        // 结构化输出格式 + 递归结构说明 hint（含嵌套结构体展开 + 枚举候选）
        let strict = self.ask_response_format(idx)?;
        let hint = format!(
            "\n\n严格要求：只输出一个 JSON 对象，含字段：{}。不要任何解释、不要代码块标记。",
            self.ask_field_desc(idx, 0)?
        );
        let mut body = Self::ask_retry_prefix(&strict, &hint);
        // 返回 T{…递归反序列化（嵌套结构体自动递归）…}
        body.push(AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(AstNode::结构体实例化表达式(
                self.ask_build_struct(idx, ask_id_node("__j"))?,
            ))),
            span: Default::default(),
        }));
        let 参 = |n: &str, t: BasicType| Parameter {
            name: n.to_string(),
            type_annotation: Some(TypeNode::基础类型(t)),
            default_value: None,
            is_variadic: false,
            annotations: vec![],
            span: Default::default(),
        };
        let f = FunctionDeclaration {
            name: 函数名.clone(),
            type_params: vec![],
            parameters: vec![参("会话", BasicType::整数), 参("提示", BasicType::字符串)],
            return_type: Some(TypeNode::自定义类型(t名)),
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
        Ok(改写)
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
        let idx = match self.符号.resolve_type(&call.type_arguments[0]) {
            QiType::结构体(i) => i,
            _ => return Err("解码为<T> 的 T 必须是结构体类型".to_string()),
        };
        let t名 = self
            .符号
            .结构体
            .get(idx as usize)
            .map(|s| s.名字.clone())
            .ok_or_else(|| "解码为：结构体未登记".to_string())?;
        let 函数名 = format!("__解码为${}", t名);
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
        let body = vec![AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(AstNode::结构体实例化表达式(
                self.ask_build_struct(idx, ask_id_node("__j"))?,
            ))),
            span: Default::default(),
        })];
        let f = FunctionDeclaration {
            name: 函数名.clone(),
            type_params: vec![],
            parameters: vec![Parameter {
                name: "__j".to_string(),
                type_annotation: Some(TypeNode::基础类型(BasicType::整数)),
                default_value: None,
                is_variadic: false,
                annotations: vec![],
                span: Default::default(),
            }],
            return_type: Some(TypeNode::自定义类型(t名)),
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
        Ok(改写)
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
        let idx = match self.符号.resolve_type(&call.type_arguments[0]) {
            QiType::结构体(i) => i,
            _ => return Err("异步询问<T> 的 T 必须是结构体类型".to_string()),
        };
        let strict = self.ask_response_format(idx)?;
        let hint = format!(
            "\n\n严格要求：只输出一个 JSON 对象，含字段：{}。不要任何解释、不要代码块标记。",
            self.ask_field_desc(idx, 0)?
        );

        // 会话落 i64 临时（多处引用不重复求值）
        let n = self.询问计数;
        self.询问计数 += 1;
        let 会话名 = format!("__aw_s{}", n);
        let (sess_v, _) = self
            .emit_expr(&call.arguments[0])?
            .ok_or_else(|| "异步询问：会话参数无值".to_string())?;
        let s_ptr = self
            .builder
            .build_alloca(self.ctx.i64_type(), &会话名)
            .map_err(|e| e.to_string())?;
        self.builder
            .build_store(s_ptr, sess_v)
            .map_err(|e| e.to_string())?;
        self.变量表.insert(会话名.clone(), (s_ptr, QiType::整数));

        // 开结构化输出 → 异步对话（同步克隆会话配置后 spawn，立即返回）→ 复原
        let 开 = ask_mcall_node(
            ask_id_node("大模型"),
            "设置配置",
            vec![
                ask_id_node(&会话名),
                ask_str_node("response_format"),
                ask_str_node(&strict),
            ],
        );
        self.emit_expr(&开)?;
        let 提示加提示 = AstNode::二元操作表达式(BinaryExpression {
            left: Box::new(call.arguments[1].clone()),
            operator: BinaryOperator::加,
            right: Box::new(ask_str_node(&hint)),
            span: Default::default(),
        });
        let 发 = ask_mcall_node(
            ask_id_node("大模型"),
            "异步对话",
            vec![ask_id_node(&会话名), 提示加提示],
        );
        let (fut_v, _) = self
            .emit_expr(&发)?
            .ok_or_else(|| "异步询问：异步对话无值".to_string())?;
        let 关 = ask_mcall_node(
            ask_id_node("大模型"),
            "设置配置",
            vec![
                ask_id_node(&会话名),
                ask_str_node("response_format"),
                ask_str_node(""),
            ],
        );
        self.emit_expr(&关)?;

        // 预登记解码接收器（幂等）—— 等待 处也会登记；这里先登记保证 T 的
        // 嵌套辅助（枚举/数组/选项）在 ask 编译单元内就绪。
        self.register_async_ask_recv(idx)?;

        Ok((
            fut_v,
            QiType::未来(super::super::types::ElemType::结构体(idx)),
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
        let t名 = self
            .符号
            .结构体
            .get(idx as usize)
            .map(|s| s.名字.clone())
            .ok_or_else(|| "异步询问：结构体未登记".to_string())?;
        let 函数名 = format!("__异步询问收${}", t名);
        if self.已合成询问.contains(&函数名) {
            return Ok(函数名);
        }
        let 解码 = AstNode::变量声明(VariableDeclaration {
            name: "__j".to_string(),
            type_annotation: Some(TypeNode::基础类型(BasicType::整数)),
            initializer: Some(Box::new(ask_mcall_node(
                ask_id_node("JSON"),
                "解码",
                vec![ask_id_node("__r")],
            ))),
            is_mutable: false,
            span: Default::default(),
        });
        let 返回 = AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(AstNode::结构体实例化表达式(
                self.ask_build_struct(idx, ask_id_node("__j"))?,
            ))),
            span: Default::default(),
        });
        let f = FunctionDeclaration {
            name: 函数名.clone(),
            type_params: vec![],
            parameters: vec![Parameter {
                name: "__r".to_string(),
                type_annotation: Some(TypeNode::基础类型(BasicType::字符串)),
                default_value: None,
                is_variadic: false,
                annotations: vec![],
                span: Default::default(),
            }],
            return_type: Some(TypeNode::自定义类型(t名)),
            body: vec![解码, 返回],
            visibility: Visibility::私有,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        self.declare_fn_proto(&f)?;
        self.待合成询问.push((f, self.当前包.clone()));
        self.已合成询问.insert(函数名.clone());
        Ok(函数名)
    }

    /// 判定枚举实例是否为内建 选项<T>（实例名 `选项$…`、无包、有/无 双变体），
    /// 是则返回内类型 T。用户枚举不可能撞名（标识符里不含 `$`）。
    pub(in crate::codegen::inkwell_gen) fn option_inner_type(&self, eidx: u32) -> Option<QiType> {
        let ei = self.符号.枚举.get(eidx as usize)?;
        if ei.包.is_none()
            && ei.名字.starts_with("选项$")
            && ei.变体.len() == 2
            && ei.变体[0].名字 == "有"
            && ei.变体[1].名字 == "无"
        {
            ei.变体[0].载荷.first().copied()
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
        内: QiType,
    ) -> Result<String, String> {
        use crate::parser::ast::{
            AstNode, BasicType, BinaryExpression, FunctionDeclaration, IfStatement,
            LiteralExpression, OptionType, Parameter, ReturnStatement, TypeNode, Visibility,
        };
        let (标, 内节点, getter) = match 内 {
            QiType::字符串 => ("字符串", BasicType::字符串, "获取字符串"),
            QiType::整数 => ("整数", BasicType::整数, "获取整数"),
            QiType::浮点数 => ("浮点数", BasicType::浮点数, "获取浮点数"),
            QiType::布尔 => ("布尔", BasicType::布尔, "获取布尔"),
            _ => return Err(
                "选项字段 v1 仅支持 选项<字符串/整数/浮点数/布尔>（选项<结构体>/选项<数组> 留 v2）"
                    .to_string(),
            ),
        };
        let 函数名 = format!("__询问选项${}", 标);
        if self.已合成询问.contains(&函数名) {
            return Ok(函数名);
        }
        let 整数字面 = |n: i64| {
            AstNode::字面量表达式(LiteralExpression {
                value: LiteralValue::整数(n),
                span: Default::default(),
            })
        };
        // 如果 (JSON.是否包含键(__句柄, __键) == 0) { 返回 无; }
        let 缺键分支 = AstNode::如果语句(IfStatement {
            condition: Box::new(AstNode::二元操作表达式(BinaryExpression {
                left: Box::new(ask_mcall_node(
                    ask_id_node("JSON"),
                    "是否包含键",
                    vec![ask_id_node("__句柄"), ask_id_node("__键")],
                )),
                operator: BinaryOperator::等于,
                right: Box::new(整数字面(0)),
                span: Default::default(),
            })),
            then_branch: vec![AstNode::返回语句(ReturnStatement {
                value: Some(Box::new(ask_id_node("无"))),
                span: Default::default(),
            })],
            else_branch: None,
            span: Default::default(),
        });
        // 取值：布尔 getter 返回 整数(0/1)，比较成真布尔再进 有()
        let 取值 = {
            let g = ask_mcall_node(
                ask_id_node("JSON"),
                getter,
                vec![ask_id_node("__句柄"), ask_id_node("__键")],
            );
            if matches!(内, QiType::布尔) {
                AstNode::二元操作表达式(BinaryExpression {
                    left: Box::new(g),
                    operator: BinaryOperator::等于,
                    right: Box::new(整数字面(1)),
                    span: Default::default(),
                })
            } else {
                g
            }
        };
        // 返回 有(取值); —— 有/无 是内置裸名构造子，由返回类型 选项<内T> 定型（规则①）
        let 有返回 = AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(AstNode::函数调用表达式(
                crate::parser::ast::FunctionCallExpression {
                    module_qualifier: None,
                    callee: "有".to_string(),
                    type_arguments: vec![],
                    arguments: vec![取值],
                    span: Default::default(),
                },
            ))),
            span: Default::default(),
        });
        let 参 = |名: &str, t: BasicType| Parameter {
            name: 名.to_string(),
            type_annotation: Some(TypeNode::基础类型(t)),
            default_value: None,
            is_variadic: false,
            annotations: vec![],
            span: Default::default(),
        };
        let f = FunctionDeclaration {
            name: 函数名.clone(),
            type_params: vec![],
            parameters: vec![参("__句柄", BasicType::整数), 参("__键", BasicType::字符串)],
            return_type: Some(TypeNode::选项类型(OptionType {
                inner_type: Box::new(TypeNode::基础类型(内节点)),
            })),
            body: vec![缺键分支, 有返回],
            visibility: Visibility::私有,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        self.declare_fn_proto(&f)?;
        self.待合成询问.push((f, self.当前包.clone()));
        self.已合成询问.insert(函数名.clone());
        Ok(函数名)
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
            .符号
            .枚举
            .get(eidx as usize)
            .ok_or_else(|| "询问：枚举未登记".to_string())?
            .clone();
        let 函数名 = format!("__询问枚举${}", ei.名字);
        if self.已合成询问.contains(&函数名) {
            return Ok(函数名);
        }
        // 兜底：第一个无载荷变体
        let 兜底 = ei
            .变体
            .iter()
            .find(|v| v.载荷.is_empty())
            .ok_or_else(|| {
                format!(
                    "询问：带载荷枚举「{}」需至少一个无载荷变体作兜底（如 未知）",
                    ei.名字
                )
            })?
            .名字
            .clone();
        let csv: String = ei
            .变体
            .iter()
            .map(|v| v.名字.clone())
            .collect::<Vec<_>>()
            .join(",");
        // 变体构造 AST：无载荷 → 枚举名.变体（字段访问）；带载荷 → 变体名(载荷getter…)
        let 枚举名 = ei.名字.clone();
        let 建变体 = |v: &super::super::type_check::EnumVariantInfo| -> Result<AstNode, String> {
            if v.载荷.is_empty() {
                Ok(AstNode::字段访问表达式(
                    crate::parser::ast::FieldAccessExpression {
                        object: Box::new(ask_id_node(&枚举名)),
                        field: v.名字.clone(),
                        span: Default::default(),
                    },
                ))
            } else {
                let mut 实参: Vec<AstNode> = Vec::new();
                for (i, ty) in v.载荷.iter().enumerate() {
                    let 键 = format!("参数{}", i + 1);
                    let 值 = match ty {
                        QiType::整数 => {
                            ask_mcall_node(ask_id_node("JSON"), "获取整数", vec![ask_id_node("__对象"), ask_str_node(&键)])
                        }
                        QiType::浮点数 => ask_mcall_node(
                            ask_id_node("JSON"),
                            "获取浮点数",
                            vec![ask_id_node("__对象"), ask_str_node(&键)],
                        ),
                        QiType::字符串 => ask_mcall_node(
                            ask_id_node("JSON"),
                            "获取字符串",
                            vec![ask_id_node("__对象"), ask_str_node(&键)],
                        ),
                        QiType::布尔 => {
                            ask_mcall_node(ask_id_node("JSON"), "获取布尔", vec![ask_id_node("__对象"), ask_str_node(&键)])
                        }
                        QiType::数组(ElemType::指针) => ask_mcall_node(
                            ask_id_node("JSON"),
                            "字段字符串数组",
                            vec![ask_id_node("__对象"), ask_str_node(&键)],
                        ),
                        QiType::数组(ElemType::整数) => ask_mcall_node(
                            ask_id_node("JSON"),
                            "字段整数数组",
                            vec![ask_id_node("__对象"), ask_str_node(&键)],
                        ),
                        _ => {
                            return Err(format!(
                                "询问：带载荷枚举「{}」变体「{}」的载荷类型暂不支持（v1：标量/字符串数组/整数数组）",
                                枚举名, v.名字
                            ))
                        }
                    };
                    实参.push(值);
                }
                // 自定义带载荷变体构造是 枚举名.变体名(载荷)（裸名仅内置 成/败/有 特例）。
                // 用「方法调用表达式」表达 枚举名.变体名(...)。
                Ok(AstNode::方法调用表达式(
                    crate::parser::ast::MethodCallExpression {
                        object: Box::new(ask_id_node(&枚举名)),
                        method_name: v.名字.clone(),
                        arguments: 实参,
                        span: Default::default(),
                    },
                ))
            }
        };
        // body：变量 __t = 枚举序号(csv, 获取字符串(__对象,"变体")); if 链; 兜底 return
        let mut body: Vec<AstNode> = Vec::new();
        body.push(AstNode::变量声明(VariableDeclaration {
            name: "__t".to_string(),
            type_annotation: Some(TypeNode::基础类型(BasicType::整数)),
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
        for v in ei.变体.iter() {
            body.push(AstNode::如果语句(IfStatement {
                condition: Box::new(AstNode::二元操作表达式(BinaryExpression {
                    left: Box::new(ask_id_node("__t")),
                    operator: BinaryOperator::等于,
                    right: Box::new(AstNode::字面量表达式(LiteralExpression {
                        value: LiteralValue::整数(v.tag),
                        span: Default::default(),
                    })),
                    span: Default::default(),
                })),
                then_branch: vec![AstNode::返回语句(ReturnStatement {
                    value: Some(Box::new(建变体(v)?)),
                    span: Default::default(),
                })],
                else_branch: None,
                span: Default::default(),
            }));
        }
        // 兜底
        let 兜底变体 = ei.变体.iter().find(|v| v.名字 == 兜底).unwrap();
        body.push(AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(建变体(兜底变体)?)),
            span: Default::default(),
        }));

        let f = FunctionDeclaration {
            name: 函数名.clone(),
            type_params: vec![],
            parameters: vec![Parameter {
                name: "__对象".to_string(),
                type_annotation: Some(TypeNode::基础类型(BasicType::整数)),
                default_value: None,
                is_variadic: false,
                annotations: vec![],
                span: Default::default(),
            }],
            return_type: Some(TypeNode::自定义类型(枚举名.clone())),
            body,
            visibility: Visibility::私有,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        self.declare_fn_proto(&f)?;
        self.待合成询问.push((f, self.当前包.clone()));
        self.已合成询问.insert(函数名.clone());
        Ok(函数名)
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
        let 结构体名 = self
            .符号
            .结构体
            .get(idx as usize)
            .ok_or_else(|| "询问：数组元素结构体未登记".to_string())?
            .名字
            .clone();
        let 函数名 = format!("__询问数组${}_{}", idx, 结构体名);
        if self.已合成询问.contains(&函数名) {
            return Ok(函数名);
        }
        // 先占坑：元素结构体里再嵌 数组<同结构体>（自引用）时直接复用名字，不无限递归
        self.已合成询问.insert(函数名.clone());
        match self.register_ask_array_body(idx, &结构体名, &函数名) {
            Ok(()) => Ok(函数名),
            Err(e) => {
                self.已合成询问.remove(&函数名);
                Err(e)
            }
        }
    }

    /// 登记询问数组 的函数体构造（拆出来便于失败时回滚占坑）。
    fn register_ask_array_body(
        &mut self,
        idx: u32,
        结构体名: &str,
        函数名: &str,
    ) -> Result<(), String> {
        use crate::parser::ast::{
            ArrayAccessExpression, ArrayType, AssignmentExpression, AstNode, BasicType,
            BinaryExpression, ExpressionStatement, FunctionDeclaration, LiteralExpression,
            Parameter, ReturnStatement, TypeNode, VariableDeclaration, Visibility, WhileStatement,
        };
        // 赋值当语句用必须包 表达式语句 —— 生成语句 对裸 赋值表达式 走 `_ => Ok(())`
        // 静默跳过（血泪：漏包时 __i 永不自增 → 死循环）
        let 语句 = |e: AstNode| {
            AstNode::表达式语句(ExpressionStatement {
                expression: Box::new(e),
                span: Default::default(),
            })
        };
        let 整数节点 = || TypeNode::基础类型(BasicType::整数);
        let 数组类型节点 = || {
            TypeNode::数组类型(ArrayType {
                element_type: Box::new(TypeNode::自定义类型(结构体名.to_string())),
                size: None,
            })
        };
        let 零 = AstNode::字面量表达式(LiteralExpression {
            value: LiteralValue::整数(0),
            span: Default::default(),
        });
        let 一 = AstNode::字面量表达式(LiteralExpression {
            value: LiteralValue::整数(1),
            span: Default::default(),
        });

        // 元素结构体字面量（句柄 = __元素）——递归支持嵌套结构体/枚举/数组字段
        let 元素字面量 = AstNode::结构体实例化表达式(
            self.ask_build_struct(idx, ask_id_node("__元素"))?,
        );

        let mut body: Vec<AstNode> = Vec::new();
        // 变量 __n: 整数 = JSON.数组长度(__数组)
        body.push(AstNode::变量声明(VariableDeclaration {
            name: "__n".to_string(),
            type_annotation: Some(整数节点()),
            initializer: Some(Box::new(ask_mcall_node(
                ask_id_node("JSON"),
                "数组长度",
                vec![ask_id_node("__数组")],
            ))),
            is_mutable: false,
            span: Default::default(),
        }));
        // 变量 __出: 数组<结构体> = JSON.分配对象数组(__n)
        body.push(AstNode::变量声明(VariableDeclaration {
            name: "__出".to_string(),
            type_annotation: Some(数组类型节点()),
            initializer: Some(Box::new(ask_mcall_node(
                ask_id_node("JSON"),
                "分配对象数组",
                vec![ask_id_node("__n")],
            ))),
            is_mutable: true,
            span: Default::default(),
        }));
        // 变量 __i: 整数 = 0
        body.push(AstNode::变量声明(VariableDeclaration {
            name: "__i".to_string(),
            type_annotation: Some(整数节点()),
            initializer: Some(Box::new(零)),
            is_mutable: true,
            span: Default::default(),
        }));
        // 当 (__i < __n) { 变量 __元素 = JSON.数组获取对象(__数组, __i);
        //                  __出[__i] = 元素字面量; __i = __i + 1; }
        let 循环体: Vec<AstNode> = vec![
            AstNode::变量声明(VariableDeclaration {
                name: "__元素".to_string(),
                type_annotation: Some(整数节点()),
                initializer: Some(Box::new(ask_mcall_node(
                    ask_id_node("JSON"),
                    "数组获取对象",
                    vec![ask_id_node("__数组"), ask_id_node("__i")],
                ))),
                is_mutable: false,
                span: Default::default(),
            }),
            语句(AstNode::赋值表达式(AssignmentExpression {
                target: Box::new(AstNode::数组访问表达式(ArrayAccessExpression {
                    array: Box::new(ask_id_node("__出")),
                    index: Box::new(ask_id_node("__i")),
                    span: Default::default(),
                })),
                value: Box::new(元素字面量),
                span: Default::default(),
            })),
            语句(AstNode::赋值表达式(AssignmentExpression {
                target: Box::new(ask_id_node("__i")),
                value: Box::new(AstNode::二元操作表达式(BinaryExpression {
                    left: Box::new(ask_id_node("__i")),
                    operator: BinaryOperator::加,
                    right: Box::new(一),
                    span: Default::default(),
                })),
                span: Default::default(),
            })),
        ];
        body.push(AstNode::当语句(WhileStatement {
            condition: Box::new(AstNode::二元操作表达式(BinaryExpression {
                left: Box::new(ask_id_node("__i")),
                operator: BinaryOperator::小于,
                right: Box::new(ask_id_node("__n")),
                span: Default::default(),
            })),
            body: 循环体,
            span: Default::default(),
        }));
        // 返回 __出
        body.push(AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(ask_id_node("__出"))),
            span: Default::default(),
        }));

        let f = FunctionDeclaration {
            name: 函数名.to_string(),
            type_params: vec![],
            parameters: vec![Parameter {
                name: "__数组".to_string(),
                type_annotation: Some(整数节点()),
                default_value: None,
                is_variadic: false,
                annotations: vec![],
                span: Default::default(),
            }],
            return_type: Some(数组类型节点()),
            body,
            visibility: Visibility::私有,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        self.declare_fn_proto(&f)?;
        self.待合成询问.push((f, self.当前包.clone()));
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
        let idx = match self.符号.resolve_type(&call.type_arguments[0]) {
            QiType::结构体(i) => i,
            _ => return Err("尝试询问<T> 的 T 必须是结构体类型".to_string()),
        };
        let t名 = self
            .符号
            .结构体
            .get(idx as usize)
            .map(|s| s.名字.clone())
            .ok_or_else(|| "尝试询问：结构体未登记".to_string())?;
        let 函数名 = format!("__尝试询问${}", t名);

        // 改写后的调用（无论是否已合成都一样）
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

        // ── 构造包装函数 AST ──
        // 前缀（首问 + 校验反馈重试 ≤2 次）与 询问 完全共用；本函数只追加成/败尾部。
        let strict = self.ask_response_format(idx)?;
        let hint = format!(
            "\n\n严格要求：只输出一个 JSON 对象，含字段：{}。不要任何解释、不要代码块标记。",
            self.ask_field_desc(idx, 0)?
        );
        let 参 = |n: &str, t: BasicType| Parameter {
            name: n.to_string(),
            type_annotation: Some(TypeNode::基础类型(t)),
            default_value: None,
            is_variadic: false,
            annotations: vec![],
            span: Default::default(),
        };
        let 前缀 = Self::ask_retry_prefix(&strict, &hint);
        let 构造子 = |名: &str, 实参: AstNode| {
            AstNode::函数调用表达式(FunctionCallExpression {
                module_qualifier: None,
                callee: 名.to_string(),
                type_arguments: vec![],
                arguments: vec![实参],
                span: Default::default(),
            })
        };
        // 如果 (__j < 1) { 返回 败(__r); }
        let 失败分支 = AstNode::如果语句(IfStatement {
            condition: Box::new(AstNode::二元操作表达式(BinaryExpression {
                left: Box::new(ask_id_node("__j")),
                operator: BinaryOperator::小于,
                right: Box::new(AstNode::字面量表达式(
                    crate::parser::ast::LiteralExpression {
                        value: LiteralValue::整数(1),
                        span: Default::default(),
                    },
                )),
                span: Default::default(),
            })),
            then_branch: vec![AstNode::返回语句(ReturnStatement {
                value: Some(Box::new(构造子("败", ask_id_node("__r")))),
                span: Default::default(),
            })],
            else_branch: None,
            span: Default::default(),
        });
        // 返回 成(T{…递归反序列化…});
        let 成功返回 = AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(构造子(
                "成",
                AstNode::结构体实例化表达式(
                    self.ask_build_struct(idx, ask_id_node("__j"))?,
                ),
            ))),
            span: Default::default(),
        });

        // body = 重试前缀（设格式/首问/解码/重试循环/复原格式）+ 失败分支 + 成功返回
        let mut body = 前缀;
        body.push(失败分支);
        body.push(成功返回);

        let f = FunctionDeclaration {
            name: 函数名.clone(),
            type_params: vec![],
            parameters: vec![参("会话", BasicType::整数), 参("提示", BasicType::字符串)],
            return_type: Some(TypeNode::结果类型(ResultType {
                ok_type: Box::new(TypeNode::自定义类型(t名)),
                err_type: Box::new(TypeNode::基础类型(BasicType::字符串)),
            })),
            body,
            visibility: Visibility::私有,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        // 声明原型（签名进符号表 + LLVM 原型，供本次调用点解析）；体入队稍后统一生成
        self.declare_fn_proto(&f)?;
        self.待合成询问.push((f, self.当前包.clone()));
        self.已合成询问.insert(函数名);
        Ok(改写)
    }

    /// `填充模板(模板字面量, 实参...)` —— 编译期类型安全插值。
    /// 模板必须是字符串**字面量**（编译期能看见才能查洞）；`{洞名}` 按出现序对应
    /// 后续实参；洞数≠实参数 → **编译错误**（报出洞清单）。脱糖成 段+实参+段… 拼接。
    pub(in crate::codegen::inkwell_gen) fn emit_fill_template(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let 模板 = match &call.arguments[0] {
            AstNode::字面量表达式(l) => match &l.value {
                LiteralValue::字符串(s) => s.clone(),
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
        let mut 段: Vec<String> = Vec::new();
        let mut 洞: Vec<String> = Vec::new();
        let mut 当前 = String::new();
        let mut 洞中 = false;
        for c in 模板.chars() {
            match c {
                '{' => {
                    段.push(std::mem::take(&mut 当前));
                    洞中 = true;
                }
                '}' if 洞中 => {
                    洞.push(std::mem::take(&mut 当前));
                    洞中 = false;
                }
                _ => 当前.push(c),
            }
        }
        if 洞中 {
            return Err("填充模板：模板有未闭合的 `{`".to_string());
        }
        段.push(当前);

        let 实参数 = call.arguments.len() - 1;
        if 洞.len() != 实参数 {
            return Err(format!(
                "填充模板：模板有 {} 个洞（{}），但给了 {} 个实参。洞与实参必须一一对应。",
                洞.len(),
                洞.iter()
                    .map(|h| format!("{{{}}}", h))
                    .collect::<Vec<_>>()
                    .join("、"),
                实参数
            ));
        }

        // 段0 实参1 段1 实参2 … 段n —— 与格式字符串同一条路：一次 qi_string_format_parts
        let mut pieces: Vec<super::super::format_string::InterpPart> =
            Vec::with_capacity(段.len() * 2);
        for (i, t) in 段.iter().enumerate() {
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
        while let Some((f, 包)) = self.待合成询问.pop() {
            let 原包 = self.当前包.clone();
            self.set_current_pkg(包);
            let r = self.emit_fn_body(&f);
            self.set_current_pkg(原包);
            r?;
        }
        Ok(())
    }
}
