//! 单元检查器·表达式层：表达式类型推断 + 调用/成员访问的宽容检查。
//!
//! 与 单元检查.rs 同属一个检查器（本文件是其子模块，直接访问其私有状态）。
//! 设计原则（宽容默认/字面量来源门槛/沉默面）见父模块文档。

use super::*;

impl UnitChecker {
    // ---------------------------------------------------------------------
    // 表达式
    // ---------------------------------------------------------------------

    pub(super) fn infer_expr(&mut self, node: &AstNode) -> Inferred {
        match node {
            AstNode::LiteralExpr(l) => Some(match &l.value {
                LiteralValue::Int(_) => TypeNode::BasicType(BasicType::Int),
                LiteralValue::Float(_) => TypeNode::BasicType(BasicType::Float),
                LiteralValue::String(_) => TypeNode::BasicType(BasicType::String),
                LiteralValue::Bool(_) => TypeNode::BasicType(BasicType::Bool),
                LiteralValue::Char(_) => TypeNode::BasicType(BasicType::Char),
            }),
            AstNode::IdentExpr(id) => self.resolve_ident(id, true),
            AstNode::BinaryExpr(b) => self.infer_binary(b),
            AstNode::UnaryExpr(u) => {
                let t = self.infer_expr(&u.operand);
                match u.operator {
                    UnaryOperator::Not => Some(TypeNode::BasicType(BasicType::Bool)),
                    _ => t,
                }
            }
            AstNode::CastExpr(c) => {
                self.infer_expr(&c.expression);
                // `x 作为 T`：codegen 容许很多转换，这里不校验，结果就是 T
                self.resolve_type_node(&c.target_type)
            }
            AstNode::CallExpr(call) => self.check_fn_call(call),
            AstNode::IndirectCallExpr(ic) => {
                let ct = self.infer_expr(&ic.callee);
                for a in &ic.arguments {
                    self.infer_expr(a);
                }
                match ct {
                    Some(TypeNode::FnType(ft)) => self.resolve_type_node(&ft.return_type),
                    _ => None,
                }
            }
            AstNode::TryPropagateExpr(tp) => {
                let inner = self.infer_expr(&tp.expression);
                match inner {
                    Some(TypeNode::ResultType(rt)) => self.resolve_type_node(&rt.ok_type),
                    Some(TypeNode::OptionType(ot)) => self.resolve_type_node(&ot.inner_type),
                    _ => None,
                }
            }
            AstNode::NullCoalesceExpr(nc) => {
                let lt = self.infer_expr(&nc.left);
                let rt = self.infer_expr(&nc.right);
                match lt {
                    Some(TypeNode::OptionType(ot)) => self.resolve_type_node(&ot.inner_type),
                    _ => rt,
                }
            }
            AstNode::MethodCallExpr(mc) => self.check_method_call(mc),
            AstNode::FieldAccessExpr(fa) => self.check_field_access(fa),
            AstNode::IndexExpr(aa) => {
                let t = self.infer_expr(&aa.array);
                self.infer_expr(&aa.index);
                match t {
                    Some(TypeNode::ArrayType(a)) => self.resolve_type_node(&a.element_type),
                    Some(TypeNode::ListType(l)) => self.resolve_type_node(&l.element_type),
                    Some(TypeNode::DictType(d)) => self.resolve_type_node(&d.value_type),
                    // 字符串下标/未知容器 → 未知（不报：字典句柄、切片等都合法）
                    _ => None,
                }
            }
            AstNode::SliceExpr(sl) => {
                let t = self.infer_expr(&sl.array);
                if let Some(s) = &sl.start {
                    self.infer_expr(s);
                }
                if let Some(e) = &sl.end {
                    self.infer_expr(e);
                }
                t
            }
            AstNode::TupleLiteralExpr(tup) => {
                let mut elems = Vec::with_capacity(tup.elements.len());
                for e in &tup.elements {
                    {
                        let t = self.infer_expr(e)?;
                        elems.push(t)
                    }
                }
                Some(TypeNode::TupleType(elems))
            }
            AstNode::DictNewExpr(dc) => {
                for (k, v) in &dc.entries {
                    self.infer_expr(k);
                    self.infer_expr(v);
                }
                let k = self
                    .resolve_type_node(&dc.key_type)
                    .unwrap_or_else(|| dc.key_type.clone());
                let v = self
                    .resolve_type_node(&dc.value_type)
                    .unwrap_or_else(|| dc.value_type.clone());
                Some(TypeNode::DictType(DictionaryType {
                    key_type: Box::new(k),
                    value_type: Box::new(v),
                }))
            }
            AstNode::ArrayLiteralExpr(al) => {
                let mut elem_ty: Inferred = None;
                let mut consistent = true;
                let mut elem_tys: Vec<Inferred> = Vec::with_capacity(al.elements.len());
                for (i, e) in al.elements.iter().enumerate() {
                    let t = self.infer_expr(e);
                    elem_tys.push(t.clone());
                    if i == 0 {
                        elem_ty = t;
                    } else if t != elem_ty {
                        consistent = false;
                    }
                }
                // 纯字面量数组的混族元素（[1, "a"]）有把握报；
                // 任一元素非字面量 → 整体沉默（宽容）
                self.check_pure_literal_array(al, &elem_tys);
                // 混合元素/未知元素 → 整体未知（不报错：宽容）
                match (consistent, elem_ty) {
                    (true, Some(t)) => Some(TypeNode::ArrayType(ArrayType {
                        element_type: Box::new(t),
                        size: Some(al.elements.len()),
                    })),
                    _ => None,
                }
            }
            AstNode::RangeExpr(r) => {
                self.infer_expr(&r.start);
                self.infer_expr(&r.end);
                None
            }
            AstNode::StringConcatExpr(sc) => {
                self.infer_expr(&sc.left);
                self.infer_expr(&sc.right);
                Some(TypeNode::BasicType(BasicType::String))
            }
            AstNode::AssignExpr(a) => self.check_assign(a),
            AstNode::StructInitExpr(sl) => self.check_struct_literal(sl),
            AstNode::AwaitExpr(w) => match self.infer_expr(&w.expression) {
                Some(TypeNode::FutureType(inner)) => self.resolve_type_node(&inner),
                t => t, // eager future：等待非未来值 = 原值
            },
            AstNode::SpawnExpr(g) => {
                self.infer_expr(&g.expression);
                None // 启动 f() 的值语义（future/句柄）依门控而定 → 未知
            }
            AstNode::AsyncBlockExpr(b) => {
                self.push_scope();
                for st in &b.body {
                    self.walk_stmt(st);
                }
                self.pop_scope();
                None
            }
            AstNode::ChannelNewExpr(c) => {
                if let Some(cap) = &c.capacity {
                    self.infer_expr(cap);
                }
                Some(TypeNode::ChannelType(ChannelType {
                    element_type: Box::new(c.element_type.clone()),
                }))
            }
            AstNode::ChannelSendExpr(s) => {
                self.infer_expr(&s.channel);
                self.infer_expr(&s.value);
                Some(TypeNode::BasicType(BasicType::Void))
            }
            AstNode::ChannelRecvExpr(r) => match self.infer_expr(&r.channel) {
                Some(TypeNode::ChannelType(c)) => self.resolve_type_node(&c.element_type),
                _ => None,
            },
            AstNode::SelectExpr(sel) => {
                let mut all_vals = sel.cases.iter().collect::<Vec<_>>();
                if let Some(d) = &sel.default_case {
                    all_vals.push(d);
                }
                if let Some(t) = &sel.timeout_case {
                    all_vals.push(t);
                }
                for case in all_vals {
                    self.push_scope();
                    match &case.kind {
                        SelectCaseKind::ChannelRecv { channel, variable } => {
                            let et = match self.infer_expr(channel) {
                                Some(TypeNode::ChannelType(c)) => {
                                    self.resolve_type_node(&c.element_type)
                                }
                                _ => None,
                            };
                            if let Some(v) = variable {
                                self.bind_var(v, et);
                            }
                        }
                        SelectCaseKind::ChannelSend { channel, value } => {
                            self.infer_expr(channel);
                            self.infer_expr(value);
                        }
                        SelectCaseKind::Timeout { ms } => {
                            self.infer_expr(ms);
                        }
                        SelectCaseKind::Default => {}
                    }
                    for st in &case.body {
                        self.walk_stmt(st);
                    }
                    self.pop_scope();
                }
                None
            }
            AstNode::AddrOfExpr(a) => {
                let t = self.infer_expr(&a.expression);
                t.map(|inner| {
                    TypeNode::PointerType(PointerType {
                        target_type: Box::new(inner),
                    })
                })
            }
            AstNode::DerefExpr(d) => match self.infer_expr(&d.expression) {
                Some(TypeNode::PointerType(p)) => self.resolve_type_node(&p.target_type),
                Some(TypeNode::RefType(r)) => self.resolve_type_node(&r.target_type),
                _ => None,
            },
            AstNode::ClosureExpr(c) => self.check_closure_with_expected(c, &[], None),
            AstNode::MatchExpr(m) => {
                if let Some(scrutinee) = self.infer_expr(&m.value) {
                    self.check_enum_match(m, &scrutinee);
                }
                let mut result: Inferred = None;
                for arm in &m.arms {
                    self.push_scope();
                    self.bind_pattern(&arm.pattern);
                    if let Some(g) = &arm.guard {
                        self.infer_expr(g);
                    }
                    let len = arm.body.len();
                    for (i, st) in arm.body.iter().enumerate() {
                        if i + 1 == len {
                            if let AstNode::ExprStmt(es) = st {
                                let t = self.infer_expr(&es.expression);
                                if result.is_none() {
                                    result = t;
                                }
                                continue;
                            }
                        }
                        self.walk_stmt(st);
                    }
                    self.pop_scope();
                }
                result
            }
            AstNode::IfStmt(if_s) => {
                self.infer_expr(&if_s.condition);
                let mut infer_branch = |stmts: &[AstNode]| -> Inferred {
                    self.push_scope();
                    let mut tail: Inferred = None;
                    let len = stmts.len();
                    for (i, st) in stmts.iter().enumerate() {
                        if i + 1 == len {
                            match st {
                                AstNode::ExprStmt(es) => {
                                    tail = self.infer_expr(&es.expression);
                                    continue;
                                }
                                AstNode::MatchExpr(_) | AstNode::IfStmt(_) => {
                                    tail = self.infer_expr(st);
                                    continue;
                                }
                                _ => {}
                            }
                        }
                        self.walk_stmt(st);
                    }
                    self.pop_scope();
                    tail
                };
                let then_ty = infer_branch(&if_s.then_branch);
                let else_ty = match if_s.else_branch.as_deref() {
                    Some(AstNode::BlockStmt(bs)) => infer_branch(&bs.statements),
                    Some(other @ AstNode::IfStmt(_)) => self.infer_expr(other),
                    _ => None,
                };
                then_ty.or(else_ty)
            }
            AstNode::FormatStringExpr(f) => {
                // 洞内表达式走正常检查，但只保留「未定义变量/未定义函数」
                // （家族比对暂不开——逐步开火纪律，见 检查模板串）
                self.check_template_string(f);
                Some(TypeNode::BasicType(BasicType::String))
            }
            // 声明类节点出现在表达式位置（理论不发生）→ 交语句处理器，返回未知
            other @ (AstNode::VarDecl(_) | AstNode::FnDecl(_)) => {
                self.walk_stmt(other);
                None
            }
            _ => None, // 其余未知节点 → 沉默
        }
    }

