//! 语句 / 控制流降级 —— 变量声明、赋值、如果/否则、当（while）、对于（for）、返回。
//!
//! 控制流用 basic block + 条件跳转搭建；每个块生成完后检查是否已有终结指令，
//! 避免重复 br/ret 触发 LLVM 校验失败。

use super::type_check::infer_expr_type;
use super::types::QiType;
use super::CodegenBackend;
use crate::parser::ast::AstNode;
use inkwell::values::FunctionValue;
use inkwell::IntPredicate;

impl<'ctx> CodegenBackend<'ctx> {
    /// 生成一条语句。`func` 为当前所在函数，用于插入新块。
    pub(super) fn emit_stmt(
        &mut self,
        node: &AstNode,
        func: FunctionValue<'ctx>,
    ) -> Result<(), String> {
        let result = self.emit_stmt_inner(node, func);
        // Remember where the innermost failing statement is, so the plain-string error can be
        // reported with a location. A success clears it: that error was recovered from.
        let mut site = self.error_site.borrow_mut();
        if result.is_ok() {
            *site = None;
        } else if site.is_none() {
            let span = match node {
                AstNode::MatchExpr(m) => Some(m.span),
                other => super::debug_info::stmt_span(other),
            };
            if let (Some(file), Some(span)) = (self.current_file.clone(), span) {
                *site = Some((file, span));
            }
        }
        drop(site);
        result
    }

