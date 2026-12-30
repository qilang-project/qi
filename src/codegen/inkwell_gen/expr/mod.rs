//! 表达式降级 —— AST 表达式 → 类型化 LLVM 值。
//!
//! 每个表达式先经类型检查器定型，再据类型选对应 LLVM 指令。
//! 返回 (值, Qi类型)，让调用点无需二次猜测。

use super::type_check::infer_expr_type;
use super::types::QiType;
use super::CodegenBackend;
use crate::parser::ast::{AstNode, BinaryOperator, LiteralValue, UnaryOperator};
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum};
use inkwell::{FloatPredicate, IntPredicate};

/// qi-runtime RC buffer 识别 magic（qi_str.rs::QI_STR_MAGIC，位于 data-24 的 header 首 8 字节）。
pub(super) const QI_STR_MAGIC: u64 = 0x5149_5352_4331_0001;

mod calls;
mod error_ops;
mod llm_sugar;

/// 不朽引用计数（qi_str.rs::IMMORTAL_RC）：runtime 对 refcount >= 此值的串 retain/free 一律 no-op。
const QI_STR_IMMORTAL_RC: u64 = 1 << 61;

/// 允许 LLVM 对浮点乘加做硬件 FMA 融合（`contract` 标志，与 Clang `-ffp-contract=on` 对齐），
/// 不破坏 NaN/Inf/signed-zero 语义。
#[inline]
fn mark_fp_contract(v: inkwell::values::FloatValue<'_>) {
    use inkwell::values::AsValueRef;
    if v.as_instruction().is_some() {
        unsafe {
            inkwell::llvm_sys::core::LLVMSetFastMathFlags(
                v.as_value_ref(),
                inkwell::llvm_sys::LLVMFastMathAllowContract,
            );
        }
    }
}

