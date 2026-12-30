//! 结构体降级 —— 声明登记、字面量堆分配、字段读写。
//!
//! 内存表示：结构体实例一律**堆分配**（`qi_runtime_alloc`），按指针传递，
//! 因此可跨函数返回（构造函数、方法返回自身、链式调用都依赖这点）。
//! LLVM 侧用具名 struct 类型 + typed GEP 定位字段，读写用 load/store，
//! 类型完全由类型检查器提供 —— 不再有旧后端的字节偏移 + i64 猜测。

use super::type_check::StructInfo;
use super::types::QiType;
use super::CodegenBackend;
use crate::parser::ast::{AstNode, Program, StructLiteralExpression};
use inkwell::types::BasicTypeEnum;
use inkwell::values::{BasicValueEnum, PointerValue};
use inkwell::AddressSpace;

impl<'ctx> CodegenBackend<'ctx> {
    /// Pass 0：登记所有顶层类型别名（`类型 别名 = 目标类型`）。
    pub(super) fn register_type_aliases(&mut self, program: &Program) -> Result<(), String> {
        for stmt in &program.statements {
            if let AstNode::TypeAliasDecl(ta) = stmt {
                self.symbol.register_type_alias(
                    self.current_pkg.clone(),
                    ta.name.clone(),
                    ta.target.clone(),
                )?;
            }
        }
        Ok(())
    }

    /// 登记所有结构体：填符号表布局 + 建 LLVM 具名 struct 类型。
    /// 第一趟：只登记结构体名字（占索引），字段类型暂空。
    /// 必须先跑完所有模块的名字登记，字段里跨模块/前向引用的结构体才能解析成 结构体(idx)。
    /// 按 (当前包, 名字) 登记 —— 跨包同名结构体各占独立索引（调用前须 设当前包）。
    pub(super) fn register_struct_names(&mut self, program: &Program) -> Result<(), String> {
        for stmt in &program.statements {
            if let AstNode::StructDecl(sd) = stmt {
                // 泛型结构体（带 <T>）：模板入注册表（字段 TypeNode 原样存），
                // 不占具体结构体索引 —— 按 (模板, 实参) 单态实例化。
                if !sd.type_params.is_empty() {
                    if sd.type_params.len() > 2 {
                        return Err(format!(
                            "泛型结构体 {} 声明了 {} 个类型参数，最多支持 2 个（<T> 或 <T, E>）",
                            sd.name,
                            sd.type_params.len()
                        ));
                    }
                    // 泛型结构体模板 v1 不支持字段默认值（单态实例化时无固定字面量语义）——
                    // 带默认值明确报错，绝不 panic。
                    if let Some(f) = sd.fields.iter().find(|f| f.default.is_some()) {
                        return Err(format!(
                            "泛型结构体 {} 的字段 {} 带默认值 —— 泛型结构体暂不支持字段默认值",
                            sd.name, f.name
                        ));
                    }
                    // 特性约束（`<T: 特性>`）v1 只支持泛型函数，结构体模板明确报错
                    if let Some(tp) = sd.type_params.iter().find(|t| t.contains(':')) {
                        return Err(format!(
                            "泛型结构体 {} 的类型参数 <{}> 带特性约束 —— 结构体暂不支持约束（目前只有泛型函数支持 <T: 特性>）",
                            sd.name,
                            tp.replace(':', ": ")
                        ));
                    }
                    self.symbol.generic_struct_templates.insert(
                        sd.name.clone(),
                        super::type_check::GenericStructTemplate {
                            type_params: sd.type_params.clone(),
                            field: sd
                                .fields
                                .iter()
                                .map(|f| (f.name.clone(), f.type_annotation.clone(), f.is_weak))
                                .collect(),
                        },
                    );
                    continue;
                }
                let field_name: Vec<String> = sd.fields.iter().map(|f| f.name.clone()).collect();
                // 字段类型先占位（整数），第二趟再解析
                let placeholder: Vec<QiType> = sd.fields.iter().map(|_| QiType::Int).collect();
                // 字段默认值：v1 只允许常量字面量（整数/浮点/字符串/布尔），其余表达式明确报错。
                let mut field_defaults: Vec<Option<AstNode>> = Vec::with_capacity(sd.fields.len());
                for f in &sd.fields {
                    match &f.default {
                        None => field_defaults.push(None),
                        Some(expr) if is_const_literal_default(expr) => {
                            field_defaults.push(Some((**expr).clone()))
                        }
                        Some(_) => {
                            return Err(format!(
                                "结构体 {} 的字段 {} 默认值必须是常量字面量（整数/浮点/字符串/布尔），暂不支持复杂表达式",
                                sd.name, f.name
                            ));
                        }
                    }
                }
                let mut field_descs: Vec<Option<String>> = Vec::with_capacity(sd.fields.len());
                let mut field_optional: Vec<bool> = Vec::with_capacity(sd.fields.len());
                for f in &sd.fields {
                    let desc = f
                        .annotations
                        .iter()
                        .find(|a| a.name == "描述" || a.name == "说明")
                        .and_then(|a| a.arg.clone());
                    let opt = f.annotations.iter().any(|a| a.name == "可选") || f.default.is_some();
                    field_descs.push(desc);
                    field_optional.push(opt);
                }
                let field_weak: Vec<bool> = sd.fields.iter().map(|f| f.is_weak).collect();
                // 登记结构体 按 (包, 名字) 幂等
                self.symbol.register_struct(StructInfo {
                    name: sd.name.clone(),
                    pkg: self.current_pkg.clone(),
                    field_name,
                    field_types: placeholder,
                    field_defaults,
                    field_descs,
                    field_optional,
                    field_weak,
                });
            }
        }
        Ok(())
    }

