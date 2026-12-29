//! Codegen for `?` error/option propagation (`TryPropagateExpression`) and
//! `??` null-coalescing (`NullCoalesceExpression`).

use super::super::types::QiType;
use super::super::CodegenBackend;
use crate::parser::ast::{NullCoalesceExpression, TryPropagateExpression};
use inkwell::values::BasicValueEnum;
use inkwell::IntPredicate;

impl<'ctx> CodegenBackend<'ctx> {
    /// Emit postfix `?` on `结果<T, E>` or `选项<T>`.
    ///
    /// - Unwraps `成(v)` / `有(v)` and yields an OWNED (+1 for RC) value of type `T`.
    /// - On `败(e)` / `无`, constructs the enclosing function's return enum variant,
    ///   runs active `延迟` cleanups, releases ARC locals, pops try frames, and returns early.
    pub(in super::super) fn emit_try_propagate(
        &mut self,
        tp: &TryPropagateExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let func = self
            .builder
            .get_insert_block()
            .and_then(|b| b.get_parent())
            .ok_or_else(|| "传播运算符 `?`：缺少当前函数上下文".to_string())?;
        if self.in_entry {
            return Err(
                "`?` 不能在 `入口` 函数中使用（入口函数不返回 结果<T, E> 或 选项<T>）".to_string(),
            );
        }
        if self.in_defer {
            return Err("`?` 不能在 `延迟` 块中使用".to_string());
        }
        if self.coro_curr.is_some() {
            return Err("`?` 暂不支持在含 等待 的协程函数内使用".to_string());
        }

        let (val, val_ty) = self
            .emit_expr(&tp.expression)?
            .ok_or_else(|| "`?` 左侧表达式无值".to_string())?;
        let QiType::BoxedEnum(eidx) = val_ty else {
            return Err(format!(
                "`?` 只能用于 `结果<T, E>` 或 `选项<T>`，实际类型为 {}",
                self.symbol.type_name(val_ty)
            ));
        };

        let (enum_name, variants) = {
            let info = self
                .symbol
                .enum_info(eidx)
                .ok_or_else(|| "`?`：枚举信息缺失".to_string())?;
            (info.name.clone(), info.variant.clone())
        };

        let is_result = enum_name.starts_with("结果$");
        let is_option = enum_name.starts_with("选项$");
        if !is_result && !is_option {
            return Err(format!(
                "`?` 只能用于 `结果<T, E>` 或 `选项<T>`，实际为枚举 {}",
                super::super::enum_gen::enum_display_name(&enum_name)
            ));
        }

        let QiType::BoxedEnum(ret_eidx) = self.current_ret_type else {
            let expected = if is_result {
                "结果<_, E>"
            } else {
                "选项<_>"
            };
            return Err(format!(
                "在返回类型为 {} 的函数中不能使用 `{}` 的 `?` 传播（函数返回类型须为 {}）",
                self.symbol.type_name(self.current_ret_type),
                super::super::enum_gen::enum_display_name(&enum_name),
                expected
            ));
        };
        let (ret_enum_name, ret_max_slots, ret_variants) = {
            let info = self
                .symbol
                .enum_info(ret_eidx)
                .ok_or_else(|| "`?`：函数返回枚举信息缺失".to_string())?;
            (
                info.name.clone(),
                info.max_payload_slots,
                info.variant.clone(),
            )
        };
        if (is_result && !ret_enum_name.starts_with("结果$"))
            || (is_option && !ret_enum_name.starts_with("选项$"))
        {
            return Err(format!(
                "`?` 传播类型不匹配：表达式为 {}，但函数返回类型是 {}",
                super::super::enum_gen::enum_display_name(&enum_name),
                super::super::enum_gen::enum_display_name(&ret_enum_name)
            ));
        }

        let i64t = self.ctx.i64_type();
        let src_ptr = val.into_pointer_value();
        let src_owned = self.arc_enabled() && self.expr_owns_rc(&tp.expression, val_ty);

        let tag_ptr = self.slot_ptr(src_ptr, i64t.into(), 0)?;
        let tag_val = self
            .builder
            .build_load(i64t, tag_ptr, "try.tag")
            .map_err(|e| e.to_string())?
            .into_int_value();

        let ok_variant_name = if is_result { "成功" } else { "有" };
        let err_variant_name = if is_result { "失败" } else { "没有" };
        let ok_v = variants
            .iter()
            .find(|v| v.name == ok_variant_name)
            .ok_or_else(|| format!("枚举缺少 {} 变体", ok_variant_name))?;
        let ok_ty = *ok_v
            .payload
            .first()
            .ok_or_else(|| format!("{} 变体缺少载荷类型", ok_variant_name))?;
        let ret_err_v = ret_variants
            .iter()
            .find(|v| v.name == err_variant_name)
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
            let alloc_name = if self.arc_enabled() {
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
            let dst_tag = self.slot_ptr(dst_base, i64t.into(), 0)?;
            self.builder
                .build_store(dst_tag, i64t.const_int(ret_err_v.tag as u64, true))
                .map_err(|e| e.to_string())?;

            if is_result {
                let src_err_v = variants
                    .iter()
                    .find(|v| v.name == "失败")
                    .ok_or_else(|| "结果枚举缺少 失败 变体".to_string())?;
                let src_err_ty = *src_err_v
                    .payload
                    .first()
                    .ok_or_else(|| "结果.失败 缺少错误载荷类型".to_string())?;
                let dst_err_ty = *ret_err_v
                    .payload
                    .first()
                    .ok_or_else(|| "返回结果.失败 缺少错误载荷类型".to_string())?;
                let src_err_llvm = self
                    .llvm_basic_type(src_err_ty)
                    .ok_or_else(|| "错误载荷类型无效".to_string())?;
                let src_slot = self.slot_ptr(src_ptr, i64t.into(), 1)?;
                let raw_err = self
                    .builder
                    .build_load(src_err_llvm, src_slot, "try.err.val")
                    .map_err(|e| e.to_string())?;
                let coerced_err = self.coerce_to_type(raw_err, src_err_ty, dst_err_ty)?;
                // Retain error payload before releasing temporary source enum.
                if self.arc_enabled()
                    && super::super::ownership::is_rc_type(dst_err_ty)
                    && coerced_err.is_pointer_value()
                {
                    self.arc_retain_any(coerced_err, dst_err_ty);
                }
                let dst_slot = self.slot_ptr(dst_base, i64t.into(), 1)?;
                self.builder
                    .build_store(dst_slot, coerced_err)
                    .map_err(|e| e.to_string())?;
            }

            if src_owned {
                self.arc_release_any(val, val_ty);
            }
            dst_base
        };

        // Run active defer blocks, profiling exit, ARC local cleanup, try-frame pop, then return.
        self.emit_defers(func)?;
        self.prof_exit()?;
        self.arc_release_locals()?;
        self.pop_try_frames()?;
        self.builder
            .build_return(Some(&ret_enum_val))
            .map_err(|e| e.to_string())?;

        // Unwrap success path: load payload slot 1, retain if RC (+1 OWNED), release temp enum if OWNED.
        self.builder.position_at_end(ok_bb);
        let ok_llvm = self
            .llvm_basic_type(ok_ty)
            .ok_or_else(|| "`?` 解包载荷类型无效".to_string())?;
        let ok_slot = self.slot_ptr(src_ptr, i64t.into(), 1)?;
        let unwrapped = self
            .builder
            .build_load(ok_llvm, ok_slot, "try.ok.val")
            .map_err(|e| e.to_string())?;
        if self.arc_enabled()
            && super::super::ownership::is_rc_type(ok_ty)
            && unwrapped.is_pointer_value()
        {
            self.arc_retain_any(unwrapped, ok_ty);
        }
        if src_owned {
            self.arc_release_any(val, val_ty);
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
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let func = self
            .builder
            .get_insert_block()
            .and_then(|b| b.get_parent())
            .ok_or_else(|| "`??`：缺少当前函数上下文".to_string())?;

        let (lv, lt) = self
            .emit_expr(&nc.left)?
            .ok_or_else(|| "`??` 左侧表达式无值".to_string())?;
        let QiType::BoxedEnum(eidx) = lt else {
            return Err(format!(
                "`??` 左侧必须是 `选项<T>`，实际类型为 {}",
                self.symbol.type_name(lt)
            ));
        };
        let (enum_name, some_tag, inner_ty) = {
            let info = self
                .symbol
                .enum_info(eidx)
                .ok_or_else(|| "`??`：枚举信息缺失".to_string())?;
            if !info.name.starts_with("选项$") {
                return Err(format!(
                    "`??` 左侧必须是 `选项<T>`，实际为 {}",
                    super::super::enum_gen::enum_display_name(&info.name)
                ));
            }
            let some_v = info
                .lookup_variant("有")
                .ok_or_else(|| "选项枚举缺少 有 变体".to_string())?;
            let t = *some_v
                .payload
                .first()
                .ok_or_else(|| "选项.有 缺少载荷类型".to_string())?;
            (info.name.clone(), some_v.tag, t)
        };
        let _ = enum_name;

        let i64t = self.ctx.i64_type();
        let opt_ptr = lv.into_pointer_value();
        let left_owned = self.arc_enabled() && self.expr_owns_rc(&nc.left, lt);
        let tag_ptr = self.slot_ptr(opt_ptr, i64t.into(), 0)?;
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
            .llvm_basic_type(inner_ty)
            .ok_or_else(|| "`??` 载荷类型无效".to_string())?;
        let payload_slot = self.slot_ptr(opt_ptr, i64t.into(), 1)?;
        let some_val = self
            .builder
            .build_load(inner_llvm, payload_slot, "coal.val")
            .map_err(|e| e.to_string())?;
        if self.arc_enabled()
            && super::super::ownership::is_rc_type(inner_ty)
            && some_val.is_pointer_value()
        {
            self.arc_retain_any(some_val, inner_ty);
        }
        if left_owned {
            self.arc_release_any(lv, lt);
        }
        let some_end = self.builder.get_insert_block().unwrap();
        self.builder
            .build_unconditional_branch(end_bb)
            .map_err(|e| e.to_string())?;

        // None branch: release temp Option if OWNED, lazily evaluate fallback, retain if BORROWED RC.
        self.builder.position_at_end(none_bb);
        if left_owned {
            self.arc_release_any(lv, lt);
        }
        let (rv_raw, rt_raw) = self
            .emit_with_expected(&nc.right, Some(inner_ty))?
            .ok_or_else(|| "`??` 右侧默认值表达式无值".to_string())?;
        let none_val = self.coerce_to_type(rv_raw, rt_raw, inner_ty)?;
        if self.arc_enabled()
            && super::super::ownership::is_rc_type(inner_ty)
            && none_val.is_pointer_value()
            && !self.expr_owns_rc(&nc.right, inner_ty)
        {
            self.arc_retain_any(none_val, inner_ty);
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
