//! 用户泛型（单态化）—— 泛型函数 / 泛型枚举 / 泛型结构体。
//!
//! 策略：**绑定式单态化**，不做 AST 替换。
//!   - 模板原样进符号表注册表（AST / TypeNode 含 T 占位）；
//!   - 调用点 / 注解处定型：显式类型实参优先，否则从实参逐 T 位置推断
//!     （全部一致才通过，冲突报人话）；
//!   - 实例 = (模板名, 类型实参) → 稳定实例名 `最大$整数`，幂等缓存；
//!   - 函数实例体排进 待合成泛型实例 队列（参照 待合成闭包 模式），
//!     末尾统一生成 —— 体生成期间压 T→实参 绑定，`解析类型` 查栈顶还原具体类型。
//!
//! ARC：实例是普通具体类型（结构体(idx)/装箱枚举(idx)），自动落进现有 RC 纪律；
//! 迟到实例的释放函数由 mod.rs 末尾再跑一遍 弧生成释放函数/弧生成枚举释放函数 补定义。

use super::type_check::{infer_expr_type, FnSignature, GenericFnTemplate};
use super::types::QiType;
use super::CodegenBackend;
use crate::parser::ast::{AstNode, FunctionCallExpression, FunctionDeclaration};
use inkwell::values::BasicValueEnum;
use std::collections::HashMap;

/// 待合成的泛型函数实例：模板 AST + 实例名 + 类型参数绑定 + 声明包。
pub(super) struct PendingGenericInstance {
    pub inst_name: String,
    pub template: FunctionDeclaration,
    pub binding: HashMap<String, QiType>,
    pub pkg: Option<String>,
    pub file: Option<String>,
}

impl<'ctx> CodegenBackend<'ctx> {
    // ───────────────────────── 泛型函数 ─────────────────────────

    /// 泛型函数调用：定型 → 单态实例化（幂等）→ 以实例名走普通函数调用。
    /// callee 不是泛型模板时返回 Ok(None)（调用点继续走普通解析）。
    pub(super) fn emit_generic_fn_call(
        &mut self,
        call: &FunctionCallExpression,
    ) -> Result<Option<Option<(BasicValueEnum<'ctx>, QiType)>>, String> {
        let Some(template) = self.symbol.generic_fn_templates.get(&call.callee).cloned() else {
            if !call.type_arguments.is_empty() {
                return Err(format!(
                    "{} 不是泛型函数，不能带显式类型实参 <...>",
                    call.callee
                ));
            }
            return Ok(None);
        };

        let param_name_table: Vec<String> = template.decl.type_params.clone();

        // 1) 定型：显式类型实参优先，否则从实参推断
        let arg_types: Vec<QiType> = if !call.type_arguments.is_empty() {
            if call.type_arguments.len() != param_name_table.len() {
                return Err(format!(
                    "泛型函数 {} 声明了 {} 个类型参数（<{}>），显式类型实参给了 {} 个",
                    call.callee,
                    param_name_table.len(),
                    param_name_table.join(", "),
                    call.type_arguments.len()
                ));
            }
            let mut v = Vec::new();
            for tn in &call.type_arguments {
                let t = self.symbol.resolve_type(tn);
                if t == QiType::Unknown {
                    return Err(format!(
                        "泛型函数 {} 的显式类型实参无法解析（未定义的类型？）",
                        call.callee
                    ));
                }
                v.push(t);
            }
            v
        } else {
            self.infer_type_args(&call.callee, &template, &call.arguments)?
        };

        // 2) 单态实例化（幂等）
        let inst_name = self.instantiate_generic_fn(&call.callee, &template, &arg_types)?;

        // 3) 以实例名走普通函数调用（原型/签名已登记）
        let inst_call = FunctionCallExpression {
            module_qualifier: call.module_qualifier.clone(),
            callee: inst_name,
            type_arguments: vec![],
            arguments: call.arguments.clone(),
            span: call.span,
        };
        self.emit_expr(&AstNode::CallExpr(inst_call)).map(Some)
    }