    fn emit_stmt_inner(&mut self, node: &AstNode, func: FunctionValue<'ctx>) -> Result<(), String> {
        // 调试信息：一条语句生成的所有指令共用这个位置 —— 断点/单步的根基。
        // 无调试信息时是空操作。见 调试信息.rs。
        self.dbg_stmt(node);
        match node {
            AstNode::VarDecl(vd) => {
                // 丢弃绑定：`变量 _ = 表达式;` / `常量 _ = 表达式;`
                // 仅求值副作用并释放 OWNED RC 临时值，不占槽位、不进符号表（允许同作用域多次写）。
                if vd.name == "_" {
                    if let Some(init) = &vd.initializer {
                        let annot_known = vd
                            .type_annotation
                            .as_ref()
                            .map(|ann| self.symbol.resolve_type(ann))
                            .filter(|t| *t != QiType::Unknown);
                        if let Some((v, t)) = self.emit_with_expected(init, annot_known)? {
                            self.arc_release_if_owned(v, t, init);
                        }
                    }
                    return Ok(());
                }

                // 类型：注解优先（结构体感知），否则由初值推断。
                // 注解解析出结构体/基础类型即用；解析不出（未知）再退回初值推断。
                let annot_known = vd
                    .type_annotation
                    .as_ref()
                    .map(|ann| self.symbol.resolve_type(ann))
                    .filter(|t| *t != QiType::Unknown);

                // 字符只在显示时区分（见 char_display.rs）：注解为 字符，
                // 或无注解而初值本身是字符表达式。要在生成初值之前判 ——
                // 初值里不会引用到本变量的新槽，但判定要看外层同名变量的旧槽。
                let is_char = super::char_display::is_char_annotation(vd.type_annotation.as_ref())
                    || (vd.type_annotation.is_none()
                        && vd
                            .initializer
                            .as_ref()
                            .is_some_and(|i| self.is_char_expr(i)));

                // 构造子初值（有/无/成/败）与泛型定型表达式（泛型函数调用/泛型枚举
                // 构造/泛型结构体字面量）：先据注解期望生成，用其真实类型定槽 ——
                // 覆盖规则②（有注解）与规则④（无注解，按参数反推实例）。
                // 推断表达式类型 认不出这些表达式（返回 未知），必须先生成拿真实类型。
                let init_val: Option<(inkwell::values::BasicValueEnum<'ctx>, QiType)> =
                    match &vd.initializer {
                        Some(init)
                            if self.recognize_ctor_call(init).is_some()
                                || self.is_generic_typed_expr(init)
                                || matches!(
                                    &**init,
                                    AstNode::MatchExpr(_)
                                        | AstNode::IfStmt(_)
                                        | AstNode::ClosureExpr(_)
                                )
                                || (annot_known.is_some()
                                    && matches!(
                                        &**init,
                                        AstNode::CallExpr(c)
                                            if c.module_qualifier.is_none()
                                                && c.type_arguments.is_empty()
                                                && matches!(
                                                    c.callee.as_str(),
                                                    "询问"
                                                        | "尝试询问"
                                                        | "异步询问"
                                                        | "JSON解码"
                                                        | "尝试JSON解码"
                                                        | "解码为"
                                                )
                                    ))
                                || (annot_known.is_none()
                                    && matches!(
                                        &**init,
                                        AstNode::ArrayLiteralExpr(_)
                                            | AstNode::ArrayNewExpr(_)
                                            | AstNode::SliceExpr(_)
                                            | AstNode::TupleLiteralExpr(_)
                                            | AstNode::DictNewExpr(_)
                                            | AstNode::IndirectCallExpr(_)
                                            | AstNode::TryPropagateExpr(_)
                                            | AstNode::NullCoalesceExpr(_)
                                    )) =>
                        {
                            Some(
                                self.emit_with_expected(init, annot_known)?
                                    .ok_or_else(|| format!("变量 {} 初值无值", vd.name))?,
                            )
                        }
                        _ => None,
                    };

                let init_type = match &init_val {
                    Some((_, vt)) => Some(*vt),
                    None => vd
                        .initializer
                        .as_ref()
                        .map(|init| infer_expr_type(init, &self.symbol)),
                };
                let ty = match (annot_known, init_type) {
                    (Some(t), _) => t,
                    (_, Some(t)) if t != QiType::Unknown => t,
                    _ => QiType::Int,
                };

                let llvmt = self
                    .llvm_basic_type(ty)
                    .ok_or_else(|| format!("变量 {} 类型无效", vd.name))?;
                // ARC：RC 槽（字符串/结构体/数组）统一在 entry 块 alloca + null
                // 初始化（支配所有 return 点，出口统一释放合法；重入声明可安全
                // 释放旧值）。非 ARC 路径也统一 entry 块 alloca（循环不吃栈）。
                let arc_rc = self.arc_enabled() && super::ownership::is_rc_type(ty);
                let ptr = if arc_rc {
                    self.arc_rc_slot(func, &vd.name)?
                } else {
                    self.entry_block_alloca(llvmt, &vd.name)?
                };

                if let Some(init) = &vd.initializer {
                    // 构造子初值已提前生成；其余就地生成
                    let (mut v, vt) = match init_val {
                        Some(x) => x,
                        None => self
                            .emit_expr(init)?
                            .ok_or_else(|| format!("变量 {} 初值无值", vd.name))?,
                    };
                    // 类型安全护栏：声明为聚合类型（数组/结构体）却拿到标量初值
                    // （整数/浮点/布尔）。若放行，下面的 协调到类型 会把标量 inttoptr
                    // 成垃圾指针，运行时解引用即段错误。拦在编译期给清晰报错。
                    // 典型：`变量 x: 数组<字符串> = 字符串::分割(...)`——分割返回的是
                    // 整数列表句柄，不是数组，应交给 列表库 读取。
                    // 只拦「注解为聚合 + 初值为标量」这一确定危险的组合，不碰
                    // 选项/结果/未来 的自动构造（走 构造初值 分支，vt 非标量）与
                    // FFI 整数句柄传参（那是形参协调，不经此处）。
                    if annot_known.is_some() {
                        let expected_agg =
                            matches!(ty, QiType::Array(_) | QiType::Dict(_) | QiType::Struct(_));
                        let actual_scalar =
                            matches!(vt, QiType::Int | QiType::Float | QiType::Bool);
                        if expected_agg && actual_scalar {
                            return Err(format!(
                                "变量 `{}` 类型不匹配：声明为聚合类型 {:?}，初值却是标量 {:?}。\
                                 若初值来自返回整数句柄的函数（如 字符串::分割 返回列表句柄），\
                                 请用 `整数` 接收句柄，再配合对应库（如 列表库）读取。",
                                vd.name, ty, vt
                            ));
                        }
                    }
                    // 隐式协调：整数→浮点提升、布尔(i1)→整数(i64) 加宽等
                    v = self.coerce_to_type(v, vt, ty)?;
                    if arc_rc && v.is_pointer_value() {
                        // 先 retain 新值（BORROWED 时），再释放旧值（首轮为 null，
                        // 循环里重入声明时是上一轮的值），最后 store。
                        self.arc_store_rc_slot(v, init, ty);
                        self.arc_release_old_rc_slot(ptr, ty)?;
                    }
                    self.builder
                        .build_store(ptr, v)
                        .map_err(|e| e.to_string())?;
                }
                // 调试信息：让 lldb `frame variable` 认得出变量名。挂在声明处，
                // 块作用域遮蔽的同名变量各自登记一条（DWARF 允许同名不同 scope）。
                self.dbg_local_var(&vd.name, ty, ptr, vd.span, None);
                if is_char {
                    self.mark_char_slot(ptr);
                }
                self.declare_local_slot(&vd.name, ptr, ty);
                self.symbol.declare_var(&vd.name, ty);
                Ok(())
            }

            AstNode::TupleDestructureDecl(td) => {
                let (tv, tt) = self
                    .emit_expr(&td.initializer)?
                    .ok_or_else(|| "元组解构右值无值".to_string())?;
                let QiType::Struct(sidx) = tt else {
                    return Err(format!(
                        "元组解构 `变量 (...) = ...` 要求右值为元组或结构体，实际类型为 {}",
                        self.symbol.type_name(tt)
                    ));
                };
                let (field_names, field_types) = self
                    .symbol
                    .struct_info(sidx)
                    .map(|s| (s.field_name.clone(), s.field_types.clone()))
                    .ok_or_else(|| "元组结构体信息缺失".to_string())?;
                if td.names.len() != field_types.len() {
                    return Err(format!(
                        "元组解构需要 {} 个变量，实际写了 {} 个",
                        field_types.len(),
                        td.names.len()
                    ));
                }
                let st = self.get_struct_llvm(sidx)?;
                let base = tv.into_pointer_value();
                for (fi, (name, &ft)) in td.names.iter().zip(field_types.iter()).enumerate() {
                    if name == "_" {
                        continue;
                    }
                    let fname = field_names.get(fi).map(|s| s.as_str()).unwrap_or("elem");
                    let fptr = self.field_ptr(base, st, fi as u32, fname)?;
                    let llvmt = self
                        .llvm_basic_type(ft)
                        .ok_or_else(|| format!("元组解构字段 {} 类型无效", name))?;
                    let fv = self
                        .builder
                        .build_load(llvmt, fptr, name)
                        .map_err(|e| e.to_string())?;
                    let is_rc = self.arc_enabled() && super::ownership::is_rc_type(ft);
                    let slot = if is_rc {
                        self.arc_rc_slot(func, name)?
                    } else {
                        self.entry_block_alloca(llvmt, name)?
                    };
                    if is_rc && fv.is_pointer_value() {
                        // Field loaded from tuple is BORROWED: retain before releasing temp tuple.
                        self.arc_retain_any(fv, ft);
                        self.arc_release_old_rc_slot(slot, ft)?;
                    }
                    self.builder
                        .build_store(slot, fv)
                        .map_err(|e| e.to_string())?;
                    self.dbg_local_var(name, ft, slot, td.span, None);
                    self.declare_local_slot(name, slot, ft);
                    self.symbol.declare_var(name, ft);
                }
                // Release temporary tuple after retaining all extracted RC fields.
                self.arc_release_if_owned(tv, tt, &td.initializer);
                Ok(())
            }

            AstNode::ExprStmt(es) => {
                if let Some((v, t)) = self.emit_expr(&es.expression)? {
                    // ARC：被丢弃的 OWNED RC 值（FFI 返回串没人接 / 结构体
                    // 数组临时没人存）→ release
                    self.arc_release_if_owned(v, t, &es.expression);
                }
                Ok(())
            }

            AstNode::ReturnStmt(ret) => {
                if self.in_defer {
                    return Err("`延迟` 块内不支持 `返回` 语句".to_string());
                }
                // 入口→main 返回 i32：无论 bare `返回` 还是带值，都 ret i32 0
                if self.in_entry {
                    if let Some(expr) = &ret.value {
                        // 求值副作用，丢弃 —— OWNED RC 值按丢弃释放
                        if let Some((v, t)) = self.emit_expr(expr)? {
                            self.arc_release_if_owned(v, t, expr);
                        }
                    }
                    self.emit_defers(func)?;
                    self.prof_exit()?; // 剖析：main 显式返回出口计时
                    self.arc_release_locals()?; // ARC：main 出口释放字符串局部
                    self.arc_release_globals()?; // ARC：main 出口释放全局 RC
                    self.pop_try_frames()?; // E4：try 体内 return 先弹异常 frame
                    let z = self.ctx.i32_type().const_int(0, false);
                    self.builder
                        .build_return(Some(&z))
                        .map_err(|e| e.to_string())?;
                    return Ok(());
                }
                // QI_CORO：协程体内 返回 → 存 promise + final suspend（真挂起点）。
                if self.coro_curr.is_some() {
                    self.emit_defers(func)?;
                    self.emit_coro_return(ret.value.as_deref())?;
                    return Ok(());
                }
                match &ret.value {
                    Some(expr) => {
                        // 规则①：返回语句以声明返回类型为构造子期望（选项/结果 定型）
                        let rt = self.current_ret_type;
                        let (v, vt) = self
                            .emit_with_expected(expr, Some(rt))?
                            .ok_or_else(|| "返回表达式无值".to_string())?;
                        // 声明返回 void：忽略返回值，emit ret void
                        if rt == QiType::Void {
                            self.arc_release_if_owned(v, vt, expr); // 值被丢弃
                            self.emit_defers(func)?;
                            self.prof_exit()?; // 剖析：void 返回出口计时
                            self.arc_release_locals()?;
                            self.pop_try_frames()?;
                            self.builder.build_return(None).map_err(|e| e.to_string())?;
                        } else if rt.future_inner().is_some() && vt.future_inner().is_none() {
                            // 函数返回 未来<T> 而值不是 future：包成 ready future
                            // ARC：结构体/数组经 ready_ptr **存指针不拷贝** ——
                            // 发送即转移：BORROWED 先 retain（future 持有一份，
                            // future 本体不回收 → 该对象泄漏，宁泄漏不悬垂）。
                            if self.arc_enabled()
                                && matches!(
                                    vt,
                                    QiType::Struct(_) | QiType::Array(_) | QiType::Dict(_)
                                )
                                && !self.expr_owns_rc(expr, vt)
                            {
                                self.arc_retain_any(v, vt);
                            }
                            let fut = self.wrap_ready_future(v, vt)?;
                            // ready_string 已把字节拷进 future；OWNED 源释放
                            // （仅字符串 —— 结构体/数组已转移进 future，不释放）
                            self.arc_release_str_if_owned(v, vt, expr);
                            self.emit_defers(func)?;
                            self.prof_exit()?; // 剖析：ready-future 返回出口计时
                            self.arc_release_locals()?;
                            self.pop_try_frames()?;
                            self.builder
                                .build_return(Some(&fut))
                                .map_err(|e| e.to_string())?;
                        } else {
                            let cv = self.coerce_return_val(v, vt, rt)?;
                            // 返回约定 +1：RC 返回值 BORROWED → retain 再 ret；
                            // OWNED → 直接 ret（所有权移交调用方）。
                            // 结构体/数组按声明返回类型 rt retain（值可能经 FFI
                            // 透传 vt 标注不准 —— qi_obj_retain 跨 magic 安全）。
                            let should_retain = if rt == QiType::String {
                                vt == QiType::String && !self.expr_owns_str(expr)
                            } else {
                                super::ownership::is_rc_type(rt) && !self.expr_owns_rc(expr, rt)
                            };
                            if self.arc_enabled() && should_retain && cv.is_pointer_value() {
                                self.arc_retain_any(cv, rt);
                            }
                            self.emit_defers(func)?;
                            self.prof_exit()?; // 剖析：普通值返回出口计时
                                               // 出口释放全部字符串局部（返回值若来自某局部：上面已
                                               // retain +1，槽 release -1，净 +1 交调用方，正确）。
                            self.arc_release_locals()?;
                            self.pop_try_frames()?;
                            self.builder
                                .build_return(Some(&cv))
                                .map_err(|e| e.to_string())?;
                        }
                    }
                    None => {
                        self.emit_defers(func)?;
                        self.prof_exit()?; // 剖析：bare 返回出口计时
                        self.arc_release_locals()?;
                        self.pop_try_frames()?;
                        if self.current_ret_type.future_inner().is_some() {
                            let fut = self.wrap_ready_future(
                                self.ctx.i64_type().const_zero().into(),
                                super::types::QiType::Int,
                            )?;
                            self.builder
                                .build_return(Some(&fut))
                                .map_err(|e| e.to_string())?;
                        } else {
                            self.builder.build_return(None).map_err(|e| e.to_string())?;
                        }
                    }
                }
                Ok(())
            }

            AstNode::IfStmt(if_stmt) => {
                let cond = self.emit_cond(&if_stmt.condition)?;
                let then_bb = self.ctx.append_basic_block(func, "then");
                let else_bb = self.ctx.append_basic_block(func, "else");
                let merge_bb = self.ctx.append_basic_block(func, "ifcont");

                self.builder
                    .build_conditional_branch(cond, then_bb, else_bb)
                    .map_err(|e| e.to_string())?;

                // then
                self.builder.position_at_end(then_bb);
                self.emit_block(&if_stmt.then_branch, func)?;
                self.branch_if_unterminated(merge_bb)?;

                // else
                self.builder.position_at_end(else_bb);
                if let Some(else_branch) = &if_stmt.else_branch {
                    match else_branch.as_ref() {
                        AstNode::BlockStmt(bs) => self.emit_block(&bs.statements, func)?,
                        // else if：else 分支是单条如果语句
                        other => self.emit_stmt(other, func)?,
                    }
                }
                self.branch_if_unterminated(merge_bb)?;

                self.builder.position_at_end(merge_bb);
                Ok(())
            }

            AstNode::WhileStmt(w) => {
                let cond_bb = self.ctx.append_basic_block(func, "while.cond");
                let body_bb = self.ctx.append_basic_block(func, "while.body");
                let end_bb = self.ctx.append_basic_block(func, "while.end");

                self.builder
                    .build_unconditional_branch(cond_bb)
                    .map_err(|e| e.to_string())?;

                self.builder.position_at_end(cond_bb);
                let cond = self.emit_cond(&w.condition)?;
                self.builder
                    .build_conditional_branch(cond, body_bb, end_bb)
                    .map_err(|e| e.to_string())?;

                self.builder.position_at_end(body_bb);
                // 继续 → 重测条件；跳出 → 循环后
                self.loop_stack.push((cond_bb, end_bb));
                let r = self.emit_block(&w.body, func);
                self.loop_stack.pop();
                r?;
                self.branch_if_unterminated(cond_bb)?;

                self.builder.position_at_end(end_bb);
                Ok(())
            }

            AstNode::LoopStmt(l) => {
                let body_bb = self.ctx.append_basic_block(func, "loop.body");
                let end_bb = self.ctx.append_basic_block(func, "loop.end");

                self.builder
                    .build_unconditional_branch(body_bb)
                    .map_err(|e| e.to_string())?;

                self.builder.position_at_end(body_bb);
                // 继续 → 循环体起始；跳出 → 循环后
                self.loop_stack.push((body_bb, end_bb));
                let r = self.emit_block(&l.body, func);
                self.loop_stack.pop();
                r?;
                self.branch_if_unterminated(body_bb)?;

                self.builder.position_at_end(end_bb);
                Ok(())
            }

            AstNode::ForStmt(f) => self.emit_for(f, func),

            AstNode::BreakStmt(_) => {
                if self.in_defer {
                    return Err("`延迟` 块内不支持 `跳出` 语句".to_string());
                }
                let (_, exit_bb) = self
                    .loop_stack
                    .last()
                    .copied()
                    .ok_or_else(|| "跳出 只能出现在 只要 / 循环 / 遍历 循环体内".to_string())?;
                // RC 局部槽在函数出口统一释放（entry 块 alloca + null 初始化），
                // 穿作用域跳转无需额外插释放。
                self.builder
                    .build_unconditional_branch(exit_bb)
                    .map_err(|e| e.to_string())?;
                Ok(())
            }

            AstNode::ContinueStmt(_) => {
                if self.in_defer {
                    return Err("`延迟` 块内不支持 `继续` 语句".to_string());
                }
                let (cont_target, _) = self
                    .loop_stack
                    .last()
                    .copied()
                    .ok_or_else(|| "继续 只能出现在 只要 / 循环 / 遍历 循环体内".to_string())?;
                self.builder
                    .build_unconditional_branch(cont_target)
                    .map_err(|e| e.to_string())?;
                Ok(())
            }

            AstNode::SelectExpr(s) => self.emit_select(s, func),

            AstNode::MatchExpr(m) => {
                if let Some((v, t)) = self.emit_match(m)? {
                    self.arc_release_if_owned(v, t, node);
                }
                Ok(())
            }

            AstNode::BlockStmt(bs) => self.emit_block(&bs.statements, func),

            AstNode::TryStmt(t) => self.emit_try(t, func),

            AstNode::ThrowStmt(t) => self.emit_throw(t),

            AstNode::DeferStmt(d) => {
                if self.in_defer {
                    return Err("`延迟` 块内不支持嵌套 `延迟` 语句".to_string());
                }
                let flag = self.entry_bool_flag(func, "defer.active")?;
                self.builder
                    .build_store(flag, self.ctx.bool_type().const_int(1, false))
                    .map_err(|e| e.to_string())?;
                let snapshot = self.var_table.clone();
                self.defer_stack.push((flag, d.body.clone(), snapshot));
                Ok(())
            }

            _ => Ok(()),
        }
    }

    /// Allocate an `i1` flag in the function's entry block and zero-initialize it to `false`.
    pub(super) fn entry_bool_flag(
        &mut self,
        func: FunctionValue<'ctx>,
        name: &str,
    ) -> Result<inkwell::values::PointerValue<'ctx>, String> {
        let boolt = self.ctx.bool_type();
        let saved = self.builder.get_insert_block();
        let entry = func
            .get_first_basic_block()
            .ok_or_else(|| "函数缺 entry 块".to_string())?;
        match entry.get_terminator() {
            Some(term) => self.builder.position_before(&term),
            None => self.builder.position_at_end(entry),
        }
        let ptr = self
            .builder
            .build_alloca(boolt, name)
            .map_err(|e| e.to_string())?;
        self.builder
            .build_store(ptr, boolt.const_zero())
            .map_err(|e| e.to_string())?;
        if let Some(bb) = saved {
            self.builder.position_at_end(bb);
        }
        Ok(ptr)
    }

