//! Codegen for `?` error/option propagation (`TryPropagateExpression`) and
//! `??` null-coalescing (`NullCoalesceExpression`).

use super::super::types::Qi类型;
use super::super::后端;
use crate::parser::ast::{NullCoalesceExpression, TryPropagateExpression};
use inkwell::values::BasicValueEnum;
use inkwell::IntPredicate;

impl<'ctx> 后端<'ctx> {
    /// Emit postfix `?` on `结果<T, E>` or `选项<T>`.
    ///
    /// - Unwraps `成(v)` / `有(v)` and yields an OWNED (+1 for RC) value of type `T`.
    /// - On `败(e)` / `无`, constructs the enclosing function's return enum variant,
    ///   runs active `延迟` cleanups, releases ARC locals, pops try frames, and returns early.
    pub(in super::super) fn emit_try_propagate(
        &mut self,
        tp: &TryPropagateExpression,
    ) -> Result<(BasicValueEnum<'ctx>, Qi类型), String> {
        let func = self
            .builder
            .get_insert_block()
            .and_then(|b| b.get_parent())
            .ok_or_else(|| "传播运算符 `?`：缺少当前函数上下文".to_string())?;
        if self.在入口中 {
            return Err(
                "`?` 不能在 `入口` 函数中使用（入口函数不返回 结果<T, E> 或 选项<T>）".to_string(),
            );
        }
        if self.in_defer {
            return Err("`?` 不能在 `延迟` 块中使用".to_string());
        }
        if self.协程当前.is_some() {
            return Err("`?` 暂不支持在含 等待 的协程函数内使用".to_string());
        }

        let (val, val_ty) = self
            .生成表达式(&tp.expression)?
            .ok_or_else(|| "`?` 左侧表达式无值".to_string())?;
        let Qi类型::装箱枚举(eidx) = val_ty else {
            return Err(format!(
                "`?` 只能用于 `结果<T, E>` 或 `选项<T>`，实际类型为 {}",
                self.符号.类型名(val_ty)
            ));
        };

        let (enum_name, variants) = {
            let info = self
                .符号
                .枚举信息(eidx)
                .ok_or_else(|| "`?`：枚举信息缺失".to_string())?;
            (info.名字.clone(), info.变体.clone())
        };

        let is_result = enum_name.starts_with("结果$");
        let is_option = enum_name.starts_with("选项$");
        if !is_result && !is_option {
            return Err(format!(
                "`?` 只能用于 `结果<T, E>` 或 `选项<T>`，实际为枚举 {}",
                super::super::enum_gen::枚举显示名(&enum_name)
            ));
        }

        let Qi类型::装箱枚举(ret_eidx) = self.当前返回类型 else {
            let expected = if is_result {
                "结果<_, E>"
            } else {
                "选项<_>"
            };
            return Err(format!(
                "在返回类型为 {} 的函数中不能使用 `{}` 的 `?` 传播（函数返回类型须为 {}）",
                self.符号.类型名(self.当前返回类型),
                super::super::enum_gen::枚举显示名(&enum_name),
                expected
            ));
        };
        let (ret_enum_name, ret_max_slots, ret_variants) = {
            let info = self
                .符号
                .枚举信息(ret_eidx)
                .ok_or_else(|| "`?`：函数返回枚举信息缺失".to_string())?;
            (info.名字.clone(), info.最大载荷槽, info.变体.clone())
        };
        if (is_result && !ret_enum_name.starts_with("结果$"))
            || (is_option && !ret_enum_name.starts_with("选项$"))
        {
            return Err(format!(
                "`?` 传播类型不匹配：表达式为 {}，但函数返回类型是 {}",
                super::super::enum_gen::枚举显示名(&enum_name),
                super::super::enum_gen::枚举显示名(&ret_enum_name)
            ));
        }

        let i64t = self.ctx.i64_type();
        let src_ptr = val.into_pointer_value();
        let src_owned = self.弧开() && self.表达式拥有RC(&tp.expression, val_ty);

        let tag_ptr = self.槽指针(src_ptr, i64t.into(), 0)?;
        let tag_val = self
            .builder
            .build_load(i64t, tag_ptr, "try.tag")
            .map_err(|e| e.to_string())?
            .into_int_value();

        let ok_variant_name = if is_result { "成" } else { "有" };
        let err_variant_name = if is_result { "败" } else { "无" };
        let ok_v = variants
            .iter()
            .find(|v| v.名字 == ok_variant_name)
            .ok_or_else(|| format!("枚举缺少 {} 变体", ok_variant_name))?;
        let ok_ty = *ok_v
            .载荷
            .first()
            .ok_or_else(|| format!("{} 变体缺少载荷类型", ok_variant_name))?;
        let ret_err_v = ret_variants
            .iter()
            .find(|v| v.名字 == err_variant_name)
            .ok_or_else(|| format!("返回枚举缺少 {} 变体", err_variant_name))?;

        let is_ok = self
            .builder
            .build_int_compare(
                IntPredicate::EQ,
                tag_val,
                i64t.const_int(ok_v.tag as u64, true),
                "try.is_ok",
            )
            .map_err(|e| e.to_string())?;

        let ok_bb = self.ctx.append_basic_block(func, "try.ok");
        let err_bb = self.ctx.append_basic_block(func, "try.err");
        self.builder
            .build_conditional_branch(is_ok, ok_bb, err_bb)
            .map_err(|e| e.to_string())?;

        // Early-return path: construct return enum variant (`败(e)` or `无`), run defers & ARC cleanup, return.
        self.builder.position_at_end(err_bb);
        let ret_enum_val = {
            let size = i64t.const_int(((1 + ret_max_slots) as u64) * 8, false);
            let alloc_name = if self.弧开() {
                "qi_obj_alloc"
            } else {
                "qi_runtime_alloc"
            };
            let alloc_fn = self
                .module
                .get_function(alloc_name)
                .ok_or_else(|| format!("运行时函数未声明: {}", alloc_name))?;
            let dst_base = self
                .builder
                .build_call(alloc_fn, &[size.into()], "try.ret.enum")
                .map_err(|e| e.to_string())?
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| "枚举分配未返回指针".to_string())?
                .into_pointer_value();
            let dst_tag = self.槽指针(dst_base, i64t.into(), 0)?;
            self.builder
                .build_store(dst_tag, i64t.const_int(ret_err_v.tag as u64, true))
                .map_err(|e| e.to_string())?;

            if is_result {
                let src_err_v = variants
                    .iter()
                    .find(|v| v.名字 == "败")
                    .ok_or_else(|| "结果枚举缺少 败 变体".to_string())?;
                let src_err_ty = *src_err_v
                    .载荷
                    .first()
                    .ok_or_else(|| "结果.败 缺少错误载荷类型".to_string())?;
                let dst_err_ty = *ret_err_v
                    .载荷
                    .first()
                    .ok_or_else(|| "返回结果.败 缺少错误载荷类型".to_string())?;
                let src_err_llvm = self
                    .llvm基础类型(src_err_ty)
                    .ok_or_else(|| "错误载荷类型无效".to_string())?;
                let src_slot = self.槽指针(src_ptr, i64t.into(), 1)?;
                let raw_err = self
                    .builder
                    .build_load(src_err_llvm, src_slot, "try.err.val")
                    .map_err(|e| e.to_string())?;
                let coerced_err = self.协调到类型(raw_err, src_err_ty, dst_err_ty)?;
                // Retain error payload before releasing temporary source enum.
                if self.弧开()
                    && super::super::ownership::是RC类型(dst_err_ty)
                    && coerced_err.is_pointer_value()
                {
                    self.弧retain任意(coerced_err, dst_err_ty);
                }
                let dst_slot = self.槽指针(dst_base, i64t.into(), 1)?;
                self.builder
                    .build_store(dst_slot, coerced_err)
                    .map_err(|e| e.to_string())?;
            }

            if src_owned {
                self.弧release任意(val, val_ty);
            }
            dst_base
        };