    /// 从调用实参推断类型实参：形参注解是裸类型参数（`a: T`）的位置，
    /// 取实参的推断类型；同一 T 的所有位置必须一致，冲突/推不出报人话。
    fn infer_type_args(
        &mut self,
        nm: &str,
        template: &GenericFnTemplate,
        args: &[AstNode],
    ) -> Result<Vec<QiType>, String> {
        let mut fixed: HashMap<String, QiType> = HashMap::new();
        for (i, p) in template.decl.parameters.iter().enumerate() {
            let Some(crate::parser::ast::TypeNode::CustomType(tp)) = &p.type_annotation else {
                continue;
            };
            if !template.decl.type_params.contains(tp) {
                continue;
            }
            let Some(arg) = args.get(i) else { continue };
            let at = infer_expr_type(arg, &self.symbol);
            if at == QiType::Unknown {
                continue; // 推不出的位置先跳过（其他位置可能能定）
            }
            match fixed.get(tp) {
                None => {
                    fixed.insert(tp.clone(), at);
                }
                Some(prev) if *prev == at => {}
                Some(prev) => {
                    return Err(format!(
                        "泛型函数 {} 的类型参数 {} 推断冲突：形参 {} 处是 {}，而形参 {} 处是 {}。所有 {} 位置的实参类型必须一致，或用显式类型实参消歧：{}::<类型>(...)",
                        nm,
                        tp,
                        template.decl.parameters[i].name,
                        self.symbol.type_name(at),
                        template
                            .decl
                            .parameters
                            .iter()
                            .find(|q| matches!(&q.type_annotation, Some(crate::parser::ast::TypeNode::CustomType(x)) if x == tp))
                            .map(|q| q.name.clone())
                            .unwrap_or_default(),
                        self.symbol.type_name(*prev),
                        tp,
                        nm
                    ));
                }
            }
        }
        let mut result = Vec::new();
        for tp in &template.decl.type_params {
            match fixed.get(tp) {
                Some(t) => result.push(*t),
                None => {
                    return Err(format!(
                        "泛型函数 {} 的类型参数 {} 无法从实参推断。请用显式类型实参：{}::<整数>(...)，或给实参加类型注解",
                        nm, tp, nm
                    ));
                }
            }
        }
        Ok(result)
    }

    /// 单态化一个泛型函数实例：登记签名 + 声明 LLVM 原型 + 排进待合成队列。
    /// 幂等（按实例名缓存）。返回实例名（如 最大$整数）。
    fn instantiate_generic_fn(
        &mut self,
        template_name: &str,
        template: &GenericFnTemplate,
        arg_types: &[QiType],
    ) -> Result<String, String> {
        // 特性约束校验（`<T: 可比较>`）：实参类型必须有 `实现 可比较 对于 该类型`。
        // 在实例名缓存之前 —— 不合格的实例绝不落表。
        for ((tp, constraints), t) in template
            .decl
            .type_params
            .iter()
            .zip(template.constraints.iter())
            .zip(arg_types.iter())
        {
            let Some(trait_name) = constraints else {
                continue;
            };
            if !self.symbol.type_implements_trait(*t, trait_name) {
                // 隐式泛型（特性作参数类型，合成名 __T0）：报错用 `函数(参数: 特性)` 形态
                let usage = if tp.starts_with("__T") {
                    let param_name = template
                        .decl
                        .parameters
                        .iter()
                        .find(|p| matches!(&p.type_annotation, Some(crate::parser::ast::TypeNode::CustomType(x)) if x == tp))
                        .map(|p| p.name.clone())
                        .unwrap_or_default();
                    format!("{}({}: {})", template_name, param_name, trait_name)
                } else {
                    format!("{}<{}: {}>", template_name, tp, trait_name)
                };
                return Err(format!(
                    "类型「{}」没有实现特性「{}」，无法用于 {}。请添加 `实现 {} 对于 {} {{ ... }}`",
                    self.symbol.type_display_name(*t),
                    trait_name,
                    usage,
                    trait_name,
                    self.symbol.type_display_name(*t)
                ));
            }
        }

        let inst_name = self.symbol.generic_instance_name(template_name, arg_types);
        self.symbol.check_generic_depth(&inst_name)?;
        if self.instantiated_generic_fns.contains(&inst_name) {
            return Ok(inst_name);
        }
        self.instantiated_generic_fns.insert(inst_name.clone());

        let binding: HashMap<String, QiType> = template
            .decl
            .type_params
            .iter()
            .cloned()
            .zip(arg_types.iter().copied())
            .collect();

        // 压绑定解析签名（参数/返回注解里的 T / 盒装<T> 都在此定型）
        self.symbol.push_type_params(binding.clone());
        let param_types: Vec<QiType> = template
            .decl
            .parameters
            .iter()
            .map(|p| {
                let t = p
                    .type_annotation
                    .as_ref()
                    .map(|t| self.symbol.resolve_type(t))
                    .unwrap_or(QiType::Int);
                if p.is_variadic {
                    QiType::Array(super::types::ElemType::from_scalar(t))
                } else {
                    t
                }
            })
            .collect();
        let ret_type = template
            .decl
            .return_type
            .as_ref()
            .map(|t| self.symbol.resolve_type(t))
            .unwrap_or(QiType::Void);
        self.symbol.pop_type_params();

        // LLVM 原型（符号带模板声明包，跨包调用走 函数按包 的全局唯一定位）
        let param_llvm: Vec<inkwell::types::BasicMetadataTypeEnum> = param_types
            .iter()
            .map(|t| {
                self.llvm_basic_type(*t)
                    .map(|b| b.into())
                    .unwrap_or_else(|| self.ctx.i64_type().into())
            })
            .collect();
        let fn_type = match self.llvm_basic_type(ret_type) {
            Some(rt) => {
                use inkwell::types::BasicType;
                rt.fn_type(&param_llvm, false)
            }
            None => self.ctx.void_type().fn_type(&param_llvm, false),
        };
        let arity = param_types.len();
        let mangled = super::pkg_symbol_name(template.pkg.as_deref(), &inst_name, arity);
        self.module.add_function(&mangled, fn_type, None);

        // 签名登记：包内（重载集，实例名唯一→单元素）+ 扁平（与 声明函数原型 同款）
        let sig = FnSignature {
            params: param_types,
            ret: ret_type,
        };
        if let Some(pkg) = template.pkg.clone() {
            self.symbol
                .add_package_function(pkg, inst_name.clone(), sig.clone());
        }
        self.symbol.func.entry(inst_name.clone()).or_insert(sig);
        // 默认参数值 / 变参标志随实例名复制
        let default_val: Vec<Option<AstNode>> = template
            .decl
            .parameters
            .iter()
            .map(|p| p.default_value.as_ref().map(|b| (**b).clone()))
            .collect();
        if default_val.iter().any(|d| d.is_some()) {
            self.symbol
                .fn_defaults
                .entry(inst_name.clone())
                .or_insert(default_val);
        }
        if template
            .decl
            .parameters
            .last()
            .map(|p| p.is_variadic)
            .unwrap_or(false)
        {
            self.symbol.fn_variadic.insert(inst_name.clone());
        }

        // 体排队末尾统一合成（避免污染当前 builder 插入点）
        self.pending_generics.push(PendingGenericInstance {
            inst_name: inst_name.clone(),
            template: template.decl.clone(),
            binding,
            pkg: template.pkg.clone(),
            file: template.file.clone(),
        });
        Ok(inst_name)
    }