    /// Emit all registered `延迟` cleanups for the current function in LIFO order.
    /// Each entry is guarded by its entry-block `i1` active flag so unreached defers do not run
    /// and each reached defer executes at most once.
    pub(super) fn emit_defers(&mut self, func: FunctionValue<'ctx>) -> Result<(), String> {
        if self.defer_stack.is_empty() || self.in_defer {
            return Ok(());
        }
        let entries = self.defer_stack.clone();
        let boolt = self.ctx.bool_type();
        let prev_in_defer = self.in_defer;
        self.in_defer = true;

        for (i, (flag, body, snapshot)) in entries.into_iter().rev().enumerate() {
            let active = self
                .builder
                .build_load(boolt, flag, &format!("defer.on.{}", i))
                .map_err(|e| e.to_string())?
                .into_int_value();
            let run_bb = self
                .ctx
                .append_basic_block(func, &format!("defer.run.{}", i));
            let skip_bb = self
                .ctx
                .append_basic_block(func, &format!("defer.skip.{}", i));
            self.builder
                .build_conditional_branch(active, run_bb, skip_bb)
                .map_err(|e| e.to_string())?;

            self.builder.position_at_end(run_bb);
            // Reset flag immediately so a throw inside defer never re-runs it.
            self.builder
                .build_store(flag, boolt.const_zero())
                .map_err(|e| e.to_string())?;

            // Restore variable snapshot from defer registration site (all allocas live in entry block).
            let saved_vars = std::mem::replace(&mut self.var_table, snapshot);
            self.symbol.enter_scope();
            for (name, (_, ty)) in &self.var_table {
                self.symbol.declare_var(name, *ty);
            }
            let r = self.emit_block(&body, func);
            self.symbol.exit_scope();
            self.var_table = saved_vars;
            if let Err(e) = r {
                self.in_defer = prev_in_defer;
                return Err(e);
            }
            self.branch_if_unterminated(skip_bb)?;
            self.builder.position_at_end(skip_bb);
        }

        self.in_defer = prev_in_defer;
        Ok(())
    }

