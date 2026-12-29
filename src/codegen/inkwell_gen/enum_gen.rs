//! 枚举降级 —— 声明登记、构造、ARC 释放函数。
//!
//! 两 tier 表示（与设计一致）：
//!   - **全无载荷枚举** = 纯 i64（变体序号 tag）。构造是常量，匹配是整数比较，零分配。
//!   - **任一变体带载荷** = 装箱堆指针：`qi_obj_alloc((1+最大载荷槽)*8)`，
//!     槽0=tag(i64)，槽1..=载荷（8 字节槽，f64 位模式 / i64 / RC 指针）。
//!     ARC 纪律完全复用结构体那套（构造 rc=1；存槽 retain/release；出口释放；
//!     qi.release.e<idx> 按 tag switch 后释放对应变体的 RC 载荷槽）。

use super::type_check::infer_expr_type;
use super::type_check::{EnumInfo, EnumVariantInfo};
use super::types::QiType;
use super::CodegenBackend;
use crate::parser::ast::{AstNode, Program};
use inkwell::values::BasicValueEnum;
use inkwell::{AddressSpace, IntPredicate};

/// 装箱枚举类型 idx 的 ARC 释放函数符号名。
pub(super) fn enum_release_name(idx: u32) -> String {
    format!("qi.release.e{}", idx)
}

/// 内建参数化枚举构造子 → (模板名, 变体名, 载荷个数, 能否从参数[0]反推 T)。
///   有(x)→选项.有(T 来自参数)   没有→选项.没有
///   成功(x)→结果.成功(T 来自参数)   失败(msg)→结果.失败(字符串，msg 非 T，不能反推)
/// 返回 None 表示不是构造子名。集中一处，未来用户泛型构造子登记进同款表即可。
pub(super) fn ctor_template(nm: &str) -> Option<(&'static str, &'static str, usize, bool)> {
    match nm {
        "有" => Some(("选项", "有", 1, true)),
        "没有" => Some(("选项", "没有", 0, false)),
        "成功" => Some(("结果", "成功", 1, true)),
        "失败" => Some(("结果", "失败", 1, false)),
        _ => None,
    }
}

/// 名字是否为保留构造子（用户不能定义同名函数）。
pub(super) fn is_reserved_ctor(nm: &str) -> bool {
    ctor_template(nm).is_some()
}

/// 枚举名的人类可读渲染：单态实例名 `选项$整数` → `选项<整数>`；
/// 嵌套 `选项$选项$整数` → `选项<选项<整数>>`；普通枚举原样。
pub(super) fn enum_display_name(nm: &str) -> String {
    match nm.split_once('$') {
        Some((template, args)) => format!("{}<{}>", template, enum_display_name(args)),
        None => nm.to_string(),
    }
}

impl<'ctx> CodegenBackend<'ctx> {
    /// 第一趟：登记枚举名字（变体名 + tag 占位，载荷类型第二趟解析）。
    /// 必须先于 解析结构体字段 / 解析枚举变体 跑完 —— 载荷/字段里跨引用的枚举才能解析。
    pub(super) fn register_enum_names(&mut self, program: &Program) -> Result<(), String> {
        for stmt in &program.statements {
            if let AstNode::EnumDecl(ed) = stmt {
                // 泛型枚举（带 <T>）：模板入注册表（载荷 TypeNode 原样存，含 T 占位），
                // 不占具体枚举索引 —— 按 (模板, 实参) 单态实例化。
                if !ed.type_params.is_empty() {
                    if ed.type_params.len() > 2 {
                        return Err(format!(
                            "泛型枚举 {} 声明了 {} 个类型参数，最多支持 2 个（<T> 或 <T, E>）",
                            ed.name,
                            ed.type_params.len()
                        ));
                    }
                    // 特性约束（`<T: 特性>`）v1 只支持泛型函数，枚举模板明确报错
                    if let Some(tp) = ed.type_params.iter().find(|t| t.contains(':')) {
                        return Err(format!(
                            "泛型枚举 {} 的类型参数 <{}> 带特性约束 —— 枚举暂不支持约束（目前只有泛型函数支持 <T: 特性>）",
                            ed.name,
                            tp.replace(':', ": ")
                        ));
                    }
                    self.symbol.generic_enum_templates.insert(
                        ed.name.clone(),
                        super::type_check::GenericEnumTemplate {
                            type_params: ed.type_params.clone(),
                            variant: ed
                                .variants
                                .iter()
                                .map(|v| (v.name.clone(), v.payload.clone()))
                                .collect(),
                        },
                    );
                    continue;
                }
                let variant: Vec<EnumVariantInfo> = ed
                    .variants
                    .iter()
                    .enumerate()
                    .map(|(i, v)| EnumVariantInfo {
                        name: v.name.clone(),
                        tag: v.value.unwrap_or(i as i64),
                        payload: vec![], // 第二趟解析
                    })
                    .collect();
                self.symbol.register_enum(EnumInfo {
                    name: ed.name.clone(),
                    pkg: self.current_pkg.clone(),
                    variant,
                    boxed: false, // 第二趟据载荷定
                    max_payload_slots: 0,
                });
            }
        }
        Ok(())
    }