    pub(super) fn infer_binary(&mut self, b: &BinaryExpression) -> Inferred {
        let l = self.infer_expr(&b.left);
        let r = self.infer_expr(&b.right);
        use BinaryOperator::*;
        if matches!(b.operator, Eq | Ne | Gt | Lt | Ge | Le) {
            self.check_comparison_operands(b, &l, &r);
        }
        match b.operator {
            Eq | Ne | Gt | Lt | Ge | Le | And | Or => Some(TypeNode::BasicType(BasicType::Bool)),
            BitAnd | BitOr | BitXor | Shl | Shr => Some(TypeNode::BasicType(BasicType::Int)),
            Add | Sub | Mul | Div | Mod => {
                let is_str =
                    |t: &Inferred| matches!(t, Some(TypeNode::BasicType(BasicType::String)));
                let is_float =
                    |t: &Inferred| matches!(t, Some(TypeNode::BasicType(BasicType::Float)));
                if b.operator == Add && (is_str(&l) || is_str(&r)) {
                    // `+` 任一侧字符串 = 拼接（另一侧自动转字符串）
                    Some(TypeNode::BasicType(BasicType::String))
                } else if is_float(&l) || is_float(&r) {
                    Some(TypeNode::BasicType(BasicType::Float))
                } else if l.is_none() || r.is_none() {
                    None // 任一侧未知 → 结果未知（不猜整数，避免误导下游比对）
                } else {
                    Some(TypeNode::BasicType(BasicType::Int))
                }
            }
        }
    }

    /// 比较运算两侧一边字符串、一边数值（整数/浮点/布尔/字符）：codegen 会把
    /// 数值硬塞给 qi_runtime_string_compare，结局是「LLVM 模块校验失败」这种
    /// 内部错误。整数/浮点/布尔之间互比是合法的（codegen 会提升），不报。
    fn check_comparison_operands(&mut self, b: &BinaryExpression, l: &Inferred, r: &Inferred) {
        let (Some(lt), Some(rt)) = (l, r) else {
            return;
        };
        let (lf, rf) = (type_family(lt), type_family(rt));
        let mixed = (lf == TypeFamily::StringFamily && rf == TypeFamily::Numeric)
            || (lf == TypeFamily::Numeric && rf == TypeFamily::StringFamily);
        if !mixed {
            return;
        }
        let symbol = match b.operator {
            BinaryOperator::Eq => "==",
            BinaryOperator::Ne => "!=",
            BinaryOperator::Gt => ">",
            BinaryOperator::Lt => "<",
            BinaryOperator::Ge => ">=",
            _ => "<=",
        };
        self.report(TypeError::General {
            message: format!(
                "不能比较 {} 和 {}（`{}` 两边要是同一种类型，先转换再比，例如 整数转字符串(x)）",
                format_type_display(lt),
                format_type_display(rt),
                symbol
            ),
            span: b.span,
        });
    }