impl<'ctx> CodegenBackend<'ctx> {
    /// 把字符串字面量 emit 成带 immortal header 的全局常量，返回指向 data 字段的 i8* 指针。
    ///
    /// 布局与 qi-runtime 的 BufHeader 严格一致（repr(C)，8 对齐，data 在 base-24 处有 header）：
    ///   { i64 magic, i64 refcount=IMMORTAL, i64 capacity=字节长度, [len+1 x i8] data(带 NUL 尾) }
    /// 这样任何字面量指针都可被 runtime 安全 retain/release（immortal ⇒ no-op），
    /// 为 Round C 的逃逸点 ARC 插入铺路。同一模块内相同字面量按内容去重。
    pub(super) fn emit_immortal_string(
        &mut self,
        s: &str,
        name_hint: &str,
    ) -> Result<inkwell::values::PointerValue<'ctx>, String> {
        if let Some(p) = self.str_lit_cache.get(s) {
            return Ok(*p);
        }
        let i64t = self.ctx.i64_type();
        let bytes = s.as_bytes();
        // data：字节 + NUL 尾（[len+1 x i8]）
        let data = self.ctx.const_string(bytes, true);
        let struct_ty = self.ctx.struct_type(
            &[
                i64t.into(),
                i64t.into(),
                i64t.into(),
                data.get_type().into(),
            ],
            false,
        );
        let init = self.ctx.const_struct(
            &[
                i64t.const_int(QI_STR_MAGIC, false).into(),
                i64t.const_int(QI_STR_IMMORTAL_RC, false).into(),
                i64t.const_int(bytes.len() as u64, false).into(),
                data.into(),
            ],
            false,
        );
        let g = self.module.add_global(struct_ty, None, name_hint);
        g.set_initializer(&init);
        g.set_constant(true);
        g.set_linkage(inkwell::module::Linkage::Private);
        g.set_unnamed_address(inkwell::values::UnnamedAddress::Global);
        // header 24 字节 + 8 对齐 ⇒ data 起点自然 8 对齐
        g.set_alignment(8);
        // GEP 到第 3 个字段（data）的首字节 → i8*，与现有字符串值表示一致
        let i32t = self.ctx.i32_type();
        let ptr = unsafe {
            g.as_pointer_value().const_gep(
                struct_ty,
                &[
                    i32t.const_zero(),
                    i32t.const_int(3, false),
                    i32t.const_zero(),
                ],
            )
        };
        self.str_lit_cache.insert(s.to_string(), ptr);
        Ok(ptr)
    }

    /// 生成表达式，返回其 LLVM 值与 Qi 类型。`空`（如无返回值调用）返回 None。
    pub(super) fn emit_expr(
        &mut self,
        node: &AstNode,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        // 内建构造子（有/无/成/败）—— 无期望上下文时按参数反推（规则④）。
        // 有期望的位置（返回/变量注解/形参/枚举载荷）走 生成带期望 提前定型。
        if let Some((nm, params)) = self.recognize_ctor_call(node) {
            return self.emit_ctor(&nm, &params, None).map(Some);
        }
        // 用户泛型枚举构造（盒装.满(x) / 盒装.空盒）—— 无期望时按载荷反推
        if let Some((template, variant, params)) = self.recognize_generic_enum_construct(node) {
            return self
                .emit_generic_enum_construct(&template, &variant, &params, None)
                .map(Some);
        }
        match node {
            AstNode::LiteralExpr(lit) => Ok(Some(self.emit_literal(&lit.value)?)),

            AstNode::IdentExpr(id) => {
                // 局部变量优先
                if let Some((ptr, t)) = self.var_table.get(&id.name).cloned() {
                    let llvmt = self
                        .llvm_basic_type(t)
                        .ok_or_else(|| format!("变量 {} 类型无效", id.name))?;
                    let v = self
                        .builder
                        .build_load(llvmt, ptr, &id.name)
                        .map_err(|e| e.to_string())?;
                    return Ok(Some((v, t)));
                }
                // 全局变量
                if let Some((g, t)) = self.global_vars.get(&id.name).map(|(g, t)| (*g, *t)) {
                    let llvmt = self
                        .llvm_basic_type(t)
                        .ok_or_else(|| format!("全局 {} 类型无效", id.name))?;
                    let v = self
                        .builder
                        .build_load(llvmt, g.as_pointer_value(), &id.name)
                        .map_err(|e| e.to_string())?;
                    return Ok(Some((v, t)));
                }
                // 否则可能是「函数名当值」→ 取函数指针
                if let Some(v) = self.ident_as_fn_value(&id.name)? {
                    return Ok(Some(v));
                }
                // 中文属格成员访问：`自身的姓名` / `客人的年龄` / `列表的长度` / `颜色的红`
                if let Some((rewritten, _)) =
                    self.symbol.resolve_possessive_chain(&id.name, id.span)
                {
                    return self.emit_expr(&rewritten);
                }
                Err(format!("未声明的变量: {}", id.name))
            }

            AstNode::BinaryExpr(b) => self.emit_binary(b).map(Some),

            // `x 作为 T` 显式类型转换（此前无此臂 → 落到兜底 None，
            // 报「变量 y 初值无值」——bug ④）
            AstNode::CastExpr(tc) => self.emit_type_cast(tc).map(Some),

            AstNode::UnaryExpr(u) => {
                let (v, t) = self
                    .emit_expr(&u.operand)?
                    .ok_or_else(|| "一元操作数无值".to_string())?;
                match u.operator {
                    UnaryOperator::Neg => {
                        if t.is_float() {
                            let r = self
                                .builder
                                .build_float_neg(v.into_float_value(), "fneg")
                                .map_err(|e| e.to_string())?;
                            Ok(Some((r.into(), QiType::Float)))
                        } else {
                            let r = self
                                .builder
                                .build_int_neg(v.into_int_value(), "ineg")
                                .map_err(|e| e.to_string())?;
                            Ok(Some((r.into(), QiType::Int)))
                        }
                    }
                    UnaryOperator::Not => {
                        let r = self
                            .builder
                            .build_not(v.into_int_value(), "not")
                            .map_err(|e| e.to_string())?;
                        Ok(Some((r.into(), QiType::Bool)))
                    }
                    UnaryOperator::Pos => Ok(Some((v, t))),
                }
            }

            AstNode::StringConcatExpr(sc) => {
                let (l, lhs_new) = self.emit_concat_operand(&sc.left)?;
                let (r, rhs_new) = self.emit_concat_operand(&sc.right)?;
                Ok(Some((
                    self.concat_strings_with_release(l, lhs_new, r, rhs_new)?,
                    QiType::String,
                )))
            }

            AstNode::CallExpr(call) => self.emit_fn_call(call),

            AstNode::IndirectCallExpr(ic) => {
                let (callee_val, callee_ty) = self
                    .emit_expr(&ic.callee)?
                    .ok_or_else(|| "被调用的表达式无值".to_string())?;
                let fidx = callee_ty.fn_value_index().ok_or_else(|| {
                    format!(
                        "表达式类型为 {}，不是可调用的函数值",
                        self.symbol.type_name(callee_ty)
                    )
                })?;
                let sig = self
                    .symbol
                    .fn_value_sig(fidx)
                    .cloned()
                    .ok_or_else(|| "间接调用的函数签名缺失".to_string())?;
                let res =
                    self.emit_fat_call(callee_val.into_pointer_value(), &sig, &ic.arguments)?;
                if self.arc_enabled()
                    && callee_val.is_pointer_value()
                    && self.expr_owns_rc(&ic.callee, callee_ty)
                {
                    self.arc_release_any(callee_val, callee_ty);
                }
                Ok(res)
            }

            AstNode::StructInitExpr(lit) => self.emit_struct_literal(lit).map(Some),

            AstNode::ClosureExpr(c) => self.emit_closure_expr(c).map(Some),
            AstNode::TryPropagateExpr(tp) => self.emit_try_propagate(tp).map(Some),
            AstNode::NullCoalesceExpr(nc) => self.emit_null_coalesce(nc).map(Some),

            AstNode::ChannelNewExpr(c) => self.emit_channel_create(c).map(Some),
            AstNode::ChannelSendExpr(s) => self.emit_channel_send(s).map(Some),
            AstNode::ChannelRecvExpr(r) => self.emit_channel_recv(r).map(Some),
            AstNode::SpawnExpr(g) => self.emit_goroutine_spawn(g),

            AstNode::FieldAccessExpr(fa) => {
                // 枚举构造 `颜色.红` / `形状.点`：接收者是枚举名（非变量）且字段是其变体
                if let AstNode::IdentExpr(id) = fa.object.as_ref() {
                    if !self.var_table.contains_key(&id.name)
                        && !self.global_vars.contains_key(&id.name)
                        && self.symbol.is_enum_name(&id.name)
                    {
                        if let Some(eidx) = self.symbol.enum_index(&id.name) {
                            if self
                                .symbol
                                .enum_info(eidx)
                                .and_then(|e| e.lookup_variant(&fa.field))
                                .is_some()
                            {
                                return self
                                    .emit_enum_construct(&id.name, &fa.field, &[])
                                    .map(Some);
                            }
                        }
                    }
                }
                // 数组 / 字典 / 字符串内建属性：.长度 / .字节数 / .字数 / .为空
                if matches!(fa.field.as_str(), "长度" | "字节数" | "字数" | "为空") {
                    let obj_ty = infer_expr_type(&fa.object, &self.symbol);
                    if fa.field == "长度" && obj_ty.array_elem().is_some() {
                        let (av, at) = self
                            .emit_expr(&fa.object)?
                            .ok_or_else(|| "数组表达式无值".to_string())?;
                        let res = self.emit_array_len(av.into_pointer_value())?;
                        self.arc_release_if_owned(av, at, &fa.object);
                        return Ok(Some(res));
                    }
                    if fa.field == "长度" && obj_ty.dict_key_val().is_some() {
                        let (dv, dt) = self
                            .emit_expr(&fa.object)?
                            .ok_or_else(|| "字典表达式无值".to_string())?;
                        let res = self.emit_dict_len(dv.into_pointer_value())?;
                        self.arc_release_if_owned(dv, dt, &fa.object);
                        return Ok(Some(res));
                    }
                    if obj_ty == QiType::String {
                        let (sv, st) = self
                            .emit_expr(&fa.object)?
                            .ok_or_else(|| "字符串表达式无值".to_string())?;
                        let res = self.emit_string_property(sv, &fa.field)?;
                        self.arc_release_if_owned(sv, st, &fa.object);
                        return Ok(Some(res));
                    }
                }
                self.emit_field_access(&fa.object, &fa.field).map(Some)
            }

            AstNode::ArrayLiteralExpr(arr) => self.emit_array_literal(arr).map(Some),
            AstNode::ArrayNewExpr(cre) => self.emit_array_create(cre).map(Some),
            AstNode::DictNewExpr(cre) => self.emit_dict_create(cre).map(Some),
            AstNode::IndexExpr(acc) => self.emit_array_access(acc).map(Some),
            AstNode::SliceExpr(sl) => self.emit_array_slice(sl).map(Some),
            AstNode::TupleLiteralExpr(tup) => {
                let mut vals = Vec::with_capacity(tup.elements.len());
                let mut types = Vec::with_capacity(tup.elements.len());
                for elem in &tup.elements {
                    let (v, vt) = self
                        .emit_expr(elem)?
                        .ok_or_else(|| "元组元素无值".to_string())?;
                    vals.push(v);
                    types.push(vt);
                }
                let idx = self.symbol.intern_tuple_struct(&types);
                let st = self.get_struct_llvm(idx)?;
                let size = self
                    .ctx
                    .i64_type()
                    .const_int((vals.len() as u64) * 8, false);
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
                    .build_call(alloc, &[size.into()], "tupmem")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "元组分配未返回指针".to_string())?
                    .into_pointer_value();
                for (i, ((v, vt), elem_node)) in vals
                    .into_iter()
                    .zip(types)
                    .zip(tup.elements.iter())
                    .enumerate()
                {
                    if self.arc_enabled() && v.is_pointer_value() {
                        self.arc_store_rc_slot(v, elem_node, vt);
                    }
                    let fptr = self.field_ptr(base, st, i as u32, &i.to_string())?;
                    self.builder
                        .build_store(fptr, v)
                        .map_err(|e| e.to_string())?;
                }
                Ok(Some((base.into(), QiType::Struct(idx))))
            }

            // 取地址：局部/全局变量 → 其 alloca 指针（按 字符串/ptr 语义暴露）
            AstNode::AddrOfExpr(a) => {
                if let AstNode::IdentExpr(id) = a.expression.as_ref() {
                    let ptr = if let Some((p, _)) = self.var_table.get(&id.name) {
                        *p
                    } else if let Some((g, _)) = self.global_vars.get(&id.name) {
                        g.as_pointer_value()
                    } else {
                        return Err(format!("取地址：未声明变量 {}", id.name));
                    };
                    return Ok(Some((ptr.into(), QiType::String)));
                }
                Err("取地址仅支持变量".to_string())
            }
            // 解引用：ptr → load i64（当整数用；指针演示够用）
            AstNode::DerefExpr(d) => {
                let (v, _t) = self
                    .emit_expr(&d.expression)?
                    .ok_or_else(|| "解引用操作数无值".to_string())?;
                let p = if v.is_pointer_value() {
                    v.into_pointer_value()
                } else {
                    self.builder
                        .build_int_to_ptr(
                            v.into_int_value(),
                            self.ctx.ptr_type(inkwell::AddressSpace::default()),
                            "i2p",
                        )
                        .map_err(|e| e.to_string())?
                };
                let val = self
                    .builder
                    .build_load(self.ctx.i64_type(), p, "deref")
                    .map_err(|e| e.to_string())?;
                Ok(Some((val, QiType::Int)))
            }

            AstNode::AwaitExpr(a) => self.emit_await(&a.expression).map(Some),

            AstNode::MethodCallExpr(mc) => {
                // 0a) 枚举构造 `形状.圆(3.14)`：接收者是枚举名（非变量）且方法是带载荷变体
                if let AstNode::IdentExpr(id) = mc.object.as_ref() {
                    if !self.var_table.contains_key(&id.name)
                        && !self.global_vars.contains_key(&id.name)
                        && self.symbol.is_enum_name(&id.name)
                    {
                        if let Some(eidx) = self.symbol.enum_index(&id.name) {
                            if self
                                .symbol
                                .enum_info(eidx)
                                .and_then(|e| e.lookup_variant(&mc.method_name))
                                .is_some()
                            {
                                return self
                                    .emit_enum_construct(&id.name, &mc.method_name, &mc.arguments)
                                    .map(Some);
                            }
                        }
                    }
                }
                // 0) 未来::就绪 / 未来::失败 静态方法
                if matches!(mc.object.as_ref(), AstNode::IdentExpr(id) if id.name == "未来") {
                    if let Some(v) =
                        self.emit_future_static_method(&mc.method_name, &mc.arguments)?
                    {
                        return Ok(Some(v));
                    }
                }
                // 0.5) 可增长数组：`甲.添加(x)` / `甲.弹出()`
                if let Some(v) =
                    self.try_array_method(&mc.object, &mc.method_name, &mc.arguments)?
                {
                    return Ok(v);
                }
                // 0.6) 泛型字典：`d.包含(k)` / `d.删除(k)` / `d.清空()` / `d.键()` / `d.值()` / `d.获取(k, 默认)`
                if let Some(v) = self.try_dict_method(&mc.object, &mc.method_name, &mc.arguments)? {
                    return Ok(v);
                }
                // 0.7) 原生字符串 SVO 方法：`s.包含(sub)` / `s.切分(",")` / `s.去空白()` 等
                if let Some(v) =
                    self.try_string_method(&mc.object, &mc.method_name, &mc.arguments)?
                {
                    return Ok(v);
                }
                // 1) 结构体方法（接收者是结构体，含链式）
                if let Some(v) =
                    self.emit_method_call(&mc.object, &mc.method_name, &mc.arguments)?
                {
                    return Ok(v);
                }
                // 1.5) IO.打印行/打印：接收者是模块名（非变量）时走通用打印（支持多参 + 各类型重载），
                //      避免 stdlib 单参 qi_runtime_println 收到多参报错。
                if matches!(mc.method_name.as_str(), "打印行" | "打印")
                    && matches!(mc.object.as_ref(), AstNode::IdentExpr(id)
                        if !self.var_table.contains_key(&id.name)
                            && !self.global_vars.contains_key(&id.name))
                {
                    if let Some(v) = self.emit_print_method(&mc.method_name, &mc.arguments)? {
                        return Ok(v);
                    }
                }
                // 2) 标准库分发（接收者是模块名/别名，如 IO.打印行 / 字符串::字节长度）
                if let Some(v) = self.try_stdlib_call(&mc.object, &mc.method_name, &mc.arguments)? {
                    return Ok(v);
                }
                // 3) 用户模块限定调用：别名.函数(...) —— 如 `导入 X.追踪 作为 追踪; 追踪.启用即时打印()`。
                //    接收者是裸标识符且不是局部变量/结构体 → 把 method 当用户函数解析。
                //    条件用 解析函数/内建返回类型（真实用户函数或编译器内建），
                //    **不含**「无限定标准库注册表」——否则 JSON.解析 这类
                //    「限定到错模块」的调用会被剥掉限定名落进按名跨模块查找，
                //    分发目标随 HashMap 序漂移（bug ②）。
                // 3.0) 用户包别名限定：`导入 Web.持久会话 作为 别名; 别名.函数()`。
                //      按**那个包**解析，而不是退回裸名 —— 裸名一旦跨包重名
                //      （Harness 也有 会话存储.创建持久会话）就会歧义失败。
                //      重载集 是「当前包优先」的，所以临时把解析包切过去即可。
                if let AstNode::IdentExpr(id) = mc.object.as_ref() {
                    // 只排除**局部**变量：同名全局往往是另一个包的模块级变量，
                    // 显式写出来的包别名应当胜过它（结构体方法调用已在分支 1 处理）。
                    if !self.var_table.contains_key(&id.name) {
                        // 限定名解析成「定义了这个函数的那个包」，依次试三种写法。
                        //
                        // 别名表存的是**导入路径全名**（`导入 Web.查询 作为 查`
                        // → 查 => "Web.查询"），而 函数按包 的键是包声明名（"查询"）
                        // —— 只按全名查会落空，退回裸名后又跟当前包的同名函数撞上：
                        // 在 包 Web 里 `查.查询参数(库,SQL,参数)` 会解析到 Web 自己
                        // 那个两参的 查询参数(上下文,名)，实参个数对不上，直接 LLVM
                        // 模块校验失败。所以全名之外还要试末段。
                        // `模块::函数()` 的方法名带着 `::` 前缀进来（词法层的写法差异，
                        // 不是名字的一部分）。以前只有标准库分发那条路 trim 了它，
                        // 用户包解析拿的是原样带前缀的名字 —— 于是 `包::函数()` 永远
                        // 查不到，只有 `包.函数()` 能用。两种写法在语言里是等价的。
                        let method_name = mc.method_name.trim_start_matches(':').to_string();
                        if let Some(pkg) = self.symbol.resolve_pkg_for_fn(&id.name, &method_name) {
                            let call = crate::parser::ast::FunctionCallExpression {
                                module_qualifier: None,
                                callee: method_name.clone(),
                                type_arguments: vec![],
                                arguments: mc.arguments.clone(),
                                span: mc.span,
                            };
                            self.qual_pkg = Some(pkg);
                            return self.emit_fn_call(&call);
                        }
                    }
                }
                if let AstNode::IdentExpr(id) = mc.object.as_ref() {
                    let method_name = mc.method_name.trim_start_matches(':');
                    if !self.var_table.contains_key(&id.name)
                        && !self.global_vars.contains_key(&id.name)
                        && (self.symbol.resolve_fn(method_name).is_some()
                            || self.symbol.generic_fn_templates.contains_key(method_name)
                            || super::type_check::builtin_ret_type(method_name).is_some())
                    {
                        let call = crate::parser::ast::FunctionCallExpression {
                            module_qualifier: None,
                            callee: method_name.to_string(),
                            type_arguments: vec![],
                            arguments: mc.arguments.clone(),
                            span: mc.span,
                        };
                        return self.emit_fn_call(&call);
                    }
                }
                // 4) 内建打印归一（IO 未导入时的 打印行 兜底）
                if let Some(v) = self.emit_print_method(&mc.method_name, &mc.arguments)? {
                    return Ok(v);
                }
                Err(format!("无法解析方法调用: {}", mc.method_name))
            }

            AstNode::AssignExpr(a) => {
                match a.target.as_ref() {
                    AstNode::IdentExpr(id) => {
                        // 中文属格字段赋值：`客人的年龄 = 20` → `客人.年龄 = 20`
                        if !self.var_table.contains_key(&id.name)
                            && !self.global_vars.contains_key(&id.name)
                        {
                            if let Some((AstNode::FieldAccessExpr(fa), _)) =
                                self.symbol.resolve_possessive_chain(&id.name, id.span)
                            {
                                return self
                                    .emit_field_assign(&fa.object, &fa.field, &a.value)
                                    .map(Some);
                            }
                        }
                        if let Some(r) = self.try_append_to_variable(&id.name, &a.value)? {
                            return Ok(Some(r));
                        }
                        let (mut v, vt) = self
                            .emit_expr(&a.value)?
                            .ok_or_else(|| "赋值右值无值".to_string())?;
                        // 局部变量优先，否则全局
                        let (ptr, target_t) =
                            if let Some((p, t)) = self.var_table.get(&id.name).cloned() {
                                (p, t)
                            } else if let Some((g, t)) =
                                self.global_vars.get(&id.name).map(|(g, t)| (*g, *t))
                            {
                                (g.as_pointer_value(), t)
                            } else {
                                return Err(format!("赋值给未声明变量: {}", id.name));
                            };
                        // 隐式协调：整数→浮点提升、布尔(i1)→整数(i64) 加宽等
                        v = self.coerce_to_type(v, vt, target_t)?;
                        // ARC：RC 槽（字符串/结构体/数组）覆写 —— 先 retain 新值
                        // （BORROWED 时；自赋值安全的关键顺序），再释放旧值，最后 store。
                        if self.arc_enabled()
                            && super::ownership::is_rc_type(target_t)
                            && v.is_pointer_value()
                        {
                            self.arc_store_rc_slot(v, &a.value, target_t);
                            self.arc_release_old_rc_slot(ptr, target_t)?;
                        }
                        self.builder
                            .build_store(ptr, v)
                            .map_err(|e| e.to_string())?;
                        Ok(Some((v, target_t)))
                    }
                    // 字段赋值 x.字段 = 值
                    AstNode::FieldAccessExpr(fa) => self
                        .emit_field_assign(&fa.object, &fa.field, &a.value)
                        .map(Some),
                    // 下标赋值 甲[i] = 值
                    AstNode::IndexExpr(acc) => self.emit_array_elem_assign(acc, &a.value).map(Some),
                    _ => Err("暂只支持标识符 / 字段 / 数组下标赋值".to_string()),
                }
            }

            // 匹配（match）：值表达式/语句式均走 emit_match
            AstNode::MatchExpr(m) => self.emit_match(m),

            // `如果 条件 { ... } 否则 { ... }` 值表达式
            AstNode::IfStmt(if_s) => self.emit_if_expr(if_s),

            AstNode::FormatStringExpr(fs) => self.gen_format_string(fs).map(Some),

            _ => Ok(None),
        }
    }

    /// `如果 条件 { 分支1 } 否则 { 分支2 }` 作为值表达式降级（支持 `否则如果` 链），
    /// 复用 `emit_match_arm_body` 与 `merge_match_arm_values`，保持统一的 ARC +1 OWNED 纪律。
    fn emit_if_expr(
        &mut self,
        if_s: &crate::parser::ast::IfStatement,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        let func = self
            .builder
            .get_insert_block()
            .and_then(|b| b.get_parent())
            .ok_or_else(|| "如果表达式不在函数体内".to_string())?;
        let cond = self.emit_cond(&if_s.condition)?;
        let then_bb = self.ctx.append_basic_block(func, "ifexpr.then");
        let else_bb = self.ctx.append_basic_block(func, "ifexpr.else");
        let end_bb = self.ctx.append_basic_block(func, "ifexpr.end");

        self.builder
            .build_conditional_branch(cond, then_bb, else_bb)
            .map_err(|e| e.to_string())?;

        let mut arm_vals: Vec<(
            BasicValueEnum<'ctx>,
            QiType,
            inkwell::basic_block::BasicBlock<'ctx>,
        )> = Vec::with_capacity(2);
        let mut has_empty_arm = false;

        // then 分支
        self.builder.position_at_end(then_bb);
        let then_val = self.emit_match_arm_body(&if_s.then_branch, func)?;
        if !self.cur_block_terminated() {
            let cur_bb = self.builder.get_insert_block().unwrap();
            match then_val {
                Some((v, t)) => arm_vals.push((v, t, cur_bb)),
                None => has_empty_arm = true,
            }
            self.builder
                .build_unconditional_branch(end_bb)
                .map_err(|e| e.to_string())?;
        }

        // else 分支（块或嵌套 `否则如果`）
        self.builder.position_at_end(else_bb);
        let else_val = match if_s.else_branch.as_deref() {
            Some(AstNode::BlockStmt(bs)) => self.emit_match_arm_body(&bs.statements, func)?,
            Some(AstNode::IfStmt(nested)) => self.emit_if_expr(nested)?,
            Some(other) => {
                self.emit_stmt(other, func)?;
                None
            }
            None => None,
        };
        if !self.cur_block_terminated() {
            let cur_bb = self.builder.get_insert_block().unwrap();
            match else_val {
                Some((v, t)) => arm_vals.push((v, t, cur_bb)),
                None => has_empty_arm = true,
            }
            self.builder
                .build_unconditional_branch(end_bb)
                .map_err(|e| e.to_string())?;
        }

        self.builder.position_at_end(end_bb);
        self.merge_match_arm_values(arm_vals, has_empty_arm, false, None, end_bb)
    }

    /// 声明或复用外部字符串运行时函数。
    fn declare_str_ffi(
        &self,
        name: &str,
        params: &[inkwell::types::BasicMetadataTypeEnum<'ctx>],
        ret_ptr: bool,
    ) -> inkwell::values::FunctionValue<'ctx> {
        if let Some(f) = self.module.get_function(name) {
            return f;
        }
        let ft = if ret_ptr {
            self.ctx
                .ptr_type(inkwell::AddressSpace::default())
                .fn_type(params, false)
        } else {
            self.ctx.i64_type().fn_type(params, false)
        };
        self.module.add_function(name, ft, None)
    }

    /// 字符串内建属性：`.长度` / `.字节数` / `.字数` / `.为空`。
    fn emit_string_property(
        &mut self,
        sv: BasicValueEnum<'ctx>,
        prop: &str,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let i64t = self.ctx.i64_type();
        match prop {
            "长度" | "字节数" => {
                let f = self.declare_str_ffi("qi_string_byte_length", &[ptrt.into()], false);
                let v = self
                    .builder
                    .build_call(f, &[sv.into()], "str.len")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "qi_string_byte_length 未返回值".to_string())?;
                Ok((v, QiType::Int))
            }
            "字数" => {
                let f = self.declare_str_ffi("qi_string_char_count", &[ptrt.into()], false);
                let v = self
                    .builder
                    .build_call(f, &[sv.into()], "str.chars")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "qi_string_char_count 未返回值".to_string())?;
                Ok((v, QiType::Int))
            }
            "为空" => {
                let f = self.declare_str_ffi("qi_string_byte_length", &[ptrt.into()], false);
                let len = self
                    .builder
                    .build_call(f, &[sv.into()], "str.len")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "qi_string_byte_length 未返回值".to_string())?
                    .into_int_value();
                let is_empty = self
                    .builder
                    .build_int_compare(IntPredicate::EQ, len, i64t.const_zero(), "str.empty")
                    .map_err(|e| e.to_string())?;
                Ok((is_empty.into(), QiType::Bool))
            }
            _ => Err(format!("字符串不支持属性 .{}", prop)),
        }
    }

    /// 原生字符串 SVO 方法分发（接收者类型为 `QiType::String`）。
    fn try_string_method(
        &mut self,
        object: &AstNode,
        method: &str,
        args: &[AstNode],
    ) -> Result<Option<Option<(BasicValueEnum<'ctx>, QiType)>>, String> {
        let method = method.trim_start_matches(':');
        if infer_expr_type(object, &self.symbol) != QiType::String {
            return Ok(None);
        }
        // 只拦截明确的字符串规范方法，其他情况返回 None 交后续兜底
        let is_str_method = matches!(
            method,
            "包含"
                | "开头是"
                | "结尾是"
                | "查找"
                | "字节查找"
                | "替换"
                | "去空白"
                | "转大写"
                | "转小写"
                | "取字"
                | "切分"
                | "字符数组"
                | "长度"
                | "字节数"
                | "字数"
                | "为空"
        );
        if !is_str_method {
            return Ok(None);
        }

        let (sv, st) = self
            .emit_expr(object)?
            .ok_or_else(|| "字符串接收者无值".to_string())?;
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let i64t = self.ctx.i64_type();

        let check_arity = |want: usize| -> Result<(), String> {
            if args.len() != want {
                Err(format!(
                    "字符串方法 .{} 需要 {} 个参数，实际传入 {} 个",
                    method,
                    want,
                    args.len()
                ))
            } else {
                Ok(())
            }
        };

        let result: (BasicValueEnum<'ctx>, QiType) = match method {
            "长度" | "字节数" | "字数" | "为空" => {
                check_arity(0)?;
                let res = self.emit_string_property(sv, method)?;
                self.arc_release_if_owned(sv, st, object);
                return Ok(Some(Some(res)));
            }
            "去空白" | "转大写" | "转小写" => {
                check_arity(0)?;
                let ffi = match method {
                    "去空白" => "qi_string_trim",
                    "转大写" => "qi_string_to_upper",
                    _ => "qi_string_to_lower",
                };
                let f = self.declare_str_ffi(ffi, &[ptrt.into()], true);
                let v = self
                    .builder
                    .build_call(f, &[sv.into()], "str.op")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| format!("{} 未返回值", ffi))?;
                self.arc_release_if_owned(sv, st, object);
                (v, QiType::String)
            }
            "字符数组" => {
                check_arity(0)?;
                let f = self.declare_str_ffi("qi_string_chars_array", &[ptrt.into()], true);
                let v = self
                    .builder
                    .build_call(f, &[sv.into()], "str.chars_arr")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "qi_string_chars_array 未返回值".to_string())?;
                self.arc_release_if_owned(sv, st, object);
                (v, QiType::Array(super::types::ElemType::Pointer))
            }
            "包含" | "开头是" | "结尾是" => {
                check_arity(1)?;
                let (av, at) = self
                    .emit_expr(&args[0])?
                    .ok_or_else(|| format!("字符串方法 .{} 实参无值", method))?;
                let ffi = match method {
                    "包含" => "qi_string_contains",
                    "开头是" => "qi_string_starts_with",
                    _ => "qi_string_ends_with",
                };
                let f = self.declare_str_ffi(ffi, &[ptrt.into(), ptrt.into()], false);
                let r = self
                    .builder
                    .build_call(f, &[sv.into(), av.into()], "str.pred")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| format!("{} 未返回值", ffi))?
                    .into_int_value();
                self.arc_release_if_owned(av, at, &args[0]);
                self.arc_release_if_owned(sv, st, object);
                let b = self
                    .builder
                    .build_int_compare(IntPredicate::NE, r, i64t.const_zero(), "str.bool")
                    .map_err(|e| e.to_string())?;
                (b.into(), QiType::Bool)
            }
            "查找" | "字节查找" => {
                check_arity(1)?;
                let (av, at) = self
                    .emit_expr(&args[0])?
                    .ok_or_else(|| format!("字符串方法 .{} 实参无值", method))?;
                let ffi = if method == "查找" {
                    "qi_string_char_find"
                } else {
                    "qi_string_find"
                };
                let f = self.declare_str_ffi(ffi, &[ptrt.into(), ptrt.into()], false);
                let r = self
                    .builder
                    .build_call(f, &[sv.into(), av.into()], "str.find")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| format!("{} 未返回值", ffi))?;
                self.arc_release_if_owned(av, at, &args[0]);
                self.arc_release_if_owned(sv, st, object);
                (r, QiType::Int)
            }
            "切分" => {
                check_arity(1)?;
                let (av, at) = self
                    .emit_expr(&args[0])?
                    .ok_or_else(|| "字符串方法 .切分 实参无值".to_string())?;
                let f = self.declare_str_ffi(
                    "qi_string_split_array",
                    &[ptrt.into(), ptrt.into()],
                    true,
                );
                let r = self
                    .builder
                    .build_call(f, &[sv.into(), av.into()], "str.split")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "qi_string_split_array 未返回值".to_string())?;
                self.arc_release_if_owned(av, at, &args[0]);
                self.arc_release_if_owned(sv, st, object);
                (r, QiType::Array(super::types::ElemType::Pointer))
            }
            "取字" => {
                if args.len() == 1 {
                    let (av, at) = self
                        .emit_expr(&args[0])?
                        .ok_or_else(|| "字符串方法 .取字 实参无值".to_string())?;
                    let idx_v = self.coerce_to_type(av, at, QiType::Int)?;
                    let f = self.declare_str_ffi(
                        "qi_string_char_at",
                        &[ptrt.into(), i64t.into()],
                        true,
                    );
                    let r = self
                        .builder
                        .build_call(f, &[sv.into(), idx_v.into()], "str.ch")
                        .map_err(|e| e.to_string())?
                        .try_as_basic_value()
                        .basic()
                        .ok_or_else(|| "qi_string_char_at 未返回值".to_string())?;
                    self.arc_release_if_owned(sv, st, object);
                    (r, QiType::String)
                } else if args.len() == 2 {
                    let (a0, t0) = self
                        .emit_expr(&args[0])?
                        .ok_or_else(|| "字符串方法 .取字 第1参数无值".to_string())?;
                    let (a1, t1) = self
                        .emit_expr(&args[1])?
                        .ok_or_else(|| "字符串方法 .取字 第2参数无值".to_string())?;
                    let s_v = self.coerce_to_type(a0, t0, QiType::Int)?;
                    let c_v = self.coerce_to_type(a1, t1, QiType::Int)?;
                    let f = self.declare_str_ffi(
                        "qi_string_char_substring",
                        &[ptrt.into(), i64t.into(), i64t.into()],
                        true,
                    );
                    let r = self
                        .builder
                        .build_call(f, &[sv.into(), s_v.into(), c_v.into()], "str.sub")
                        .map_err(|e| e.to_string())?
                        .try_as_basic_value()
                        .basic()
                        .ok_or_else(|| "qi_string_char_substring 未返回值".to_string())?;
                    self.arc_release_if_owned(sv, st, object);
                    (r, QiType::String)
                } else {
                    return Err(format!(
                        "字符串方法 .取字 需要 1 个参数（索引）或 2 个参数（起始索引, 字数），实际传入 {} 个",
                        args.len()
                    ));
                }
            }
            "替换" => {
                check_arity(2)?;
                let (a0, t0) = self
                    .emit_expr(&args[0])?
                    .ok_or_else(|| "字符串方法 .替换 第1参数无值".to_string())?;
                let (a1, t1) = self
                    .emit_expr(&args[1])?
                    .ok_or_else(|| "字符串方法 .替换 第2参数无值".to_string())?;
                let f = self.declare_str_ffi(
                    "qi_string_replace",
                    &[ptrt.into(), ptrt.into(), ptrt.into()],
                    true,
                );
                let r = self
                    .builder
                    .build_call(f, &[sv.into(), a0.into(), a1.into()], "str.rep")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "qi_string_replace 未返回值".to_string())?;
                self.arc_release_if_owned(a1, t1, &args[1]);
                self.arc_release_if_owned(a0, t0, &args[0]);
                self.arc_release_if_owned(sv, st, object);
                (r, QiType::String)
            }
            _ => unreachable!(),
        };

        Ok(Some(Some(result)))
    }

    /// 字面量降级。
    fn emit_literal(&mut self, v: &LiteralValue) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        Ok(match v {
            LiteralValue::Int(n) => (
                self.ctx.i64_type().const_int(*n as u64, true).into(),
                QiType::Int,
            ),
            LiteralValue::Float(f) => (self.ctx.f64_type().const_float(*f).into(), QiType::Float),
            LiteralValue::Bool(b) => (
                self.ctx.bool_type().const_int(*b as u64, false).into(),
                QiType::Bool,
            ),
            LiteralValue::Char(c) => (
                self.ctx.i64_type().const_int(*c as u64, false).into(),
                QiType::Int,
            ),
            LiteralValue::String(s) => {
                // 带 immortal header 的全局常量（可安全 retain/release），而非裸 rodata
                let p = self.emit_immortal_string(s, "qi.str")?;
                (p.into(), QiType::String)
            }
        })
    }

    /// 二元运算：据操作数类型选 int/float 指令；比较返回 i1。
    fn emit_binary(
        &mut self,
        b: &crate::parser::ast::BinaryExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        use BinaryOperator::*;

        // 字符串 + 字符串 → 拼接
        if b.operator == Add {
            let lt = infer_expr_type(&b.left, &self.symbol);
            let rt = infer_expr_type(&b.right, &self.symbol);
            if lt == QiType::String || rt == QiType::String {
                let (l, lhs_new) = self.emit_concat_operand(&b.left)?;
                let (r, rhs_new) = self.emit_concat_operand(&b.right)?;
                return Ok((
                    self.concat_strings_with_release(l, lhs_new, r, rhs_new)?,
                    QiType::String,
                ));
            }
        }

        // 逻辑与/或：**短路**。
        //
        // 曾经这里是一句 build_and / build_or —— 两侧都先求值再按位算。
        // 对纯值表达式没区别，可只要右边有副作用就露馅，而最常见的副作用
        // 恰恰是「守卫」这个惯用法：
        //
        //     变量 d: 整数 = 0;
        //     如果 (d != 0 与 (100 / d) > 5) { … }   // 除零，退出码 None
        //
        // 左边已经判定是假，右边照样求值，于是这条教科书写法直接崩。
        // `或` 同理：`如果 (缓存命中 或 去查数据库() > 0)` 每次都会查库。
        //
        // 这是差分模糊测试（tests/差分模糊.rs，种子 777024）跑出来的第一个
        // 真发现：生成的程序比参考求值器多打印了一次函数副作用。
        //
        // 改法是标准的控制流降级：左边为真/假就直接跳过右边，用 phi 收口。
        //   与：left ? eval(right) : false
        //   或：left ? true : eval(right)
        if b.operator == And || b.operator == Or {
            let is_and = b.operator == And;
            let lhs_val = self.emit_as_i1(&b.left)?;
            let curr_fn = self
                .builder
                .get_insert_block()
                .and_then(|bb| bb.get_parent())
                .ok_or_else(|| "逻辑短路：不在函数体内".to_string())?;

            let rhs_bb = self.ctx.append_basic_block(curr_fn, "短路.右");
            let merge_bb = self.ctx.append_basic_block(curr_fn, "短路.汇合");

            // 左操作数可能自己就是一串控制流（嵌套的 与/或），phi 要认的是
            // **求完左边之后所在的那个块**，不是进函数时那个。
            let lhs_end_bb = self
                .builder
                .get_insert_block()
                .ok_or_else(|| "逻辑短路：左操作数后无插入点".to_string())?;
            if is_and {
                self.builder
                    .build_conditional_branch(lhs_val, rhs_bb, merge_bb)
                    .map_err(|e| e.to_string())?;
            } else {
                self.builder
                    .build_conditional_branch(lhs_val, merge_bb, rhs_bb)
                    .map_err(|e| e.to_string())?;
            }

            self.builder.position_at_end(rhs_bb);
            let rhs_val = self.emit_as_i1(&b.right)?;
            // 同理：右操作数也可能建了块，phi 认的是它结束时所在的块
            let rhs_end_bb = self
                .builder
                .get_insert_block()
                .ok_or_else(|| "逻辑短路：右操作数后无插入点".to_string())?;
            self.builder
                .build_unconditional_branch(merge_bb)
                .map_err(|e| e.to_string())?;

            self.builder.position_at_end(merge_bb);
            let i1 = self.ctx.bool_type();
            let phi = self
                .builder
                .build_phi(i1, if is_and { "与" } else { "或" })
                .map_err(|e| e.to_string())?;
            // 短路那条边带的是定值：与 短路出 假，或 短路出 真
            let short_circuit_val = if is_and {
                i1.const_zero()
            } else {
                i1.const_all_ones()
            };
            phi.add_incoming(&[(&short_circuit_val, lhs_end_bb), (&rhs_val, rhs_end_bb)]);
            return Ok((phi.as_basic_value(), QiType::Bool));
        }

        // 位运算：& | ^ << >>（仅整数合法）
        if matches!(b.operator, BitAnd | BitOr | BitXor | Shl | Shr) {
            return self.emit_bitwise(b);
        }

        let (lv, lt) = self
            .emit_expr(&b.left)?
            .ok_or_else(|| "二元左操作数无值".to_string())?;
        let (rv, rt) = self
            .emit_expr(&b.right)?
            .ok_or_else(|| "二元右操作数无值".to_string())?;

        // 字符串比较：== / != / < / <= / > / >= → qi_runtime_string_compare(返回 <0/0/>0)
        if (lt == QiType::String || rt == QiType::String)
            && matches!(b.operator, Eq | Ne | Gt | Lt | Ge | Le)
        {
            let cmp =
                self.call_returning_i32("qi_runtime_string_compare", &[lv.into(), rv.into()])?;
            // ARC：比较已读完字节，OWNED 操作数（拼接/FFI 返回串）释放
            self.arc_release_str_if_owned(lv, lt, &b.left);
            self.arc_release_str_if_owned(rv, rt, &b.right);
            let zero = self.ctx.i32_type().const_zero();
            let pred = match b.operator {
                Eq => IntPredicate::EQ,
                Ne => IntPredicate::NE,
                Gt => IntPredicate::SGT,
                Lt => IntPredicate::SLT,
                Ge => IntPredicate::SGE,
                Le => IntPredicate::SLE,
                _ => unreachable!(),
            };
            let c = self
                .builder
                .build_int_compare(pred, cmp, zero, "strcmp")
                .map_err(|e| e.to_string())?;
            return Ok((c.into(), QiType::Bool));
        }

        // The type inference above could not tell, but a value turned out to be a string
        if lt == QiType::String || rt == QiType::String {
            if b.operator != Add {
                return Err("字符串只能用 + 拼接或比较，不能做 - * / % 运算".to_string());
            }
            let lhs_owned = self.arc_enabled() && self.expr_owns_str(&b.left);
            let rhs_owned = self.arc_enabled() && self.expr_owns_str(&b.right);
            let (l, lhs_new) = self.value_to_concat_operand(&b.left, lv, lt, lhs_owned)?;
            let (r, rhs_new) = self.value_to_concat_operand(&b.right, rv, rt, rhs_owned)?;
            return Ok((
                self.concat_strings_with_release(l, lhs_new, r, rhs_new)?,
                QiType::String,
            ));
        }

        // 指针比较：任一操作数是 指针 → 两侧统一 ptrtoint 成 i64 再整数比较。
        // 覆盖 `malloc(n) != 0`（右侧是整数字面量）、指针==指针、指针!=指针。
        // 指针不参与算术（malloc 结果只能比较/传回 C），算术运算人话报错，
        // 也避免指针值落进下面的 into_int_value panic。
        if lt == QiType::Pointer || rt == QiType::Pointer {
            if !matches!(b.operator, Eq | Ne | Gt | Lt | Ge | Le) {
                return Err(
                    "指针不支持算术运算 —— 只能做比较（== != 大于 小于 …）或传回 C 函数"
                        .to_string(),
                );
            }
            let i64t = self.ctx.i64_type();
            let li = if lv.is_pointer_value() {
                self.builder
                    .build_ptr_to_int(lv.into_pointer_value(), i64t, "p2i")
                    .map_err(|e| e.to_string())?
            } else {
                let iv = lv.into_int_value();
                if iv.get_type().get_bit_width() < 64 {
                    self.widen_int_to_i64(iv)?
                } else {
                    iv
                }
            };
            let ri = if rv.is_pointer_value() {
                self.builder
                    .build_ptr_to_int(rv.into_pointer_value(), i64t, "p2i")
                    .map_err(|e| e.to_string())?
            } else {
                let iv = rv.into_int_value();
                if iv.get_type().get_bit_width() < 64 {
                    self.widen_int_to_i64(iv)?
                } else {
                    iv
                }
            };
            let pred = match b.operator {
                Eq => IntPredicate::EQ,
                Ne => IntPredicate::NE,
                // 地址序比较按无符号（指针无正负）
                Gt => IntPredicate::UGT,
                Lt => IntPredicate::ULT,
                Ge => IntPredicate::UGE,
                Le => IntPredicate::ULE,
                _ => unreachable!(),
            };
            let c = self
                .builder
                .build_int_compare(pred, li, ri, "ptrcmp")
                .map_err(|e| e.to_string())?;
            return Ok((c.into(), QiType::Bool));
        }

        // 复合类型（结构体/装箱枚举/数组/…）不支持算术与比较 —— 人话报错，
        // 不落进 int 路径（指针值 into_int_value 会 panic）。泛型 T 实例化成
        // 这类类型时用 `>` 等比较也在此拦截。无载荷枚举是 i64 tag，放行。
        for (t, side) in [(lt, "左"), (rt, "右")] {
            let kind = match t {
                QiType::Struct(_) => Some("结构体"),
                QiType::BoxedEnum(_) => Some("带载荷枚举"),
                QiType::Array(_) => Some("数组"),
                QiType::FnValue(_) => Some("函数值"),
                QiType::Future(_) => Some("未来"),
                QiType::Channel(_) => Some("通道"),
                _ => None,
            };
            if let Some(n) = kind {
                return Err(format!(
                    "比较/算术运算不支持{}操作数（{}）。比较只对 整数/浮点数/字符串 合法；枚举请用 匹配 解构后再比较",
                    side, n
                ));
            }
        }

        let use_float = lt.is_float() || rt.is_float();

        if use_float {
            let lf = self.emit_to_float(lv, lt)?;
            let rf = self.emit_to_float(rv, rt)?;
            let v: BasicValueEnum = match b.operator {
                Add => {
                    let r = self
                        .builder
                        .build_float_add(lf, rf, "fadd")
                        .map_err(|e| e.to_string())?;
                    mark_fp_contract(r);
                    r.into()
                }
                Sub => {
                    let r = self
                        .builder
                        .build_float_sub(lf, rf, "fsub")
                        .map_err(|e| e.to_string())?;
                    mark_fp_contract(r);
                    r.into()
                }
                Mul => {
                    let r = self
                        .builder
                        .build_float_mul(lf, rf, "fmul")
                        .map_err(|e| e.to_string())?;
                    mark_fp_contract(r);
                    r.into()
                }
                Div => self
                    .builder
                    .build_float_div(lf, rf, "fdiv")
                    .map_err(|e| e.to_string())?
                    .into(),
                Mod => self
                    .builder
                    .build_float_rem(lf, rf, "frem")
                    .map_err(|e| e.to_string())?
                    .into(),
                _ => {
                    let pred = match b.operator {
                        Eq => FloatPredicate::OEQ,
                        Ne => FloatPredicate::ONE,
                        Gt => FloatPredicate::OGT,
                        Lt => FloatPredicate::OLT,
                        Ge => FloatPredicate::OGE,
                        Le => FloatPredicate::OLE,
                        _ => return Err("非法浮点比较".to_string()),
                    };
                    let c = self
                        .builder
                        .build_float_compare(pred, lf, rf, "fcmp")
                        .map_err(|e| e.to_string())?;
                    return Ok((c.into(), QiType::Bool));
                }
            };
            Ok((v, QiType::Float))
        } else {
            let mut li = lv.into_int_value();
            let mut ri = rv.into_int_value();
            // 位宽对齐：布尔是 i1，整数是 i64，混在一起 LLVM 不收。
            //
            // 「布尔(i1) 按隐式加宽规则 zext 成 i64 参与」这条规则位运算和逻辑
            // 运算都照做了（见 生成位运算 / 891 行附近），唯独算术与比较这条
            // 路径漏了，于是 `变量 n: 整数 = 1; 变量 b: 布尔 = 真; n == b` 发出
            //     icmp eq i64 %n1, i1 %b2
            // ——非法 IR。verifier 兜得住，但报的是一句没有源码定位的英文
            // 「Both operands to ICmp instruction are not of the same type!」。
            //
            // 让它可比而不是报错，是因为 qi 惯用整数当布尔（`字符串::等于(甲,乙) == 1`
            // 满仓库都是），真=1/假=0 的 zext 正是这套惯用法的语义。
            //
            // **只对 i1 开火**，别的位宽不符一律留给 verifier。整数加宽到i64 走的是
            // zext（无符号扩展）—— 对 i1 正确，对一个装着负数的 i32 就是把 -1 变成
            // 4294967295，正是这套改动想消灭的那类静默错答案。
            // 目前 i32 到不了这里（`C整数` 的返回在 extern 调用点就按声明的符号性
            // sext/zext 成 i64 了，见 外部.rs 的 c_i32ret_s / c_i32ret_u），但这条
            // 不该靠「目前到不了」维持：真漏进来时要的是 verifier 当场拦下，
            // 而不是这里替它猜一个符号性。
            let (lhs_width, rhs_width) =
                (li.get_type().get_bit_width(), ri.get_type().get_bit_width());
            if lhs_width != rhs_width && lhs_width.min(rhs_width) == 1 {
                li = self.widen_int_to_i64(li)?;
                ri = self.widen_int_to_i64(ri)?;
            }
            let v: BasicValueEnum = match b.operator {
                Add => self
                    .builder
                    .build_int_add(li, ri, "iadd")
                    .map_err(|e| e.to_string())?
                    .into(),
                Sub => self
                    .builder
                    .build_int_sub(li, ri, "isub")
                    .map_err(|e| e.to_string())?
                    .into(),
                Mul => self
                    .builder
                    .build_int_mul(li, ri, "imul")
                    .map_err(|e| e.to_string())?
                    .into(),
                // 除零抛异常、INT64_MIN / -1 回绕（见 runtime_checks.rs）
                Div => self.emit_int_division(li, ri, false)?.into(),
                Mod => self.emit_int_division(li, ri, true)?.into(),
                _ => {
                    let pred = match b.operator {
                        Eq => IntPredicate::EQ,
                        Ne => IntPredicate::NE,
                        Gt => IntPredicate::SGT,
                        Lt => IntPredicate::SLT,
                        Ge => IntPredicate::SGE,
                        Le => IntPredicate::SLE,
                        _ => return Err("非法整数比较".to_string()),
                    };
                    let c = self
                        .builder
                        .build_int_compare(pred, li, ri, "icmp")
                        .map_err(|e| e.to_string())?;
                    return Ok((c.into(), QiType::Bool));
                }
            };
            Ok((v, QiType::Int))
        }
    }

    /// 位运算 & | ^ << >>：只对整数合法（i64 按位 / 移位，>> 为算术右移）。
    /// 浮点 / 字符串操作数直接编译报错；布尔(i1) 按隐式加宽规则 zext 成 i64 参与。
    fn emit_bitwise(
        &mut self,
        b: &crate::parser::ast::BinaryExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        use BinaryOperator::*;
        let symbol = match b.operator {
            BitAnd => "&",
            BitOr => "|",
            BitXor => "^",
            Shl => "<<",
            Shr => ">>",
            _ => unreachable!(),
        };
        // 先按推断类型把浮点/字符串挡在编译期（人话报错）
        for (side, side_name) in [(&b.left, "左"), (&b.right, "右")] {
            let t = infer_expr_type(side, &self.symbol);
            match t {
                QiType::Float => {
                    return Err(format!(
                        "位运算 {} 只能用于整数，{}操作数是浮点数。请先用 浮点数转整数(...) 转换",
                        symbol, side_name
                    ));
                }
                QiType::String => {
                    return Err(format!(
                        "位运算 {} 只能用于整数，{}操作数是字符串",
                        symbol, side_name
                    ));
                }
                _ => {}
            }
        }
        let (lv, lt) = self
            .emit_expr(&b.left)?
            .ok_or_else(|| "位运算左操作数无值".to_string())?;
        let (rv, rt) = self
            .emit_expr(&b.right)?
            .ok_or_else(|| "位运算右操作数无值".to_string())?;
        // 生成后再兜一层（推断为 未知 但实际生成出浮点/指针值的情况）
        if !lv.is_int_value() || !rv.is_int_value() {
            return Err(format!("位运算 {} 只能用于整数", symbol));
        }
        let li = self.widen_int_to_i64(lv.into_int_value())?;
        let ri = self.widen_int_to_i64(rv.into_int_value())?;
        let _ = (lt, rt);
        let v: BasicValueEnum = match b.operator {
            BitAnd => self
                .builder
                .build_and(li, ri, "band")
                .map_err(|e| e.to_string())?
                .into(),
            BitOr => self
                .builder
                .build_or(li, ri, "bor")
                .map_err(|e| e.to_string())?
                .into(),
            BitXor => self
                .builder
                .build_xor(li, ri, "bxor")
                .map_err(|e| e.to_string())?
                .into(),
            Shl => self
                .builder
                .build_left_shift(li, ri, "shl")
                .map_err(|e| e.to_string())?
                .into(),
            // 算术右移（带符号，i64）
            Shr => self
                .builder
                .build_right_shift(li, ri, true, "ashr")
                .map_err(|e| e.to_string())?
                .into(),
            _ => unreachable!(),
        };
        Ok((v, QiType::Int))
    }

    /// 窄位宽整数（典型 i1 布尔）zext 到 i64；已是 i64 原样返回。
    pub(super) fn widen_int_to_i64(
        &mut self,
        iv: inkwell::values::IntValue<'ctx>,
    ) -> Result<inkwell::values::IntValue<'ctx>, String> {
        if iv.get_type().get_bit_width() < 64 {
            self.builder
                .build_int_z_extend(iv, self.ctx.i64_type(), "zext")
                .map_err(|e| e.to_string())
        } else {
            Ok(iv)
        }
    }

    /// 把任意数值值转 double（int→sitofp，float 原样）。
    fn emit_to_float(
        &mut self,
        v: BasicValueEnum<'ctx>,
        t: QiType,
    ) -> Result<inkwell::values::FloatValue<'ctx>, String> {
        if t.is_float() {
            Ok(v.into_float_value())
        } else {
            self.builder
                .build_signed_int_to_float(v.into_int_value(), self.ctx.f64_type(), "sitofp")
                .map_err(|e| e.to_string())
        }
    }

    /// 把一个值协调到目标 Qi 类型的 LLVM 表示（实参传递 / 赋值等处）。
    /// int↔float 提升；ptr(字符串/结构体/数组/函数值) ↔ i64 句柄 双向；位宽对齐。
    pub(super) fn coerce_to_type(
        &mut self,
        v: BasicValueEnum<'ctx>,
        actual: QiType,
        expected: QiType,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        let target_ptr = matches!(
            expected,
            QiType::String
                | QiType::Pointer
                | QiType::Struct(_)
                | QiType::BoxedEnum(_)
                | QiType::FnValue(_)
                | QiType::Array(_)
                | QiType::Dict(_)
                | QiType::Channel(_)
                | QiType::Future(_)
        );
        if expected.is_float() && !actual.is_float() && v.is_int_value() {
            return Ok(self.emit_to_float(v, actual)?.into());
        }
        if v.is_pointer_value() && !target_ptr && expected != QiType::Unknown {
            // ptr → i64 句柄（如通道句柄 / 传给 整数 形参）
            return Ok(self
                .builder
                .build_ptr_to_int(v.into_pointer_value(), self.ctx.i64_type(), "p2i")
                .map_err(|e| e.to_string())?
                .into());
        }
        if v.is_int_value() && target_ptr {
            // i64 句柄 → ptr（如整数句柄传给 字符串/结构体 形参）
            return Ok(self
                .builder
                .build_int_to_ptr(
                    v.into_int_value(),
                    self.ctx.ptr_type(inkwell::AddressSpace::default()),
                    "i2p",
                )
                .map_err(|e| e.to_string())?
                .into());
        }
        // 布尔(i1) → 整数(i64) 隐式加宽：比较/逻辑结果当整数用（真=1 假=0）。
        // 覆盖 实参 / 变量初值与赋值 / 数组元素 等一切「期待整数拿到 i1」处。
        if v.is_int_value() && expected == QiType::Int {
            let iv = v.into_int_value();
            if iv.get_type().get_bit_width() < 64 {
                return Ok(self.widen_int_to_i64(iv)?.into());
            }
        }
        Ok(v)
    }

    /// 生成表达式并保证结果是 i8*（字符串）；数值先转字符串。
    pub(super) fn emit_as_string(
        &mut self,
        node: &AstNode,
    ) -> Result<inkwell::values::PointerValue<'ctx>, String> {
        Ok(self.emit_concat_operand(node)?.0)
    }

    /// 拼接场景专用：生成字符串操作数，并返回它是否是「本次新建、绝不逃逸的临时值」。
    ///
    /// 新建 = true 仅当结构上 100% 确定该指针是本表达式刚 alloc 出来、
    /// 且只会作为上层拼接的输入被消费一次（拼接读完字节即可安全释放）：
    ///   - 数值 → int_to_string / float_to_string 的产物
    ///   - 字符串拼接表达式 / 字符串 `+` 表达式的产物（拼接链中间结果）
    ///
    /// 其余（字面量、变量/字段/函数调用返回的字符串）一律 false —— 可能是活变量、
    /// 可能逃逸（存进结构体 / session / 全局）、可能被后续再引用，绝不能释放。
    /// 保守铁律：拿不准就 false（宁泄漏不 over-release）。
    pub(super) fn emit_concat_operand(
        &mut self,
        node: &AstNode,
    ) -> Result<(inkwell::values::PointerValue<'ctx>, bool), String> {
        // 先据 AST 结构判断「若结果是字符串，是否为新建临时」。
        // QI_ARC=1：改用统一所有权判定（OWNED = 拼接后可释放），覆盖 FFI 返回串 /
        // 用户函数返回串等更多回收点；关闭时保留旧启发式，行为不变。
        let struct_newly_created = if self.arc_enabled() {
            self.expr_owns_str(node)
        } else {
            is_fresh_string_expr(node)
        };
        let (v, t) = self
            .emit_expr(node)?
            .ok_or_else(|| "字符串拼接操作数无值".to_string())?;
        self.value_to_concat_operand(node, v, t, struct_newly_created)
    }

    /// Second half of `emit_concat_operand`: the value is already emitted.
    fn value_to_concat_operand(
        &mut self,
        node: &AstNode,
        v: BasicValueEnum<'ctx>,
        t: QiType,
        struct_newly_created: bool,
    ) -> Result<(inkwell::values::PointerValue<'ctx>, bool), String> {
        let is_char = self.is_char_expr(node);
        match t {
            QiType::String => Ok((v.into_pointer_value(), struct_newly_created)),
            // 字符拼进字符串是那个字符，不是码点数字（见 char_display.rs）
            QiType::Int | QiType::Unknown if is_char && v.is_int_value() => {
                Ok((self.char_to_string(v.into_int_value())?, true))
            }
            QiType::Bool => Ok((self.bool_to_string(v.into_int_value())?, false)),
            QiType::Int | QiType::Unknown => {
                let iv = v.into_int_value();
                // 未知先扩展到 i64
                let iv = if iv.get_type().get_bit_width() != 64 {
                    self.builder
                        .build_int_z_extend(iv, self.ctx.i64_type(), "zext")
                        .map_err(|e| e.to_string())?
                } else {
                    iv
                };
                // int_to_string 产物永远是新建临时
                Ok((
                    self.call_returning_ptr("qi_runtime_int_to_string", &[iv.into()])?,
                    true,
                ))
            }
            QiType::Float => Ok((
                self.call_returning_ptr(
                    "qi_runtime_float_to_string",
                    &[v.into_float_value().into()],
                )?,
                true,
            )),
            _ => Ok((
                self.emit_as_string_legacy(node, v, t)?,
                struct_newly_created,
            )),
        }
    }

    /// 旧路径的错误分支（结构体/函数值/数组/未来/空 → 报错），供 生成拼接操作数 复用。
    pub(super) fn emit_as_string_legacy(
        &mut self,
        _node: &AstNode,
        v: BasicValueEnum<'ctx>,
        t: QiType,
    ) -> Result<inkwell::values::PointerValue<'ctx>, String> {
        match t {
            QiType::String => Ok(v.into_pointer_value()),
            QiType::Struct(_) => Err("结构体不能直接拼接为字符串".to_string()),
            QiType::FnValue(_) => Err("函数值不能拼接为字符串".to_string()),
            QiType::Array(_) => Err("数组不能直接拼接为字符串".to_string()),
            QiType::Dict(_) => Err("字典不能直接拼接为字符串".to_string()),
            QiType::Channel(_) => Err("通道不能拼接为字符串".to_string()),
            QiType::Future(_) => Err("未来不能直接拼接为字符串（先 等待）".to_string()),
            QiType::Enum(_) | QiType::BoxedEnum(_) => {
                Err("枚举不能直接拼接为字符串（用 匹配 解构）".to_string())
            }
            QiType::Void => Err("空值不能拼接".to_string()),
            QiType::Pointer => Err("C 指针不能直接拼接为字符串（先 作为 整数）".to_string()),
            // 数值类型在 生成拼接操作数 里已转字符串处理，不会走到这里
            QiType::Int | QiType::Bool | QiType::Float | QiType::Unknown => {
                Err("数值应先经 生成拼接操作数 转字符串".to_string())
            }
        }
    }

    /// 生成表达式并保证结果是 i1。
    fn emit_as_i1(&mut self, node: &AstNode) -> Result<inkwell::values::IntValue<'ctx>, String> {
        let (v, _t) = self
            .emit_expr(node)?
            .ok_or_else(|| "布尔操作数无值".to_string())?;
        let iv = v.into_int_value();
        if iv.get_type().get_bit_width() == 1 {
            Ok(iv)
        } else {
            // 非零即真
            self.builder
                .build_int_compare(IntPredicate::NE, iv, iv.get_type().const_zero(), "tobool")
                .map_err(|e| e.to_string())
        }
    }

    /// 调 qi_runtime_string_concat 拼两串。
    fn concat_strings(
        &mut self,
        l: inkwell::values::PointerValue<'ctx>,
        r: inkwell::values::PointerValue<'ctx>,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        self.concat_strings_with_release(l, false, r, false)
    }

    /// 拼两串，并在 concat 读完字节后释放新建的临时操作数。
    ///
    /// 安全前提（调用点必须保证）：`l新建`/`r新建` 仅当该指针是本次刚 alloc、
    /// 只作为这次拼接输入、绝不逃逸也绝不被再引用的临时值时才为 true。
    /// concat 内部先把两侧字节完整拷进新 buffer 再返回，所以返回后释放操作数安全。
    pub(super) fn concat_strings_with_release(
        &mut self,
        l: inkwell::values::PointerValue<'ctx>,
        lhs_created: bool,
        r: inkwell::values::PointerValue<'ctx>,
        rhs_created: bool,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        let p = self.call_returning_ptr("qi_runtime_string_concat", &[l.into(), r.into()])?;
        // concat 已完成，操作数字节不再需要 —— 释放本次新建的临时值。
        if lhs_created {
            self.release_temp_str(l);
        }
        if rhs_created {
            self.release_temp_str(r);
        }
        Ok(p.into())
    }

    /// 对一个「确定新建且已消费完毕」的临时字符串发 qi_string_free。
    fn release_temp_str(&mut self, ptr: inkwell::values::PointerValue<'ctx>) {
        if let Some(f) = self.module.get_function("qi_string_free") {
            let _ = self.builder.build_call(f, &[ptr.into()], "");
        }
    }

    /// 调用一个返回 ptr 的运行时函数。
    pub(super) fn call_returning_ptr(
        &mut self,
        rtname: &str,
        args: &[BasicMetadataValueEnum<'ctx>],
    ) -> Result<inkwell::values::PointerValue<'ctx>, String> {
        let f = self
            .module
            .get_function(rtname)
            .ok_or_else(|| format!("运行时函数未声明: {}", rtname))?;
        let cs = self
            .builder
            .build_call(f, args, "call")
            .map_err(|e| e.to_string())?;
        cs.try_as_basic_value()
            .basic()
            .map(|v| v.into_pointer_value())
            .ok_or_else(|| format!("{} 未返回值", rtname))
    }

    /// 调用一个返回 i32 的运行时函数（如 qi_runtime_string_compare），返回 IntValue。
    fn call_returning_i32(
        &mut self,
        rtname: &str,
        args: &[BasicMetadataValueEnum<'ctx>],
    ) -> Result<inkwell::values::IntValue<'ctx>, String> {
        let f = self
            .module
            .get_function(rtname)
            .ok_or_else(|| format!("运行时函数未声明: {}", rtname))?;
        let cs = self
            .builder
            .build_call(f, args, "call")
            .map_err(|e| e.to_string())?;
        cs.try_as_basic_value()
            .basic()
            .map(|v| v.into_int_value())
            .ok_or_else(|| format!("{} 未返回值", rtname))
    }
}

