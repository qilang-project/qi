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
            AstNode::字面量表达式(l) => Some(match &l.value {
                LiteralValue::整数(_) => TypeNode::基础类型(BasicType::整数),
                LiteralValue::浮点数(_) => TypeNode::基础类型(BasicType::浮点数),
                LiteralValue::字符串(_) => TypeNode::基础类型(BasicType::字符串),
                LiteralValue::布尔(_) => TypeNode::基础类型(BasicType::布尔),
                LiteralValue::字符(_) => TypeNode::基础类型(BasicType::字符),
            }),
            AstNode::标识符表达式(id) => self.resolve_ident(id, true),
            AstNode::二元操作表达式(b) => self.infer_binary(b),
            AstNode::一元操作表达式(u) => {
                let t = self.infer_expr(&u.operand);
                match u.operator {
                    UnaryOperator::非 => Some(TypeNode::基础类型(BasicType::布尔)),
                    _ => t,
                }
            }
            AstNode::类型转换表达式(c) => {
                self.infer_expr(&c.expression);
                // `x 作为 T`：codegen 容许很多转换，这里不校验，结果就是 T
                self.resolve_type_node(&c.target_type)
            }
            AstNode::函数调用表达式(call) => self.check_fn_call(call),
            AstNode::间接调用表达式(ic) => {
                let ct = self.infer_expr(&ic.callee);
                for a in &ic.arguments {
                    self.infer_expr(a);
                }
                match ct {
                    Some(TypeNode::函数类型(ft)) => self.resolve_type_node(&ft.return_type),
                    _ => None,
                }
            }
            AstNode::尝试传播表达式(tp) => {
                let inner = self.infer_expr(&tp.expression);
                match inner {
                    Some(TypeNode::结果类型(rt)) => self.resolve_type_node(&rt.ok_type),
                    Some(TypeNode::选项类型(ot)) => self.resolve_type_node(&ot.inner_type),
                    _ => None,
                }
            }
            AstNode::空合并表达式(nc) => {
                let lt = self.infer_expr(&nc.left);
                let rt = self.infer_expr(&nc.right);
                match lt {
                    Some(TypeNode::选项类型(ot)) => self.resolve_type_node(&ot.inner_type),
                    _ => rt,
                }
            }
            AstNode::方法调用表达式(mc) => self.check_method_call(mc),
            AstNode::字段访问表达式(fa) => self.check_field_access(fa),
            AstNode::数组访问表达式(aa) => {
                let t = self.infer_expr(&aa.array);
                self.infer_expr(&aa.index);
                match t {
                    Some(TypeNode::数组类型(a)) => self.resolve_type_node(&a.element_type),
                    Some(TypeNode::列表类型(l)) => self.resolve_type_node(&l.element_type),
                    Some(TypeNode::字典类型(d)) => self.resolve_type_node(&d.value_type),
                    // 字符串下标/未知容器 → 未知（不报：字典句柄、切片等都合法）
                    _ => None,
                }
            }
            AstNode::数组切片表达式(sl) => {
                let t = self.infer_expr(&sl.array);
                if let Some(s) = &sl.start {
                    self.infer_expr(s);
                }
                if let Some(e) = &sl.end {
                    self.infer_expr(e);
                }
                t
            }
            AstNode::元组字面量表达式(tup) => {
                let mut elems = Vec::with_capacity(tup.elements.len());
                for e in &tup.elements {
                    match self.infer_expr(e) {
                        Some(t) => elems.push(t),
                        None => return None,
                    }
                }
                Some(TypeNode::元组类型(elems))
            }
            AstNode::字典创建表达式(dc) => {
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
                Some(TypeNode::字典类型(DictionaryType {
                    key_type: Box::new(k),
                    value_type: Box::new(v),
                }))
            }
            AstNode::数组字面量表达式(al) => {
                let mut 元素型: Inferred = None;
                let mut 一致 = true;
                let mut 各元素型: Vec<Inferred> = Vec::with_capacity(al.elements.len());
                for (i, e) in al.elements.iter().enumerate() {
                    let t = self.infer_expr(e);
                    各元素型.push(t.clone());
                    if i == 0 {
                        元素型 = t;
                    } else if t != 元素型 {
                        一致 = false;
                    }
                }
                // 纯字面量数组的混族元素（[1, "a"]）有把握报；
                // 任一元素非字面量 → 整体沉默（宽容）
                self.check_pure_literal_array(al, &各元素型);
                // 混合元素/未知元素 → 整体未知（不报错：宽容）
                match (一致, 元素型) {
                    (true, Some(t)) => Some(TypeNode::数组类型(ArrayType {
                        element_type: Box::new(t),
                        size: Some(al.elements.len()),
                    })),
                    _ => None,
                }
            }
            AstNode::区间表达式(r) => {
                self.infer_expr(&r.start);
                self.infer_expr(&r.end);
                None
            }
            AstNode::字符串连接表达式(sc) => {
                self.infer_expr(&sc.left);
                self.infer_expr(&sc.right);
                Some(TypeNode::基础类型(BasicType::字符串))
            }
            AstNode::赋值表达式(a) => self.check_assign(a),
            AstNode::结构体实例化表达式(sl) => self.check_struct_literal(sl),
            AstNode::等待表达式(w) => match self.infer_expr(&w.expression) {
                Some(TypeNode::未来类型(inner)) => self.resolve_type_node(&inner),
                t => t, // eager future：等待非未来值 = 原值
            },
            AstNode::协程启动表达式(g) => {
                self.infer_expr(&g.expression);
                None // 启动 f() 的值语义（future/句柄）依门控而定 → 未知
            }
            AstNode::异步块表达式(b) => {
                self.push_scope();
                for st in &b.body {
                    self.walk_stmt(st);
                }
                self.pop_scope();
                None
            }
            AstNode::通道创建表达式(c) => {
                if let Some(cap) = &c.capacity {
                    self.infer_expr(cap);
                }
                Some(TypeNode::通道类型(ChannelType {
                    element_type: Box::new(c.element_type.clone()),
                }))
            }
            AstNode::通道发送表达式(s) => {
                self.infer_expr(&s.channel);
                self.infer_expr(&s.value);
                Some(TypeNode::基础类型(BasicType::空))
            }
            AstNode::通道接收表达式(r) => match self.infer_expr(&r.channel) {
                Some(TypeNode::通道类型(c)) => self.resolve_type_node(&c.element_type),
                _ => None,
            },
            AstNode::选择表达式(sel) => {
                let mut 所有 = sel.cases.iter().collect::<Vec<_>>();
                if let Some(d) = &sel.default_case {
                    所有.push(d);
                }
                if let Some(t) = &sel.timeout_case {
                    所有.push(t);
                }
                for case in 所有 {
                    self.push_scope();
                    match &case.kind {
                        SelectCaseKind::通道接收 { channel, variable } => {
                            let et = match self.infer_expr(channel) {
                                Some(TypeNode::通道类型(c)) => {
                                    self.resolve_type_node(&c.element_type)
                                }
                                _ => None,
                            };
                            if let Some(v) = variable {
                                self.bind_var(v, et);
                            }
                        }
                        SelectCaseKind::通道发送 { channel, value } => {
                            self.infer_expr(channel);
                            self.infer_expr(value);
                        }
                        SelectCaseKind::超时 { 毫秒 } => {
                            self.infer_expr(毫秒);
                        }
                        SelectCaseKind::默认 => {}
                    }
                    for st in &case.body {
                        self.walk_stmt(st);
                    }
                    self.pop_scope();
                }
                None
            }
            AstNode::取地址表达式(a) => {
                let t = self.infer_expr(&a.expression);
                t.map(|inner| {
                    TypeNode::指针类型(PointerType {
                        target_type: Box::new(inner),
                    })
                })
            }
            AstNode::解引用表达式(d) => match self.infer_expr(&d.expression) {
                Some(TypeNode::指针类型(p)) => self.resolve_type_node(&p.target_type),
                Some(TypeNode::引用类型(r)) => self.resolve_type_node(&r.target_type),
                _ => None,
            },
            AstNode::闭包表达式(c) => {
                let 旧返回 = self.当前返回.take();
                self.当前返回 = c
                    .return_type
                    .as_ref()
                    .and_then(|t| self.resolve_type_node(t));
                self.push_scope();
                for p in &c.parameters {
                    let t = p
                        .type_annotation
                        .as_ref()
                        .and_then(|a| self.resolve_type_node(a));
                    self.bind_var(&p.name, t);
                }
                for st in &c.body {
                    self.walk_stmt(st);
                }
                self.pop_scope();
                self.当前返回 = 旧返回;
                None // 闭包值类型（函数值）→ 未知（间接调用一律沉默）
            }
            AstNode::匹配表达式(m) => {
                self.infer_expr(&m.value);
                let mut 结果: Inferred = None;
                for arm in &m.arms {
                    self.push_scope();
                    self.bind_pattern(&arm.pattern);
                    if let Some(g) = &arm.guard {
                        self.infer_expr(g);
                    }
                    let len = arm.body.len();
                    for (i, st) in arm.body.iter().enumerate() {
                        if i + 1 == len {
                            if let AstNode::表达式语句(es) = st {
                                let t = self.infer_expr(&es.expression);
                                if 结果.is_none() {
                                    结果 = t;
                                }
                                continue;
                            }
                        }
                        self.walk_stmt(st);
                    }
                    self.pop_scope();
                }
                结果
            }
            AstNode::格式字符串表达式(f) => {
                // 洞内表达式走正常检查，但只保留「未定义变量/未定义函数」
                // （家族比对暂不开——逐步开火纪律，见 检查模板串）
                self.check_template_string(f);
                Some(TypeNode::基础类型(BasicType::字符串))
            }
            // 声明类节点出现在表达式位置（理论不发生）→ 交语句处理器，返回未知
            other @ (AstNode::变量声明(_) | AstNode::函数声明(_)) => {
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
        if matches!(
            b.operator,
            等于 | 不等于 | 大于 | 小于 | 大于等于 | 小于等于
        ) {
            self.check_comparison_operands(b, &l, &r);
        }
        match b.operator {
            等于 | 不等于 | 大于 | 小于 | 大于等于 | 小于等于 | 与 | 或 => {
                Some(TypeNode::基础类型(BasicType::布尔))
            }
            位与 | 位或 | 位异或 | 左移 | 右移 => {
                Some(TypeNode::基础类型(BasicType::整数))
            }
            加 | 减 | 乘 | 除 | 取余 => {
                let 是串 = |t: &Inferred| matches!(t, Some(TypeNode::基础类型(BasicType::字符串)));
                let 是浮 = |t: &Inferred| matches!(t, Some(TypeNode::基础类型(BasicType::浮点数)));
                if b.operator == 加 && (是串(&l) || 是串(&r)) {
                    // `+` 任一侧字符串 = 拼接（另一侧自动转字符串）
                    Some(TypeNode::基础类型(BasicType::字符串))
                } else if 是浮(&l) || 是浮(&r) {
                    Some(TypeNode::基础类型(BasicType::浮点数))
                } else if l.is_none() || r.is_none() {
                    None // 任一侧未知 → 结果未知（不猜整数，避免误导下游比对）
                } else {
                    Some(TypeNode::基础类型(BasicType::整数))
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
        let mixed = (lf == TypeFamily::字符串族 && rf == TypeFamily::数值)
            || (lf == TypeFamily::数值 && rf == TypeFamily::字符串族);
        if !mixed {
            return;
        }
        let symbol = match b.operator {
            BinaryOperator::等于 => "==",
            BinaryOperator::不等于 => "!=",
            BinaryOperator::大于 => ">",
            BinaryOperator::小于 => "<",
            BinaryOperator::大于等于 => ">=",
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
        let 值型 = self.infer_expr(&a.value);
        let 值是字面量 = self.is_literal_origin(&a.value);
        let 目标型: Inferred = match a.target.as_ref() {
            AstNode::标识符表达式(id) => {
                let t = self.resolve_ident(id, true);
                // 常量重赋值：目标解析到 `常量` 绑定 → 报错（重入声明不走这里）
                if self.is_const_var(&id.name) {
                    self.report(TypeError::General {
                        message: format!("不能给常量 `{}` 重新赋值", id.name),
                        span: a.span,
                    });
                }
                // 维护字面量标记：字面量赋值 → 标记；句柄/调用结果覆写 → 清除
                self.mark_literal_var(&id.name, 值是字面量);
                t
            }
            other => self.infer_expr(other),
        };
        if let (Some(t), Some(v), true) = (&目标型, &值型, 值是字面量) {
            if !families_compatible(t, v) {
                self.report(TypeError::TypeMismatch {
                    expected: format!("赋值目标类型是 {}", format_type_display(t)),
                    actual: format!("赋的值却是 {}", format_type_display(v)),
                    span: a.span,
                });
            }
        }
        值型
    }

    pub(super) fn bind_pattern(&mut self, pat: &MatchPattern) {
        match pat {
            MatchPattern::变量绑定(n) => self.bind_var(n, None),
            MatchPattern::结构体模式 { fields, .. } => {
                for (_, p) in fields {
                    self.bind_pattern(p);
                }
            }
            MatchPattern::枚举变体模式 { bindings, .. } => {
                for p in bindings {
                    self.bind_pattern(p);
                }
            }
            MatchPattern::元组模式(ps) | MatchPattern::数组模式(ps) | MatchPattern::或模式(ps) => {
                for p in ps {
                    self.bind_pattern(p);
                }
            }
            MatchPattern::范围模式 { start, end, .. } => {
                if let Some(s) = start {
                    self.infer_expr(s);
                }
                if let Some(e) = end {
                    self.infer_expr(e);
                }
            }
            MatchPattern::字面量(_) | MatchPattern::通配符 => {}
        }
    }

    // ---------------------------------------------------------------------
    // 调用 / 成员访问
    // ---------------------------------------------------------------------

    pub(super) fn check_fn_call(&mut self, call: &FunctionCallExpression) -> Inferred {
        // 实参先各自推断一遍（收集类型 + 报实参内部的错）
        let 实参型: Vec<Inferred> = call.arguments.iter().map(|a| self.infer_expr(a)).collect();
        let n = call.arguments.len();
        let callee = call.callee.trim_start_matches(':');

        // 模块限定调用（语法动作合成，如 数学.最大值）：查注册表，miss 沉默
        if let Some(q) = &call.module_qualifier {
            let 模块 = self.模块别名.get(q).cloned().unwrap_or_else(|| q.clone());
            if let Some((形参, 返回)) = registry_sig(Some(&模块), callee) {
                self.check_registry_args(callee, &形参, &实参型, &call.arguments, call.span);
                return registry_ret_conservative(&返回);
            }
            return None; // 模块限定：未播种来源，一律沉默
        }

        // 1) callee 是局部变量/全局变量（函数值间接调用）→ 沉默
        if self.lookup_local(callee).is_some() || self.全局变量.contains_key(callee) {
            return match self
                .lookup_local(callee)
                .or_else(|| self.全局变量.get(callee))
            {
                Some(Some(TypeNode::函数类型(f))) => self.resolve_type_node(&f.return_type),
                _ => None,
            };
        }

        // 2) 内置函数（打印族/转换/同步/协程/AI 糖/构造子）。
        //    用户也定义了同名函数时两边解析有歧义（codegen 拦截顺序因名而异）
        //    → 整体沉默，只在两边都认识时不做任何硬校验。
        let 内置 = is_builtin_fn(callee);
        let 用户 = self.函数表.get(callee).cloned();
        match (内置, 用户) {
            (Some(_), Some(_)) => return None, // 同名歧义 → 沉默
            (Some(ret), None) => return ret,
            (None, Some(重载集)) => {
                // 3) 用户函数（全单元合并的重载集，按元数匹配）
                return self.check_against_sig(
                    callee,
                    &重载集,
                    n,
                    &实参型,
                    &call.arguments,
                    call.span,
                );
            }
            (None, None) => {}
        }

        // 4) 裸枚举变体构造：`有些(5)` → 枚举类型（载荷元数+类型可查：跨枚举重名沉默）
        if let Some(枚举名) = self.变体归属.get(callee).cloned() {
            if !self.歧义变体.contains(callee) {
                if let Some(&元数) = self.变体元数.get(&(枚举名.clone(), callee.to_string()))
                {
                    if n != 元数 {
                        self.report(TypeError::FunctionCallError {
                            message: format!(
                                "枚举变体 '{}.{}' 载荷元数不匹配: 期望 {}, 实际 {}",
                                枚举名, callee, 元数, n
                            ),
                            span: call.span,
                        });
                    } else {
                        self.check_variant_payload_types(
                            &枚举名,
                            callee,
                            &实参型,
                            &call.arguments,
                            call.span,
                        );
                    }
                }
            }
            return Some(TypeNode::自定义类型(枚举名));
        }

        // 5) 类型名当构造器/静态调用、导入符号、类型参数 → 沉默
        if self.结构体表.contains_key(callee)
            || self.枚举表.contains_key(callee)
            || self.联合体集.contains(callee)
            || self.导入符号.contains(callee)
            || self.当前类型参数.contains(callee)
        {
            return None;
        }

        // 6) 无限定标准库回退（镜像 codegen 尝试无限定标准库）
        if let Some((形参, 返回)) = registry_sig(None, callee) {
            self.check_registry_args(callee, &形参, &实参型, &call.arguments, call.span);
            return registry_ret_conservative(&返回);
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
        名: &str,
        形参: &[String],
        实参型: &[Inferred],
        实参节点: &[AstNode],
        span: crate::lexer::Span,
    ) {
        if 实参型.len() != 形参.len() {
            self.report(TypeError::FunctionCallError {
                message: format!(
                    "标准库函数 '{}' 参数数量不匹配: 期望 {}, 实际 {}",
                    名,
                    形参.len(),
                    实参型.len()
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
        for (i, at) in 实参型.iter().enumerate() {
            if let (Some(pt), Some(a)) = (registry_param_conservative(&形参[i]), at) {
                if self.check_struct_fed_to_scalar(&pt, a) {
                    self.report(TypeError::TypeMismatch {
                        expected: format!(
                            "标准库函数 '{}' 第 {} 个参数期望 {}",
                            名,
                            i + 1,
                            format_type_display(&pt)
                        ),
                        actual: format!("实参却是结构体 {}", format_type_display(a)),
                        span,
                    });
                    continue;
                }
            }
            if !实参节点
                .get(i)
                .map(|n| self.is_literal_origin(n))
                .unwrap_or(false)
            {
                continue;
            }
            if let (Some(pt), Some(a)) = (registry_param_conservative(&形参[i]), at) {
                if !families_compatible(&pt, a) {
                    self.report(TypeError::TypeMismatch {
                        expected: format!(
                            "标准库函数 '{}' 第 {} 个参数期望 {}",
                            名,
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
        名: &str,
        重载集: &[FnSig],
        n: usize,
        实参型: &[Inferred],
        实参节点: &[AstNode],
        span: crate::lexer::Span,
    ) -> Inferred {
        let 匹配: Vec<&FnSig> = 重载集.iter().filter(|s| s.accepts_arity(n)).collect();
        if 匹配.is_empty() {
            // 全单元没有任何一个重载吃这个元数 → 有把握报（默认值/变参已计入）
            let 元数集: Vec<String> = 重载集.iter().map(|s| s.参数.len().to_string()).collect();
            self.report(TypeError::FunctionCallError {
                message: format!(
                    "函数 '{}' 参数数量不匹配: 期望 {}, 实际 {}",
                    名,
                    元数集.join("/"),
                    n
                ),
                span,
            });
            return None;
        }
        // 恰好一个候选时才做实参类型比对（多候选 → 类型检查沉默，只用返回类型交集）
        if 匹配.len() == 1 {
            let sig = 匹配[0];
            let 旧类型参数 = std::mem::replace(
                &mut self.当前类型参数,
                sig.类型参数.iter().cloned().collect(),
            );
            for (i, at) in 实参型.iter().enumerate().take(sig.参数.len()) {
                let 形参型 = sig.参数[i]
                    .type_annotation
                    .as_ref()
                    .and_then(|t| self.resolve_type_node(t));

                // **已知结构体喂给标量形参** —— 跟来源有没有把握无关，
                // 一个结构体值不可能是字符串/数字/数组。真事：
                //   取查询(上下文值, "saved")   // 形参 字符串，实参 上下文
                // 编译得过，运行时恒返回空串，页面表现是「已保存」永远不出现，
                // 而 cookie 其实存对了 —— 没有任何报错。
                if let (Some(pt), Some(a)) = (形参型.clone(), at.clone()) {
                    if self.check_struct_fed_to_scalar(&pt, &a) {
                        self.report(TypeError::TypeMismatch {
                            expected: format!(
                                "函数 '{}' 第 {} 个参数期望 {}",
                                名,
                                i + 1,
                                format_type_display(&pt)
                            ),
                            actual: format!("实参却是结构体 {}", format_type_display(&a)),
                            span,
                        });
                        continue;
                    }
                }

                // 其余：只对字面量来源的实参做家族比对（句柄惯用法沉默）
                if !实参节点
                    .get(i)
                    .map(|n| self.is_literal_origin(n))
                    .unwrap_or(false)
                {
                    continue;
                }
                if let (Some(pt), Some(a)) = (形参型, at) {
                    if !families_compatible(&pt, a) {
                        self.report(TypeError::TypeMismatch {
                            expected: format!(
                                "函数 '{}' 第 {} 个参数期望 {}",
                                名,
                                i + 1,
                                format_type_display(&pt)
                            ),
                            actual: format!("实参却是 {}", format_type_display(a)),
                            span,
                        });
                    }
                }
            }
            self.当前类型参数 = 旧类型参数;
        } else {
            // 多候选：仅当**全部**候选在某实参位都期望同一家族时才比对（谨慎开火）
            self.check_multi_candidate_args(名, &匹配, 实参型, 实参节点, span);
        }
        // 返回类型：所有元数匹配的候选一致才采信
        let mut 返回: Option<Inferred> = None;
        for sig in &匹配 {
            let 旧类型参数 = std::mem::replace(
                &mut self.当前类型参数,
                sig.类型参数.iter().cloned().collect(),
            );
            let rt = sig.返回.as_ref().and_then(|t| self.resolve_type_node(t));
            self.当前类型参数 = 旧类型参数;
            match &返回 {
                None => 返回 = Some(rt),
                Some(prev) if *prev == rt => {}
                Some(_) => return None, // 候选返回类型不一致 → 未知
            }
        }
        返回.flatten()
    }

    pub(super) fn check_method_call(&mut self, mc: &MethodCallExpression) -> Inferred {
        let method = mc.method_name.trim_start_matches(':');

        // 接收者是「裸标识符且不是变量」→ 模块/包/类型的限定调用
        if let AstNode::标识符表达式(id) = mc.object.as_ref() {
            let 是变量 =
                self.lookup_local(&id.name).is_some() || self.全局变量.contains_key(&id.name);
            if !是变量 {
                let 实参型: Vec<Inferred> =
                    mc.arguments.iter().map(|a| self.infer_expr(a)).collect();
                return self.check_qualified_call(
                    &id.name,
                    method,
                    &mc.arguments,
                    &实参型,
                    mc.span,
                );
            }
        }

        // 值接收者：obj.方法(...)
        let 对象型 = self.infer_expr(&mc.object);
        for a in &mc.arguments {
            self.infer_expr(a);
        }
        match 对象型 {
            Some(TypeNode::字典类型(d)) => match method {
                "包含" | "存在" | "删除" => Some(TypeNode::基础类型(BasicType::布尔)),
                "清空" => Some(TypeNode::基础类型(BasicType::空)),
                "键" => self.resolve_type_node(&d.key_type).map(|k| {
                    TypeNode::数组类型(ArrayType {
                        element_type: Box::new(k),
                        size: None,
                    })
                }),
                "值" => self.resolve_type_node(&d.value_type).map(|v| {
                    TypeNode::数组类型(ArrayType {
                        element_type: Box::new(v),
                        size: None,
                    })
                }),
                "获取" => self.resolve_type_node(&d.value_type),
                _ => None,
            },
            Some(TypeNode::自定义类型(名)) => {
                match self.类型方法.get(&(名, method.to_string())) {
                    Some(重载集) => {
                        let 重载集 = 重载集.clone();
                        let n = mc.arguments.len();
                        // 本单元声明的方法：元数有把握可查（默认值/变参已计入）
                        if !重载集.iter().any(|s| s.accepts_arity(n)) {
                            let 元数集: Vec<String> =
                                重载集.iter().map(|s| s.参数.len().to_string()).collect();
                            self.report(TypeError::FunctionCallError {
                                message: format!(
                                    "方法 '{}' 参数数量不匹配: 期望 {}, 实际 {}",
                                    method,
                                    元数集.join("/"),
                                    n
                                ),
                                span: mc.span,
                            });
                            return None;
                        }
                        // 返回类型：元数匹配的候选一致才采信
                        let mut 返回: Option<Inferred> = None;
                        for sig in 重载集.iter().filter(|s| s.accepts_arity(n)) {
                            let rt = sig.返回.as_ref().and_then(|t| self.resolve_type_node(t));
                            match &返回 {
                                None => 返回 = Some(rt),
                                Some(prev) if *prev == rt => {}
                                Some(_) => return None,
                            }
                        }
                        返回.flatten()
                    }
                    None => None, // 特性方法/嵌入方法/内建通用方法 → 沉默
                }
            }
            // 可增长数组：`甲.弹出()` → 元素类型（`添加` 无返回值，沉默即可）
            Some(TypeNode::数组类型(at)) if method == "弹出" && mc.arguments.is_empty() => {
                Some(*at.element_type)
            }
            _ => None, // 字符串/数组/句柄上的内建方法（s.长度() 等）→ 沉默
        }
    }

    /// 「模块名/包别名/类型名 . 方法」限定调用的解析（实参已由调用方推断）。
    pub(super) fn check_qualified_call(
        &mut self,
        接收者: &str,
        method: &str,
        实参节点: &[AstNode],
        实参型: &[Inferred],
        span: crate::lexer::Span,
    ) -> Inferred {
        let n = 实参节点.len();
        let reg = stdlib_registry();
        // ① 标准库：别名 → 模块名；或裸模块名直用（无需导入，镜像 codegen）
        let 模块 = self
            .模块别名
            .get(接收者)
            .cloned()
            .unwrap_or_else(|| 接收者.to_string());
        if let Some(f) = reg
            .get_function(&模块, method)
            .or_else(|| reg.get_function(&format!("标准库.{}", 模块), method))
        {
            let (形参, 返回) = (f.param_types.clone(), f.return_type.clone());
            self.check_registry_args(method, &形参, 实参型, 实参节点, span);
            return registry_ret_conservative(&返回);
        }
        // 模块在注册表里存在但函数没查到 → 注册表可能不全，沉默
        if reg.has_module(&模块) || reg.has_module(&format!("标准库.{}", 模块)) {
            return None;
        }
        // ② 用户包限定：`家庭.建库(...)` / `检索.构建(...)` —— 包函数已随
        //    collect_programs 进入编译单元 → 查合并函数表；miss 沉默（可能是再导出）
        if self.不透明别名.contains(接收者) || self.包名集.contains(接收者) {
            if let Some(重载集) = self.函数表.get(method) {
                // 只取返回类型（限定路径不做元数/类型硬校验：跨包重名合并有歧义）
                if 重载集.len() == 1 && 重载集[0].类型参数.is_empty() {
                    return 重载集[0].返回.clone();
                }
            }
            return None;
        }
        // ③ 枚举静态：`枚举名.变体(...)`（带载荷构造，载荷元数可查）
        if self.枚举表.contains_key(接收者) {
            let 是变体 = self
                .枚举表
                .get(接收者)
                .map(|变体集| 变体集.contains(method))
                .unwrap_or(false);
            if 是变体 {
                let 元数 = self
                    .变体元数
                    .get(&(接收者.to_string(), method.to_string()))
                    .copied();
                if let Some(元数) = 元数 {
                    if n != 元数 {
                        self.report(TypeError::FunctionCallError {
                            message: format!(
                                "枚举变体 '{}.{}' 载荷元数不匹配: 期望 {}, 实际 {}",
                                接收者, method, 元数, n
                            ),
                            span,
                        });
                    } else {
                        self.check_variant_payload_types(接收者, method, 实参型, 实参节点, span);
                    }
                }
            }
            return Some(TypeNode::自定义类型(接收者.to_string()));
        }
        // ④ 类型静态方法：`结构体::关联函数(...)` / `未来::就绪(...)` 等 → 沉默
        //   （含一切解析不到的裸接收者：可能是未登记包的别名——绝不报未定义变量）
        None
    }

    pub(super) fn check_field_access(&mut self, fa: &FieldAccessExpression) -> Inferred {
        // 接收者是裸标识符且非变量：枚举变体 / 模块成员 / 类型静态 → 特殊处理
        if let AstNode::标识符表达式(id) = fa.object.as_ref() {
            let 是变量 =
                self.lookup_local(&id.name).is_some() || self.全局变量.contains_key(&id.name);
            if !是变量 {
                // 枚举变体值：颜色.红
                if self.枚举表.contains_key(&id.name) {
                    return Some(TypeNode::自定义类型(id.name.clone()));
                }
                // 模块常量/包成员/类型静态/未知裸名 → 沉默未知
                return None;
            }
        }
        let 对象型 = self.infer_expr(&fa.object);
        match 对象型 {
            Some(TypeNode::字典类型(_)) if fa.field == "长度" => {
                Some(TypeNode::基础类型(BasicType::整数))
            }
            Some(TypeNode::元组类型(elems)) => {
                if let Ok(idx) = fa.field.parse::<usize>() {
                    elems.get(idx).and_then(|t| self.resolve_type_node(t))
                } else {
                    None
                }
            }
            Some(TypeNode::自定义类型(名)) => {
                if let Some(info) = self.结构体表.get(&名) {
                    // 字段集封闭（无嵌入、非泛型）时才做字段名检查
                    if let Some(f) = info.字段.iter().find(|f| f.name == fa.field) {
                        let t = f.type_annotation.clone();
                        // 泛型结构体的字段类型可能含类型参数 → 借类型参数环境判定
                        let 旧 = std::mem::replace(
                            &mut self.当前类型参数,
                            info.类型参数.iter().cloned().collect(),
                        );
                        let r = self.resolve_type_node(&t);
                        self.当前类型参数 = 旧;
                        r
                    } else if !info.有嵌入 && info.类型参数.is_empty() {
                        self.report(TypeError::General {
                            message: format!("结构体 '{}' 没有字段 '{}'", 名, fa.field),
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
            // 数组/列表/字符串的 .长度 属性
            Some(
                TypeNode::数组类型(_)
                | TypeNode::列表类型(_)
                | TypeNode::基础类型(BasicType::字符串),
            ) if fa.field == "长度" => Some(TypeNode::基础类型(BasicType::整数)),
            _ => None,
        }
    }

    pub(super) fn check_struct_literal(&mut self, sl: &StructLiteralExpression) -> Inferred {
        // spread 基值先推断一遍（捕获未定义变量等；类型是否一致交由 codegen 报错）。
        if let Some(base) = &sl.spread_base {
            let _ = self.infer_expr(base);
        }
        // 字段值先各自推断
        let 值型: Vec<Inferred> = sl
            .fields
            .iter()
            .map(|f| self.infer_expr(&f.value))
            .collect();

        let info = match self.结构体表.get(&sl.struct_name) {
            Some(i) => i,
            None => {
                // 导入符号/联合体/类型参数/内建泛型包装 → 沉默；其余报未定义
                if self.导入符号.contains(&sl.struct_name)
                    || self.联合体集.contains(&sl.struct_name)
                    || self.当前类型参数.contains(&sl.struct_name)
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
        let 封闭 = !info.有嵌入;
        let 字段表: Vec<(String, TypeNode)> = info
            .字段
            .iter()
            .map(|f| (f.name.clone(), f.type_annotation.clone()))
            .collect();
        let 结构类型参数: HashSet<String> = info.类型参数.iter().cloned().collect();

        for (fv, vt) in sl.fields.iter().zip(值型.iter()) {
            match 字段表.iter().find(|(n, _)| *n == fv.name) {
                Some((_, ft)) => {
                    // 字段类型含该结构体的类型参数 → 沉默
                    let 旧 = std::mem::replace(&mut self.当前类型参数, 结构类型参数.clone());
                    let 已知字段型 = self.resolve_type_node(ft);
                    self.当前类型参数 = 旧;
                    // 只对字面量来源的字段值做家族比对（句柄惯用法沉默）
                    if !self.is_literal_origin(&fv.value) {
                        continue;
                    }
                    if let (Some(ft), Some(vt)) = (已知字段型, vt) {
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
                None if 封闭 => {
                    self.report(TypeError::General {
                        message: format!("结构体 '{}' 没有字段 '{}'", sl.struct_name, fv.name),
                        span: fv.span,
                    });
                }
                None => {}
            }
        }

        Some(TypeNode::自定义类型(sl.struct_name.clone()))
    }
}