    /// 第二趟：所有名字登记后，解析字段真实类型（跨模块结构体已可解析）。
    /// 只写**本包**登记的那条（绝不覆写别包同名结构体的布局）；同包重复定义且
    /// 字段不一致 → 编译报错（否则 字段名/字段类型 错位 → 字段读错内存）。
    pub(super) fn resolve_struct_fields(&mut self, program: &Program) -> Result<(), String> {
        for stmt in &program.statements {
            if let AstNode::StructDecl(sd) = stmt {
                if !sd.type_params.is_empty() {
                    continue; // 泛型模板：实例化时才解析字段
                }
                let idx = self
                    .symbol
                    .cur_pkg_struct_index(&sd.name)
                    .ok_or_else(|| format!("内部错误：结构体 {} 未在第一趟登记", sd.name))?;
                let names: Vec<String> = sd.fields.iter().map(|f| f.name.clone()).collect();
                if self.symbol.struct_def[idx as usize].field_name != names {
                    return Err(format!(
                        "结构体 {} 在包 {} 中重复定义且字段不一致",
                        sd.name,
                        self.current_pkg.as_deref().unwrap_or("(无包)")
                    ));
                }
                let field_types: Vec<QiType> = sd
                    .fields
                    .iter()
                    .map(|f| self.symbol.resolve_type(&f.type_annotation))
                    .collect();
                for (f, &ft) in sd.fields.iter().zip(field_types.iter()) {
                    if f.is_weak && matches!(ft, QiType::BoxedEnum(_)) {
                        return Err(format!(
                            "结构体 {} 的弱引用字段 `{}` 不能声明为装箱枚举（如 `选项<T>`），请直接声明为目标结构体/容器类型（如 `弱 {}: 目标类型`）",
                            sd.name, f.name, f.name
                        ));
                    }
                }
                self.symbol.struct_def[idx as usize].field_types = field_types;
            }
        }
        Ok(())
    }

    /// 第三趟：据最终字段类型建所有 LLVM struct 类型（顺序与索引一致）。
    pub(super) fn build_struct_llvm_types(&mut self) -> Result<(), String> {
        self.struct_llvm.clear();
        self.ensure_struct_llvm_types();
        Ok(())
    }