    /// 生成所有待合成泛型函数实例的函数体（体内可能再实例化新的泛型 → 循环到清空）。
    /// 与 合成待处理闭包 交替调用（见 mod.rs）。
    pub(super) fn synth_pending_generics(&mut self) -> Result<(), String> {
        while let Some(inst) = self.pending_generics.pop() {
            let orig_pkg = self.current_pkg.clone();
            let orig_file = self.current_file.clone();
            self.activate_program_context(inst.pkg.clone(), inst.file.clone());
            self.symbol.push_type_params(inst.binding.clone());
            let mut f = inst.template.clone();
            f.name = inst.inst_name.clone();
            f.type_params = Vec::new();
            let r = self.emit_fn_body(&f);
            self.symbol.pop_type_params();
            self.activate_program_context(orig_pkg, orig_file);
            r?;
        }
        Ok(())
    }

    // ───────────────────────── 泛型枚举构造 ─────────────────────────

    /// 识别 `盒装.满(x)` / `盒装.空盒` 形态的泛型枚举模板构造。
    /// 接收者是裸标识符（非变量/全局/已登记枚举名）且命中泛型枚举模板的变体名。
    /// 返回 (模板名, 变体名, 实参)。
    pub(super) fn recognize_generic_enum_construct(
        &self,
        node: &AstNode,
    ) -> Option<(String, String, Vec<AstNode>)> {
        let (obj, variant, args): (&AstNode, &str, Vec<AstNode>) = match node {
            AstNode::MethodCallExpr(mc) => {
                (mc.object.as_ref(), &mc.method_name, mc.arguments.clone())
            }
            AstNode::FieldAccessExpr(fa) => (fa.object.as_ref(), &fa.field, Vec::new()),
            _ => return None,
        };
        let AstNode::IdentExpr(id) = obj else {
            return None;
        };
        if self.var_table.contains_key(&id.name)
            || self.global_vars.contains_key(&id.name)
            || self.symbol.is_enum_name(&id.name)
        {
            return None;
        }
        let template = self.symbol.generic_enum_templates.get(&id.name)?;
        if !template.variant.iter().any(|(n, _)| n == variant) {
            return None;
        }
        Some((id.name.clone(), variant.to_string(), args))
    }