    pub(super) fn check_assign(&mut self, a: &AssignmentExpression) -> Inferred {
        self.check_match_value_position(&a.value, "赋值右值", a.span);
        let val_ty = self.infer_expr(&a.value);
        let val_is_lit = self.is_literal_origin(&a.value);
        let target_ty: Inferred = match a.target.as_ref() {
            AstNode::IdentExpr(id) => {
                let t = self.resolve_ident(id, true);
                // 常量重赋值：目标解析到 `常量` 绑定 → 报错（重入声明不走这里）
                if self.is_const_var(&id.name) {
                    self.report(TypeError::General {
                        message: format!("不能给常量 `{}` 重新赋值", id.name),
                        span: a.span,
                    });
                }
                // 维护字面量标记：字面量赋值 → 标记；句柄/调用结果覆写 → 清除
                self.mark_literal_var(&id.name, val_is_lit);
                t
            }
            other => self.infer_expr(other),
        };
        if let (Some(t), Some(v)) = (&target_ty, &val_ty) {
            self.report_scalar_fed_to_struct(
                t,
                v,
                || "赋值目标类型是".to_string(),
                "赋的值",
                a.span,
            );
        }
        if let (Some(t), Some(v), true) = (&target_ty, &val_ty, val_is_lit) {
            if !families_compatible(t, v) {
                self.report(TypeError::TypeMismatch {
                    expected: format!("赋值目标类型是 {}", format_type_display(t)),
                    actual: format!("赋的值却是 {}", format_type_display(v)),
                    span: a.span,
                });
            }
        }
        val_ty
    }

    pub(super) fn bind_pattern(&mut self, pat: &MatchPattern) {
        match pat {
            MatchPattern::Binding(n) => self.bind_var(n, None),
            MatchPattern::StructPattern { fields, .. } => {
                for (_, p) in fields {
                    self.bind_pattern(p);
                }
            }
            MatchPattern::EnumVariantPattern { bindings, .. } => {
                for p in bindings {
                    self.bind_pattern(p);
                }
            }
            MatchPattern::TuplePattern(ps)
            | MatchPattern::ArrayPattern(ps)
            | MatchPattern::OrPattern(ps) => {
                for p in ps {
                    self.bind_pattern(p);
                }
            }
            MatchPattern::RangePattern { start, end, .. } => {
                if let Some(s) = start {
                    self.infer_expr(s);
                }
                if let Some(e) = end {
                    self.infer_expr(e);
                }
            }
            MatchPattern::Literal(_) | MatchPattern::Wildcard => {}
        }
    }

    // ---------------------------------------------------------------------
    // 调用 / 成员访问
    // ---------------------------------------------------------------------

    /// 带上下文期望参数/返回类型的闭包体检查。
    /// 省略参数类型注解时优先使用 `expected_params[i]`；返回 `None`（闭包值本身类型保持沉默，
    /// 供需要知道闭包返回类型的高阶数组方法单独调用 `check_closure_return_type`）。
    pub(super) fn check_closure_with_expected(
        &mut self,
        c: &ClosureExpression,
        expected_params: &[Inferred],
        expected_ret: Inferred,
    ) -> Inferred {
        let _ = self.check_closure_and_infer_ret(c, expected_params, expected_ret);
        None
    }

    fn check_closure_and_infer_ret(
        &mut self,
        c: &ClosureExpression,
        expected_params: &[Inferred],
        expected_ret: Inferred,
    ) -> Inferred {
        let old_ret = self.curr_ret.take();
        let declared_ret = c
            .return_type
            .as_ref()
            .and_then(|t| self.resolve_type_node(t));
        self.curr_ret = declared_ret.clone().or(expected_ret);
        self.push_scope();
        for (i, p) in c.parameters.iter().enumerate() {
            let t = p
                .type_annotation
                .as_ref()
                .and_then(|a| self.resolve_type_node(a))
                .or_else(|| expected_params.get(i).cloned().flatten());
            self.bind_var(&p.name, t);
        }
        let mut inferred_ret: Inferred = declared_ret;
        for st in &c.body {
            if inferred_ret.is_none() {
                if let AstNode::ReturnStmt(ret) = st {
                    if let Some(val) = ret.value.as_deref() {
                        let vty = self.infer_expr(val);
                        if let Some(dt) = self.curr_ret.clone() {
                            if let Some(ref actual) = vty {
                                let target = match &dt {
                                    TypeNode::FutureType(inner) => inner.as_ref(),
                                    t => t,
                                };
                                self.report_scalar_fed_to_struct(
                                    target,
                                    actual,
                                    || "函数返回类型声明为".to_string(),
                                    "返回值",
                                    ret.span,
                                );
                            }
                        }
                        inferred_ret = vty;
                        continue;
                    }
                }
            }
            self.walk_stmt(st);
        }
        self.pop_scope();
        self.curr_ret = old_ret;
        inferred_ret
    }

    /// 推断实参列表，若已知形参签名为 `FnType` 则对闭包实参注入期望参数/返回类型。
    fn infer_call_args_with_sig(&mut self, args: &[AstNode], sig: Option<&FnSig>) -> Vec<Inferred> {
        args.iter()
            .enumerate()
            .map(|(i, a)| {
                if let (AstNode::ClosureExpr(cl), Some(s)) = (a, sig) {
                    if let Some(p) = s.params.get(i) {
                        if let Some(TypeNode::FnType(ft)) = p
                            .type_annotation
                            .as_ref()
                            .and_then(|t| self.resolve_type_node(t))
                        {
                            let exp_params: Vec<Inferred> = ft
                                .parameters
                                .iter()
                                .map(|pt| self.resolve_type_node(pt))
                                .collect();
                            let exp_ret = self.resolve_type_node(&ft.return_type);
                            return self.check_closure_with_expected(cl, &exp_params, exp_ret);
                        }
                    }
                }
                self.infer_expr(a)
            })
            .collect()
    }

