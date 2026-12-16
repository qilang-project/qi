//! 匹配（match）表达式降级 —— 支持语句语义与值表达式语义（PHI 合并）。
//!
//! 支持的分支模式：
//!   - 字面量：整数 / 浮点 / 布尔 / 字符 / 字符串（字符串用 qi_runtime_string_compare == 0）
//!   - 或模式：`1 | 2 | 3`（各子模式条件 OR）
//!   - 守卫：`模式 如果 条件 =>`（模式命中后再测守卫，不中落入下一分支）
//!   - 通配符 `_` 与 变量绑定（兜底分支；变量绑定把目标值绑进分支体作用域）
//!   - 枚举变体解构（含穷尽性检查）
//!
//! 值语义：若所有汇入 end_bb 的分支均产生兼容类型的值，则通过 PHI 节点返回合并值
//! （ARC 下对 RC 类型保证返回 OWNED +1）；若有分支无值或类型不兼容（语句式匹配），
//! 则释放各分支临时 OWNED RC 值并返回 Ok(None)。

use super::types::QiType;
use super::CodegenBackend;
use crate::parser::ast::{AstNode, LiteralValue, MatchExpression, MatchPattern};
use inkwell::basic_block::BasicBlock;
use inkwell::values::{BasicValueEnum, FunctionValue, IntValue, PointerValue};
use inkwell::{FloatPredicate, IntPredicate};
use std::collections::HashSet;