    /// 泛型枚举模板构造降级：定型实例（期望优先，否则按载荷实参反推）→ 复用枚举构造。
    pub(super) fn emit_generic_enum_construct(
        &mut self,
        template_name: &str,
        variant_name: &str,
        args: &[AstNode],
        expected: Option<QiType>,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let template = self
            .symbol
            .generic_enum_templates
            .get(template_name)
            .cloned()
            .ok_or_else(|| format!("内部错误：{} 不是泛型枚举模板", template_name))?;
        let (_, payload_nodes) = template
            .variant
            .iter()
            .find(|(n, _)| n == variant_name)
            .cloned()
            .ok_or_else(|| format!("泛型枚举 {} 无变体 {}", template_name, variant_name))?;
        if args.len() != payload_nodes.len() {
            return Err(format!(
                "枚举变体 {}.{} 需要 {} 个载荷，实际传入 {} 个",
                template_name,
                variant_name,
                payload_nodes.len(),
                args.len()
            ));
        }

        // ① 期望是本模板的实例 → 直接用
        let prefix = format!("{}$", template_name);
        let idx = match expected {
            Some(QiType::BoxedEnum(i)) | Some(QiType::Enum(i))
                if self
                    .symbol
                    .enum_info(i)
                    .map(|e| e.name.starts_with(&prefix))
                    .unwrap_or(false) =>
            {
                i
            }
            _ => {
                // ② 从载荷实参反推：载荷注解是裸 T 的位置取实参推断类型
                let mut fixed: HashMap<String, QiType> = HashMap::new();
                for (k, tn) in payload_nodes.iter().enumerate() {
                    let crate::parser::ast::TypeNode::CustomType(tp) = tn else {
                        continue;
                    };
                    if !template.type_params.contains(tp) {
                        continue;
                    }
                    let at = infer_expr_type(&args[k], &self.symbol);
                    if at == QiType::Unknown {
                        continue;
                    }
                    match fixed.get(tp) {
                        None => {
                            fixed.insert(tp.clone(), at);
                        }
                        Some(prev) if *prev == at => {}
                        Some(prev) => {
                            return Err(format!(
                                "枚举 {}.{} 的类型参数 {} 推断冲突：{} 与 {} 不一致",
                                template_name,
                                variant_name,
                                tp,
                                self.symbol.type_name(*prev),
                                self.symbol.type_name(at)
                            ));
                        }
                    }
                }
                let mut arg_types = Vec::new();
                for tp in &template.type_params {
                    match fixed.get(tp) {
                        Some(t) => arg_types.push(*t),
                        None => {
                            return Err(format!(
                                "{}.{} 的类型参数 {} 无法推断，请给变量 / 返回值加类型注解，例如 : {}<整数>",
                                template_name, variant_name, tp, template_name
                            ));
                        }
                    }
                }
                self.symbol
                    .instantiate_param_enum(template_name, &arg_types)?
            }
        };

        let inst_name = self
            .symbol
            .enum_info(idx)
            .map(|e| e.name.clone())
            .ok_or_else(|| "泛型枚举实例缺失".to_string())?;
        self.emit_enum_construct(&inst_name, variant_name, args)
    }

    // ───────────────────────── 定型辅助 ─────────────────────────

    /// 该初值表达式是否需要「先生成拿真实类型再定槽」（推断表达式类型 认不出，
    /// 必须携带期望走 生成带期望）：内建/泛型枚举构造子、泛型结构体字面量、
    /// 显式泛型调用或泛型模板函数调用。
    pub(super) fn is_generic_typed_expr(&self, node: &AstNode) -> bool {
        if self.recognize_generic_enum_construct(node).is_some() {
            return true;
        }
        match node {
            AstNode::CallExpr(call) => {
                !call.type_arguments.is_empty()
                    || self.symbol.generic_fn_templates.contains_key(&call.callee)
            }
            AstNode::StructInitExpr(lit) => {
                !lit.type_arguments.is_empty()
                    || self
                        .symbol
                        .generic_struct_templates
                        .contains_key(&lit.struct_name)
            }
            _ => false,
        }
    }
}