    pub(super) fn check_fn_call(&mut self, call: &FunctionCallExpression) -> Inferred {
        let n = call.arguments.len();
        let callee = call.callee.trim_start_matches(':');

        // 若是唯一匹配的非内置用户函数调用，或有已知 FnType 签名，先取期望签名以支持闭包上下文参数类型推导
        let expected_sig: Option<FnSig> = if call.module_qualifier.is_none()
            && self.lookup_local(callee).is_none()
            && !self.global_var.contains_key(callee)
            && is_builtin_fn(callee).is_none()
        {
            self.fn_table.get(callee).and_then(|overloads| {
                let mut matched = overloads.iter().filter(|s| s.accepts_arity(n));
                match (matched.next(), matched.next()) {
                    (Some(sig), None) => Some(sig.clone()),
                    _ => None,
                }
            })
        } else {
            None
        };

        // 实参先各自推断一遍（收集类型 + 报实参内部的错）
        let arg_tys: Vec<Inferred> =
            self.infer_call_args_with_sig(&call.arguments, expected_sig.as_ref());

        // 模块限定调用（语法动作合成，如 数学.最大值）：查注册表，miss 沉默
        if let Some(q) = &call.module_qualifier {
            let module = self.mod_alias.get(q).cloned().unwrap_or_else(|| q.clone());
            if let Some((formal_params, ret)) = registry_sig(Some(&module), callee) {
                self.check_registry_args(
                    callee,
                    &formal_params,
                    &arg_tys,
                    &call.arguments,
                    call.span,
                );
                return registry_ret_conservative(&ret);
            }
            return None; // 模块限定：未播种来源，一律沉默
        }

        // 1) callee 是局部变量/全局变量（函数值间接调用）→ 沉默
        if self.lookup_local(callee).is_some() || self.global_var.contains_key(callee) {
            return match self
                .lookup_local(callee)
                .or_else(|| self.global_var.get(callee))
            {
                Some(Some(TypeNode::FnType(f))) => self.resolve_type_node(&f.return_type),
                _ => None,
            };
        }

        // 2) 内置函数（打印族/转换/同步/协程/AI 糖/构造子）。
        //    用户也定义了同名函数时两边解析有歧义（codegen 拦截顺序因名而异）
        //    → 整体沉默，只在两边都认识时不做任何硬校验。
        let builtin_val = is_builtin_fn(callee);
        let user_val = self.fn_table.get(callee).cloned();
        match (builtin_val, user_val) {
            (Some(_), Some(_)) => return None, // 同名歧义 → 沉默
            (Some(ret), None) => return ret,
            (None, Some(overloads)) => {
                // 3) 用户函数（全单元合并的重载集，按元数匹配）
                return self.check_against_sig(
                    callee,
                    &overloads,
                    n,
                    &arg_tys,
                    &call.arguments,
                    call.span,
                );
            }
            (None, None) => {}
        }

        // 4) 裸枚举变体构造：`有些(5)` → 枚举类型（载荷元数+类型可查：跨枚举重名沉默）
        if let Some(enum_name) = self.variant_owner.get(callee).cloned() {
            if !self.ambiguous_variants.contains(callee) {
                if let Some(&arity) = self
                    .variant_arity
                    .get(&(enum_name.clone(), callee.to_string()))
                {
                    if n != arity {
                        self.report(TypeError::FunctionCallError {
                            message: format!(
                                "枚举变体 '{}.{}' 载荷元数不匹配: 期望 {}, 实际 {}",
                                enum_name, callee, arity, n
                            ),
                            span: call.span,
                        });
                    } else {
                        self.check_variant_payload_types(
                            &enum_name,
                            callee,
                            &arg_tys,
                            &call.arguments,
                            call.span,
                        );
                    }
                }
            }
            return Some(TypeNode::CustomType(enum_name));
        }

        // 5) 类型名当构造器/静态调用、导入符号、类型参数 → 沉默
        if self.struct_table.contains_key(callee)
            || self.enum_table.contains_key(callee)
            || self.union_set.contains(callee)
            || self.imported_syms.contains(callee)
            || self.current_type_params.contains(callee)
        {
            return None;
        }

        // 6) 无限定标准库回退（镜像 codegen 尝试无限定标准库）
        if let Some((formal_params, ret)) = registry_sig(None, callee) {
            self.check_registry_args(callee, &formal_params, &arg_tys, &call.arguments, call.span);
            return registry_ret_conservative(&ret);
        }

        // 6.5) 中文属格单层方法调用兜底：`客人的简介()` / `自身的介绍()` / `文本的去空白()`
        if callee.contains('的') {
            let de_len = '的'.len_utf8();
            for (pos, ch) in callee.char_indices() {
                if ch != '的' || pos == 0 {
                    continue;
                }
                let head = &callee[..pos];
                let method = &callee[pos + de_len..];
                if method.is_empty() {
                    continue;
                }
                if self.lookup_local(head).is_some() || self.global_var.contains_key(head) {
                    let mc = MethodCallExpression {
                        object: Box::new(AstNode::IdentExpr(IdentifierExpression {
                            name: head.to_string(),
                            span: call.span,
                        })),
                        method_name: method.to_string(),
                        arguments: call.arguments.clone(),
                        span: call.span,
                    };
                    return self.check_method_call_with_args(&mc, Some(arg_tys));
                }
            }
        }

        // 7) 哪个来源都不认识 → 有把握报未定义
        self.report(TypeError::FunctionCallError {
            message: format!("未定义的函数 '{}'", callee),
            span: call.span,
        });
        None
    }

    /// 标准库（注册表）调用的实参检查。
    ///
    /// 之前这条路只取返回类型、完全不看实参，于是
    /// `数组长度(某个 数组<字符串>)` 这种把类型化数组喂给 JSON 句柄形参的写法
    /// 既不报错也不工作，静默返回 0 —— 属于最难查的一类 bug。
    /// 注册表函数都是定长的，顺带把元数也校上：少传实参在 codegen 那边会拿到
    /// 垃圾寄存器，运行时随机段错误。
    pub(super) fn check_registry_args(
        &mut self,
        nm: &str,
        formal_params: &[String],
        arg_tys: &[Inferred],
        arg_nodes: &[AstNode],
        span: crate::lexer::Span,
    ) {
        if arg_tys.len() != formal_params.len() {
            self.report(TypeError::FunctionCallError {
                message: format!(
                    "标准库函数 '{}' 参数数量不匹配: 期望 {}, 实际 {}",
                    nm,
                    formal_params.len(),
                    arg_tys.len()
                ),
                span,
            });
            return;
        }
        // 与用户函数同一把尺子：只对「有把握来源」的实参比对家族，句柄惯用法沉默。
        //
        // **例外：已知结构体喂给标量形参**（取查询(上下文值, "k") 这种）——
        // 那一类跟来源有没有把握无关，一个结构体值不可能是字符串/数字/数组。
        // 家族矩阵把结构体归入「沉默」放过了它，而它编译得过、运行时静默返回空。
        for (i, at) in arg_tys.iter().enumerate() {
            if let (Some(pt), Some(a)) = (registry_param_conservative(&formal_params[i]), at) {
                if self.check_struct_fed_to_scalar(&pt, a) {
                    self.report(TypeError::TypeMismatch {
                        expected: format!(
                            "标准库函数 '{}' 第 {} 个参数期望 {}",
                            nm,
                            i + 1,
                            format_type_display(&pt)
                        ),
                        actual: format!("实参却是结构体 {}", format_type_display(a)),
                        span,
                    });
                    continue;
                }
            }
            if !arg_nodes
                .get(i)
                .map(|n| self.is_literal_origin(n))
                .unwrap_or(false)
            {
                continue;
            }
            if let (Some(pt), Some(a)) = (registry_param_conservative(&formal_params[i]), at) {
                if !families_compatible(&pt, a) {
                    self.report(TypeError::TypeMismatch {
                        expected: format!(
                            "标准库函数 '{}' 第 {} 个参数期望 {}",
                            nm,
                            i + 1,
                            format_type_display(&pt)
                        ),
                        actual: format!("实参却是 {}", format_type_display(a)),
                        span,
                    });
                }
            }
        }
    }

