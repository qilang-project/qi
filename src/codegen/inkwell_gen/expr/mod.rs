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
const QI_STR_MAGIC: u64 = 0x5149_5352_4331_0001;

mod calls;
mod error_ops;
mod llm_sugar;

/// 不朽引用计数（qi_str.rs::IMMORTAL_RC）：runtime 对 refcount >= 此值的串 retain/free 一律 no-op。
const QI_STR_IMMORTAL_RC: u64 = 1 << 61;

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
        if let Some(p) = self.字符串字面量缓存.get(s) {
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
        self.字符串字面量缓存.insert(s.to_string(), ptr);
        Ok(ptr)
    }

    /// 生成表达式，返回其 LLVM 值与 Qi 类型。`空`（如无返回值调用）返回 None。
    pub(super) fn emit_expr(
        &mut self,
        node: &AstNode,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        // 内建构造子（有/无/成/败）—— 无期望上下文时按参数反推（规则④）。
        // 有期望的位置（返回/变量注解/形参/枚举载荷）走 生成带期望 提前定型。
        if let Some((名, 参数)) = self.recognize_ctor_call(node) {
            return self.emit_ctor(&名, &参数, None).map(Some);
        }
        // 用户泛型枚举构造（盒装.满(x) / 盒装.空盒）—— 无期望时按载荷反推
        if let Some((模板, 变体, 参数)) = self.recognize_generic_enum_construct(node) {
            return self
                .emit_generic_enum_construct(&模板, &变体, &参数, None)
                .map(Some);
        }
        match node {
            AstNode::字面量表达式(lit) => Ok(Some(self.emit_literal(&lit.value)?)),

            AstNode::标识符表达式(id) => {
                // 局部变量优先
                if let Some((ptr, t)) = self.变量表.get(&id.name).cloned() {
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
                if let Some((g, t)) = self.全局变量表.get(&id.name).map(|(g, t)| (*g, *t)) {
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
                Err(format!("未声明的变量: {}", id.name))
            }

            AstNode::二元操作表达式(b) => self.emit_binary(b).map(Some),

            // `x 作为 T` 显式类型转换（此前无此臂 → 落到兜底 None，
            // 报「变量 y 初值无值」——bug ④）
            AstNode::类型转换表达式(tc) => self.emit_type_cast(tc).map(Some),

            AstNode::一元操作表达式(u) => {
                let (v, t) = self
                    .emit_expr(&u.operand)?
                    .ok_or_else(|| "一元操作数无值".to_string())?;
                match u.operator {
                    UnaryOperator::负 => {
                        if t.is_float() {
                            let r = self
                                .builder
                                .build_float_neg(v.into_float_value(), "fneg")
                                .map_err(|e| e.to_string())?;
                            Ok(Some((r.into(), QiType::浮点数)))
                        } else {
                            let r = self
                                .builder
                                .build_int_neg(v.into_int_value(), "ineg")
                                .map_err(|e| e.to_string())?;
                            Ok(Some((r.into(), QiType::整数)))
                        }
                    }
                    UnaryOperator::非 => {
                        let r = self
                            .builder
                            .build_not(v.into_int_value(), "not")
                            .map_err(|e| e.to_string())?;
                        Ok(Some((r.into(), QiType::布尔)))
                    }
                    UnaryOperator::正 => Ok(Some((v, t))),
                }
            }

            AstNode::字符串连接表达式(sc) => {
                let (l, l新) = self.emit_concat_operand(&sc.left)?;
                let (r, r新) = self.emit_concat_operand(&sc.right)?;
                Ok(Some((
                    self.concat_strings_with_release(l, l新, r, r新)?,
                    QiType::字符串,
                )))
            }

            AstNode::函数调用表达式(call) => self.emit_fn_call(call),

            AstNode::间接调用表达式(ic) => {
                let (callee_val, callee_ty) = self
                    .emit_expr(&ic.callee)?
                    .ok_or_else(|| "被调用的表达式无值".to_string())?;
                let fidx = callee_ty.fn_value_index().ok_or_else(|| {
                    format!(
                        "表达式类型为 {}，不是可调用的函数值",
                        self.符号.type_name(callee_ty)
                    )
                })?;
                let sig = self
                    .符号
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

            AstNode::结构体实例化表达式(lit) => self.emit_struct_literal(lit).map(Some),

            AstNode::闭包表达式(c) => self.emit_closure_expr(c).map(Some),
            AstNode::尝试传播表达式(tp) => self.emit_try_propagate(tp).map(Some),
            AstNode::空合并表达式(nc) => self.emit_null_coalesce(nc).map(Some),

            AstNode::通道创建表达式(c) => self.emit_channel_create(c).map(Some),
            AstNode::通道发送表达式(s) => self.emit_channel_send(s).map(Some),
            AstNode::通道接收表达式(r) => self.emit_channel_recv(r).map(Some),
            AstNode::协程启动表达式(g) => self.emit_goroutine_spawn(g),

            AstNode::字段访问表达式(fa) => {
                // 枚举构造 `颜色.红` / `形状.点`：接收者是枚举名（非变量）且字段是其变体
                if let AstNode::标识符表达式(id) = fa.object.as_ref() {
                    if !self.变量表.contains_key(&id.name)
                        && !self.全局变量表.contains_key(&id.name)
                        && self.符号.is_enum_name(&id.name)
                    {
                        if let Some(eidx) = self.符号.enum_index(&id.name) {
                            if self
                                .符号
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
                // 数组 / 字典 .长度 属性
                if fa.field == "长度" {
                    let obj_ty = infer_expr_type(&fa.object, &self.符号);
                    if obj_ty.array_elem().is_some() {
                        let (av, at) = self
                            .emit_expr(&fa.object)?
                            .ok_or_else(|| "数组表达式无值".to_string())?;
                        let res = self.emit_array_len(av.into_pointer_value())?;
                        self.arc_release_if_owned(av, at, &fa.object);
                        return Ok(Some(res));
                    }
                    if obj_ty.dict_key_val().is_some() {
                        let (dv, dt) = self
                            .emit_expr(&fa.object)?
                            .ok_or_else(|| "字典表达式无值".to_string())?;
                        let res = self.emit_dict_len(dv.into_pointer_value())?;
                        self.arc_release_if_owned(dv, dt, &fa.object);
                        return Ok(Some(res));
                    }
                }
                self.emit_field_access(&fa.object, &fa.field).map(Some)
            }

            AstNode::数组字面量表达式(arr) => self.emit_array_literal(arr).map(Some),
            AstNode::数组创建表达式(cre) => self.emit_array_create(cre).map(Some),
            AstNode::字典创建表达式(cre) => self.emit_dict_create(cre).map(Some),
            AstNode::数组访问表达式(acc) => self.emit_array_access(acc).map(Some),
            AstNode::数组切片表达式(sl) => self.emit_array_slice(sl).map(Some),
            AstNode::元组字面量表达式(tup) => {
                let mut vals = Vec::with_capacity(tup.elements.len());
                let mut types = Vec::with_capacity(tup.elements.len());
                for elem in &tup.elements {
                    let (v, vt) = self
                        .emit_expr(elem)?
                        .ok_or_else(|| "元组元素无值".to_string())?;
                    vals.push(v);
                    types.push(vt);
                }
                let idx = self.符号.intern_tuple_struct(&types);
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
                    .zip(types.into_iter())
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
                Ok(Some((base.into(), QiType::结构体(idx))))
            }

            // 取地址：局部/全局变量 → 其 alloca 指针（按 字符串/ptr 语义暴露）
            AstNode::取地址表达式(a) => {
                if let AstNode::标识符表达式(id) = a.expression.as_ref() {
                    let ptr = if let Some((p, _)) = self.变量表.get(&id.name) {
                        *p
                    } else if let Some((g, _)) = self.全局变量表.get(&id.name) {
                        g.as_pointer_value()
                    } else {
                        return Err(format!("取地址：未声明变量 {}", id.name));
                    };
                    return Ok(Some((ptr.into(), QiType::字符串)));
                }
                Err("取地址仅支持变量".to_string())
            }
            // 解引用：ptr → load i64（当整数用；指针演示够用）
            AstNode::解引用表达式(d) => {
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
                Ok(Some((val, QiType::整数)))
            }

            AstNode::等待表达式(a) => self.emit_await(&a.expression).map(Some),

            AstNode::方法调用表达式(mc) => {
                // 0a) 枚举构造 `形状.圆(3.14)`：接收者是枚举名（非变量）且方法是带载荷变体
                if let AstNode::标识符表达式(id) = mc.object.as_ref() {
                    if !self.变量表.contains_key(&id.name)
                        && !self.全局变量表.contains_key(&id.name)
                        && self.符号.is_enum_name(&id.name)
                    {
                        if let Some(eidx) = self.符号.enum_index(&id.name) {
                            if self
                                .符号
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
                if matches!(mc.object.as_ref(), AstNode::标识符表达式(id) if id.name == "未来")
                {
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
                // 1) 结构体方法（接收者是结构体，含链式）
                if let Some(v) =
                    self.emit_method_call(&mc.object, &mc.method_name, &mc.arguments)?
                {
                    return Ok(v);
                }
                // 1.5) IO.打印行/打印：接收者是模块名（非变量）时走通用打印（支持多参 + 各类型重载），
                //      避免 stdlib 单参 qi_runtime_println 收到多参报错。
                if matches!(mc.method_name.as_str(), "打印行" | "打印")
                    && matches!(mc.object.as_ref(), AstNode::标识符表达式(id)
                        if !self.变量表.contains_key(&id.name)
                            && !self.全局变量表.contains_key(&id.name))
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
                if let AstNode::标识符表达式(id) = mc.object.as_ref() {
                    // 只排除**局部**变量：同名全局往往是另一个包的模块级变量，
                    // 显式写出来的包别名应当胜过它（结构体方法调用已在分支 1 处理）。
                    if !self.变量表.contains_key(&id.name) {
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
                        let 方法名 = mc.method_name.trim_start_matches(':').to_string();
                        let 有此函数 = |包: &str| {
                            self.符号
                                .函数按包
                                .contains_key(&(包.to_string(), 方法名.clone()))
                        };
                        let 别名指向 = self.包别名.get(&id.name).cloned();
                        let 包名 = 别名指向
                            .clone()
                            .filter(|包| 有此函数(包))
                            .or_else(|| {
                                // 全名不匹配 → 试末段（Web.查询 → 查询）
                                别名指向
                                    .as_deref()
                                    .and_then(|全名| 全名.rsplit('.').next())
                                    .filter(|末段| 有此函数(末段))
                                    .map(|末段| 末段.to_string())
                            })
                            .or_else(|| {
                                // `导入 界面;` 这种同项目模块不进别名表，限定名就是包名
                                有此函数(&id.name).then(|| id.name.clone())
                            });
                        if let Some(包) = 包名 {
                            let call = crate::parser::ast::FunctionCallExpression {
                                module_qualifier: None,
                                callee: 方法名.clone(),
                                type_arguments: vec![],
                                arguments: mc.arguments.clone(),
                                span: mc.span.clone(),
                            };
                            self.限定包 = Some(包);
                            return self.emit_fn_call(&call);
                        }
                    }
                }
                if let AstNode::标识符表达式(id) = mc.object.as_ref() {
                    let 方法名 = mc.method_name.trim_start_matches(':');
                    if !self.变量表.contains_key(&id.name)
                        && !self.全局变量表.contains_key(&id.name)
                        && (self.符号.resolve_fn(方法名).is_some()
                            || super::type_check::builtin_ret_type(方法名).is_some())
                    {
                        let call = crate::parser::ast::FunctionCallExpression {
                            module_qualifier: None,
                            callee: 方法名.to_string(),
                            type_arguments: vec![],
                            arguments: mc.arguments.clone(),
                            span: mc.span.clone(),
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

            AstNode::赋值表达式(a) => {
                match a.target.as_ref() {
                    AstNode::标识符表达式(id) => {
                        let (mut v, vt) = self
                            .emit_expr(&a.value)?
                            .ok_or_else(|| "赋值右值无值".to_string())?;
                        // 局部变量优先，否则全局
                        let (ptr, target_t) =
                            if let Some((p, t)) = self.变量表.get(&id.name).cloned() {
                                (p, t)
                            } else if let Some((g, t)) =
                                self.全局变量表.get(&id.name).map(|(g, t)| (*g, *t))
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
                    AstNode::字段访问表达式(fa) => self
                        .emit_field_assign(&fa.object, &fa.field, &a.value)
                        .map(Some),
                    // 下标赋值 甲[i] = 值
                    AstNode::数组访问表达式(acc) => {
                        self.emit_array_elem_assign(acc, &a.value).map(Some)
                    }
                    _ => Err("暂只支持标识符 / 字段 / 数组下标赋值".to_string()),
                }
            }

            // 匹配（match）：语句语义的 if-else 链降级（见 匹配.rs），不产生值
            AstNode::匹配表达式(m) => self.emit_match(m),

            AstNode::格式字符串表达式(fs) => self.gen_format_string(fs).map(Some),

            _ => Ok(None),
        }
    }

    /// 字面量降级。
    fn emit_literal(&mut self, v: &LiteralValue) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        Ok(match v {
            LiteralValue::整数(n) => (
                self.ctx.i64_type().const_int(*n as u64, true).into(),
                QiType::整数,
            ),
            LiteralValue::浮点数(f) => {
                (self.ctx.f64_type().const_float(*f).into(), QiType::浮点数)
            }
            LiteralValue::布尔(b) => (
                self.ctx.bool_type().const_int(*b as u64, false).into(),
                QiType::布尔,
            ),
            LiteralValue::字符(c) => (
                self.ctx.i64_type().const_int(*c as u64, false).into(),
                QiType::整数,
            ),
            LiteralValue::字符串(s) => {
                // 带 immortal header 的全局常量（可安全 retain/release），而非裸 rodata
                let p = self.emit_immortal_string(s, "qi.str")?;
                (p.into(), QiType::字符串)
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
        if b.operator == 加 {
            let lt = infer_expr_type(&b.left, &self.符号);
            let rt = infer_expr_type(&b.right, &self.符号);
            if lt == QiType::字符串 || rt == QiType::字符串 {
                let (l, l新) = self.emit_concat_operand(&b.left)?;
                let (r, r新) = self.emit_concat_operand(&b.right)?;
                return Ok((
                    self.concat_strings_with_release(l, l新, r, r新)?,
                    QiType::字符串,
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
        if b.operator == 与 || b.operator == 或 {
            let 是与 = b.operator == 与;
            let 左值 = self.emit_as_i1(&b.left)?;
            let 当前函数 = self
                .builder
                .get_insert_block()
                .and_then(|bb| bb.get_parent())
                .ok_or_else(|| "逻辑短路：不在函数体内".to_string())?;

            let 右块 = self.ctx.append_basic_block(当前函数, "短路.右");
            let 汇合块 = self.ctx.append_basic_block(当前函数, "短路.汇合");

            // 左操作数可能自己就是一串控制流（嵌套的 与/或），phi 要认的是
            // **求完左边之后所在的那个块**，不是进函数时那个。
            let 左结束块 = self
                .builder
                .get_insert_block()
                .ok_or_else(|| "逻辑短路：左操作数后无插入点".to_string())?;
            if 是与 {
                self.builder
                    .build_conditional_branch(左值, 右块, 汇合块)
                    .map_err(|e| e.to_string())?;
            } else {
                self.builder
                    .build_conditional_branch(左值, 汇合块, 右块)
                    .map_err(|e| e.to_string())?;
            }

            self.builder.position_at_end(右块);
            let 右值 = self.emit_as_i1(&b.right)?;
            // 同理：右操作数也可能建了块，phi 认的是它结束时所在的块
            let 右结束块 = self
                .builder
                .get_insert_block()
                .ok_or_else(|| "逻辑短路：右操作数后无插入点".to_string())?;
            self.builder
                .build_unconditional_branch(汇合块)
                .map_err(|e| e.to_string())?;

            self.builder.position_at_end(汇合块);
            let i1 = self.ctx.bool_type();
            let phi = self
                .builder
                .build_phi(i1, if 是与 { "与" } else { "或" })
                .map_err(|e| e.to_string())?;
            // 短路那条边带的是定值：与 短路出 假，或 短路出 真
            let 短路值 = if 是与 {
                i1.const_zero()
            } else {
                i1.const_all_ones()
            };
            phi.add_incoming(&[(&短路值, 左结束块), (&右值, 右结束块)]);
            return Ok((phi.as_basic_value(), QiType::布尔));
        }

        // 位运算：& | ^ << >>（仅整数合法）
        if matches!(b.operator, 位与 | 位或 | 位异或 | 左移 | 右移) {
            return self.emit_bitwise(b);
        }

        let (lv, lt) = self
            .emit_expr(&b.left)?
            .ok_or_else(|| "二元左操作数无值".to_string())?;
        let (rv, rt) = self
            .emit_expr(&b.right)?
            .ok_or_else(|| "二元右操作数无值".to_string())?;

        // 字符串比较：== / != / < / <= / > / >= → qi_runtime_string_compare(返回 <0/0/>0)
        if (lt == QiType::字符串 || rt == QiType::字符串)
            && matches!(
                b.operator,
                等于 | 不等于 | 大于 | 小于 | 大于等于 | 小于等于
            )
        {
            let cmp =
                self.call_returning_i32("qi_runtime_string_compare", &[lv.into(), rv.into()])?;
            // ARC：比较已读完字节，OWNED 操作数（拼接/FFI 返回串）释放
            self.arc_release_str_if_owned(lv, lt, &b.left);
            self.arc_release_str_if_owned(rv, rt, &b.right);
            let zero = self.ctx.i32_type().const_zero();
            let pred = match b.operator {
                等于 => IntPredicate::EQ,
                不等于 => IntPredicate::NE,
                大于 => IntPredicate::SGT,
                小于 => IntPredicate::SLT,
                大于等于 => IntPredicate::SGE,
                小于等于 => IntPredicate::SLE,
                _ => unreachable!(),
            };
            let c = self
                .builder
                .build_int_compare(pred, cmp, zero, "strcmp")
                .map_err(|e| e.to_string())?;
            return Ok((c.into(), QiType::布尔));
        }

        // 指针比较：任一操作数是 指针 → 两侧统一 ptrtoint 成 i64 再整数比较。
        // 覆盖 `malloc(n) != 0`（右侧是整数字面量）、指针==指针、指针!=指针。
        // 指针不参与算术（malloc 结果只能比较/传回 C），算术运算人话报错，
        // 也避免指针值落进下面的 into_int_value panic。
        if lt == QiType::指针 || rt == QiType::指针 {
            if !matches!(
                b.operator,
                等于 | 不等于 | 大于 | 小于 | 大于等于 | 小于等于
            ) {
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
                等于 => IntPredicate::EQ,
                不等于 => IntPredicate::NE,
                // 地址序比较按无符号（指针无正负）
                大于 => IntPredicate::UGT,
                小于 => IntPredicate::ULT,
                大于等于 => IntPredicate::UGE,
                小于等于 => IntPredicate::ULE,
                _ => unreachable!(),
            };
            let c = self
                .builder
                .build_int_compare(pred, li, ri, "ptrcmp")
                .map_err(|e| e.to_string())?;
            return Ok((c.into(), QiType::布尔));
        }

        // 复合类型（结构体/装箱枚举/数组/…）不支持算术与比较 —— 人话报错，
        // 不落进 int 路径（指针值 into_int_value 会 panic）。泛型 T 实例化成
        // 这类类型时用 `>` 等比较也在此拦截。无载荷枚举是 i64 tag，放行。
        for (t, 侧) in [(lt, "左"), (rt, "右")] {
            let 种类 = match t {
                QiType::结构体(_) => Some("结构体"),
                QiType::装箱枚举(_) => Some("带载荷枚举"),
                QiType::数组(_) => Some("数组"),
                QiType::函数值(_) => Some("函数值"),
                QiType::未来(_) => Some("未来"),
                QiType::通道(_) => Some("通道"),
                _ => None,
            };
            if let Some(n) = 种类 {
                return Err(format!(
                    "比较/算术运算不支持{}操作数（{}）。比较只对 整数/浮点数/字符串 合法；枚举请用 匹配 解构后再比较",
                    侧, n
                ));
            }
        }

        let 用浮点 = lt.is_float() || rt.is_float();

        if 用浮点 {
            let lf = self.to_float(lv, lt)?;
            let rf = self.to_float(rv, rt)?;
            let v: BasicValueEnum = match b.operator {
                加 => self
                    .builder
                    .build_float_add(lf, rf, "fadd")
                    .map_err(|e| e.to_string())?
                    .into(),
                减 => self
                    .builder
                    .build_float_sub(lf, rf, "fsub")
                    .map_err(|e| e.to_string())?
                    .into(),
                乘 => self
                    .builder
                    .build_float_mul(lf, rf, "fmul")
                    .map_err(|e| e.to_string())?
                    .into(),
                除 => self
                    .builder
                    .build_float_div(lf, rf, "fdiv")
                    .map_err(|e| e.to_string())?
                    .into(),
                取余 => self
                    .builder
                    .build_float_rem(lf, rf, "frem")
                    .map_err(|e| e.to_string())?
                    .into(),
                _ => {
                    let pred = match b.operator {
                        等于 => FloatPredicate::OEQ,
                        不等于 => FloatPredicate::ONE,
                        大于 => FloatPredicate::OGT,
                        小于 => FloatPredicate::OLT,
                        大于等于 => FloatPredicate::OGE,
                        小于等于 => FloatPredicate::OLE,
                        _ => return Err("非法浮点比较".to_string()),
                    };
                    let c = self
                        .builder
                        .build_float_compare(pred, lf, rf, "fcmp")
                        .map_err(|e| e.to_string())?;
                    return Ok((c.into(), QiType::布尔));
                }
            };
            Ok((v, QiType::浮点数))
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
            let (左宽, 右宽) = (li.get_type().get_bit_width(), ri.get_type().get_bit_width());
            if 左宽 != 右宽 && 左宽.min(右宽) == 1 {
                li = self.widen_int_to_i64(li)?;
                ri = self.widen_int_to_i64(ri)?;
            }
            let v: BasicValueEnum = match b.operator {
                加 => self
                    .builder
                    .build_int_add(li, ri, "iadd")
                    .map_err(|e| e.to_string())?
                    .into(),
                减 => self
                    .builder
                    .build_int_sub(li, ri, "isub")
                    .map_err(|e| e.to_string())?
                    .into(),
                乘 => self
                    .builder
                    .build_int_mul(li, ri, "imul")
                    .map_err(|e| e.to_string())?
                    .into(),
                // 除零抛异常、INT64_MIN / -1 回绕（见 runtime_checks.rs）
                除 => self.emit_int_division(li, ri, false)?.into(),
                取余 => self.emit_int_division(li, ri, true)?.into(),
                _ => {
                    let pred = match b.operator {
                        等于 => IntPredicate::EQ,
                        不等于 => IntPredicate::NE,
                        大于 => IntPredicate::SGT,
                        小于 => IntPredicate::SLT,
                        大于等于 => IntPredicate::SGE,
                        小于等于 => IntPredicate::SLE,
                        _ => return Err("非法整数比较".to_string()),
                    };
                    let c = self
                        .builder
                        .build_int_compare(pred, li, ri, "icmp")
                        .map_err(|e| e.to_string())?;
                    return Ok((c.into(), QiType::布尔));
                }
            };
            Ok((v, QiType::整数))
        }
    }

    /// 位运算 & | ^ << >>：只对整数合法（i64 按位 / 移位，>> 为算术右移）。
    /// 浮点 / 字符串操作数直接编译报错；布尔(i1) 按隐式加宽规则 zext 成 i64 参与。
    fn emit_bitwise(
        &mut self,
        b: &crate::parser::ast::BinaryExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        use BinaryOperator::*;
        let 符号 = match b.operator {
            位与 => "&",
            位或 => "|",
            位异或 => "^",
            左移 => "<<",
            右移 => ">>",
            _ => unreachable!(),
        };
        // 先按推断类型把浮点/字符串挡在编译期（人话报错）
        for (side, 侧名) in [(&b.left, "左"), (&b.right, "右")] {
            let t = infer_expr_type(side, &self.符号);
            match t {
                QiType::浮点数 => {
                    return Err(format!(
                        "位运算 {} 只能用于整数，{}操作数是浮点数。请先用 浮点数转整数(...) 转换",
                        符号, 侧名
                    ));
                }
                QiType::字符串 => {
                    return Err(format!(
                        "位运算 {} 只能用于整数，{}操作数是字符串",
                        符号, 侧名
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
            return Err(format!("位运算 {} 只能用于整数", 符号));
        }
        let li = self.widen_int_to_i64(lv.into_int_value())?;
        let ri = self.widen_int_to_i64(rv.into_int_value())?;
        let _ = (lt, rt);
        let v: BasicValueEnum = match b.operator {
            位与 => self
                .builder
                .build_and(li, ri, "band")
                .map_err(|e| e.to_string())?
                .into(),
            位或 => self
                .builder
                .build_or(li, ri, "bor")
                .map_err(|e| e.to_string())?
                .into(),
            位异或 => self
                .builder
                .build_xor(li, ri, "bxor")
                .map_err(|e| e.to_string())?
                .into(),
            左移 => self
                .builder
                .build_left_shift(li, ri, "shl")
                .map_err(|e| e.to_string())?
                .into(),
            // 算术右移（带符号，i64）
            右移 => self
                .builder
                .build_right_shift(li, ri, true, "ashr")
                .map_err(|e| e.to_string())?
                .into(),
            _ => unreachable!(),
        };
        Ok((v, QiType::整数))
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
    fn to_float(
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
        实际: QiType,
        期望: QiType,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        let 目标ptr = matches!(
            期望,
            QiType::字符串
                | QiType::指针
                | QiType::结构体(_)
                | QiType::装箱枚举(_)
                | QiType::函数值(_)
                | QiType::数组(_)
                | QiType::字典(_)
                | QiType::通道(_)
                | QiType::未来(_)
        );
        if 期望.is_float() && !实际.is_float() && v.is_int_value() {
            return Ok(self.to_float(v, 实际)?.into());
        }
        if v.is_pointer_value() && !目标ptr && 期望 != QiType::未知 {
            // ptr → i64 句柄（如通道句柄 / 传给 整数 形参）
            return Ok(self
                .builder
                .build_ptr_to_int(v.into_pointer_value(), self.ctx.i64_type(), "p2i")
                .map_err(|e| e.to_string())?
                .into());
        }
        if v.is_int_value() && 目标ptr {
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
        if v.is_int_value() && 期望 == QiType::整数 {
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
        let 结构上新建 = if self.arc_enabled() {
            self.expr_owns_str(node)
        } else {
            is_fresh_string_expr(node)
        };
        let is_char = self.is_char_expr(node);
        let (v, t) = self
            .emit_expr(node)?
            .ok_or_else(|| "字符串拼接操作数无值".to_string())?;
        match t {
            QiType::字符串 => Ok((v.into_pointer_value(), 结构上新建)),
            // 字符拼进字符串是那个字符，不是码点数字（见 char_display.rs）
            QiType::整数 | QiType::未知 if is_char && v.is_int_value() => {
                Ok((self.char_to_string(v.into_int_value())?, true))
            }
            QiType::整数 | QiType::布尔 | QiType::未知 => {
                let iv = v.into_int_value();
                // 布尔/未知先扩展到 i64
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
            QiType::浮点数 => Ok((
                self.call_returning_ptr(
                    "qi_runtime_float_to_string",
                    &[v.into_float_value().into()],
                )?,
                true,
            )),
            _ => Ok((self.emit_as_string_legacy(node, v, t)?, 结构上新建)),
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
            QiType::字符串 => Ok(v.into_pointer_value()),
            QiType::结构体(_) => Err("结构体不能直接拼接为字符串".to_string()),
            QiType::函数值(_) => Err("函数值不能拼接为字符串".to_string()),
            QiType::数组(_) => Err("数组不能直接拼接为字符串".to_string()),
            QiType::字典(_) => Err("字典不能直接拼接为字符串".to_string()),
            QiType::通道(_) => Err("通道不能拼接为字符串".to_string()),
            QiType::未来(_) => Err("未来不能直接拼接为字符串（先 等待）".to_string()),
            QiType::枚举(_) | QiType::装箱枚举(_) => {
                Err("枚举不能直接拼接为字符串（用 匹配 解构）".to_string())
            }
            QiType::空 => Err("空值不能拼接".to_string()),
            QiType::指针 => Err("C 指针不能直接拼接为字符串（先 作为 整数）".to_string()),
            // 数值类型在 生成拼接操作数 里已转字符串处理，不会走到这里
            QiType::整数 | QiType::布尔 | QiType::浮点数 | QiType::未知 => {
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
    fn concat_strings_with_release(
        &mut self,
        l: inkwell::values::PointerValue<'ctx>,
        l新建: bool,
        r: inkwell::values::PointerValue<'ctx>,
        r新建: bool,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        let p = self.call_returning_ptr("qi_runtime_string_concat", &[l.into(), r.into()])?;
        // concat 已完成，操作数字节不再需要 —— 释放本次新建的临时值。
        if l新建 {
            self.release_temp_str(l);
        }
        if r新建 {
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
        AstNode::字符串连接表达式(_) => true,
        AstNode::二元操作表达式(b) => b.operator == crate::parser::ast::BinaryOperator::加,
        // 格式字符串：含插值 → qi_string_format_parts 的新串；纯文本 → 字面量（immortal）
        AstNode::格式字符串表达式(fs) => fs
            .parts
            .iter()
            .any(|p| matches!(p, crate::parser::ast::FormatStringPart::表达式 { .. })),
        _ => false,
    }
}