    /// 第二趟：解析各变体载荷类型，定装箱标志与最大载荷槽数。
    /// 只写本包登记的那条；同包重复定义变体不一致 → 编译报错。
    pub(super) fn resolve_enum_variants(&mut self, program: &Program) -> Result<(), String> {
        for stmt in &program.statements {
            if let AstNode::EnumDecl(ed) = stmt {
                if !ed.type_params.is_empty() {
                    continue; // 泛型模板：实例化时才解析载荷
                }
                let idx = self
                    .symbol
                    .cur_pkg_enum_index(&ed.name)
                    .ok_or_else(|| format!("内部错误：枚举 {} 未在第一趟登记", ed.name))?;
                let names: Vec<String> = ed.variants.iter().map(|v| v.name.clone()).collect();
                let already_exists: Vec<String> = self.symbol.enum_def[idx as usize]
                    .variant
                    .iter()
                    .map(|v| v.name.clone())
                    .collect();
                if already_exists != names {
                    return Err(format!(
                        "枚举 {} 在包 {} 中重复定义且变体不一致",
                        ed.name,
                        self.current_pkg.as_deref().unwrap_or("(无包)")
                    ));
                }
                let mut boxed = false;
                let mut max_val = 0usize;
                let mut variant: Vec<EnumVariantInfo> = Vec::new();
                for (i, v) in ed.variants.iter().enumerate() {
                    let payload: Vec<QiType> = v
                        .payload
                        .iter()
                        .map(|t| self.symbol.resolve_type(t))
                        .collect();
                    if !payload.is_empty() {
                        boxed = true;
                    }
                    if payload.len() > max_val {
                        max_val = payload.len();
                    }
                    variant.push(EnumVariantInfo {
                        name: v.name.clone(),
                        tag: v.value.unwrap_or(i as i64),
                        payload,
                    });
                }
                let info = &mut self.symbol.enum_def[idx as usize];
                info.variant = variant;
                info.boxed = boxed;
                info.max_payload_slots = max_val;
            }
        }
        Ok(())
    }

    /// 枚举构造：无载荷 → i64 tag 常量（Qi类型::枚举）；
    /// 装箱 → 堆分配 + 存 tag + 逐载荷存槽（Qi类型::装箱枚举，rc=1 OWNED）。
    pub(super) fn emit_enum_construct(
        &mut self,
        enum_name: &str,
        variant_name: &str,
        params: &[AstNode],
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let idx = self
            .symbol
            .enum_index(enum_name)
            .ok_or_else(|| format!("未定义的枚举: {}", enum_name))?;
        let (boxed, max_val, tag, payload_types): (bool, usize, i64, Vec<QiType>) = {
            let info = self
                .symbol
                .enum_info(idx)
                .ok_or_else(|| "枚举信息缺失".to_string())?;
            let v = info
                .lookup_variant(variant_name)
                .ok_or_else(|| format!("枚举 {} 无变体 {}", enum_name, variant_name))?;
            (info.boxed, info.max_payload_slots, v.tag, v.payload.clone())
        };
        if params.len() != payload_types.len() {
            return Err(format!(
                "枚举变体 {}.{} 需要 {} 个载荷，实际传入 {} 个",
                enum_name,
                variant_name,
                payload_types.len(),
                params.len()
            ));
        }

        let i64t = self.ctx.i64_type();

        if !boxed {
            // 无载荷枚举：纯 i64 常量 tag
            return Ok((i64t.const_int(tag as u64, true).into(), QiType::Enum(idx)));
        }

        // 装箱：alloc (1+最大)*8 字节 —— 槽0=tag，槽1..=载荷
        let size = i64t.const_int(((1 + max_val) as u64) * 8, false);
        let alloc_name = if self.arc_enabled() {
            "qi_obj_alloc"
        } else {
            "qi_runtime_alloc"
        };
        let alloc = self
            .module
            .get_function(alloc_name)
            .ok_or_else(|| format!("运行时函数未声明: {}", alloc_name))?;
        let base = self
            .builder
            .build_call(alloc, &[size.into()], "enummem")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "枚举分配未返回指针".to_string())?
            .into_pointer_value();