    /// 按用户函数重载集检查元数与（有把握的）实参类型，返回推断的返回类型。
    pub(super) fn check_against_sig(
        &mut self,
        nm: &str,
        overloads: &[FnSig],
        n: usize,
        arg_tys: &[Inferred],
        arg_nodes: &[AstNode],
        span: crate::lexer::Span,
    ) -> Inferred {
        let matched: Vec<&FnSig> = overloads.iter().filter(|s| s.accepts_arity(n)).collect();
        if matched.is_empty() {
            // 全单元没有任何一个重载吃这个元数 → 有把握报（默认值/变参已计入）
            let arity_set: Vec<String> = overloads
                .iter()
                .map(|s| s.params.len().to_string())
                .collect();
            self.report(TypeError::FunctionCallError {
                message: format!(
                    "函数 '{}' 参数数量不匹配: 期望 {}, 实际 {}",
                    nm,
                    arity_set.join("/"),
                    n
                ),
                span,
            });
            return None;
        }
        // 恰好一个候选时才做实参类型比对（多候选 → 类型检查沉默，只用返回类型交集）
        if matched.len() == 1 {
            let sig = matched[0];
            let old_type_params = std::mem::replace(
                &mut self.current_type_params,
                sig.type_params.iter().cloned().collect(),
            );
            for (i, at) in arg_tys.iter().enumerate().take(sig.params.len()) {
                let formal_tys = sig.params[i]
                    .type_annotation
                    .as_ref()
                    .and_then(|t| self.resolve_type_node(t));

                // **已知结构体喂给标量形参** —— 跟来源有没有把握无关，
                // 一个结构体值不可能是字符串/数字/数组。真事：
                //   取查询(上下文值, "saved")   // 形参 字符串，实参 上下文
                // 编译得过，运行时恒返回空串，页面表现是「已保存」永远不出现，
                // 而 cookie 其实存对了 —— 没有任何报错。
                if let (Some(pt), Some(a)) = (formal_tys.clone(), at.clone()) {
                    if self.check_struct_fed_to_scalar(&pt, &a) {
                        self.report(TypeError::TypeMismatch {
                            expected: format!(
                                "函数 '{}' 第 {} 个参数期望 {}",
                                nm,
                                i + 1,
                                format_type_display(&pt)
                            ),
                            actual: format!("实参却是结构体 {}", format_type_display(&a)),
                            span,
                        });
                        continue;
                    }
                    if !sig.params[i].is_variadic
                        && self.report_scalar_fed_to_struct(
                            &pt,
                            &a,
                            || format!("函数 '{}' 第 {} 个参数期望", nm, i + 1),
                            "实参",
                            span,
                        )
                    {
                        continue;
                    }
                }

                // 其余：只对字面量来源的实参做家族比对（句柄惯用法沉默）
                if !arg_nodes
                    .get(i)
                    .map(|n| self.is_literal_origin(n))
                    .unwrap_or(false)
                {
                    continue;
                }
                if let (Some(pt), Some(a)) = (formal_tys, at) {
                    if !families_compatible(&pt, a) {
                        self.report(TypeError::TypeMismatch {
                            expected: format!(
                                "函数 '{}' 第 {} 个参数期望 {}",
                                nm,
                                i + 1,
                                format_type_display(&pt)
                            ),
                            actual: format!("实参却是 {}", format_type_display(a)),
                            span,
                        });
                    }
                }
            }
            self.current_type_params = old_type_params;
        } else {
            // 多候选：仅当**全部**候选在某实参位都期望同一家族时才比对（谨慎开火）
            self.check_multi_candidate_args(nm, &matched, arg_tys, arg_nodes, span);
        }
        // 返回类型：所有元数匹配的候选一致才采信
        let mut ret: Option<Inferred> = None;
        for sig in &matched {
            let old_type_params = std::mem::replace(
                &mut self.current_type_params,
                sig.type_params.iter().cloned().collect(),
            );
            let rt = sig.ret.as_ref().and_then(|t| self.resolve_type_node(t));
            self.current_type_params = old_type_params;
            match &ret {
                None => ret = Some(rt),
                Some(prev) if *prev == rt => {}
                Some(_) => return None, // 候选返回类型不一致 → 未知
            }
        }
        ret.flatten()
    }

    pub(super) fn check_method_call(&mut self, mc: &MethodCallExpression) -> Inferred {
        self.check_method_call_with_args(mc, None)
    }