/// 该表达式若结果为字符串，是否是「本次新建、绝不逃逸、只被消费一次」的临时值？
///
/// 保守：只认拼接产物（字符串拼接表达式 / 字符串 `+`）。这类中间结果必然是
/// qi_runtime_string_concat 刚 alloc 的堆串，且在 AST 里只作为上层拼接的输入出现，
/// 消费完即死，释放绝对安全。
///
/// 其它一律 false（宁泄漏不 over-release）：
///   - 字面量：immortal header 全局常量，free 是 no-op，但也没必要发
///   - 标识符/字段访问：活变量或可能逃逸的值
///   - 函数调用返回：所有权语义不明（可能被缓存 / 存进结构体 / 是借引用）
///
/// 数值 → int/float_to_string 的新建性不在这里判（在 生成拼接操作数 里直接标 true，
/// 因为那两个函数的产物一定是新建临时）。
pub(super) fn is_fresh_string_expr(node: &AstNode) -> bool {
    match node {
        AstNode::StringConcatExpr(_) => true,
        AstNode::BinaryExpr(b) => b.operator == crate::parser::ast::BinaryOperator::Add,
        // 格式字符串：含插值 → qi_string_format_parts 的新串；纯文本 → 字面量（immortal）
        AstNode::FormatStringExpr(fs) => fs
            .parts
            .iter()
            .any(|p| matches!(p, crate::parser::ast::FormatStringPart::Expr { .. })),
        _ => false,
    }
}