impl<'ctx> CodegenBackend<'ctx> {
    /// 匹配表达式 → if-else 链。见模块头注释。
    pub(super) fn emit_match(
        &mut self,
        m: &MatchExpression,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        let func = self
            .builder
            .get_insert_block()
            .and_then(|b| b.get_parent())
            .ok_or_else(|| "匹配：builder 无插入点".to_string())?;

        let (v, vt) = self
            .emit_expr(&m.value)?
            .ok_or_else(|| "匹配 的目标表达式无值".to_string())?;

        // 枚举 scrutinee → 专用降级（tag 比较 + 载荷解构 + 穷尽性检查）
        if let Some(idx) = vt.enum_index() {
            let 装箱 = matches!(vt, QiType::装箱枚举(_));
            return self.emit_enum_match(idx, 装箱, v, vt, m, func);
        }

        // 非枚举 scrutinee 用变体分支 → 报人话错误
        for arm in &m.arms {
            if matches!(arm.pattern, MatchPattern::枚举变体模式 { .. }) {
                return Err("匹配：变体解构分支（如 `圆(x) =>`）只能用于枚举类型的目标".to_string());
            }
        }

        let end_bb = self.ctx.append_basic_block(func, "match.end");

        // end 块可达性追踪：
        //   - 落空可达：模式链一路不中落到 end（存在未守卫的兜底分支即堵死）
        //   - 有分支汇入：某分支体没有终结（返回/抛出/跳出）自然汇入 end
        // 两者皆无 ⇒ end 不可达 ⇒ 发 unreachable，函数尾不再强制补一条返回。
        let mut 落空可达 = true;
        let mut 有分支汇入 = false;
        let mut 有空分支 = false;
        let mut 分支值: Vec<(BasicValueEnum<'ctx>, QiType, BasicBlock<'ctx>)> = Vec::new();

        for (i, arm) in m.arms.iter().enumerate() {
            let body_bb = self
                .ctx
                .append_basic_block(func, &format!("match.body{}", i));
            let next_bb = self
                .ctx
                .append_basic_block(func, &format!("match.next{}", i));

            // 兜底分支（_ / 变量绑定）：模式恒真；其余生成比较条件
            let 兜底 = matches!(
                arm.pattern,
                MatchPattern::通配符 | MatchPattern::变量绑定(_)
            );
            if 兜底 {
                self.builder
                    .build_unconditional_branch(body_bb)
                    .map_err(|e| e.to_string())?;
            } else {
                let cond = self.match_pattern_cond(&arm.pattern, v, vt)?;
                self.builder
                    .build_conditional_branch(cond, body_bb, next_bb)
                    .map_err(|e| e.to_string())?;
            }

            self.builder.position_at_end(body_bb);

            // 变量绑定：目标值拷入分支局部槽（entry 块 alloca），体内可读。
            // 分支结束后恢复同名旧绑定（避免污染 匹配 之后的作用域）。
            let 旧绑定 = if let MatchPattern::变量绑定(name) = &arm.pattern {
                let llvmt = self
                    .llvm_basic_type(vt)
                    .ok_or_else(|| "匹配 绑定变量类型无效".to_string())?;
                let slot = self.entry_block_alloca(llvmt, name)?;
                self.builder
                    .build_store(slot, v)
                    .map_err(|e| e.to_string())?;
                let old = self.变量表.insert(name.clone(), (slot, vt));
                self.符号.declare_var(name, vt);
                Some((name.clone(), old))
            } else {
                None
            };

            // 守卫：模式命中后再测；不中 → 下一分支
            if let Some(g) = &arm.guard {
                let gv = self.emit_cond(g)?;
                let guard_ok = self
                    .ctx
                    .append_basic_block(func, &format!("match.guard{}", i));
                self.builder
                    .build_conditional_branch(gv, guard_ok, next_bb)
                    .map_err(|e| e.to_string())?;
                self.builder.position_at_end(guard_ok);
            }

            let r = self.emit_match_arm_body(&arm.body, func);
            if let Some((name, old)) = 旧绑定 {
                match old {
                    Some(o) => {
                        self.变量表.insert(name, o);
                    }
                    None => {
                        self.变量表.remove(&name);
                    }
                }
            }
            let 分支结果 = r?;
            if !self.cur_block_terminated() {
                有分支汇入 = true;
                if let Some(cur_bb) = self.builder.get_insert_block() {
                    match 分支结果 {
                        Some((av, at)) => 分支值.push((av, at, cur_bb)),
                        None => 有空分支 = true,
                    }
                }
            }
            self.branch_if_unterminated(end_bb)?;

            if 兜底 && arm.guard.is_none() {
                // 未守卫兜底：模式链到此必中，落空路径被堵死。
                // （其后的分支已不可达，仍照常生成，保守计入 有分支汇入。）
                落空可达 = false;
            }
            self.builder.position_at_end(next_bb);
        }

        // 所有分支不中（或兜底分支之后的不可达链）→ 落到 end（不可达时发 unreachable，避免虚假 PHI 前驱）
        let fallthrough_bb = self.builder.get_insert_block();
        if 落空可达 {
            self.builder
                .build_unconditional_branch(end_bb)
                .map_err(|e| e.to_string())?;
        } else {
            self.builder
                .build_unreachable()
                .map_err(|e| e.to_string())?;
        }
        self.builder.position_at_end(end_bb);

        if !落空可达 && !有分支汇入 {
            // 全分支终结 + 无落空路径：end 不可达。发 unreachable，让上层的
            // 当前块已终结() 生效 —— 函数尾不再要求多余的 `返回 不可达`。
            self.builder
                .build_unreachable()
                .map_err(|e| e.to_string())?;
            return Ok(None);
        }

        let 合并结果 =
            self.merge_match_arm_values(分支值, 有空分支, 落空可达, fallthrough_bb, end_bb)?;

        // ARC：目标值若是结构上新建的 OWNED RC 临时（如函数调用返回的串）→ 释放。
        // 变量 / 字面量（BORROWED / immortal）不动。
        self.arc_release_if_owned(v, vt, &m.value);
        Ok(合并结果)
    }