        // 槽0 = tag
        let tagptr = self.slot_ptr(base, i64t.into(), 0)?;
        self.builder
            .build_store(tagptr, i64t.const_int(tag as u64, true))
            .map_err(|e| e.to_string())?;

        // 载荷槽（槽1..）
        for (k, (arg, ft)) in params.iter().zip(payload_types.iter()).enumerate() {
            // 期望透传：载荷本身是构造子（如 选项<选项<整数>> 的 有(有(5)) / 有(无)）时定型
            let (mut v, vt) = self
                .emit_with_expected(arg, Some(*ft))?
                .ok_or_else(|| "枚举载荷实参无值".to_string())?;
            v = self.coerce_to_type(v, vt, *ft)?;
            // ARC：RC 载荷（字符串/结构体/数组/装箱枚举）存槽 —— BORROWED retain / OWNED 转移
            if self.arc_enabled() && super::ownership::is_rc_type(*ft) && v.is_pointer_value() {
                self.arc_store_rc_slot(v, arg, *ft);
            }
            let slot = self.slot_ptr(base, i64t.into(), (k + 1) as u64)?;
            self.builder
                .build_store(slot, v)
                .map_err(|e| e.to_string())?;
        }

        Ok((base.into(), QiType::BoxedEnum(idx)))
    }

    // ───────────────── 参数化枚举构造子（选项/结果）codegen ─────────────────

    /// 识别一个表达式节点是否为内建构造子调用（裸 有(x)/没有/成功(x)/失败(msg)）。
    /// 返回 (构造子名, 实参)。
    /// - 裸 `没有` 在无同名局部/全局变量遮蔽时解析为 `选项.没有`；
    /// - `成功(x)`/`失败(e)`/`有(x)` 仅在带括号调用且无同名可调用（`QiType::FnValue(_)`）
    ///   局部/全局变量遮蔽时生效；非函数类型的普通标量/对象变量绝不遮蔽构造子调用。
    pub(super) fn recognize_ctor_call(&self, node: &AstNode) -> Option<(String, Vec<AstNode>)> {
        match node {
            AstNode::CallExpr(call)
                if call.module_qualifier.is_none()
                    && matches!(call.callee.as_str(), "有" | "成功" | "失败") =>
            {
                let shadowed_by_callable = self
                    .var_table
                    .get(&call.callee)
                    .map(|(_, t)| *t)
                    .or_else(|| self.global_vars.get(&call.callee).map(|(_, t)| *t))
                    .is_some_and(|t| matches!(t, QiType::FnValue(_)));
                if shadowed_by_callable {
                    None
                } else {
                    Some((call.callee.clone(), call.arguments.clone()))
                }
            }
            AstNode::IdentExpr(id)
                if id.name == "没有"
                    && !self.var_table.contains_key(&id.name)
                    && !self.global_vars.contains_key(&id.name) =>
            {
                Some(("没有".to_string(), Vec::new()))
            }
            _ => None,
        }
    }

    /// 将已知的 `QiType` 还原为 AST `TypeNode`，供省略 `::<T>` 时按期望类型自动补齐。
    pub(super) fn qi_type_to_type_node(&self, t: QiType) -> Option<crate::parser::ast::TypeNode> {
        use crate::parser::ast::{ArrayType, BasicType, DictionaryType, TypeNode};
        match t {
            QiType::Int => Some(TypeNode::BasicType(BasicType::Int)),
            QiType::Float => Some(TypeNode::BasicType(BasicType::Float)),
            QiType::Bool => Some(TypeNode::BasicType(BasicType::Bool)),
            QiType::String => Some(TypeNode::BasicType(BasicType::String)),
            QiType::Void => Some(TypeNode::BasicType(BasicType::Void)),
            QiType::Struct(idx) => self
                .symbol
                .struct_info(idx)
                .map(|s| TypeNode::CustomType(s.name.clone())),
            QiType::Enum(idx) | QiType::BoxedEnum(idx) => self
                .symbol
                .enum_info(idx)
                .map(|e| TypeNode::CustomType(e.name.clone())),
            QiType::Array(elem) => {
                let inner = self.qi_type_to_type_node(elem.scalar())?;
                Some(TypeNode::ArrayType(ArrayType {
                    element_type: Box::new(inner),
                    size: None,
                }))
            }
            QiType::Dict(_) => {
                let (k, v) = t.dict_key_val()?;
                let kt = self.qi_type_to_type_node(k.scalar())?;
                let vt = self.qi_type_to_type_node(v.scalar())?;
                Some(TypeNode::DictType(DictionaryType {
                    key_type: Box::new(kt),
                    value_type: Box::new(vt),
                }))
            }
            _ => None,
        }
    }

    /// 生成表达式；若目标处有期望类型（返回/变量注解/形参/载荷位），先透传给构造子定型，
    /// 以及为省略 `::<T>` 的 `询问`/`尝试询问`/`异步询问`/`JSON解码`/`解码为` 自动补齐类型参数。
    pub(super) fn emit_with_expected(
        &mut self,
        node: &AstNode,
        expected: Option<QiType>,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        if let Some((nm, params)) = self.recognize_ctor_call(node) {
            return self.emit_ctor(&nm, &params, expected).map(Some);
        }
        if let Some((template, variant, params)) = self.recognize_generic_enum_construct(node) {
            return self
                .emit_generic_enum_construct(&template, &variant, &params, expected)
                .map(Some);
        }
        if let (Some(QiType::FnValue(fidx)), AstNode::ClosureExpr(c)) = (expected, node) {
            if let Some(sig) = self.symbol.fn_value_sig(fidx).cloned() {
                return self
                    .emit_closure_expr_with_expected(c, Some(&sig.params), Some(sig.ret))
                    .map(Some);
            }
        }
        if let (Some(exp_ty), AstNode::CallExpr(call)) = (expected, node) {
            if call.module_qualifier.is_none() && call.type_arguments.is_empty() {
                let target_ty: Option<QiType> = match call.callee.as_str() {
                    "询问" | "JSON解码" | "解码为" => Some(exp_ty),
                    "异步询问" => exp_ty.future_inner().map(|e| e.scalar()),
                    "尝试询问" | "尝试JSON解码" => match exp_ty {
                        QiType::BoxedEnum(eidx) => self.symbol.enum_info(eidx).and_then(|info| {
                            if info.name.starts_with("结果$") {
                                info.lookup_variant("成功")
                                    .and_then(|v| v.payload.first().copied())
                            } else {
                                None
                            }
                        }),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(tty) = target_ty {
                    if let Some(tn) = self.qi_type_to_type_node(tty) {
                        let mut cloned = call.clone();
                        cloned.type_arguments = vec![tn];
                        return self.emit_fn_call(&cloned);
                    }
                }
            }
        }
        self.emit_expr(node)
    }

    /// 构造子降级：定型对应的枚举实例，再复用装箱枚举构造。
    ///
    /// 定型（按序）：
    ///   ① 期望是匹配模板的装箱枚举实例 → 直接用它（覆盖规则①②③：注解/返回/形参）；
    ///   ② 否则若能从参数[0]反推 T（有/成）→ 按需实例化（规则④）；
    ///   ③ 否则（裸 无 / 败 缺上下文）→ 人话报错。
    pub(super) fn emit_ctor(
        &mut self,
        nm: &str,
        params: &[AstNode],
        expected: Option<QiType>,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let (template, variant, payload_count, inferable) =
            ctor_template(nm).ok_or_else(|| format!("内部错误：{} 不是构造子", nm))?;
        if params.len() != payload_count {
            return Err(format!(
                "构造子 {} 需要 {} 个参数，实际传入 {} 个",
                nm,
                payload_count,
                params.len()
            ));
        }

        // ① 期望是本模板的装箱枚举实例 → 直接用
        let prefix = format!("{}$", template);
        let idx = match expected {
            Some(QiType::BoxedEnum(i))
                if self
                    .symbol
                    .enum_info(i)
                    .map(|e| e.name.starts_with(&prefix))
                    .unwrap_or(false) =>
            {
                i
            }
            _ => {
                // ②/③ 反推 T 或报错
                if inferable {
                    let elem = infer_expr_type(&params[0], &self.symbol);
                    if elem == QiType::Unknown {
                        return Err(format!(
                            "{} 的载荷类型无法推断，请给变量 / 返回值加类型注解，例如 : {}<整数>",
                            nm, template
                        ));
                    }
                    self.symbol.instantiate_param_enum(template, &[elem])?
                } else {
                    return Err(format!(
                        "{} 需要类型上下文，给变量加 : {}<...> 注解（或用于已声明返回类型的返回语句 / 已知形参类型的实参位）",
                        nm, template
                    ));
                }
            }
        };

        let inst_name = self
            .symbol
            .enum_info(idx)
            .map(|e| e.name.clone())
            .ok_or_else(|| "参数化枚举实例缺失".to_string())?;
        self.emit_enum_construct(&inst_name, variant, params)
    }

    /// 为所有装箱枚举 emit ARC 释放函数（qi.release.e<idx>）。先声明后定义（幂等）。
    /// 在 弧生成释放函数（结构体/数组）之后调用一次；QI_ARC 关时不产生任何 IR。
    pub(super) fn arc_emit_enum_release_fns(&mut self) -> Result<(), String> {
        if !self.arc_enabled() {
            return Ok(());
        }
        // 合成函数无 DISubprogram：进来前先摘掉可能残留的调试位置。
        let _ = self.dbg_suspend_loc();
        let ptrt = self.ctx.ptr_type(AddressSpace::default());
        let sig = self.ctx.void_type().fn_type(&[ptrt.into()], false);
        let n = self.symbol.enum_def.len();
        for i in 0..n {
            if self.symbol.enum_def[i].boxed {
                let name = enum_release_name(i as u32);
                if self.module.get_function(&name).is_none() {
                    self.module.add_function(&name, sig, None);
                }
            }
        }
        for i in 0..n {
            if self.symbol.enum_def[i].boxed {
                self.arc_define_enum_release(i as u32)?;
            }
        }
        Ok(())
    }

    /// 定义 qi.release.e<idx>：
    ///   null → ret；qi_obj_dec(p) 旧值 != 1 → ret；
    ///   load tag = p[0]；switch tag → 各带 RC 载荷的变体块逐槽 release；
    ///   qi_obj_free(p)。无 RC 载荷的变体走 default（只 free 本体）。
    fn arc_define_enum_release(&mut self, idx: u32) -> Result<(), String> {
        let func = self
            .module
            .get_function(&enum_release_name(idx))
            .ok_or_else(|| "枚举释放函数原型缺失".to_string())?;
        if func.get_first_basic_block().is_some() {
            return Ok(()); // 已定义
        }
        let ptrt = self.ctx.ptr_type(AddressSpace::default());
        let i64t = self.ctx.i64_type();
        let p = func.get_nth_param(0).unwrap().into_pointer_value();

        let entry = self.ctx.append_basic_block(func, "entry");
        let dec_bb = self.ctx.append_basic_block(func, "dec");
        let switch_bb = self.ctx.append_basic_block(func, "switch");
        let free_bb = self.ctx.append_basic_block(func, "free");
        let ret_bb = self.ctx.append_basic_block(func, "ret");

        // entry：null 短路
        self.builder.position_at_end(entry);
        let isnull = self
            .builder
            .build_is_null(p, "isnull")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(isnull, ret_bb, dec_bb)
            .map_err(|e| e.to_string())?;

        // dec：旧 refcount == 1 才真释放（内联快路径，免 FFI 与唯一持有者原子 RMW）
        self.builder.position_at_end(dec_bb);
        let dec = self.arc_obj_dec_helper();
        let old = self
            .builder
            .build_call(dec, &[p.into()], "old")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or("qi.arc.obj_dec 未返回")?
            .into_int_value();
        let last = self
            .builder
            .build_int_compare(IntPredicate::EQ, old, i64t.const_int(1, false), "last")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(last, switch_bb, ret_bb)
            .map_err(|e| e.to_string())?;

        // switch：按 tag 分派到各变体的载荷释放块（仅含 RC 载荷的变体建块）
        self.builder.position_at_end(switch_bb);
        let tagptr = self.slot_ptr(p, i64t.into(), 0)?;
        let tag = self
            .builder
            .build_load(i64t, tagptr, "tag")
            .map_err(|e| e.to_string())?
            .into_int_value();

        // 收集需要 emit 释放块的变体（含 RC 载荷）
        let variant_table: Vec<EnumVariantInfo> =
            self.symbol.enum_def[idx as usize].variant.clone();
        let mut cases: Vec<(
            inkwell::values::IntValue<'ctx>,
            inkwell::basic_block::BasicBlock<'ctx>,
        )> = Vec::new();
        for v in &variant_table {
            let has_rc = v.payload.iter().any(|t| super::ownership::is_rc_type(*t));
            if !has_rc {
                continue;
            }
            let blk = self.ctx.append_basic_block(func, &format!("v{}", v.tag));
            cases.push((i64t.const_int(v.tag as u64, true), blk));
        }
        self.builder
            .build_switch(tag, free_bb, &cases)
            .map_err(|e| e.to_string())?;

        // 各变体块：逐 RC 载荷槽 load + release，再汇入 free
        let mut ci = 0usize;
        for v in &variant_table {
            let has_rc = v.payload.iter().any(|t| super::ownership::is_rc_type(*t));
            if !has_rc {
                continue;
            }
            let blk = cases[ci].1;
            ci += 1;
            self.builder.position_at_end(blk);
            for (k, ft) in v.payload.iter().enumerate() {
                if !super::ownership::is_rc_type(*ft) {
                    continue;
                }
                let slot = self.slot_ptr(p, i64t.into(), (k + 1) as u64)?;
                let ev = self
                    .builder
                    .build_load(ptrt, slot, "pl")
                    .map_err(|e| e.to_string())?;
                self.arc_release_any(ev, *ft);
            }
            self.builder
                .build_unconditional_branch(free_bb)
                .map_err(|e| e.to_string())?;
        }

        // free：回收本体
        self.builder.position_at_end(free_bb);
        let free = self
            .module
            .get_function("qi_obj_free")
            .ok_or("qi_obj_free 未声明")?;
        self.builder
            .build_call(free, &[p.into()], "")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_unconditional_branch(ret_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(ret_bb);
        self.builder.build_return(None).map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::codegen::inkwell_gen::compile_to_object;
    use crate::config::CompilationTarget;
    use crate::parser::Parser;

    fn compile_src(src: &str) -> Result<(), String> {
        let program = Parser::new()
            .parse_source(src)
            .map_err(|e| format!("parse error: {e}"))?;
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let obj = tmp.path().join("test.o");
        compile_to_object(&program, &obj, CompilationTarget::default())
    }

    #[test]
    fn scalar_global_var_does_not_shadow_result_or_option_ctor_call() {
        let src = r#"
包 主程序

变量 失败: 整数 = 0
变量 成功: 整数 = 0
变量 有: 整数 = 0

函数 检查(数: 整数): 结果<整数, 字符串> {
    如果 数 < 0 {
        失败 = 失败 + 1
        返回 失败("出错")
    }
    成功 = 成功 + 1
    返回 成功(数)
}

函数 取值(数: 整数): 选项<整数> {
    如果 数 == 0 {
        返回 没有
    }
    有 = 有 + 1
    返回 有(数)
}

函数 入口() {
    匹配 检查(-1) {
        成功(值) => 打印行(值),
        失败(错) => 打印行(错),
    }
    匹配 取值(7) {
        有(值) => 打印行(值),
        没有 => 打印行("空"),
    }
}
"#;
        compile_src(src).expect("scalar global named 失败/成功/有 must not shadow ctor calls");
    }

    #[test]
    fn scalar_local_var_does_not_shadow_result_ctor_call() {
        let src = r#"
包 主程序

函数 试一试(): 结果<整数, 字符串> {
    变量 失败: 整数 = 1
    如果 失败 > 0 {
        返回 失败("局部标量不遮蔽")
    }
    返回 成功(0)
}

函数 入口() {
    匹配 试一试() {
        成功(值) => 打印行(值),
        失败(错) => 打印行(错),
    }
}
"#;
        compile_src(src).expect("scalar local named 失败 must not shadow 失败(...) ctor call");
    }

    #[test]
    fn callable_var_still_shadows_ctor_call() {
        let src = r#"
包 主程序

函数 入口() {
    变量 失败: 函数(整数): 整数 = 闭包(值: 整数): 整数 => 值 + 1
    变量 数: 整数 = 失败(41)
    打印行(数)
}
"#;
        compile_src(src).expect("FnValue local named 失败 should still shadow ctor call");
    }
}