    /// 生成一个语句块（带作用域），保留 self 的作用域栈平衡。
    /// 变量表侧：进块压遮蔽帧，退块逆序恢复被遮蔽的外层槽 ——
    /// 内层同名 `变量 x` 不再永久覆盖外层 x 的槽指针。
    pub(super) fn emit_block(
        &mut self,
        stmts: &[AstNode],
        func: FunctionValue<'ctx>,
    ) -> Result<(), String> {
        self.symbol.enter_scope();
        self.scope_shadow_stack.push(Vec::new());
        for s in stmts {
            let r = self.emit_stmt(s, func);
            if r.is_err() {
                // 出错也要弹帧，保持栈平衡（错误会向上传播终止编译）
                self.pop_scope_frame();
                self.symbol.exit_scope();
                return r;
            }
            // 已终结（return/break）后不再生成同块后续指令
            if self.cur_block_terminated() {
                break;
            }
        }
        self.pop_scope_frame();
        self.symbol.exit_scope();
        Ok(())
    }

    /// 把局部变量登记进 变量表；若当前在某个块作用域帧内，记下被覆盖的旧项
    /// （退块时恢复）。函数顶层（无帧）行为与旧 flat 语义一致。
    pub(super) fn declare_local_slot(
        &mut self,
        nm: &str,
        ptr: inkwell::values::PointerValue<'ctx>,
        t: QiType,
    ) {
        let old = self.var_table.insert(nm.to_string(), (ptr, t));
        if let Some(frame) = self.scope_shadow_stack.last_mut() {
            frame.push((nm.to_string(), old));
        }
    }

    /// 弹出当前块的遮蔽帧：逆序移除本块声明的变量、恢复被遮蔽的外层槽。
    /// 被移出的内层 RC 槽（字符串/结构体/数组）记入 弧隐藏引用计数槽 ——
    /// 它们是 entry 块 alloca + null 初始化，函数出口 / 协程 cleanup 仍需释放。
    pub(super) fn pop_scope_frame(&mut self) {
        if let Some(frame) = self.scope_shadow_stack.pop() {
            for (nm, old) in frame.into_iter().rev() {
                if let Some((inner_slot, inner_t)) = self.var_table.remove(&nm) {
                    if super::ownership::is_rc_type(inner_t) {
                        self.arc_hidden_rc_slots
                            .push((nm.clone(), inner_slot, inner_t));
                    }
                }
                if let Some(elem_item) = old {
                    self.var_table.insert(nm, elem_item);
                }
            }
        }
    }