    /// 枚举 匹配降级：tag 比较 if-else 链 + 载荷解构（BORROWED 借用，retain/release 平衡）。
    ///
    /// - 无载荷枚举：`v` 是 i64 tag，直接与变体 tag 比较。
    /// - 装箱枚举：`v` 是指针，load 槽0 得 tag；命中变体后 load 槽1.. 载荷绑进变量。
    /// - 分支形式：`变体名 =>`（含无载荷 `点`）/ `变体名(绑定...) =>` / `_` / 整体绑定兜底。
    /// - 穷尽性：无 `_`/整体兜底且未覆盖全部变体（无守卫分支才算覆盖）→ 编译报错。
    #[allow(clippy::too_many_arguments)]
    fn emit_enum_match(
        &mut self,
        idx: u32,
        装箱: bool,
        v: BasicValueEnum<'ctx>,
        vt: QiType,
        m: &MatchExpression,
        func: inkwell::values::FunctionValue<'ctx>,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        let i64t = self.ctx.i64_type();
        let 变体表 = self.符号.枚举[idx as usize].变体.clone();
        let 是变体 = |name: &str| 变体表.iter().any(|v| v.名字 == name);

        // ── 穷尽性预检 + 模式合法性校验（一次遍历）──
        let mut 覆盖: HashSet<String> = HashSet::new();
        let mut 有兜底 = false;
        for arm in &m.arms {
            let 无守卫 = arm.guard.is_none();
            match &arm.pattern {
                MatchPattern::通配符 => {
                    if 无守卫 {
                        有兜底 = true;
                    }
                }
                MatchPattern::变量绑定(name) => {
                    if 是变体(name) {
                        if 无守卫 {
                            覆盖.insert(name.clone());
                        }
                    } else if 无守卫 {
                        有兜底 = true; // 整体绑定当兜底
                    }
                }
                MatchPattern::枚举变体模式 {
                    variant_name,
                    bindings,
                    ..
                } => {
                    let vinfo =
                        变体表
                            .iter()
                            .find(|v| &v.名字 == variant_name)
                            .ok_or_else(|| {
                                format!(
                                    "匹配：枚举 {} 没有变体 {}",
                                    super::enum_gen::enum_display_name(
                                        &self.符号.枚举[idx as usize].名字
                                    ),
                                    variant_name
                                )
                            })?;
                    if bindings.len() != vinfo.载荷.len() {
                        return Err(format!(
                            "匹配：变体 {} 解构需要 {} 个绑定，实际写了 {} 个",
                            variant_name,
                            vinfo.载荷.len(),
                            bindings.len()
                        ));
                    }
                    if 无守卫 {
                        覆盖.insert(variant_name.clone());
                    }
                }
                MatchPattern::或模式(subs) => {
                    for sub in subs {
                        match sub {
                            MatchPattern::变量绑定(name) if 是变体(name) => {
                                if 无守卫 {
                                    覆盖.insert(name.clone());
                                }
                            }
                            MatchPattern::枚举变体模式 {
                                variant_name,
                                bindings,
                                ..
                            } => {
                                if !bindings.is_empty() {
                                    return Err(format!(
                                        "匹配：枚举或模式 `{}` 暂不支持带载荷变量绑定",
                                        variant_name
                                    ));
                                }
                                if !是变体(variant_name) {
                                    return Err(format!(
                                        "匹配：枚举 {} 没有变体 {}",
                                        super::enum_gen::enum_display_name(
                                            &self.符号.枚举[idx as usize].名字
                                        ),
                                        variant_name
                                    ));
                                }
                                if 无守卫 {
                                    覆盖.insert(variant_name.clone());
                                }
                            }
                            _ => {
                                return Err(
                                    "匹配：枚举或模式只支持无载荷变体名（如 `红 | 黄 =>`）"
                                        .to_string(),
                                );
                            }
                        }
                    }
                }
                MatchPattern::字面量(_) => {
                    return Err(
                        "匹配：枚举目标的分支要用变体名（如 `红 =>` / `圆(x) =>`），不能用字面量"
                            .to_string(),
                    );
                }
                _ => {
                    return Err("匹配：枚举目标暂不支持该模式（用变体名 / `_` 兜底）".to_string());
                }
            }
        }
        if !有兜底 {
            let 缺: Vec<String> = 变体表
                .iter()
                .map(|v| v.名字.clone())
                .filter(|n| !覆盖.contains(n))
                .collect();
            if !缺.is_empty() {
                return Err(format!(
                    "匹配：未覆盖枚举 {} 的全部变体，缺少 [{}]。补齐这些分支，或加 `_ =>` 兜底",
                    super::enum_gen::enum_display_name(&self.符号.枚举[idx as usize].名字),
                    缺.join("、")
                ));
            }
        }

        // ── tag 值 ──
        let tagval: IntValue<'ctx> = if 装箱 {
            let base = v.into_pointer_value();
            let tp = self.slot_ptr(base, i64t.into(), 0)?;
            self.builder
                .build_load(i64t, tp, "tag")
                .map_err(|e| e.to_string())?
                .into_int_value()
        } else {
            v.into_int_value()
        };