    fn check_method_call_with_args(
        &mut self,
        mc: &MethodCallExpression,
        pre_inferred_args: Option<Vec<Inferred>>,
    ) -> Inferred {
        let method = mc.method_name.trim_start_matches(':');

        // 接收者是「裸标识符且不是变量」→ 模块/包/类型的限定调用
        if let AstNode::IdentExpr(id) = mc.object.as_ref() {
            let is_var =
                self.lookup_local(&id.name).is_some() || self.global_var.contains_key(&id.name);
            if !is_var {
                let arg_tys: Vec<Inferred> = pre_inferred_args
                    .unwrap_or_else(|| mc.arguments.iter().map(|a| self.infer_expr(a)).collect());
                return self.check_qualified_call(
                    &id.name,
                    method,
                    &mc.arguments,
                    &arg_tys,
                    mc.span,
                );
            }
        }

        // 值接收者：obj.方法(...)
        let obj_ty = self.infer_expr(&mc.object);
        if let Some(receiver) = &obj_ty {
            self.check_method_exists(mc, receiver, method);
        }

        // 数组高阶方法（.映射 / .过滤 / .归约）：在推断闭包实参时注入元素与累计期望类型
        if let Some(TypeNode::ArrayType(at)) = &obj_ty {
            let elem_ty = self.resolve_type_node(&at.element_type);
            match method {
                "映射" if mc.arguments.len() == 1 => {
                    if let Some(AstNode::ClosureExpr(cl)) = mc.arguments.first() {
                        if pre_inferred_args.is_none() {
                            let ret = self.check_closure_and_infer_ret(cl, &[elem_ty], None);
                            return ret.map(|r| {
                                TypeNode::ArrayType(ArrayType {
                                    element_type: Box::new(r),
                                    size: None,
                                })
                            });
                        }
                    } else if pre_inferred_args.is_none() {
                        self.infer_expr(&mc.arguments[0]);
                    }
                    return None;
                }
                "过滤" if mc.arguments.len() == 1 => {
                    if let Some(AstNode::ClosureExpr(cl)) = mc.arguments.first() {
                        if pre_inferred_args.is_none() {
                            let _ = self.check_closure_with_expected(
                                cl,
                                &[elem_ty.clone()],
                                Some(TypeNode::BasicType(BasicType::Bool)),
                            );
                        }
                    } else if pre_inferred_args.is_none() {
                        self.infer_expr(&mc.arguments[0]);
                    }
                    return elem_ty.map(|e| {
                        TypeNode::ArrayType(ArrayType {
                            element_type: Box::new(e),
                            size: None,
                        })
                    });
                }
                "归约" if mc.arguments.len() == 2 => {
                    let init_ty = match pre_inferred_args {
                        Some(ref pre) => pre.first().cloned().flatten(),
                        None => self.infer_expr(&mc.arguments[0]),
                    };
                    if let Some(AstNode::ClosureExpr(cl)) = mc.arguments.get(1) {
                        if pre_inferred_args.is_none() {
                            let _ = self.check_closure_with_expected(
                                cl,
                                &[init_ty.clone(), elem_ty],
                                init_ty.clone(),
                            );
                        }
                    } else if pre_inferred_args.is_none() {
                        self.infer_expr(&mc.arguments[1]);
                    }
                    return init_ty;
                }
                _ => {}
            }
        }

        // 查找结构体方法签名（含通过类型别名附加的方法），用于向闭包实参注入期望类型
        let struct_method_overloads: Option<Vec<FnSig>> = match &obj_ty {
            Some(TypeNode::CustomType(nm)) => {
                if let Some(v) = self.type_methods.get(&(nm.clone(), method.to_string())) {
                    Some(v.clone())
                } else {
                    self.type_methods.iter().find_map(|((ty, m), v)| {
                        if m == method
                            && matches!(
                                self.resolve_type_node(&TypeNode::CustomType(ty.clone())),
                                Some(TypeNode::CustomType(resolved)) if resolved == *nm
                            )
                        {
                            Some(v.clone())
                        } else {
                            None
                        }
                    })
                }
            }
            _ => None,
        };
        let expected_method_sig: Option<FnSig> = struct_method_overloads.as_ref().and_then(|ov| {
            let n = mc.arguments.len();
            let mut matched = ov.iter().filter(|s| s.accepts_arity(n));
            match (matched.next(), matched.next()) {
                (Some(sig), None) => Some(sig.clone()),
                _ => None,
            }
        });
        let arg_tys: Vec<Inferred> = pre_inferred_args.unwrap_or_else(|| {
            self.infer_call_args_with_sig(&mc.arguments, expected_method_sig.as_ref())
        });

        match obj_ty {
            Some(TypeNode::DictType(d)) => match method {
                "包含" | "存在" | "删除" => Some(TypeNode::BasicType(BasicType::Bool)),
                "清空" => Some(TypeNode::BasicType(BasicType::Void)),
                "键" => self.resolve_type_node(&d.key_type).map(|k| {
                    TypeNode::ArrayType(ArrayType {
                        element_type: Box::new(k),
                        size: None,
                    })
                }),
                "值" => self.resolve_type_node(&d.value_type).map(|v| {
                    TypeNode::ArrayType(ArrayType {
                        element_type: Box::new(v),
                        size: None,
                    })
                }),
                "获取" => self.resolve_type_node(&d.value_type),
                _ => None,
            },
            Some(TypeNode::CustomType(_)) => {
                match struct_method_overloads {
                    Some(overloads) => {
                        let n = mc.arguments.len();
                        // 本单元声明的方法：元数有把握可查（默认值/变参已计入）
                        if !overloads.iter().any(|s| s.accepts_arity(n)) {
                            let arity_set: Vec<String> = overloads
                                .iter()
                                .map(|s| s.params.len().to_string())
                                .collect();
                            self.report(TypeError::FunctionCallError {
                                message: format!(
                                    "方法 '{}' 参数数量不匹配: 期望 {}, 实际 {}",
                                    method,
                                    arity_set.join("/"),
                                    n
                                ),
                                span: mc.span,
                            });
                            return None;
                        }
                        // 恰好一个候选时才比对「标量当结构体」
                        let mut matched = overloads.iter().filter(|s| s.accepts_arity(n));
                        if let (Some(sig), None) = (matched.next(), matched.next()) {
                            let old = std::mem::replace(
                                &mut self.current_type_params,
                                sig.type_params.iter().cloned().collect(),
                            );
                            for (i, (p, at)) in sig.params.iter().zip(&arg_tys).enumerate() {
                                let formal = p
                                    .type_annotation
                                    .as_ref()
                                    .and_then(|t| self.resolve_type_node(t));
                                if let (Some(pt), Some(a), false) = (&formal, at, p.is_variadic) {
                                    self.report_scalar_fed_to_struct(
                                        pt,
                                        a,
                                        || format!("方法 '{}' 第 {} 个参数期望", method, i + 1),
                                        "实参",
                                        mc.span,
                                    );
                                }
                            }
                            self.current_type_params = old;
                        }
                        // 返回类型：元数匹配的候选一致才采信
                        let mut ret: Option<Inferred> = None;
                        for sig in overloads.iter().filter(|s| s.accepts_arity(n)) {
                            let rt = sig.ret.as_ref().and_then(|t| self.resolve_type_node(t));
                            match &ret {
                                None => ret = Some(rt),
                                Some(prev) if *prev == rt => {}
                                Some(_) => return None,
                            }
                        }
                        ret.flatten()
                    }
                    None => None, // 特性方法/嵌入方法/内建通用方法 → 沉默
                }
            }
            // 可增长数组：`甲.弹出()` → 元素类型（`添加` 无返回值，沉默即可）
            Some(TypeNode::ArrayType(at)) if method == "弹出" && mc.arguments.is_empty() => {
                self.resolve_type_node(&at.element_type)
            }
            // 原生字符串 SVO 规范方法
            Some(TypeNode::BasicType(BasicType::String)) => match method {
                "包含" | "开头是" | "结尾是" | "为空" => {
                    Some(TypeNode::BasicType(BasicType::Bool))
                }
                "查找" | "字节查找" | "长度" | "字节数" | "字数" => {
                    Some(TypeNode::BasicType(BasicType::Int))
                }
                "替换" | "去空白" | "转大写" | "转小写" | "取字" => {
                    Some(TypeNode::BasicType(BasicType::String))
                }
                "切分" | "字符数组" => Some(TypeNode::ArrayType(ArrayType {
                    element_type: Box::new(TypeNode::BasicType(BasicType::String)),
                    size: None,
                })),
                _ => None,
            },
            _ => None, // 其他句柄/扩展方法 → 沉默
        }
    }

    /// `包.函数(...)` 的「标量当结构体」检查；调用方保证函数名全单元唯一且非泛型。
    fn check_qualified_struct_args(
        &mut self,
        name: &str,
        sig: &FnSig,
        arg_tys: &[Inferred],
        span: crate::lexer::Span,
    ) {
        if !sig.accepts_arity(arg_tys.len()) {
            return;
        }
        for (i, (p, at)) in sig.params.iter().zip(arg_tys).enumerate() {
            let formal = p
                .type_annotation
                .as_ref()
                .and_then(|t| self.resolve_type_node(t));
            if let (Some(pt), Some(a), false) = (&formal, at, p.is_variadic) {
                self.report_scalar_fed_to_struct(
                    pt,
                    a,
                    || format!("函数 '{}' 第 {} 个参数期望", name, i + 1),
                    "实参",
                    span,
                );
            }
        }
    }