        // Run active defer blocks, profiling exit, ARC local cleanup, try-frame pop, then return.
        self.emit_defers(func)?;
        self.剖析出口()?;
        self.弧释放局部()?;
        self.弹try帧()?;
        self.builder
            .build_return(Some(&ret_enum_val))
            .map_err(|e| e.to_string())?;

        // Unwrap success path: load payload slot 1, retain if RC (+1 OWNED), release temp enum if OWNED.
        self.builder.position_at_end(ok_bb);
        let ok_llvm = self
            .llvm基础类型(ok_ty)
            .ok_or_else(|| "`?` 解包载荷类型无效".to_string())?;
        let ok_slot = self.槽指针(src_ptr, i64t.into(), 1)?;
        let unwrapped = self
            .builder
            .build_load(ok_llvm, ok_slot, "try.ok.val")
            .map_err(|e| e.to_string())?;
        if self.弧开() && super::super::ownership::是RC类型(ok_ty) && unwrapped.is_pointer_value()
        {
            self.弧retain任意(unwrapped, ok_ty);
        }
        if src_owned {
            self.弧release任意(val, val_ty);
        }
        Ok((unwrapped, ok_ty))
    }

    /// Emit `opt ?? fallback` on `选项<T>`.
    ///
    /// Lazily evaluates `fallback` only when `opt` is `无`. Always yields an OWNED (+1 for RC)
    /// value of type `T`.
    pub(in super::super) fn emit_null_coalesce(
        &mut self,
        nc: &NullCoalesceExpression,
    ) -> Result<(BasicValueEnum<'ctx>, Qi类型), String> {
        let func = self
            .builder
            .get_insert_block()
            .and_then(|b| b.get_parent())
            .ok_or_else(|| "`??`：缺少当前函数上下文".to_string())?;

        let (lv, lt) = self
            .生成表达式(&nc.left)?
            .ok_or_else(|| "`??` 左侧表达式无值".to_string())?;
        let Qi类型::装箱枚举(eidx) = lt else {
            return Err(format!(
                "`??` 左侧必须是 `选项<T>`，实际类型为 {}",
                self.符号.类型名(lt)
            ));
        };
        let (enum_name, some_tag, inner_ty) = {
            let info = self
                .符号
                .枚举信息(eidx)
                .ok_or_else(|| "`??`：枚举信息缺失".to_string())?;
            if !info.名字.starts_with("选项$") {
                return Err(format!(
                    "`??` 左侧必须是 `选项<T>`，实际为 {}",
                    super::super::enum_gen::枚举显示名(&info.名字)
                ));
            }
            let some_v = info
                .查变体("有")
                .ok_or_else(|| "选项枚举缺少 有 变体".to_string())?;
            let t = *some_v
                .载荷
                .first()
                .ok_or_else(|| "选项.有 缺少载荷类型".to_string())?;
            (info.名字.clone(), some_v.tag, t)
        };
        let _ = enum_name;

        let i64t = self.ctx.i64_type();
        let opt_ptr = lv.into_pointer_value();
        let left_owned = self.弧开() && self.表达式拥有RC(&nc.left, lt);
        let tag_ptr = self.槽指针(opt_ptr, i64t.into(), 0)?;
        let tag_val = self
            .builder
            .build_load(i64t, tag_ptr, "coal.tag")
            .map_err(|e| e.to_string())?
            .into_int_value();
        let is_some = self
            .builder
            .build_int_compare(
                IntPredicate::EQ,
                tag_val,
                i64t.const_int(some_tag as u64, true),
                "coal.is_some",
            )
            .map_err(|e| e.to_string())?;

        let some_bb = self.ctx.append_basic_block(func, "coal.some");
        let none_bb = self.ctx.append_basic_block(func, "coal.none");
        let end_bb = self.ctx.append_basic_block(func, "coal.end");
        self.builder
            .build_conditional_branch(is_some, some_bb, none_bb)
            .map_err(|e| e.to_string())?;

        // Some branch: unwrap payload, retain if RC (+1 OWNED), release temp Option if OWNED.
        self.builder.position_at_end(some_bb);
        let inner_llvm = self
            .llvm基础类型(inner_ty)
            .ok_or_else(|| "`??` 载荷类型无效".to_string())?;
        let payload_slot = self.槽指针(opt_ptr, i64t.into(), 1)?;
        let some_val = self
            .builder
            .build_load(inner_llvm, payload_slot, "coal.val")
            .map_err(|e| e.to_string())?;
        if self.弧开() && super::super::ownership::是RC类型(inner_ty) && some_val.is_pointer_value()
        {
            self.弧retain任意(some_val, inner_ty);
        }
        if left_owned {
            self.弧release任意(lv, lt);
        }
        let some_end = self.builder.get_insert_block().unwrap();
        self.builder
            .build_unconditional_branch(end_bb)
            .map_err(|e| e.to_string())?;

        // None branch: release temp Option if OWNED, lazily evaluate fallback, retain if BORROWED RC.
        self.builder.position_at_end(none_bb);
        if left_owned {
            self.弧release任意(lv, lt);
        }
        let (rv_raw, rt_raw) = self
            .生成带期望(&nc.right, Some(inner_ty))?
            .ok_or_else(|| "`??` 右侧默认值表达式无值".to_string())?;
        let none_val = self.协调到类型(rv_raw, rt_raw, inner_ty)?;
        if self.弧开()
            && super::super::ownership::是RC类型(inner_ty)
            && none_val.is_pointer_value()
            && !self.表达式拥有RC(&nc.right, inner_ty)
        {
            self.弧retain任意(none_val, inner_ty);
        }
        let none_end = self.builder.get_insert_block().unwrap();
        self.builder
            .build_unconditional_branch(end_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(end_bb);
        let phi = self
            .builder
            .build_phi(inner_llvm, "coal.res")
            .map_err(|e| e.to_string())?;
        phi.add_incoming(&[(&some_val, some_end), (&none_val, none_end)]);
        Ok((phi.as_basic_value(), inner_ty))
    }
}