    /// `对于 变量 在 起..止` 形式的整数区间循环。range 期望为二元「..」表达式；
    /// 前端把范围建成什么节点不确定，这里保守支持 数组访问/范围模式暂略，
    /// 仅覆盖最常见的 `对于 i 在 0..n`（若 range 非区间则跳过循环体）。
    fn emit_for(
        &mut self,
        f: &crate::parser::ast::ForStatement,
        func: FunctionValue<'ctx>,
    ) -> Result<(), String> {
        // 一等流迭代：`对于 片段 在 流式(会话, 提示) { ... }` —— 开流 → 逐块读到空 → 自动关流。
        if let crate::parser::ast::AstNode::CallExpr(c) = f.range.as_ref() {
            if c.callee == "流式" && c.arguments.len() == 2 {
                let c = c.clone();
                return self.emit_for_stream(f, &c, func);
            }
        }

        // 解构遍历：`对于 (k, v) 在 字典` / `对于 (i, x) 在 数组`
        if f.value_variable.is_some() {
            return self.emit_for_array(f, func);
        }

        // range 若不是可识别的区间，先尝试「对于 x 在 数组/字典」遍历；
        // 都不是则退化为不执行（保守，不误生成）。
        let (start_pos, end_pos, inclusive) = match self.unpack_range(&f.range)? {
            Some(x) => x,
            None => return self.emit_for_array(f, func),
        };

        let i64t = self.ctx.i64_type();
        // entry 块 alloca：嵌套循环里的 for 不再每次外层迭代吃栈
        let ivar = self.entry_block_alloca(i64t.into(), &f.variable)?;
        self.builder
            .build_store(ivar, start_pos)
            .map_err(|e| e.to_string())?;
        // 循环变量自成一层作用域：遮蔽的外层同名变量在循环结束后恢复
        self.scope_shadow_stack.push(Vec::new());
        self.declare_local_slot(&f.variable, ivar, QiType::Int);
        self.symbol.declare_var(&f.variable, QiType::Int);

        let cond_bb = self.ctx.append_basic_block(func, "for.cond");
        let body_bb = self.ctx.append_basic_block(func, "for.body");
        let step_bb = self.ctx.append_basic_block(func, "for.step");
        let end_bb = self.ctx.append_basic_block(func, "for.end");

        self.builder
            .build_unconditional_branch(cond_bb)
            .map_err(|e| e.to_string())?;
        self.builder.position_at_end(cond_bb);
        let cur = self
            .builder
            .build_load(i64t, ivar, "i")
            .map_err(|e| e.to_string())?
            .into_int_value();
        // `..` 半开（SLT，不含 止）；`到` 闭区间（SLE，含 止 —— 用 SLE 而非
        // 止+1，避免 止 = i64::MAX 时加一溢出）。
        let pred_val = if inclusive {
            IntPredicate::SLE
        } else {
            IntPredicate::SLT
        };
        let cond = self
            .builder
            .build_int_compare(pred_val, cur, end_pos, "for.cmp")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(cond, body_bb, end_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(body_bb);
        // 继续 → step（先自增再重测，不跳过步进）；跳出 → 循环后
        self.loop_stack.push((step_bb, end_bb));
        let r = self.emit_block(&f.body, func);
        self.loop_stack.pop();
        if r.is_err() {
            self.pop_scope_frame(); // 循环变量帧（出错也保持栈平衡）
            return r;
        }
        self.branch_if_unterminated(step_bb)?;

        // step：自增 + 回测（体内全路径 return/跳出 时不可达，仍合法）
        // 半开区间（!inclusive）满足 cur < end <= i64::MAX，cur + 1 必不有符号溢出（nsw），
        // 给 LLVM SCEV/LoopVectorize 提供准确归纳变量边界以消解越界检查与触发 SIMD。
        self.builder.position_at_end(step_bb);
        let cur2 = self
            .builder
            .build_load(i64t, ivar, "i")
            .map_err(|e| e.to_string())?
            .into_int_value();
        let next = if !inclusive {
            self.builder
                .build_int_nsw_add(cur2, i64t.const_int(1, false), "inc")
                .map_err(|e| e.to_string())?
        } else {
            self.builder
                .build_int_add(cur2, i64t.const_int(1, false), "inc")
                .map_err(|e| e.to_string())?
        };
        self.builder
            .build_store(ivar, next)
            .map_err(|e| e.to_string())?;
        self.builder
            .build_unconditional_branch(cond_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(end_bb);
        self.pop_scope_frame(); // 循环变量出作用域，恢复被遮蔽的外层同名变量
        Ok(())
    }

    /// 一等流迭代：`对于 片段 在 流式(会话, 提示) { ... }`。
    /// 开流(大模型.流式对话) → 循环读(读取流)到空块 → 循环体（片段在作用域）→ 自动关流(关闭流)。
    /// stdlib 调用走合成 MethodCall（规范模块名解析，不依赖用户 import 别名）。
    fn emit_for_stream(
        &mut self,
        f: &crate::parser::ast::ForStatement,
        c: &crate::parser::ast::FunctionCallExpression,
        func: FunctionValue<'ctx>,
    ) -> Result<(), String> {
        use crate::parser::ast::{AstNode, IdentifierExpression, MethodCallExpression};
        let mkid = |n: &str| {
            AstNode::IdentExpr(IdentifierExpression {
                name: n.to_string(),
                span: Default::default(),
            })
        };
        let mkcall = |obj: AstNode, m: &str, args: Vec<AstNode>| {
            AstNode::MethodCallExpr(MethodCallExpression {
                object: Box::new(obj),
                method_name: m.to_string(),
                arguments: args,
                span: Default::default(),
            })
        };

        let i64t = self.ctx.i64_type();

        // 流 = 大模型.流式对话(会话, 提示) —— 存进 i64 临时（唯一命名）
        let open_stream = mkcall(
            mkid("大模型"),
            "流式对话",
            vec![c.arguments[0].clone(), c.arguments[1].clone()],
        );
        let (stream_val, _) = self
            .emit_expr(&open_stream)?
            .ok_or_else(|| "流式对话无返回值".to_string())?;
        let stream_ptr = self.entry_block_alloca(i64t.into(), "__stream")?;
        self.builder
            .build_store(stream_ptr, stream_val)
            .map_err(|e| e.to_string())?;
        let stream_name = format!("__stream{}", self.ask_count);
        self.ask_count += 1;
        self.var_table
            .insert(stream_name.clone(), (stream_ptr, QiType::Int));

        // 片段循环变量（字符串）——自成一层作用域，循环结束后恢复被遮蔽的外层同名变量
        let strt = self
            .llvm_basic_type(QiType::String)
            .ok_or_else(|| "字符串类型无效".to_string())?;
        let piece_ptr = self.entry_block_alloca(strt, &f.variable)?;
        self.scope_shadow_stack.push(Vec::new());
        self.declare_local_slot(&f.variable, piece_ptr, QiType::String);
        self.symbol.declare_var(&f.variable, QiType::String);
        // ARC：片段槽 null 初始化 —— 下面每轮读新块前要 release 旧块（首轮 release(null) 安全）。
        if self.arc_enabled() {
            let null_ptr = self
                .ctx
                .ptr_type(inkwell::AddressSpace::default())
                .const_null();
            self.builder
                .build_store(piece_ptr, null_ptr)
                .map_err(|e| e.to_string())?;
        }

        let cond_bb = self.ctx.append_basic_block(func, "stream.cond");
        let body_bb = self.ctx.append_basic_block(func, "stream.body");
        let end_bb = self.ctx.append_basic_block(func, "stream.end");

        self.builder
            .build_unconditional_branch(cond_bb)
            .map_err(|e| e.to_string())?;

        // cond：片段 = 读取流(流)；字节长度==0 → end，否则 body
        self.builder.position_at_end(cond_bb);
        let read_val = mkcall(mkid("大模型"), "读取流", vec![mkid(&stream_name)]);
        let (piece_val, _) = self
            .emit_expr(&read_val)?
            .ok_or_else(|| "读取流无返回值".to_string())?;
        // ARC：释放上一块（首轮为 null，安全），再存新块 —— 否则长流每块都泄漏。
        self.arc_release_old_str_slot(piece_ptr)?;
        self.builder
            .build_store(piece_ptr, piece_val)
            .map_err(|e| e.to_string())?;
        let len_v = mkcall(mkid("字符串"), "字节长度", vec![mkid(&f.variable)]);
        let (len_val, _) = self
            .emit_expr(&len_v)?
            .ok_or_else(|| "字节长度无返回值".to_string())?;
        let is_empty = self
            .builder
            .build_int_compare(
                IntPredicate::EQ,
                len_val.into_int_value(),
                i64t.const_zero(),
                "stream.empty",
            )
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(is_empty, end_bb, body_bb)
            .map_err(|e| e.to_string())?;

        // body：跑循环体（继续→cond 再读一块；跳出→end）
        self.builder.position_at_end(body_bb);
        self.loop_stack.push((cond_bb, end_bb));
        let r = self.emit_block(&f.body, func);
        self.loop_stack.pop();
        if r.is_err() {
            self.pop_scope_frame(); // 片段变量帧
            return r;
        }
        self.branch_if_unterminated(cond_bb)?;

        // end：关流
        self.builder.position_at_end(end_bb);
        let closed = mkcall(mkid("大模型"), "关闭流", vec![mkid(&stream_name)]);
        let r = self.emit_expr(&closed);
        self.pop_scope_frame(); // 片段变量出作用域
        r?;
        Ok(())
    }

    /// `对于 元素 在 数组` —— 按数组长度头逐槽遍历，元素拷入循环变量。
    /// range 表达式类型不是数组时保守跳过循环体（与旧行为一致，不误生成）。
    fn emit_for_array(
        &mut self,
        f: &crate::parser::ast::ForStatement,
        func: FunctionValue<'ctx>,
    ) -> Result<(), String> {
        // 不是区间、也不是数组 → 报错，**不能**静默不执行。
        //
        // 以前这里两处都是 `return Ok(())`：`对于 名 在 <列表句柄>` 编译通过、
        // 循环体一次都不进、没有任何提示。而 分割 / 数据库查询 / 列表库 给的
        // 全是列表句柄（一个整数），这是最容易踩的写法 —— 页面就是空的，
        // 从模板一路查到 SQL 都找不出毛病。
        let Some((av, at)) = self.emit_expr(&f.range)? else {
            return Err(format!(
                "`遍历 … 取 {}` 的被遍历对象没有值（是个无返回值的表达式）",
                f.variable
            ));
        };
        if let Some((k_elem, v_elem)) = at.dict_key_val() {
            return self.emit_for_dict(f, func, av, at, k_elem, v_elem);
        }
        // `对于 字 在 文本` / `对于 (i, 字) 在 文本`：按 Unicode 字符展开为临时 RC `数组<字符串>`
        let (av, at, temp_chars_owned) = if at == QiType::String {
            let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
            let chars_fn = match self.module.get_function("qi_string_chars_array") {
                Some(fnv) => fnv,
                None => self.module.add_function(
                    "qi_string_chars_array",
                    ptrt.fn_type(&[ptrt.into()], false),
                    None,
                ),
            };
            let arr_v = self
                .builder
                .build_call(chars_fn, &[av.into()], "str.chars")
                .map_err(|e| e.to_string())?
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| "qi_string_chars_array 未返回值".to_string())?;
            self.arc_release_if_owned(av, at, &f.range);
            (arr_v, QiType::Array(super::types::ElemType::Pointer), true)
        } else {
            (av, at, false)
        };
        let Some(elem) = at.array_elem() else {
            let hint = if at == QiType::Int {
                "\n  整数多半是**列表句柄**（分割 / 数据库查询 / 列表库 返回的都是）。\
                 \n  用 列表.转字符串数组(句柄) 先变成 数组<字符串> 再遍历。"
            } else {
                ""
            };
            return Err(format!(
                "`遍历 … 取 {}` 只能遍历整数区间、数组、字典或字符串，这里是 {:?}{}",
                f.variable, at, hint
            ));
        };
        let base = av.into_pointer_value();
        let i64t = self.ctx.i64_type();

        // ARC：遍历期间**钉住**数组本体（隐藏槽里持一份引用，循环结束放掉）。
        let pin_slot = if self.arc_enabled() {
            let slot = self.arc_rc_slot(func, "each.pin")?;
            if !temp_chars_owned && !self.expr_owns_rc(&f.range, at) {
                self.arc_retain_any(base.into(), at);
            }
            self.builder
                .build_store(slot, base)
                .map_err(|e| e.to_string())?;
            self.arc_hidden_rc_slots
                .push(("each.pin".to_string(), slot, at));
            Some(slot)
        } else {
            None
        };

        // 数组长度（头槽）
        let head = self.slot_ptr(base, i64t.into(), 0)?;
        let len = self
            .builder
            .build_load(i64t, head, "each.len")
            .map_err(|e| e.to_string())?
            .into_int_value();

        // 循环变量：单变量 `对于 x 在 数组` 绑元素；双变量 `对于 (i, x) 在 数组` 绑 (下标, 元素)。
        let elem_var_name: &str = match &f.value_variable {
            Some(vname) => vname.as_str(),
            None => f.variable.as_str(),
        };
        let idx_var_name: Option<&str> = match &f.value_variable {
            Some(_) if f.variable != "_" => Some(f.variable.as_str()),
            _ => None,
        };
        let elem_qi = elem.scalar();
        let elem_llvm = self.elem_llvm_type(elem);
        let evar = if elem_var_name != "_" {
            Some(
                if self.arc_enabled() && super::ownership::is_rc_type(elem_qi) {
                    self.arc_rc_slot(func, elem_var_name)?
                } else {
                    self.entry_block_alloca(elem_llvm, elem_var_name)?
                },
            )
        } else {
            None
        };
        let ivar = self.entry_block_alloca(i64t.into(), idx_var_name.unwrap_or("each.idx"))?;
        self.builder
            .build_store(ivar, i64t.const_zero())
            .map_err(|e| e.to_string())?;
        // 循环变量自成一层作用域，循环结束后恢复被遮蔽的外层同名变量
        self.scope_shadow_stack.push(Vec::new());
        if let Some(iname) = idx_var_name {
            self.declare_local_slot(iname, ivar, QiType::Int);
            self.symbol.declare_var(iname, QiType::Int);
        }
        if let Some(eptr) = evar {
            self.declare_local_slot(elem_var_name, eptr, elem_qi);
            self.symbol.declare_var(elem_var_name, elem_qi);
        }

        let cond_bb = self.ctx.append_basic_block(func, "each.cond");
        let body_bb = self.ctx.append_basic_block(func, "each.body");
        let step_bb = self.ctx.append_basic_block(func, "each.step");
        let end_bb = self.ctx.append_basic_block(func, "each.end");

        self.builder
            .build_unconditional_branch(cond_bb)
            .map_err(|e| e.to_string())?;
        self.builder.position_at_end(cond_bb);
        let cur = self
            .builder
            .build_load(i64t, ivar, "each.i")
            .map_err(|e| e.to_string())?
            .into_int_value();
        let cond = self
            .builder
            .build_int_compare(IntPredicate::SLT, cur, len, "each.cmp")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(cond, body_bb, end_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(body_bb);
        if let Some(eptr) = evar {
            // 元素槽（0-based 下标 cur：布尔数组 1 字节步长，其余 8 字节步长）→ 载入循环变量
            let slot = self.elem_slot_ptr_dyn(base, elem, cur)?;
            let ev = self
                .builder
                .build_load(elem_llvm, slot, "each.elem")
                .map_err(|e| e.to_string())?;
            // ARC：RC 元素拷入局部槽是借用 → 先 retain 新值，再释放上一轮旧值
            // （首轮为 null），最后 store；与出口「释放 RC 局部」平衡。
            if self.arc_enabled() && super::ownership::is_rc_type(elem_qi) {
                self.arc_retain_any(ev, elem_qi);
                self.arc_release_old_rc_slot(eptr, elem_qi)?;
            }
            self.builder
                .build_store(eptr, ev)
                .map_err(|e| e.to_string())?;
        }

        // 继续 → step（先步进再重测）；跳出 → 循环后
        self.loop_stack.push((step_bb, end_bb));
        let r = self.emit_block(&f.body, func);
        self.loop_stack.pop();
        if r.is_err() {
            self.pop_scope_frame(); // 元素变量帧（出错也保持栈平衡）
            return r;
        }
        self.branch_if_unterminated(step_bb)?;

        self.builder.position_at_end(step_bb);
        let cur2 = self
            .builder
            .build_load(i64t, ivar, "each.i2")
            .map_err(|e| e.to_string())?
            .into_int_value();
        let next = self
            .builder
            .build_int_nsw_add(cur2, i64t.const_int(1, false), "each.inc")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_store(ivar, next)
            .map_err(|e| e.to_string())?;
        self.builder
            .build_unconditional_branch(cond_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(end_bb);
        if let Some(slot) = pin_slot {
            // 正常走完 / 跳出：放掉钉住的那份，槽清空（出口再放读到 null，no-op）
            self.arc_release_old_rc_slot(slot, at)?;
            self.builder
                .build_store(
                    slot,
                    self.ctx
                        .ptr_type(inkwell::AddressSpace::default())
                        .const_null(),
                )
                .map_err(|e| e.to_string())?;
        }
        self.pop_scope_frame(); // 元素变量出作用域，恢复被遮蔽的外层同名变量
        Ok(())
    }

    /// Emit `对于 (k, v) 在 字典` and `对于 k 在 字典` by snapshotting keys with `qi_dict_keys`
    /// and looking up each value, keeping ARC zero-leak on both normal and early exits.
    fn emit_for_dict(
        &mut self,
        f: &crate::parser::ast::ForStatement,
        func: FunctionValue<'ctx>,
        dv: inkwell::values::BasicValueEnum<'ctx>,
        dt: QiType,
        k_elem: super::types::ElemType,
        v_elem: super::types::ElemType,
    ) -> Result<(), String> {
        let dict_ptr = dv.into_pointer_value();
        let i64t = self.ctx.i64_type();
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let k_ty = k_elem.scalar();
        let v_ty = v_elem.scalar();
        let keys_arr_ty = QiType::Array(k_elem);

        // Pin dictionary for the duration of the loop (handles OWNED temp dicts cleanly).
        let dict_pin = if self.arc_enabled() {
            let slot = self.arc_rc_slot(func, "dict.pin")?;
            if !self.expr_owns_rc(&f.range, dt) {
                self.arc_retain_any(dict_ptr.into(), dt);
            }
            self.builder
                .build_store(slot, dict_ptr)
                .map_err(|e| e.to_string())?;
            self.arc_hidden_rc_slots
                .push(("dict.pin".to_string(), slot, dt));
            Some(slot)
        } else {
            None
        };

        // Snapshot keys via qi_dict_keys (returns OWNED array of keys).
        let f_keys = self
            .module
            .get_function("qi_dict_keys")
            .ok_or_else(|| "运行时函数未声明: qi_dict_keys".to_string())?;
        let keys_base = self
            .builder
            .build_call(f_keys, &[dict_ptr.into()], "diter.keys")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "qi_dict_keys 未返回".to_string())?
            .into_pointer_value();

        let keys_pin = if self.arc_enabled() {
            let slot = self.arc_rc_slot(func, "diter.kpin")?;
            self.builder
                .build_store(slot, keys_base)
                .map_err(|e| e.to_string())?;
            self.arc_hidden_rc_slots
                .push(("diter.kpin".to_string(), slot, keys_arr_ty));
            Some(slot)
        } else {
            None
        };

        let head = self.slot_ptr(keys_base, i64t.into(), 0)?;
        let len = self
            .builder
            .build_load(i64t, head, "diter.len")
            .map_err(|e| e.to_string())?
            .into_int_value();

        let k_llvm = self.elem_llvm_type(k_elem);
        let kvar = if f.variable != "_" {
            Some(
                if self.arc_enabled() && super::ownership::is_rc_type(k_ty) {
                    self.arc_rc_slot(func, &f.variable)?
                } else {
                    self.entry_block_alloca(k_llvm, &f.variable)?
                },
            )
        } else {
            None
        };
        let v_llvm = self
            .llvm_basic_type(v_ty)
            .ok_or_else(|| "字典遍历值类型无效".to_string())?;
        let v_name = f.value_variable.as_deref().filter(|&n| n != "_");
        let vvar = if let Some(vn) = v_name {
            Some(
                if self.arc_enabled() && super::ownership::is_rc_type(v_ty) {
                    self.arc_rc_slot(func, vn)?
                } else {
                    self.entry_block_alloca(v_llvm, vn)?
                },
            )
        } else {
            None
        };

        let ivar = self.entry_block_alloca(i64t.into(), "diter.idx")?;
        self.builder
            .build_store(ivar, i64t.const_zero())
            .map_err(|e| e.to_string())?;

        self.scope_shadow_stack.push(Vec::new());
        if let Some(kptr) = kvar {
            self.declare_local_slot(&f.variable, kptr, k_ty);
            self.symbol.declare_var(&f.variable, k_ty);
        }
        if let (Some(vn), Some(vptr)) = (v_name, vvar) {
            self.declare_local_slot(vn, vptr, v_ty);
            self.symbol.declare_var(vn, v_ty);
        }

        let cond_bb = self.ctx.append_basic_block(func, "diter.cond");
        let body_bb = self.ctx.append_basic_block(func, "diter.body");
        let step_bb = self.ctx.append_basic_block(func, "diter.step");
        let end_bb = self.ctx.append_basic_block(func, "diter.end");

        self.builder
            .build_unconditional_branch(cond_bb)
            .map_err(|e| e.to_string())?;
        self.builder.position_at_end(cond_bb);
        let cur = self
            .builder
            .build_load(i64t, ivar, "diter.i")
            .map_err(|e| e.to_string())?
            .into_int_value();
        let cond = self
            .builder
            .build_int_compare(IntPredicate::SLT, cur, len, "diter.cmp")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(cond, body_bb, end_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(body_bb);
        let off = self
            .builder
            .build_int_add(cur, i64t.const_int(1, false), "diter.off")
            .map_err(|e| e.to_string())?;
        let kslot = self.slot_ptr_dyn(keys_base, k_llvm, off)?;
        let kval = self
            .builder
            .build_load(k_llvm, kslot, "diter.k")
            .map_err(|e| e.to_string())?;

        if let Some(kptr) = kvar {
            if self.arc_enabled() && super::ownership::is_rc_type(k_ty) && kval.is_pointer_value() {
                self.arc_retain_any(kval, k_ty);
                self.arc_release_old_rc_slot(kptr, k_ty)?;
            }
            self.builder
                .build_store(kptr, kval)
                .map_err(|e| e.to_string())?;
        }

        if let Some(vptr) = vvar {
            let k_i64 = self.pack_val_to_i64(kval, k_ty)?;
            let use_rc_key = self.arc_enabled() && k_ty == QiType::String;
            let vval = if v_ty == QiType::String {
                let fname = if use_rc_key {
                    "qi_dict_get_str_rc_str"
                } else {
                    "qi_dict_get_str"
                };
                let fget = self
                    .module
                    .get_function(fname)
                    .ok_or_else(|| format!("运行时函数未声明: {}", fname))?;
                self.builder
                    .build_call(fget, &[dict_ptr.into(), k_i64.into()], "diter.vs")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| format!("{} 未返回", fname))?
            } else {
                let fname = if use_rc_key {
                    "qi_dict_get_rc_str"
                } else {
                    "qi_dict_get"
                };
                let fget = self
                    .module
                    .get_function(fname)
                    .ok_or_else(|| format!("运行时函数未声明: {}", fname))?;
                let raw = self
                    .builder
                    .build_call(
                        fget,
                        &[dict_ptr.into(), k_i64.into(), i64t.const_zero().into()],
                        "diter.vr",
                    )
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| format!("{} 未返回", fname))?
                    .into_int_value();
                self.unpack_i64_to_val(raw, v_ty)?
            };
            if self.arc_enabled() && super::ownership::is_rc_type(v_ty) && vval.is_pointer_value() {
                self.arc_retain_any(vval, v_ty);
                self.arc_release_old_rc_slot(vptr, v_ty)?;
            }
            self.builder
                .build_store(vptr, vval)
                .map_err(|e| e.to_string())?;
        }

        self.loop_stack.push((step_bb, end_bb));
        let r = self.emit_block(&f.body, func);
        self.loop_stack.pop();
        if r.is_err() {
            self.pop_scope_frame();
            return r;
        }
        self.branch_if_unterminated(step_bb)?;

        self.builder.position_at_end(step_bb);
        let cur2 = self
            .builder
            .build_load(i64t, ivar, "diter.i2")
            .map_err(|e| e.to_string())?
            .into_int_value();
        let next = self
            .builder
            .build_int_add(cur2, i64t.const_int(1, false), "diter.inc")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_store(ivar, next)
            .map_err(|e| e.to_string())?;
        self.builder
            .build_unconditional_branch(cond_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(end_bb);
        if let Some(slot) = keys_pin {
            self.arc_release_old_rc_slot(slot, keys_arr_ty)?;
            self.builder
                .build_store(slot, ptrt.const_null())
                .map_err(|e| e.to_string())?;
        }
        if let Some(slot) = dict_pin {
            self.arc_release_old_rc_slot(slot, dt)?;
            self.builder
                .build_store(slot, ptrt.const_null())
                .map_err(|e| e.to_string())?;
        }
        self.pop_scope_frame();
        Ok(())
    }

    /// 尝试把 range 节点拆成 (起始 i64 值, 终止 i64 值, 是否含端点)。
    /// 前端把 `起..止`（半开）/ `起 到 止`（闭）都建成 区间表达式 节点；
    /// 起止在循环块之外求值（各一次）。非区间节点返回 None（走数组遍历）。
    fn unpack_range(
        &mut self,
        range: &AstNode,
    ) -> Result<
        Option<(
            inkwell::values::IntValue<'ctx>,
            inkwell::values::IntValue<'ctx>,
            bool,
        )>,
        String,
    > {
        let AstNode::RangeExpr(r) = range else {
            return Ok(None);
        };
        let kw = if r.inclusive { "到" } else { ".." };
        let (sv, st) = self
            .emit_expr(&r.start)?
            .ok_or_else(|| "区间起点无值".to_string())?;
        let (ev, et) = self
            .emit_expr(&r.end)?
            .ok_or_else(|| "区间终点无值".to_string())?;
        for (t, side) in [(st, "起点"), (et, "终点")] {
            if t.is_float() || t == QiType::String {
                return Err(format!(
                    "区间循环（{}）的{}必须是整数，不能是{}",
                    kw,
                    side,
                    if t.is_float() {
                        "浮点数"
                    } else {
                        "字符串"
                    }
                ));
            }
        }
        if !sv.is_int_value() || !ev.is_int_value() {
            return Err(format!("区间循环（{}）的起止必须是整数", kw));
        }
        let s = self.widen_int_to_i64(sv.into_int_value())?;
        let e = self.widen_int_to_i64(ev.into_int_value())?;
        Ok(Some((s, e, r.inclusive)))
    }

    /// 生成条件表达式并归一到 i1。
    pub(super) fn emit_cond(
        &mut self,
        node: &AstNode,
    ) -> Result<inkwell::values::IntValue<'ctx>, String> {
        let (v, _t) = self
            .emit_expr(node)?
            .ok_or_else(|| "条件表达式无值".to_string())?;
        let iv = v.into_int_value();
        if iv.get_type().get_bit_width() == 1 {
            Ok(iv)
        } else {
            self.builder
                .build_int_compare(IntPredicate::NE, iv, iv.get_type().const_zero(), "tobool")
                .map_err(|e| e.to_string())
        }
    }

    /// 把整数值 sitofp 成 double。
    fn convert_to_float(
        &mut self,
        v: inkwell::values::BasicValueEnum<'ctx>,
    ) -> Result<inkwell::values::BasicValueEnum<'ctx>, String> {
        Ok(self
            .builder
            .build_signed_int_to_float(v.into_int_value(), self.ctx.f64_type(), "sitofp")
            .map_err(|e| e.to_string())?
            .into())
    }