    /// 「模块名/包别名/类型名 . 方法」限定调用的解析（实参已由调用方推断）。
    pub(super) fn check_qualified_call(
        &mut self,
        receiver: &str,
        method: &str,
        arg_nodes: &[AstNode],
        arg_tys: &[Inferred],
        span: crate::lexer::Span,
    ) -> Inferred {
        let n = arg_nodes.len();
        // 显式导入的用户包（非标准库别名）优先于同名标准库裸名回退（如 `导入 CLI;`）
        if !self.mod_alias.contains_key(receiver) && self.opaque_aliases.contains(receiver) {
            if let Some(overloads) = self.fn_table.get(method) {
                if overloads.len() == 1 && overloads[0].type_params.is_empty() {
                    let sig = overloads[0].clone();
                    self.check_qualified_struct_args(method, &sig, arg_tys, span);
                    return sig.ret;
                }
            }
            return None;
        }
        let reg = stdlib_registry();
        // ① 标准库：别名 → 模块名；或裸模块名直用（无需导入，镜像 codegen）
        let module = self
            .mod_alias
            .get(receiver)
            .cloned()
            .unwrap_or_else(|| receiver.to_string());
        if let Some(f) = reg
            .get_function(&module, method)
            .or_else(|| reg.get_function(&format!("标准库.{}", module), method))
        {
            let (formal_params, ret) = (f.param_types.clone(), f.return_type.clone());
            self.check_registry_args(method, &formal_params, arg_tys, arg_nodes, span);
            return registry_ret_conservative(&ret);
        }
        // 模块在注册表里存在但函数没查到 → 注册表可能不全，沉默
        if reg.has_module(&module) || reg.has_module(&format!("标准库.{}", module)) {
            return None;
        }
        // ② 用户包限定：`家庭.建库(...)` / `检索.构建(...)` —— 包函数已随
        //    collect_programs 进入编译单元 → 查合并函数表；miss 沉默（可能是再导出）
        if self.opaque_aliases.contains(receiver) || self.pkg_names.contains(receiver) {
            if let Some(overloads) = self.fn_table.get(method) {
                // 只取返回类型 + 「标量当结构体」（不做元数/家族校验：跨包重名合并有歧义）
                if overloads.len() == 1 && overloads[0].type_params.is_empty() {
                    let sig = overloads[0].clone();
                    self.check_qualified_struct_args(method, &sig, arg_tys, span);
                    return sig.ret;
                }
            }
            return None;
        }
        // ③ 枚举静态：`枚举名.变体(...)`（带载荷构造，载荷元数可查）
        if self.enum_table.contains_key(receiver) {
            let is_variant = self
                .enum_table
                .get(receiver)
                .map(|variant_set| variant_set.contains(method))
                .unwrap_or(false);
            if is_variant {
                let arity = self
                    .variant_arity
                    .get(&(receiver.to_string(), method.to_string()))
                    .copied();
                if let Some(arity) = arity {
                    if n != arity {
                        self.report(TypeError::FunctionCallError {
                            message: format!(
                                "枚举变体 '{}.{}' 载荷元数不匹配: 期望 {}, 实际 {}",
                                receiver, method, arity, n
                            ),
                            span,
                        });
                    } else {
                        self.check_variant_payload_types(
                            receiver, method, arg_tys, arg_nodes, span,
                        );
                    }
                }
            }
            return Some(TypeNode::CustomType(receiver.to_string()));
        }
        // ④ 类型静态方法：`结构体::关联函数(...)` / `未来::就绪(...)` 等 → 沉默
        //   （含一切解析不到的裸接收者：可能是未登记包的别名——绝不报未定义变量）
        None
    }

