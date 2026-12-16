//! 单元检查器·新增检查项（2026-07 波2 召回提升）。
//!
//! 与 单元检查.rs 同属一个检查器（子模块，直接访问其私有状态）。
//! 每一项都遵守父模块的宽容默认与字面量来源门槛，一项一验（四道门全绿）。
//!
//! 本文件承载：
//! - 枚举变体载荷类型检查（元数匹配后按位家族比对，泛型载荷沉默）
//! - 常量重赋值检查（重入声明是新声明，不误伤）
//! - 纯字面量数组的混族元素检查
//! - 模板串洞内检查（只报未定义变量/函数，家族比对不开）
//! - 重载 >1 时的实参家族比对（全部候选同族才开火）

use super::*;

impl UnitChecker {
    /// 枚举变体载荷的按位类型检查（裸构造与 `枚举.变体(...)` 限定构造共用）。
    ///
    /// 开火条件（全部满足才比对，任一不满足 → 沉默）：
    /// - 实参个数与声明元数一致（元数错已另行报过，不重复）；
    /// - 该位实参是字面量来源且类型已知；
    /// - 该位载荷声明类型不含枚举的泛型类型参数；
    /// - 两侧家族均非「沉默」且不同族。
    pub(super) fn check_variant_payload_types(
        &mut self,
        enum_name: &str,
        variant_name: &str,
        arg_tys: &[Inferred],
        arg_nodes: &[AstNode],
        span: crate::lexer::Span,
    ) {
        let Some(payload) = self
            .variant_payload
            .get(&(enum_name.to_string(), variant_name.to_string()))
            .cloned()
        else {
            return;
        };
        if payload.len() != arg_nodes.len() {
            return; // 元数不匹配已在调用方报过
        }
        let enum_params: HashSet<String> = self
            .enum_type_params
            .get(enum_name)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect();
        for (i, decl) in payload.iter().enumerate() {
            if !arg_nodes
                .get(i)
                .map(|n| self.is_literal_origin(n))
                .unwrap_or(false)
            {
                continue;
            }
            let Some(Some(actual)) = arg_tys.get(i) else {
                continue;
            };
            // 载荷类型含枚举类型参数（如 盒装<T> 的 T）→ 沉默
            let old = std::mem::replace(&mut self.current_type_params, enum_params.clone());
            let known_decl = self.resolve_type_node(decl);
            self.current_type_params = old;
            let Some(decl) = known_decl else {
                continue;
            };
            if !families_compatible(&decl, actual) {
                self.report(TypeError::TypeMismatch {
                    expected: format!(
                        "枚举变体 '{}.{}' 第 {} 个载荷声明为 {}",
                        enum_name,
                        variant_name,
                        i + 1,
                        format_type_display(&decl)
                    ),
                    actual: format!("实参却是 {}", format_type_display(actual)),
                    span,
                });
            }
        }
    }

    /// 数组混族元素检查：`[1, "a"]` 报；任一元素不是**字面量来源**
    /// （调用返回/句柄/未知表达式…）→ 整体沉默。整数/浮点/布尔同为数值族不报。
    ///
    /// 门槛用 `是字面量来源` 而不是「直接字面量表达式本体」：后者被
    /// `变量 歪: 字符串 = "x"; 变量 表: 数组<整数> = [甲, 歪];` 一句话绕开，
    /// 而 codegen 对此毫无察觉 —— 实测跑出来是**退出码 0，打印字符串的堆地址**
    /// （`4359364632`），静默错答案里最难发现的一种。
    ///
    /// 放宽是安全的：`是字面量来源` 认的是「由字面量初始化且未被非字面量覆写
    /// 的局部变量」，它的类型跟字面量一样确定，句柄惯用法（函数返回值存进
    /// 整数变量再传）仍然落在沉默面里。
    pub(super) fn check_pure_literal_array(
        &mut self,
        al: &ArrayLiteralExpression,
        elem_tys: &[Inferred],
    ) {
        if al.elements.len() < 2 {
            return;
        }
        // 门槛：所有元素都是字面量来源（字面量本体、字面量变量、字面量组合式）
        if !al.elements.iter().all(|e| self.is_literal_origin(e)) {
            return;
        }
        let mut first_elem: Option<(TypeFamily, TypeNode)> = None;
        for (i, t) in elem_tys.iter().enumerate() {
            let Some(t) = t else { return }; // 字面量类型必已知，保险起见
            let f = type_family(t);
            if f == TypeFamily::Silent {
                return;
            }
            match &first_elem {
                None => first_elem = Some((f, t.clone())),
                Some((f0, t0)) if *f0 != f => {
                    self.report(TypeError::TypeMismatch {
                        expected: format!("数组元素第 1 个是 {}", format_type_display(t0)),
                        actual: format!("第 {} 个却是 {}", i + 1, format_type_display(t)),
                        span: al.span,
                    });
                    return; // 报一次即止，避免长数组刷屏
                }
                Some(_) => {}
            }
        }
    }