    /// 把返回值协调到函数声明的返回类型对应的 LLVM 表示。
    /// 处理：int→float 提升；ptr(字符串/结构体/函数值/句柄) ↔ i64 句柄；bool↔i64。
    fn coerce_return_val(
        &mut self,
        v: inkwell::values::BasicValueEnum<'ctx>,
        actual: QiType,
        expected: QiType,
    ) -> Result<inkwell::values::BasicValueEnum<'ctx>, String> {
        use inkwell::values::BasicValueEnum::*;
        // 目标是否 ptr 语义
        let target_ptr = matches!(
            expected,
            QiType::String
                | QiType::Struct(_)
                | QiType::BoxedEnum(_)
                | QiType::FnValue(_)
                | QiType::Array(_)
                | QiType::Dict(_)
                | QiType::Channel(_)
                | QiType::Future(_)
        );
        // 浮点提升
        if expected.is_float() && !actual.is_float() {
            return self.convert_to_float(v);
        }
        match v {
            PointerValue(pv) => {
                if target_ptr {
                    Ok(v)
                } else {
                    // ptr → i64 句柄
                    Ok(self
                        .builder
                        .build_ptr_to_int(pv, self.ctx.i64_type(), "p2i")
                        .map_err(|e| e.to_string())?
                        .into())
                }
            }
            IntValue(iv) => {
                if target_ptr {
                    // i64 句柄 → ptr
                    Ok(self
                        .builder
                        .build_int_to_ptr(
                            iv,
                            self.ctx.ptr_type(inkwell::AddressSpace::default()),
                            "i2p",
                        )
                        .map_err(|e| e.to_string())?
                        .into())
                } else {
                    // 整数位宽协调（布尔 i1 ↔ i64 等）
                    let want_bits = if expected == QiType::Bool { 1 } else { 64 };
                    let cur = iv.get_type().get_bit_width();
                    if cur == want_bits {
                        Ok(v)
                    } else if cur < want_bits {
                        Ok(self
                            .builder
                            .build_int_z_extend(iv, self.ctx.i64_type(), "zext")
                            .map_err(|e| e.to_string())?
                            .into())
                    } else if expected == QiType::Bool {
                        Ok(self
                            .builder
                            .build_int_compare(
                                IntPredicate::NE,
                                iv,
                                iv.get_type().const_zero(),
                                "tobool",
                            )
                            .map_err(|e| e.to_string())?
                            .into())
                    } else {
                        Ok(self
                            .builder
                            .build_int_truncate(iv, self.ctx.bool_type(), "trunc")
                            .map_err(|e| e.to_string())?
                            .into())
                    }
                }
            }
            _ => Ok(v),
        }
    }

    /// 当前基本块是否已有终结指令（ret/br 等）。
    pub(super) fn cur_block_terminated(&self) -> bool {
        self.builder
            .get_insert_block()
            .and_then(|b| b.get_terminator())
            .is_some()
    }

    /// 若当前块未终结，则无条件跳到目标块。
    pub(super) fn branch_if_unterminated(
        &self,
        target: inkwell::basic_block::BasicBlock<'ctx>,
    ) -> Result<(), String> {
        if !self.cur_block_terminated() {
            self.builder
                .build_unconditional_branch(target)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}