    pub(super) fn check_field_access(&mut self, fa: &FieldAccessExpression) -> Inferred {
        // 接收者是裸标识符且非变量：枚举变体 / 模块成员 / 类型静态 → 特殊处理
        if let AstNode::IdentExpr(id) = fa.object.as_ref() {
            let is_var =
                self.lookup_local(&id.name).is_some() || self.global_var.contains_key(&id.name);
            if !is_var {
                // 枚举变体值：颜色.红
                if self.enum_table.contains_key(&id.name) {
                    return Some(TypeNode::CustomType(id.name.clone()));
                }
                // 模块常量/包成员/类型静态/未知裸名 → 沉默未知
                return None;
            }
        }
        let obj_ty = self.infer_expr(&fa.object);
        match obj_ty {
            Some(TypeNode::DictType(_)) if fa.field == "长度" => {
                Some(TypeNode::BasicType(BasicType::Int))
            }
            Some(TypeNode::TupleType(elems)) => {
                if let Ok(idx) = fa.field.parse::<usize>() {
                    elems.get(idx).and_then(|t| self.resolve_type_node(t))
                } else {
                    None
                }
            }
            Some(TypeNode::CustomType(nm)) => {
                if let Some(info) = self.lookup_struct_info(&nm).cloned() {
                    // 字段集封闭（无嵌入、非泛型）时才做字段名检查
                    if let Some(f) = info.field.iter().find(|f| f.name == fa.field) {
                        let t = f.type_annotation.clone();
                        // 泛型结构体的字段类型可能含类型参数 → 借类型参数环境判定
                        let old = std::mem::replace(
                            &mut self.current_type_params,
                            info.type_params.iter().cloned().collect(),
                        );
                        let r = self.resolve_type_node(&t);
                        self.current_type_params = old;
                        r
                    } else if !info.has_embedded && info.type_params.is_empty() {
                        self.report(TypeError::General {
                            message: format!("结构体 '{}' 没有字段 '{}'", nm, fa.field),
                            span: fa.span,
                        });
                        None
                    } else {
                        None // 嵌入字段/泛型 → 字段集不封闭，沉默
                    }
                } else {
                    None // 枚举值的 .字段？（如变体载荷访问）→ 沉默
                }
            }
            // 数组/列表的 .长度 属性
            Some(TypeNode::ArrayType(_) | TypeNode::ListType(_)) if fa.field == "长度" => {
                Some(TypeNode::BasicType(BasicType::Int))
            }
            // 字符串属性：.长度 / .字节数 / .字数 / .为空
            Some(TypeNode::BasicType(BasicType::String)) => match fa.field.as_str() {
                "长度" | "字节数" | "字数" => Some(TypeNode::BasicType(BasicType::Int)),
                "为空" => Some(TypeNode::BasicType(BasicType::Bool)),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn check_struct_literal(&mut self, sl: &StructLiteralExpression) -> Inferred {
        // spread 基值先推断一遍（捕获未定义变量等；类型是否一致交由 codegen 报错）。
        if let Some(base) = &sl.spread_base {
            let _ = self.infer_expr(base);
        }
        // 字段值先各自推断
        let val_ty: Vec<Inferred> = sl
            .fields
            .iter()
            .map(|f| {
                self.check_match_value_position(
                    &f.value,
                    &format!("字段 `{}` 的初值", f.name),
                    sl.span,
                );
                self.infer_expr(&f.value)
            })
            .collect();

        let info = match self.lookup_struct_info(&sl.struct_name) {
            Some(i) => i,
            None => {
                // 导入符号/联合体/类型参数/内建泛型包装 → 沉默；其余报未定义
                if self.imported_syms.contains(&sl.struct_name)
                    || self.union_set.contains(&sl.struct_name)
                    || self.current_type_params.contains(&sl.struct_name)
                    || matches!(sl.struct_name.as_str(), "选项" | "结果" | "未来" | "通道")
                {
                    return None;
                }
                self.report(TypeError::General {
                    message: format!("未定义的结构体类型 '{}'", sl.struct_name),
                    span: sl.span,
                });
                return None;
            }
        };

        // 字段集封闭（无嵌入）时检查字段名；类型比对只对具体基础类型字段做
        let closed_ty = !info.has_embedded;
        let field_table: Vec<(String, TypeNode)> = info
            .field
            .iter()
            .map(|f| (f.name.clone(), f.type_annotation.clone()))
            .collect();
        let struct_type_params: HashSet<String> = info.type_params.iter().cloned().collect();

        for (fv, vt) in sl.fields.iter().zip(val_ty.iter()) {
            match field_table.iter().find(|(n, _)| *n == fv.name) {
                Some((_, ft)) => {
                    // 字段类型含该结构体的类型参数 → 沉默
                    let old = std::mem::replace(
                        &mut self.current_type_params,
                        struct_type_params.clone(),
                    );
                    let known_field_ty = self.resolve_type_node(ft);
                    self.current_type_params = old;
                    if let (Some(ft), Some(vt)) = (&known_field_ty, vt) {
                        self.report_scalar_fed_to_struct(
                            ft,
                            vt,
                            || format!("结构体 '{}' 字段 '{}' 声明为", sl.struct_name, fv.name),
                            "字段值",
                            fv.span,
                        );
                    }
                    // 只对字面量来源的字段值做家族比对（句柄惯用法沉默）
                    if !self.is_literal_origin(&fv.value) {
                        continue;
                    }
                    if let (Some(ft), Some(vt)) = (known_field_ty, vt) {
                        if !families_compatible(&ft, vt) {
                            self.report(TypeError::TypeMismatch {
                                expected: format!(
                                    "结构体 '{}' 字段 '{}' 声明为 {}",
                                    sl.struct_name,
                                    fv.name,
                                    format_type_display(&ft)
                                ),
                                actual: format!("字面量值却是 {}", format_type_display(vt)),
                                span: fv.span,
                            });
                        }
                    }
                }
                None if closed_ty => {
                    self.report(TypeError::General {
                        message: format!("结构体 '{}' 没有字段 '{}'", sl.struct_name, fv.name),
                        span: fv.span,
                    });
                }
                None => {}
            }
        }

        self.resolve_type_node(&TypeNode::CustomType(sl.struct_name.clone()))
            .or_else(|| Some(TypeNode::CustomType(sl.struct_name.clone())))
    }

    /// Check that a `匹配` expression used in a value-consuming position actually
    /// yields a value, mirroring codegen's `emit_match` / `emit_match_arm_body` /
    /// `merge_match_arm_values` rules so `qi check` catches `初值无值` / `返回表达式无值`
    /// before codegen.
    pub(super) fn check_match_value_position(
        &mut self,
        expr: &AstNode,
        context_desc: &str,
        span: crate::lexer::Span,
    ) {
        let AstNode::MatchExpr(m) = expr else {
            return;
        };
        let (yielding_arms, has_empty_arm, has_return) = self.analyze_match_value_arms(m);
        if yielding_arms == 0 {
            let message = if has_return {
                format!(
                    "{} 中的 `匹配` 表达式没有产出值（分支里写了 `返回` 会直接从外层函数返回；若要让 `匹配` 作为值表达式，请直接写 `模式 => 值` 或块尾表达式，不要写 `返回`）",
                    context_desc
                )
            } else {
                format!("{} 中的 `匹配` 表达式没有分支产出值", context_desc)
            };
            self.report(TypeError::General { message, span });
        } else if has_empty_arm {
            self.report(TypeError::General {
                message: format!(
                    "{} 中的 `匹配` 表达式存在未产出值的分支（每个未终结分支末尾都需要一个值表达式）",
                    context_desc
                ),
                span,
            });
        }
    }

    fn analyze_match_value_arms(&self, m: &MatchExpression) -> (usize, bool, bool) {
        let mut yielding_arms = 0usize;
        let mut has_empty_arm = false;
        let mut has_return = false;

        for arm in &m.arms {
            if return_paths::block_contains_return(&arm.body) {
                has_return = true;
            }
            if return_paths::block_terminates_or_jumps(&arm.body) {
                continue;
            }
            match arm.body.last() {
                Some(AstNode::ExprStmt(es)) => match es.expression.as_ref() {
                    AstNode::MatchExpr(inner) => {
                        let (inner_yields, inner_empty, inner_ret) =
                            self.analyze_match_value_arms(inner);
                        has_return |= inner_ret;
                        if inner_yields == 0 || inner_empty {
                            has_empty_arm = true;
                        } else {
                            yielding_arms += 1;
                        }
                    }
                    other => {
                        if self.expr_is_known_void(other) {
                            has_empty_arm = true;
                        } else {
                            yielding_arms += 1;
                        }
                    }
                },
                _ => {
                    has_empty_arm = true;
                }
            }
        }
        (yielding_arms, has_empty_arm, has_return)
    }

    /// Pure, side-effect-free check for expressions known to return `Void` in codegen.
    /// Unknown expressions conservatively return `false` to preserve zero false positives.
    fn expr_is_known_void(&self, expr: &AstNode) -> bool {
        match expr {
            AstNode::ChannelSendExpr(_) => true,
            AstNode::CallExpr(call) => {
                if matches!(call.callee.as_str(), "打印" | "打印行") {
                    return true;
                }
                if let Some(cands) = self.fn_table.get(&call.callee) {
                    if !cands.is_empty()
                        && cands.iter().all(|sig| {
                            matches!(sig.ret, Some(TypeNode::BasicType(BasicType::Void)))
                        })
                    {
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod match_value_tests {
    use crate::parser::Parser;
    use crate::semantic::analyze_unit;

    fn check_source(src: &str) -> Vec<String> {
        let prog = Parser::new()
            .parse_source(src)
            .expect("source should parse");
        analyze_unit(&[prog])
            .into_iter()
            .map(|e| e.to_string())
            .collect()
    }

    #[test]
    fn rejects_match_value_with_return_in_arms() {
        let errs = check_source(
            r#"
包 主程序;
函数 测试(方向: 字符串): 字符串 {
    变量 符号: 字符串 = 匹配 方向 {
        "收入" => { 返回 "+"; }
        _ => { 返回 "-"; }
    };
    返回 符号;
}
"#,
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("没有产出值") && e.contains("返回")),
            "expected match value error, got: {:?}",
            errs
        );
    }

    #[test]
    fn rejects_match_value_with_empty_or_void_arm() {
        let errs = check_source(
            r#"
包 主程序;
函数 测试(n: 整数): 字符串 {
    变量 符号: 字符串 = 匹配 n {
        1 => { 打印行("hi"); }
        _ => "-"
    };
    返回 符号;
}
"#,
        );
        assert!(
            errs.iter().any(|e| e.contains("存在未产出值的分支")),
            "expected empty arm error, got: {:?}",
            errs
        );
    }

    #[test]
    fn rejects_return_of_non_yielding_match() {
        let errs = check_source(
            r#"
包 主程序;
函数 测试(n: 整数): 整数 {
    返回 匹配 n {
        1 => { 返回 10; }
        _ => { 返回 20; }
    };
}
"#,
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("返回表达式") && e.contains("没有产出值")),
            "expected return match value error, got: {:?}",
            errs
        );
    }

    #[test]
    fn accepts_valid_match_value_and_statement_match() {
        let errs = check_source(
            r#"
包 主程序;
函数 合法值匹配(n: 整数): 字符串 {
    变量 a: 字符串 = 匹配 n {
        0 => { 抛出 "坏"; }
        1 => {
            变量 暂 = "+";
            暂;
        }
        _ => "-"
    };
    返回 a;
}
函数 合法语句匹配(n: 整数): 字符串 {
    匹配 n {
        1 => { 返回 "+"; }
        _ => { 返回 "-"; }
    }
}
"#,
        );
        assert!(errs.is_empty(), "expected no errors, got: {:?}", errs);
    }
}