    /// 模板串（f"…{洞}…"）洞内检查——逐步开火版。
    ///
    /// parse_format_string 对洞只造「伪标识符」节点（洞原文整串当名字，span
    /// 是 (0,0)）——镜像 codegen `生成格式字符串` 的做法，用 LALRPOP 的
    /// `pub Expr` 入口把洞原文真解析成表达式再走正常推断：
    /// `{真}`/`{3.14}` 得到字面量、`{加一(n)}` 得到调用……解析失败 → 沉默
    /// （codegen 编译时会自己报）。
    ///
    /// 开火面（2026-07 波2，先窄后宽）：只保留洞内的**未定义变量/未定义函数**
    /// ——这两类与洞外同样有把握；家族比对等其余报错全部丢弃（302 语料模板串
    /// 使用极多，宽面开火易爆误报）。
    ///
    /// span：洞内节点的 span 是洞文本内的相对偏移（ExprParser 从 0 起算），
    /// 换算不回原文件 → 统一改指模板串本体（grammar 给 f.span 回填了真值）。
    pub(super) fn check_template_string(&mut self, f: &FormatStringExpression) {
        let start_pos = self.err.len();
        for part in &f.parts {
            if let FormatStringPart::Expr { expr, .. } = part {
                match expr.as_ref() {
                    AstNode::IdentExpr(id) => {
                        if let Ok(section) = crate::parser::cached_expr_parser().parse(&id.name) {
                            self.infer_expr(&section);
                        }
                    }
                    other => {
                        self.infer_expr(other);
                    }
                }
            }
        }
        let collected = self.err.split_off(start_pos);
        for mut e in collected {
            let kept = match &e {
                TypeError::UndefinedVariable { .. } => true,
                TypeError::FunctionCallError { message, .. } => message.contains("未定义的函数"),
                _ => false,
            };
            if kept {
                e.with_span(f.span);
                self.err.push(e);
            }
        }
    }

    /// 元数命中 >1 个候选时的实参比对（谨慎开火版）。
    ///
    /// 某实参位开火需同时满足（任一不满足 → 该位沉默）：
    /// - 实参是字面量来源且类型已知、家族非沉默；
    /// - **每个**候选在该位都有形参（不是变参位、没有越界吃默认值的歧义）、
    ///   形参类型已知（不含该候选的泛型参数）、家族非沉默；
    /// - 所有候选在该位期望的家族一致，且与实参家族不同。
    pub(super) fn check_multi_candidate_args(
        &mut self,
        nm: &str,
        matched: &[&FnSig],
        arg_tys: &[Inferred],
        arg_nodes: &[AstNode],
        span: crate::lexer::Span,
    ) {
        let family_name = |f: TypeFamily| match f {
            TypeFamily::Numeric => "数值",
            TypeFamily::StringFamily => "字符串",
            TypeFamily::Container => "容器",
            TypeFamily::Silent => "未知",
        };
        for (i, at) in arg_tys.iter().enumerate() {
            if !arg_nodes
                .get(i)
                .map(|n| self.is_literal_origin(n))
                .unwrap_or(false)
            {
                continue;
            }
            let Some(at) = at else { continue };
            let arg_family = type_family(at);
            if arg_family == TypeFamily::Silent {
                continue;
            }
            let mut expected_family: Option<TypeFamily> = None;
            let mut certain = true;
            for sig in matched {
                let Some(p) = sig.params.get(i) else {
                    certain = false;
                    break;
                };
                if p.is_variadic {
                    certain = false;
                    break;
                }
                let old = std::mem::replace(
                    &mut self.current_type_params,
                    sig.type_params.iter().cloned().collect(),
                );
                let formal_tys = p
                    .type_annotation
                    .as_ref()
                    .and_then(|t| self.resolve_type_node(t));
                self.current_type_params = old;
                let Some(pt) = formal_tys else {
                    certain = false;
                    break;
                };
                let pf = type_family(&pt);
                if pf == TypeFamily::Silent {
                    certain = false;
                    break;
                }
                match expected_family {
                    None => expected_family = Some(pf),
                    Some(f0) if f0 == pf => {}
                    Some(_) => {
                        certain = false;
                        break;
                    }
                }
            }
            if let (true, Some(f0)) = (certain, expected_family) {
                if f0 != arg_family {
                    self.report(TypeError::TypeMismatch {
                        expected: format!(
                            "函数 '{}' 第 {} 个参数各重载均期望{}类型",
                            nm,
                            i + 1,
                            family_name(f0)
                        ),
                        actual: format!("实参却是 {}", format_type_display(at)),
                        span,
                    });
                }
            }
        }
    }
}