    /// 补建 结构体llvm 缺口（泛型结构体实例在函数体生成期间迟到登记，
    /// LLVM 类型在首次使用时惰性补齐）。幂等。
    pub(super) fn ensure_struct_llvm_types(&mut self) {
        for i in self.struct_llvm.len()..self.symbol.struct_def.len() {
            let field_types = self.symbol.struct_def[i].field_types.clone();
            let name = self.symbol.struct_def[i].name.clone();
            let llvm_fields: Vec<BasicTypeEnum> = field_types
                .iter()
                .map(|t| {
                    self.llvm_basic_type(*t)
                        .unwrap_or_else(|| self.ctx.i64_type().into())
                })
                .collect();
            // LLVM 类型名带包名 —— 跨包同名结构体不靠 LLVM 自动改名（.0 后缀）区分
            let type_name = match &self.symbol.struct_def[i].pkg {
                Some(p) => format!("struct.{}.{}", p, name),
                None => format!("struct.{}", name),
            };
            let st = self.ctx.opaque_struct_type(&type_name);
            st.set_body(&llvm_fields, false);
            self.struct_llvm.push(st);
        }
    }

    /// 按索引取结构体 LLVM 类型（缺则惰性补建 —— 泛型实例迟到登记的关键）。
    pub(super) fn get_struct_llvm(
        &mut self,
        idx: u32,
    ) -> Result<inkwell::types::StructType<'ctx>, String> {
        if idx as usize >= self.struct_llvm.len() {
            self.ensure_struct_llvm_types();
        }
        self.struct_llvm
            .get(idx as usize)
            .copied()
            .ok_or_else(|| format!("结构体索引 {} 越界", idx))
    }

    /// 结构体字面量 → 堆分配指针 + 逐字段 store。
    /// 泛型字面量（对<整数> { … }）先按 (模板, 实参) 单态实例化取具体索引。
    pub(super) fn emit_struct_literal(
        &mut self,
        lit: &StructLiteralExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let idx = if !lit.type_arguments.is_empty() {
            let args: Vec<QiType> = lit
                .type_arguments
                .iter()
                .map(|t| self.symbol.resolve_type(t))
                .collect();
            if args.contains(&QiType::Unknown) {
                return Err(format!(
                    "泛型结构体字面量 {} 的类型实参无法解析（未定义的类型？）",
                    lit.struct_name
                ));
            }
            self.symbol
                .instantiate_param_struct(&lit.struct_name, &args)?
        } else if let Some(idx) = self.symbol.struct_index(&lit.struct_name) {
            idx
        } else if let Some((_, crate::parser::ast::TypeNode::GenericType(g))) =
            self.symbol.lookup_type_alias(&lit.struct_name)
        {
            let args: Vec<QiType> = g
                .type_arguments
                .iter()
                .map(|t| self.symbol.resolve_type(t))
                .collect();
            self.symbol.instantiate_param_struct(&g.base_type, &args)?
        } else if self
            .symbol
            .generic_struct_templates
            .contains_key(&lit.struct_name)
        {
            return Err(format!(
                "{} 是泛型结构体，字面量需要带类型实参，例如 新建 {}<整数> {{ … }}",
                lit.struct_name, lit.struct_name
            ));
        } else {
            return Err(self.symbol.struct_resolve_error(&lit.struct_name));
        };
        let st = self.get_struct_llvm(idx)?;

        // 堆分配：size = LLVM 结构体大小（用 target-independent 常量占位不可靠，
        // 直接用 store 之前的 GEP 定位；分配大小取字段数*8 的保守上界，够放所有字段，
        // 与旧后端一致，指针可 GC 追踪）。这里用精确布局大小更稳：字段数*8。
        let field_count = self
            .symbol
            .struct_info(idx)
            .map(|s| s.field_name.len())
            .unwrap_or(0);
        let size = self
            .ctx
            .i64_type()
            .const_int((field_count as u64) * 8, false);
        // QI_ARC=1：走 RC 对象分配器（ptr-24 header + refcount=1 + 零初始化）；
        // 开启 QI_MEM_PROF=1 时走 qi_obj_alloc_typed 附带结构体中文名用于按类型内存剖析。
        let base = if self.arc_enabled() && self.mem_prof {
            let alloc = self
                .module
                .get_function("qi_obj_alloc_typed")
                .ok_or_else(|| "运行时函数未声明: qi_obj_alloc_typed".to_string())?;
            let ty_ptr = self.emit_immortal_string(&lit.struct_name, "qi.mem.ty")?;
            let cs = self
                .builder
                .build_call(alloc, &[size.into(), ty_ptr.into()], "structmem")
                .map_err(|e| e.to_string())?;
            cs.try_as_basic_value()
                .basic()
                .ok_or_else(|| "qi_obj_alloc_typed 未返回指针".to_string())?
                .into_pointer_value()
        } else {
            let alloc_name = if self.arc_enabled() {
                "qi_obj_alloc"
            } else {
                "qi_runtime_alloc"
            };
            let alloc = self
                .module
                .get_function(alloc_name)
                .ok_or_else(|| format!("运行时函数未声明: {}", alloc_name))?;
            let cs = self
                .builder
                .build_call(alloc, &[size.into()], "structmem")
                .map_err(|e| e.to_string())?;
            cs.try_as_basic_value()
                .basic()
                .ok_or_else(|| "qi_runtime_alloc 未返回指针".to_string())?
                .into_pointer_value()
        };

        // ARC：先把「字面量没覆盖到的字符串字段」置 null（qi_runtime_alloc 不清零，
        // 否则后续字段赋值的旧值 release 会读到垃圾指针）。
        if self.arc_enabled() {
            let info = self
                .symbol
                .struct_info(idx)
                .map(|s| (s.field_name.clone(), s.field_types.clone()));
            if let Some((field_name, field_types)) = info {
                let ptrt = self.ctx.ptr_type(AddressSpace::default());
                // zip 迭代：字段名/字段类型 结构上不可能越界（长度不一致只会少迭代，
                // 且第二趟已强制两者一致）
                for (fi, (nm, ft)) in field_name.iter().zip(field_types.iter()).enumerate() {
                    if *ft == QiType::String && !lit.fields.iter().any(|fv| &fv.name == nm) {
                        let fptr = self.field_ptr(base, st, fi as u32, nm)?;
                        self.builder
                            .build_store(fptr, ptrt.const_null())
                            .map_err(|e| e.to_string())?;
                    }
                }
            }
        }

        // 逐字段初始化（按字面量出现顺序，用字段名定索引）
        for fv in &lit.fields {
            let (fidx, ftype, is_weak) = self
                .symbol
                .struct_info(idx)
                .and_then(|s| {
                    let (fi, ft) = s.lookup_field(&fv.name)?;
                    let weak = s.field_weak.get(fi as usize).copied().unwrap_or(false);
                    Some((fi, ft, weak))
                })
                .ok_or_else(|| format!("结构体 {} 无字段 {}", lit.struct_name, fv.name))?;
            let (mut v, vt) = self
                .emit_with_expected(&fv.value, Some(ftype))?
                .ok_or_else(|| format!("字段 {} 初值无值", fv.name))?;
            if ftype.is_float() && !vt.is_float() {
                v = self.int_to_float_val(v)?;
            }
            // ARC：RC 值（字符串/结构体/数组）存进强字段 —— BORROWED retain /
            // OWNED 转移（字段持有一份）。弱 RC 字段包装为受活检的 WeakCell 句柄，
            // 并释放可能 OWNED 的临时初值，既打破循环引用又杜绝悬垂 UAF。
            let mut stored_v = v;
            if self.arc_enabled() && v.is_pointer_value() {
                if is_weak && super::ownership::is_rc_type(ftype) {
                    let wcreate = self.weak_runtime_fn("qi_weak_create");
                    let cell = self
                        .builder
                        .build_call(wcreate, &[v.into()], "wcell")
                        .map_err(|e| e.to_string())?
                        .try_as_basic_value()
                        .basic()
                        .ok_or_else(|| "qi_weak_create 未返回值".to_string())?;
                    self.arc_release_if_owned(v, ftype, &fv.value);
                    stored_v = cell;
                } else if !is_weak {
                    self.arc_store_rc_slot(v, &fv.value, ftype);
                }
            }
            let fptr = self.field_ptr(base, st, fidx, &fv.name)?;
            self.builder
                .build_store(fptr, stored_v)
                .map_err(|e| e.to_string())?;
        }

        // ── spread 更新 / 字段默认值：填充「未被显式提供」的字段 ──
        // 显式字段优先：拷贝/默认都跳过已提供字段（两个集合天然不相交，顺序无关）。
        let provided: std::collections::HashSet<String> =
            lit.fields.iter().map(|f| f.name.clone()).collect();

        if let Some(base_node) = &lit.spread_base {
            // 基值求值 + 类型校验：..基 必须与本结构体同类型。
            let (base_val, base_type) = self
                .emit_expr(base_node)?
                .ok_or_else(|| "展开语法 .. 的基值无值".to_string())?;
            if base_type != QiType::Struct(idx) {
                return Err(format!(
                    "展开语法 ..基 的类型必须与 {} 一致，实际是 {}",
                    lit.struct_name,
                    self.symbol.type_name(base_type)
                ));
            }
            let base_ptr = base_val.into_pointer_value();
            let (field_name, field_types, field_weak) = self
                .symbol
                .struct_info(idx)
                .map(|s| {
                    (
                        s.field_name.clone(),
                        s.field_types.clone(),
                        s.field_weak.clone(),
                    )
                })
                .ok_or_else(|| format!("结构体 {} 信息缺失", lit.struct_name))?;
            for (fi, (nm, ft)) in field_name.iter().zip(field_types.iter()).enumerate() {
                if provided.contains(nm) {
                    continue;
                }
                let is_weak = field_weak.get(fi).copied().unwrap_or(false);
                // load base.名 → （强 RC 则 retain）→ store 到新对象同名槽
                let src = self.field_ptr(base_ptr, st, fi as u32, nm)?;
                let llvmt = self
                    .llvm_basic_type(*ft)
                    .ok_or_else(|| format!("字段 {} 类型无效", nm))?;
                let v = self
                    .builder
                    .build_load(llvmt, src, nm)
                    .map_err(|e| e.to_string())?;
                // ARC 关键：从基值 load 出的强 RC 字段是 BORROWED，新对象多持一份引用
                // → 必须 retain；弱 RC 字段拷贝的是 WeakCell 句柄，需 qi_weak_retain。
                if self.arc_enabled() {
                    if is_weak && super::ownership::is_rc_type(*ft) && v.is_pointer_value() {
                        let wret = self.weak_runtime_fn("qi_weak_retain");
                        self.builder
                            .build_call(wret, &[v.into()], "")
                            .map_err(|e| e.to_string())?;
                    } else if !is_weak {
                        self.arc_retain_any(v, *ft);
                    }
                }
                let dst = self.field_ptr(base, st, fi as u32, nm)?;
                self.builder
                    .build_store(dst, v)
                    .map_err(|e| e.to_string())?;
            }
            // 基值若 OWNED（如内联 新建）拷完即释放：已 retain 的拷贝字段净额 +1 存活，
            // 被覆写/未拷贝字段随基值释放回收，收支平衡。BORROWED（变量）则 no-op。
            if self.arc_enabled() {
                self.arc_release_if_owned(base_val, base_type, base_node);
            }
        } else {
            // 无 spread：用字段默认值填「未显式提供且声明了默认值」的字段；
            // 未提供且无默认 → 保持零/空初值（沿用既有语义，不报错）。
            let (field_name, field_types, field_defaults, field_weak) = self
                .symbol
                .struct_info(idx)
                .map(|s| {
                    (
                        s.field_name.clone(),
                        s.field_types.clone(),
                        s.field_defaults.clone(),
                        s.field_weak.clone(),
                    )
                })
                .ok_or_else(|| format!("结构体 {} 信息缺失", lit.struct_name))?;
            for (fi, nm) in field_name.iter().enumerate() {
                if provided.contains(nm) {
                    continue;
                }
                let def_node = match field_defaults.get(fi).and_then(|d| d.as_ref()) {
                    Some(n) => n.clone(),
                    None => continue,
                };
                let ft = field_types[fi];
                let is_weak = field_weak.get(fi).copied().unwrap_or(false);
                let (mut v, vt) = self
                    .emit_expr(&def_node)?
                    .ok_or_else(|| format!("字段 {} 默认值无值", nm))?;
                if ft.is_float() && !vt.is_float() {
                    v = self.int_to_float_val(v)?;
                }
                let mut stored_v = v;
                if self.arc_enabled() && v.is_pointer_value() {
                    if is_weak && super::ownership::is_rc_type(ft) {
                        let wcreate = self.weak_runtime_fn("qi_weak_create");
                        let cell = self
                            .builder
                            .build_call(wcreate, &[v.into()], "wcell")
                            .map_err(|e| e.to_string())?
                            .try_as_basic_value()
                            .basic()
                            .ok_or_else(|| "qi_weak_create 未返回值".to_string())?;
                        self.arc_release_if_owned(v, ft, &def_node);
                        stored_v = cell;
                    } else if !is_weak {
                        self.arc_store_rc_slot(v, &def_node, ft);
                    }
                }
                let dst = self.field_ptr(base, st, fi as u32, nm)?;
                self.builder
                    .build_store(dst, stored_v)
                    .map_err(|e| e.to_string())?;
            }
        }

        Ok((base.into(), QiType::Struct(idx)))
    }

    /// 字段访问 x.字段 → GEP + load，返回 (值, 字段类型)。
    pub(super) fn emit_field_access(
        &mut self,
        object: &AstNode,
        field: &str,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let (base, idx) = self.eval_struct_ptr(object)?;
        let st = self.get_struct_llvm(idx)?;
        let (fidx, ftype, is_weak) = self
            .symbol
            .struct_info(idx)
            .and_then(|s| {
                let (fi, ft) = s.lookup_field(field)?;
                let weak = s.field_weak.get(fi as usize).copied().unwrap_or(false);
                Some((fi, ft, weak))
            })
            .ok_or_else(|| format!("结构体无字段 {}", field))?;
        let fptr = self.field_ptr(base, st, fidx, field)?;
        let llvmt = self
            .llvm_basic_type(ftype)
            .ok_or_else(|| format!("字段 {} 类型无效", field))?;
        let mut v = self
            .builder
            .build_load(llvmt, fptr, field)
            .map_err(|e| e.to_string())?;
        // Weak RC field read: upgrade WeakCell into an owned (+1) strong reference
        // (throws if target was already freed). Never double-retain when base is temp.
        if is_weak
            && super::ownership::is_rc_type(ftype)
            && self.arc_enabled()
            && v.is_pointer_value()
        {
            let upgraded = self.emit_weak_upgrade_checked(v.into_pointer_value())?;
            v = upgraded.into();
            if self.field_base_is_temp(object) {
                self.arc_release_any(base.into(), QiType::Struct(idx));
            }
            return Ok((v, ftype));
        }
        // ARC：基是一次性临时（`新建 点{…}.横` / `新点(i).纵` / `c.加一().值`）——
        // 谁也不持有它，不放就是每次求值漏一个本体（度量：100 轮漏 100 个）。
        // 顺序是命根子：**先 retain 字段再放基**。反过来的话基归零 → 释放函数
        // 逐字段级联回收 → 手里这个刚 load 的字段指针立刻悬垂。
        // retain 后该字段访问的结果变成 OWNED，判定侧 表达式拥有字符串 /
        // 表达式拥有对象 的 字段访问表达式 分支引用的是同一个 字段基是临时。
        if self.arc_enabled() && self.field_base_is_temp(object) {
            self.arc_retain_any(v, ftype);
            self.arc_release_any(base.into(), QiType::Struct(idx));
        }
        Ok((v, ftype))
    }

    /// 字段赋值 x.字段 = 值 → GEP + store。
    pub(super) fn emit_field_assign(
        &mut self,
        object: &AstNode,
        field: &str,
        value: &AstNode,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        if let Some(r) = self.try_append_to_field(object, field, value)? {
            return Ok(r);
        }
        let (base, idx) = self.eval_struct_ptr(object)?;
        let st = self.get_struct_llvm(idx)?;
        let (fidx, ftype, is_weak) = self
            .symbol
            .struct_info(idx)
            .and_then(|s| {
                let (fi, ft) = s.lookup_field(field)?;
                let weak = s.field_weak.get(fi as usize).copied().unwrap_or(false);
                Some((fi, ft, weak))
            })
            .ok_or_else(|| format!("结构体无字段 {}", field))?;
        let (mut v, vt) = self
            .emit_expr(value)?
            .ok_or_else(|| "字段赋值右值无值".to_string())?;
        if ftype.is_float() && !vt.is_float() {
            v = self.int_to_float_val(v)?;
        }
        let fptr = self.field_ptr(base, st, fidx, field)?;
        if is_weak
            && super::ownership::is_rc_type(ftype)
            && self.arc_enabled()
            && v.is_pointer_value()
        {
            let ptrt = self.ctx.ptr_type(AddressSpace::default());
            let old_cell = self
                .builder
                .build_load(ptrt, fptr, "old.wcell")
                .map_err(|e| e.to_string())?;
            let wcreate = self.weak_runtime_fn("qi_weak_create");
            let new_cell = self
                .builder
                .build_call(wcreate, &[v.into()], "new.wcell")
                .map_err(|e| e.to_string())?
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| "qi_weak_create 未返回值".to_string())?;
            self.builder
                .build_store(fptr, new_cell)
                .map_err(|e| e.to_string())?;
            let wrel = self.weak_runtime_fn("qi_weak_release");
            self.builder
                .build_call(wrel, &[old_cell.into()], "")
                .map_err(|e| e.to_string())?;
            self.arc_release_if_owned(v, ftype, value);
            if self.expr_owns_rc(object, QiType::Struct(idx)) {
                self.arc_release_any(base.into(), QiType::Struct(idx));
            }
            return Ok((v, ftype));
        }
        // ARC：强 RC 字段覆写 —— 先 retain 新值，再释放旧值。
        if !is_weak && self.arc_enabled() && v.is_pointer_value() {
            self.arc_store_rc_slot(v, value, ftype);
            self.arc_release_old_rc_slot(fptr, ftype)?;
        }
        self.builder
            .build_store(fptr, v)
            .map_err(|e| e.to_string())?;
        if self.arc_enabled() && self.expr_owns_rc(object, QiType::Struct(idx)) {
            self.arc_release_any(base.into(), QiType::Struct(idx));
        }
        Ok((v, ftype))
    }

    /// 求某表达式的结构体指针 + 结构体索引。表达式类型必须是结构体。
    pub(super) fn eval_struct_ptr(
        &mut self,
        object: &AstNode,
    ) -> Result<(PointerValue<'ctx>, u32), String> {
        let (v, t) = self
            .emit_expr(object)?
            .ok_or_else(|| "结构体表达式无值".to_string())?;
        let idx = t
            .struct_index()
            .ok_or_else(|| "该表达式不是结构体，无法访问字段/方法".to_string())?;
        Ok((v.into_pointer_value(), idx))
    }

    /// 计算字段的 typed GEP 指针。
    pub(super) fn field_ptr(
        &self,
        base: PointerValue<'ctx>,
        st: inkwell::types::StructType<'ctx>,
        fidx: u32,
        name: &str,
    ) -> Result<PointerValue<'ctx>, String> {
        self.builder
            .build_struct_gep(st, base, fidx, name)
            .map_err(|_| format!("字段 {} GEP 失败", name))
    }

    /// 整数值 sitofp → double（结构体字段/字面量隐式提升用）。
    fn int_to_float_val(&self, v: BasicValueEnum<'ctx>) -> Result<BasicValueEnum<'ctx>, String> {
        Ok(self
            .builder
            .build_signed_int_to_float(v.into_int_value(), self.ctx.f64_type(), "sitofp")
            .map_err(|e| e.to_string())?
            .into())
    }

    /// 便捷：不透明指针类型。
    #[allow(dead_code)]
    fn ptr_type(&self) -> inkwell::types::PointerType<'ctx> {
        self.ctx.ptr_type(AddressSpace::default())
    }
}

/// 字段默认值是否为受支持的常量字面量（整数/浮点/字符串/布尔/字符）。
/// v1 只放行字面量节点；`-5`（一元表达式）、函数调用、标识符等一律不算 —— 交由
/// 登记结构体名字 报清晰编译错误。
fn is_const_literal_default(node: &AstNode) -> bool {
    use crate::parser::ast::LiteralValue;
    matches!(
        node,
        AstNode::LiteralExpr(lit)
            if matches!(
                lit.value,
                LiteralValue::Int(_)
                    | LiteralValue::Float(_)
                    | LiteralValue::String(_)
                    | LiteralValue::Bool(_)
                    | LiteralValue::Char(_)
            )
    )
}