        let end_bb = self.ctx.append_basic_block(func, "match.end");
        // 枚举匹配经上方穷尽性校验已保证全覆盖，落空路径不可达。
        let 落空可达 = false;
        let mut 有分支汇入 = false;
        let mut 有空分支 = false;
        let mut 分支值: Vec<(BasicValueEnum<'ctx>, QiType, BasicBlock<'ctx>)> = Vec::new();

        for (i, arm) in m.arms.iter().enumerate() {
            let body_bb = self
                .ctx
                .append_basic_block(func, &format!("ematch.body{}", i));
            let next_bb = self
                .ctx
                .append_basic_block(func, &format!("ematch.next{}", i));

            // 兜底：`_` 或 整体绑定（变量绑定且名字不是变体）
            let 整体绑定名: Option<String> = match &arm.pattern {
                MatchPattern::变量绑定(name) if !是变体(name) => Some(name.clone()),
                _ => None,
            };
            let 兜底 = matches!(arm.pattern, MatchPattern::通配符) || 整体绑定名.is_some();

            if 兜底 {
                self.builder
                    .build_unconditional_branch(body_bb)
                    .map_err(|e| e.to_string())?;
            } else if let MatchPattern::或模式(subs) = &arm.pattern {
                let mut acc: Option<IntValue<'ctx>> = None;
                for sub in subs {
                    let variant_name = match sub {
                        MatchPattern::变量绑定(name) => name.as_str(),
                        MatchPattern::枚举变体模式 { variant_name, .. } => {
                            variant_name.as_str()
                        }
                        _ => unreachable!(),
                    };
                    let vtag = 变体表
                        .iter()
                        .find(|v| v.名字 == variant_name)
                        .map(|v| v.tag)
                        .ok_or_else(|| format!("匹配：变体 {} 未登记", variant_name))?;
                    let c = self
                        .builder
                        .build_int_compare(
                            IntPredicate::EQ,
                            tagval,
                            i64t.const_int(vtag as u64, true),
                            "ematch.ortag",
                        )
                        .map_err(|e| e.to_string())?;
                    acc = Some(match acc {
                        None => c,
                        Some(a) => self
                            .builder
                            .build_or(a, c, "ematch.or")
                            .map_err(|e| e.to_string())?,
                    });
                }
                let cond = acc.ok_or_else(|| "匹配：空的枚举或模式".to_string())?;
                self.builder
                    .build_conditional_branch(cond, body_bb, next_bb)
                    .map_err(|e| e.to_string())?;
            } else {
                // 变体名 → tag 常量；命中 = tagval == 该 tag
                let variant_name = match &arm.pattern {
                    MatchPattern::变量绑定(name) => name.clone(), // 无载荷变体
                    MatchPattern::枚举变体模式 { variant_name, .. } => variant_name.clone(),
                    _ => unreachable!(),
                };
                let vtag = 变体表
                    .iter()
                    .find(|v| v.名字 == variant_name)
                    .map(|v| v.tag)
                    .ok_or_else(|| format!("匹配：变体 {} 未登记", variant_name))?;
                let cond = self
                    .builder
                    .build_int_compare(
                        IntPredicate::EQ,
                        tagval,
                        i64t.const_int(vtag as u64, true),
                        "ematch.tageq",
                    )
                    .map_err(|e| e.to_string())?;
                self.builder
                    .build_conditional_branch(cond, body_bb, next_bb)
                    .map_err(|e| e.to_string())?;
            }

            self.builder.position_at_end(body_bb);

            // ── 绑定：整体绑定 / 载荷解构 ──
            // (name, 旧绑定) 用于分支结束后恢复；rc槽 用于 fall-through 平衡 release。
            let mut 旧绑定: Vec<(String, Option<(PointerValue<'ctx>, QiType)>)> = Vec::new();
            let mut rc槽: Vec<(PointerValue<'ctx>, QiType)> = Vec::new();

            if let Some(name) = &整体绑定名 {
                // 整体绑定：绑 scrutinee 本身
                let llvmt = self
                    .llvm_basic_type(vt)
                    .ok_or_else(|| "匹配 整体绑定类型无效".to_string())?;
                let slot = self.entry_block_alloca(llvmt, name)?;
                if self.arc_enabled() && super::ownership::is_rc_type(vt) && v.is_pointer_value() {
                    self.arc_retain_any(v, vt); // +1，出口/fall-through -1 平衡
                    rc槽.push((slot, vt));
                }
                self.builder
                    .build_store(slot, v)
                    .map_err(|e| e.to_string())?;
                let old = self.变量表.insert(name.clone(), (slot, vt));
                self.符号.declare_var(name, vt);
                旧绑定.push((name.clone(), old));
            } else if let MatchPattern::枚举变体模式 {
                variant_name,
                bindings,
                ..
            } = &arm.pattern
            {
                // 载荷解构（仅装箱枚举有载荷；无载荷变体 bindings 为空）
                let 载荷类型: Vec<QiType> = 变体表
                    .iter()
                    .find(|v| &v.名字 == variant_name)
                    .map(|v| v.载荷.clone())
                    .unwrap_or_default();
                if !载荷类型.is_empty() {
                    let base = v.into_pointer_value();
                    for (k, (bpat, ft)) in bindings.iter().zip(载荷类型.iter()).enumerate() {
                        // 绑定子模式：变量绑定(name) 取值；通配符 跳过
                        let name = match bpat {
                            MatchPattern::变量绑定(n) => n.clone(),
                            MatchPattern::通配符 => continue,
                            _ => return Err("匹配：变体载荷位置只支持变量名或 `_`".to_string()),
                        };
                        let llvmt = self
                            .llvm_basic_type(*ft)
                            .ok_or_else(|| "匹配 载荷类型无效".to_string())?;
                        let slotp = self.slot_ptr(base, i64t.into(), (k + 1) as u64)?;
                        let val = self
                            .builder
                            .build_load(llvmt, slotp, &name)
                            .map_err(|e| e.to_string())?;
                        let local = self.entry_block_alloca(llvmt, &name)?;
                        // RC 载荷绑定：retain +1（出口/fall-through -1 平衡），借用不动 scrutinee
                        if self.arc_enabled()
                            && super::ownership::is_rc_type(*ft)
                            && val.is_pointer_value()
                        {
                            self.arc_retain_any(val, *ft);
                            rc槽.push((local, *ft));
                        }
                        self.builder
                            .build_store(local, val)
                            .map_err(|e| e.to_string())?;
                        let old = self.变量表.insert(name.clone(), (local, *ft));
                        self.符号.declare_var(&name, *ft);
                        旧绑定.push((name.clone(), old));
                    }
                }
            }

            // 守卫：命中后再测；不中 → 下一分支。守卫失败路径必须平衡释放已 retain
            // 的 RC 载荷绑定（否则守卫落空时泄漏），故经 guard_fail 清理块再入 next。
            if let Some(g) = &arm.guard {
                let gv = self.emit_cond(g)?;
                let guard_ok = self
                    .ctx
                    .append_basic_block(func, &format!("ematch.guard{}", i));
                if rc槽.is_empty() {
                    self.builder
                        .build_conditional_branch(gv, guard_ok, next_bb)
                        .map_err(|e| e.to_string())?;
                } else {
                    let guard_fail = self
                        .ctx
                        .append_basic_block(func, &format!("ematch.gfail{}", i));
                    self.builder
                        .build_conditional_branch(gv, guard_ok, guard_fail)
                        .map_err(|e| e.to_string())?;
                    self.builder.position_at_end(guard_fail);
                    let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
                    for (slot, t) in &rc槽 {
                        let cur = self
                            .builder
                            .build_load(ptrt, *slot, "arc.gfail")
                            .map_err(|e| e.to_string())?;
                        self.arc_release_any(cur, *t);
                    }
                    self.builder
                        .build_unconditional_branch(next_bb)
                        .map_err(|e| e.to_string())?;
                }
                self.builder.position_at_end(guard_ok);
            }

            let r = self.emit_match_arm_body(&arm.body, func);
            // fall-through（体未终结）：平衡释放 RC 绑定（+1 归还）；
            // 注意 生成匹配分支体 已对返回的 BORROWED RC 值完成 retain(+1)，此处释放安全。
            if r.is_ok() && !self.cur_block_terminated() {
                for (slot, t) in &rc槽 {
                    let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
                    let cur = self
                        .builder
                        .build_load(ptrt, *slot, "arc.bind")
                        .map_err(|e| e.to_string())?;
                    self.arc_release_any(cur, *t);
                }
            }
            // 恢复旧绑定（无论体是否终结）：匹配 之后作用域不被污染
            for (name, old) in 旧绑定.into_iter().rev() {
                match old {
                    Some(o) => {
                        self.变量表.insert(name, o);
                    }
                    None => {
                        self.变量表.remove(&name);
                    }
                }
            }
            let 分支结果 = r?;
            if !self.cur_block_terminated() {
                有分支汇入 = true;
                if let Some(cur_bb) = self.builder.get_insert_block() {
                    match 分支结果 {
                        Some((av, at)) => 分支值.push((av, at, cur_bb)),
                        None => 有空分支 = true,
                    }
                }
            }
            self.branch_if_unterminated(end_bb)?;

            self.builder.position_at_end(next_bb);
        }

        // 枚举匹配穷尽：末 next_bb 不可达
        let fallthrough_bb = self.builder.get_insert_block();
        self.builder
            .build_unreachable()
            .map_err(|e| e.to_string())?;
        self.builder.position_at_end(end_bb);

        if !落空可达 && !有分支汇入 {
            self.builder
                .build_unreachable()
                .map_err(|e| e.to_string())?;
            return Ok(None);
        }

        let 合并结果 =
            self.merge_match_arm_values(分支值, 有空分支, 落空可达, fallthrough_bb, end_bb)?;

        // ARC：scrutinee 若是 OWNED 临时（如就地构造的装箱枚举）→ 释放
        self.arc_release_if_owned(v, vt, &m.value);
        Ok(合并结果)
    }

    /// 执行单个匹配分支体，并提取尾表达式的值（若末尾是 `表达式语句` 且块未终结）。
    /// ARC 纪律：若产出的是 BORROWED RC 值，在此立即 retain 为 OWNED(+1)，
    /// 保证无论后续释放枚举载荷绑定还是 PHI 合并，分支产出的 RC 值统一为 OWNED(+1)。
    fn emit_match_arm_body(
        &mut self,
        stmts: &[AstNode],
        func: FunctionValue<'ctx>,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        self.符号.enter_scope();
        self.作用域遮蔽栈.push(Vec::new());
        if stmts.is_empty() {
            self.pop_scope_frame();
            self.符号.exit_scope();
            return Ok(None);
        }
        for s in &stmts[..stmts.len() - 1] {
            let r = self.emit_stmt(s, func);
            if r.is_err() {
                self.pop_scope_frame();
                self.符号.exit_scope();
                return r.map(|_| None);
            }
            if self.cur_block_terminated() {
                self.pop_scope_frame();
                self.符号.exit_scope();
                return Ok(None);
            }
        }
        let last = &stmts[stmts.len() - 1];
        let res = match last {
            AstNode::表达式语句(es) => match self.emit_expr(&es.expression) {
                Ok(Some((v, t))) => {
                    if !self.cur_block_terminated()
                        && self.arc_enabled()
                        && super::ownership::is_rc_type(t)
                        && v.is_pointer_value()
                        && !self.expr_owns_rc(&es.expression, t)
                    {
                        self.arc_retain_any(v, t);
                    }
                    Ok(Some((v, t)))
                }
                Ok(None) => Ok(None),
                Err(e) => Err(e),
            },
            _ => self.emit_stmt(last, func).map(|_| None),
        };
        self.pop_scope_frame();
        self.符号.exit_scope();
        res
    }

    /// 合并所有非终结分支的值为 end_bb 的 PHI 节点；若含空分支或分支类型不兼容，
    /// 则视作语句式匹配：在各分支跳转前释放已持有的 OWNED RC 值并返回 Ok(None)。
    fn merge_match_arm_values(
        &mut self,
        分支值: Vec<(BasicValueEnum<'ctx>, QiType, BasicBlock<'ctx>)>,
        有空分支: bool,
        落空可达: bool,
        fallthrough_bb: Option<BasicBlock<'ctx>>,
        end_bb: BasicBlock<'ctx>,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        let 清理已产出rc =
            |this: &mut Self, items: &[(BasicValueEnum<'ctx>, QiType, BasicBlock<'ctx>)]| {
                if !this.arc_enabled() {
                    return;
                }
                for &(av, at, bb) in items {
                    if super::ownership::is_rc_type(at) && av.is_pointer_value() {
                        if let Some(term) = bb.get_terminator() {
                            this.builder.position_before(&term);
                            this.arc_release_any(av, at);
                        }
                    }
                }
                this.builder.position_at_end(end_bb);
            };

        if 有空分支 || 分支值.is_empty() {
            清理已产出rc(self, &分支值);
            return Ok(None);
        }

        let mut 目标 = 分支值[0].1;
        let mut 兼容 = true;
        for &(_, t, _) in &分支值[1..] {
            if t == 目标 {
                continue;
            }
            match (目标, t) {
                (QiType::整数, QiType::浮点数) | (QiType::浮点数, QiType::整数) => {
                    目标 = QiType::浮点数;
                }
                (QiType::布尔, QiType::整数) | (QiType::整数, QiType::布尔) => {
                    目标 = QiType::整数;
                }
                (QiType::布尔, QiType::浮点数) | (QiType::浮点数, QiType::布尔) => {
                    目标 = QiType::浮点数;
                }
                _ => {
                    兼容 = false;
                    break;
                }
            }
        }
        let Some(目标llvm) = self.llvm_basic_type(目标) else {
            清理已产出rc(self, &分支值);
            return Ok(None);
        };
        if !兼容 {
            清理已产出rc(self, &分支值);
            return Ok(None);
        }

        let mut 协调后: Vec<(BasicValueEnum<'ctx>, BasicBlock<'ctx>)> =
            Vec::with_capacity(分支值.len());
        for (av, at, bb) in 分支值 {
            let v = if at != 目标 {
                if let Some(term) = bb.get_terminator() {
                    self.builder.position_before(&term);
                }
                self.coerce_to_type(av, at, 目标)?
            } else {
                av
            };
            协调后.push((v, bb));
        }

        self.builder.position_at_end(end_bb);
        let phi = self
            .builder
            .build_phi(目标llvm, "match.val")
            .map_err(|e| e.to_string())?;
        for (av, bb) in &协调后 {
            phi.add_incoming(&[(av, *bb)]);
        }
        if 落空可达 {
            if let Some(ft_bb) = fallthrough_bb {
                let zero = 目标llvm.const_zero();
                phi.add_incoming(&[(&zero, ft_bb)]);
            }
        }
        Ok(Some((phi.as_basic_value(), 目标)))
    }

    /// 单个模式 → i1 命中条件（仅字面量 / 或模式；兜底模式恒真；其余报错）。
    fn match_pattern_cond(
        &mut self,
        p: &MatchPattern,
        v: BasicValueEnum<'ctx>,
        vt: QiType,
    ) -> Result<IntValue<'ctx>, String> {
        match p {
            MatchPattern::字面量(lit) => self.match_literal_cond(lit, v, vt),
            MatchPattern::范围模式 {
                start,
                end,
                inclusive,
            } => {
                if !v.is_int_value() {
                    return Err("匹配：区间模式仅支持整数目标".to_string());
                }
                let iv = v.into_int_value();
                let i64t = iv.get_type();
                let mut cond: Option<IntValue<'ctx>> = None;
                if let Some(s_node) = start {
                    if let AstNode::字面量表达式(lit) = s_node.as_ref() {
                        if let LiteralValue::整数(n) = lit.value {
                            let c = self
                                .builder
                                .build_int_compare(
                                    IntPredicate::SGE,
                                    iv,
                                    i64t.const_int(n as u64, true),
                                    "match.rge",
                                )
                                .map_err(|e| e.to_string())?;
                            cond = Some(c);
                        }
                    }
                }
                if let Some(e_node) = end {
                    if let AstNode::字面量表达式(lit) = e_node.as_ref() {
                        if let LiteralValue::整数(n) = lit.value {
                            let pred = if *inclusive {
                                IntPredicate::SLE
                            } else {
                                IntPredicate::SLT
                            };
                            let c = self
                                .builder
                                .build_int_compare(
                                    pred,
                                    iv,
                                    i64t.const_int(n as u64, true),
                                    "match.rle",
                                )
                                .map_err(|e| e.to_string())?;
                            cond = Some(match cond {
                                None => c,
                                Some(prev) => self
                                    .builder
                                    .build_and(prev, c, "match.rand")
                                    .map_err(|e| e.to_string())?,
                            });
                        }
                    }
                }
                cond.ok_or_else(|| "匹配：区间模式需要整数起止边界".to_string())
            }
            MatchPattern::或模式(ps) => {
                let mut acc: Option<IntValue<'ctx>> = None;
                for sub in ps {
                    let c = self.match_pattern_cond(sub, v, vt)?;
                    acc = Some(match acc {
                        None => c,
                        Some(a) => self
                            .builder
                            .build_or(a, c, "match.or")
                            .map_err(|e| e.to_string())?,
                    });
                }
                acc.ok_or_else(|| "匹配：空的或模式".to_string())
            }
            MatchPattern::通配符 | MatchPattern::变量绑定(_) => {
                Ok(self.ctx.bool_type().const_int(1, false))
            }
            _ => Err(
                "匹配 暂不支持该模式（当前支持：整数/浮点/布尔/字符串字面量、或模式、守卫、_ 与变量绑定兜底）"
                    .to_string(),
            ),
        }
    }

    /// 字面量模式 → i1 相等条件。
    fn match_literal_cond(
        &mut self,
        lit: &LiteralValue,
        v: BasicValueEnum<'ctx>,
        vt: QiType,
    ) -> Result<IntValue<'ctx>, String> {
        match lit {
            LiteralValue::整数(n) => {
                if !v.is_int_value() {
                    return Err("匹配：整数模式但目标不是整数".to_string());
                }
                let iv = v.into_int_value();
                let c = iv.get_type().const_int(*n as u64, true);
                self.builder
                    .build_int_compare(IntPredicate::EQ, iv, c, "match.int")
                    .map_err(|e| e.to_string())
            }
            LiteralValue::字符(ch) => {
                if !v.is_int_value() {
                    return Err("匹配：字符模式但目标不是整数/字符".to_string());
                }
                let iv = v.into_int_value();
                let c = iv.get_type().const_int(*ch as u64, false);
                self.builder
                    .build_int_compare(IntPredicate::EQ, iv, c, "match.chr")
                    .map_err(|e| e.to_string())
            }
            LiteralValue::布尔(b) => {
                if !v.is_int_value() {
                    return Err("匹配：布尔模式但目标不是布尔".to_string());
                }
                let iv = v.into_int_value();
                let c = iv.get_type().const_int(*b as u64, false);
                self.builder
                    .build_int_compare(IntPredicate::EQ, iv, c, "match.bool")
                    .map_err(|e| e.to_string())
            }
            LiteralValue::浮点数(f) => {
                if !v.is_float_value() {
                    return Err("匹配：浮点模式但目标不是浮点数".to_string());
                }
                let fv = v.into_float_value();
                let c = self.ctx.f64_type().const_float(*f);
                self.builder
                    .build_float_compare(FloatPredicate::OEQ, fv, c, "match.flt")
                    .map_err(|e| e.to_string())
            }
            LiteralValue::字符串(s) => {
                if vt != QiType::字符串 || !v.is_pointer_value() {
                    return Err("匹配：字符串模式但目标不是字符串".to_string());
                }
                let lit_ptr = self.emit_immortal_string(s, "qi.match.str")?;
                let f = self
                    .module
                    .get_function("qi_runtime_string_compare")
                    .ok_or_else(|| "运行时函数未声明: qi_runtime_string_compare".to_string())?;
                let cs = self
                    .builder
                    .build_call(f, &[v.into(), lit_ptr.into()], "match.strcmp")
                    .map_err(|e| e.to_string())?;
                let r = cs
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "string_compare 未返回".to_string())?
                    .into_int_value();
                self.builder
                    .build_int_compare(
                        IntPredicate::EQ,
                        r,
                        r.get_type().const_zero(),
                        "match.streq",
                    )
                    .map_err(|e| e.to_string())
            }
        }
    }
}
