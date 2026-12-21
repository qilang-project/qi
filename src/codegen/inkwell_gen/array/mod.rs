//! 数组字面量 + 数组索引访问 + `.长度` 属性。
//!
//! 表示：连续堆分配，**头部一个 i64 长度槽**，之后 n 个元素槽（每槽 8 字节）：
//!   `[len@0, elem0@1, elem1@2, ...]`
//! 索引访问对元素偏移 +1（跳过长度头）；`.长度` 读头。数组值本身是 ptr。
//! 仅支持同构标量元素（整数/浮点/布尔/指针）；嵌套/结构体元素按指针存。

mod grow;
use super::types::{ElemType, QiType};
use super::CodegenBackend;
use crate::parser::ast::{ArrayAccessExpression, ArrayLiteralExpression, AstNode};
use inkwell::values::{BasicValue, BasicValueEnum, IntValue, PointerValue};

impl<'ctx> CodegenBackend<'ctx> {
    /// `[a, b, c]` → 堆分配（长度头 + 元素）+ 逐元素 store，返回数组指针。
    pub(super) fn emit_array_literal(
        &mut self,
        arr: &ArrayLiteralExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        // 先求值首元素，以实际降级结果定元素类型（兼容闭包字面量 `[闭包(...){...}]`、
        // 泛型调用等 `推断表达式类型` 尚未登记签名的表达式）。
        let mut first_val_ir: Option<(BasicValueEnum<'ctx>, QiType)> = None;
        let elem = if let Some(first) = arr.elements.first() {
            let (v0, vt0) = self
                .emit_expr(first)?
                .ok_or_else(|| "数组元素无值".to_string())?;
            let e = ElemType::from_scalar(vt0);
            first_val_ir = Some((v0, vt0));
            e
        } else {
            ElemType::Int
        };

        let n = arr.elements.len() as u64;
        let i64t = self.ctx.i64_type();
        // 布尔数组走 1 字节紧凑存储（8 字节长度头 + n 字节元素），其余每槽 8 字节
        let total_bytes = if elem == ElemType::Bool {
            8 + n
        } else {
            (n + 1) * 8
        };
        let size = i64t.const_int(total_bytes, false);
        // QI_ARC=1：数组本体走 RC 对象分配器（见 结构体.rs 同款注释）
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
            .build_call(alloc, &[size.into()], "arrmem")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "alloc 未返回".to_string())?
            .into_pointer_value();

        // 头部存长度
        let head = self.slot_ptr(base, i64t.into(), 0)?;
        let st = self
            .builder
            .build_store(head, i64t.const_int(n, false))
            .map_err(|e| e.to_string())?;
        self.tag_array_len_tbaa(st);

        let elem_llvm = self.elem_llvm_type(elem);
        for (i, e) in arr.elements.iter().enumerate() {
            let (mut v, vt) = if i == 0 {
                first_val_ir.take().unwrap()
            } else {
                self.emit_expr(e)?
                    .ok_or_else(|| "数组元素无值".to_string())?
            };
            // 隐式协调：整数→浮点提升、布尔(i1)→整数(i64) 加宽（[1, x>0] 混填）
            v = self.coerce_to_type(v, vt, elem.scalar())?;
            // ARC：RC 值（字符串/结构体/数组/闭包）存进元素槽 —— BORROWED retain /
            // OWNED 转移。本体归零时 qi.release.arr.p 逐槽动态释放。
            if self.arc_enabled() && v.is_pointer_value() {
                self.arc_store_rc_slot(v, e, vt);
            }
            // 元素偏移（布尔数组 1 字节紧凑步长，其余 8 字节步长）
            let slot = self.elem_slot_ptr(base, elem, i as u64)?;
            let est = self
                .builder
                .build_store(slot, v)
                .map_err(|e| e.to_string())?;
            self.tag_array_elem_tbaa(est);
        }
        Ok((base.into(), QiType::Array(elem)))
    }

    /// `数组<T>(n)` → 按运行期长度分配，长度头写 n，元素槽清零。
    ///
    /// 为什么需要它：字面量 `[a,b,c]` 只能写死元素个数，而「查库查出 n 行、
    /// 渲染成 n 张卡片」这类场景 n 是运行期才知道的。有了它，配上本来就能用的
    /// 索引赋值与 `对于` 迭代，动态列表就齐了 —— 不必再往语言里塞一个新容器类型。
    ///
    /// 元素清零而不是留脏内存：RC 元素（字符串/结构体/数组）的槽必须是
    /// null 才安全 —— 本体归零时会逐槽 release，读到野指针就是段错误。
    pub(super) fn emit_array_create(
        &mut self,
        cre: &crate::parser::ast::ArrayCreateExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let elem = match &cre.element_type {
            crate::parser::ast::TypeNode::ArrayType(at) => {
                ElemType::from_scalar(self.symbol.resolve_type(&at.element_type))
            }
            _ => ElemType::Int,
        };
        let i64t = self.ctx.i64_type();
        let (nv, _) = self
            .emit_expr(&cre.length)?
            .ok_or_else(|| "数组长度表达式无值".to_string())?;
        let n = nv.into_int_value();

        // 负数长度按 0 处理：分配 (n+1)*8 时 n 为负会算出一个巨大的 usize，
        // 直接把分配器打爆。夹一下比崩了好排查。
        let zero = i64t.const_zero();
        let is_neg = self
            .builder
            .build_int_compare(inkwell::IntPredicate::SLT, n, zero, "neglen")
            .map_err(|e| e.to_string())?;
        let n = self
            .builder
            .build_select(is_neg, zero, n, "len0")
            .map_err(|e| e.to_string())?
            .into_int_value();

        let byte_count = if elem == ElemType::Bool {
            self.builder
                .build_int_add(n, i64t.const_int(8, false), "bytes")
                .map_err(|e| e.to_string())?
        } else {
            let slot_count = self
                .builder
                .build_int_add(n, i64t.const_int(1, false), "slots")
                .map_err(|e| e.to_string())?;
            self.builder
                .build_int_mul(slot_count, i64t.const_int(8, false), "bytes")
                .map_err(|e| e.to_string())?
        };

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
            .build_call(alloc, &[byte_count.into()], "arrmem")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "alloc 未返回".to_string())?
            .into_pointer_value();

        let head = self.slot_ptr(base, i64t.into(), 0)?;
        let st = self
            .builder
            .build_store(head, n)
            .map_err(|e| e.to_string())?;
        self.tag_array_len_tbaa(st);

        // 元素区清零：ARC 开启时 qi_obj_alloc 已经走 alloc_zeroed（OS 零页延迟映射），
        // 再 memset 会把大数组白清零两遍并迫使全部物理页提前缺页。仅非 ARC 路径补清零。
        if !self.arc_enabled() {
            let elem_bytes = if elem == ElemType::Bool {
                n
            } else {
                self.builder
                    .build_int_mul(n, i64t.const_int(8, false), "elembytes")
                    .map_err(|e| e.to_string())?
            };
            let first_elem = self.slot_ptr(base, i64t.into(), 1)?;
            self.builder
                .build_memset(first_elem, 8, self.ctx.i8_type().const_zero(), elem_bytes)
                .map_err(|e| e.to_string())?;
        }

        Ok((base.into(), QiType::Array(elem)))
    }

    /// `arr[idx]` → 越界检查 + GEP(idx+1) + load，返回元素值。
    /// 越界（含负下标、空数组）抛可捕获的「下标越界」异常，见 runtime_checks.rs。
    pub(super) fn emit_array_access(
        &mut self,
        acc: &ArrayAccessExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let (av, at) = self
            .emit_expr(&acc.array)?
            .ok_or_else(|| "数组表达式无值".to_string())?;
        if let Some((ke, ve)) = at.dict_key_val() {
            return self.emit_dict_get(av.into_pointer_value(), ke, ve, &acc.index);
        }
        reject_non_indexable(at)?;
        let elem = at.array_elem().unwrap_or(ElemType::Int);
        let base = as_array_pointer(av)?;
        let (iv, _) = self
            .emit_expr(&acc.index)?
            .ok_or_else(|| "数组下标无值".to_string())?;
        let index = self.emit_index_check(base, index_as_int(iv)?)?;

        let elem_llvm = self.elem_llvm_type(elem);
        let slot = self.elem_slot_ptr_dyn(base, elem, index)?;
        let v = self
            .builder
            .build_load(elem_llvm, slot, "arrget")
            .map_err(|e| e.to_string())?;
        if let Some(inst) = v.as_instruction_value() {
            self.tag_array_elem_tbaa(inst);
        }
        Ok((v, elem.scalar()))
    }

    /// Emit array slicing `arr[start..end]` / `arr[..end]` / `arr[start..]` / `arr[..]` / `arr[start 到 end]`.
    /// Returns a newly allocated OWNED `数组<T>` with bounds clamped to `[0, len]`, retaining RC elements.
    pub(super) fn emit_array_slice(
        &mut self,
        sl: &crate::parser::ast::ArraySliceExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let func = self
            .builder
            .get_insert_block()
            .and_then(|b| b.get_parent())
            .ok_or_else(|| "数组切片：缺少当前函数上下文".to_string())?;
        let (av, at) = self
            .emit_expr(&sl.array)?
            .ok_or_else(|| "数组切片的目标表达式无值".to_string())?;
        let Some(elem) = at.array_elem() else {
            return Err(format!(
                "切片语法 `[起..止]` 仅支持数组，实际类型为 {}",
                self.symbol.type_name(at)
            ));
        };
        let src_base = as_array_pointer(av)?;
        let i64t = self.ctx.i64_type();
        let zero = i64t.const_zero();
        let one = i64t.const_int(1, false);

        let src_head = self.slot_ptr(src_base, i64t.into(), 0)?;
        let len = self
            .builder
            .build_load(i64t, src_head, "slice.len")
            .map_err(|e| e.to_string())?
            .into_int_value();

        // Evaluate and clamp start to [0, len].
        let raw_start = match &sl.start {
            Some(s_expr) => {
                let (sv, _) = self
                    .emit_expr(s_expr)?
                    .ok_or_else(|| "切片起始下标无值".to_string())?;
                index_as_int(sv)?
            }
            None => zero,
        };
        let s_neg = self
            .builder
            .build_int_compare(inkwell::IntPredicate::SLT, raw_start, zero, "s.neg")
            .map_err(|e| e.to_string())?;
        let s_ge0 = self
            .builder
            .build_select(s_neg, zero, raw_start, "s.ge0")
            .map_err(|e| e.to_string())?
            .into_int_value();
        let s_over = self
            .builder
            .build_int_compare(inkwell::IntPredicate::SGT, s_ge0, len, "s.over")
            .map_err(|e| e.to_string())?;
        let start = self
            .builder
            .build_select(s_over, len, s_ge0, "slice.start")
            .map_err(|e| e.to_string())?
            .into_int_value();

        // Evaluate and clamp end to [start, len] (inclusive adds 1).
        let raw_end = match &sl.end {
            Some(e_expr) => {
                let (ev, _) = self
                    .emit_expr(e_expr)?
                    .ok_or_else(|| "切片结束下标无值".to_string())?;
                let mut e_i = index_as_int(ev)?;
                if sl.inclusive {
                    e_i = self
                        .builder
                        .build_int_add(e_i, one, "e.inc")
                        .map_err(|e| e.to_string())?;
                }
                e_i
            }
            None => len,
        };
        let e_lt_s = self
            .builder
            .build_int_compare(inkwell::IntPredicate::SLT, raw_end, start, "e.lts")
            .map_err(|e| e.to_string())?;
        let e_ge_s = self
            .builder
            .build_select(e_lt_s, start, raw_end, "e.ges")
            .map_err(|e| e.to_string())?
            .into_int_value();
        let e_over = self
            .builder
            .build_int_compare(inkwell::IntPredicate::SGT, e_ge_s, len, "e.over")
            .map_err(|e| e.to_string())?;
        let end = self
            .builder
            .build_select(e_over, len, e_ge_s, "slice.end")
            .map_err(|e| e.to_string())?
            .into_int_value();

        let new_len = self
            .builder
            .build_int_sub(end, start, "slice.newlen")
            .map_err(|e| e.to_string())?;
        let bytes = if elem == ElemType::Bool {
            self.builder
                .build_int_add(new_len, i64t.const_int(8, false), "slice.bytes")
                .map_err(|e| e.to_string())?
        } else {
            let slots = self
                .builder
                .build_int_add(new_len, one, "slice.slots")
                .map_err(|e| e.to_string())?;
            self.builder
                .build_int_mul(slots, i64t.const_int(8, false), "slice.bytes")
                .map_err(|e| e.to_string())?
        };

        let alloc_name = if self.arc_enabled() {
            "qi_obj_alloc"
        } else {
            "qi_runtime_alloc"
        };
        let alloc = self
            .module
            .get_function(alloc_name)
            .ok_or_else(|| format!("运行时函数未声明: {}", alloc_name))?;
        let dst_base = self
            .builder
            .build_call(alloc, &[bytes.into()], "slice.mem")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "切片分配未返回指针".to_string())?
            .into_pointer_value();

        let dst_head = self.slot_ptr(dst_base, i64t.into(), 0)?;
        let hst = self
            .builder
            .build_store(dst_head, new_len)
            .map_err(|e| e.to_string())?;
        self.tag_array_len_tbaa(hst);

        // Copy elements in a tight loop: dst[k + 1] = src[start + k + 1] (retaining RC elements).
        let idx_slot = self.entry_block_alloca(i64t.into(), "slice.k")?;
        self.builder
            .build_store(idx_slot, zero)
            .map_err(|e| e.to_string())?;

        let cond_bb = self.ctx.append_basic_block(func, "slice.cond");
        let body_bb = self.ctx.append_basic_block(func, "slice.body");
        let done_bb = self.ctx.append_basic_block(func, "slice.done");
        self.builder
            .build_unconditional_branch(cond_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(cond_bb);
        let k = self
            .builder
            .build_load(i64t, idx_slot, "k")
            .map_err(|e| e.to_string())?
            .into_int_value();
        let cmp = self
            .builder
            .build_int_compare(inkwell::IntPredicate::SLT, k, new_len, "k.lt")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(cmp, body_bb, done_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(body_bb);
        let elem_llvm = self.elem_llvm_type(elem);
        let elem_qi = elem.scalar();
        let src_off = self
            .builder
            .build_int_add(start, k, "src.idx")
            .map_err(|e| e.to_string())?;
        let src_slot = self.elem_slot_ptr_dyn(src_base, elem, src_off)?;
        let elem_val = self
            .builder
            .build_load(elem_llvm, src_slot, "slice.elem")
            .map_err(|e| e.to_string())?;
        if self.arc_enabled()
            && super::ownership::is_rc_type(elem_qi)
            && elem_val.is_pointer_value()
        {
            self.arc_retain_any(elem_val, elem_qi);
        }
        let dst_slot = self.elem_slot_ptr_dyn(dst_base, elem, k)?;
        let dst_st = self
            .builder
            .build_store(dst_slot, elem_val)
            .map_err(|e| e.to_string())?;
        self.tag_array_elem_tbaa(dst_st);
        let next_k = self
            .builder
            .build_int_add(k, one, "k.next")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_store(idx_slot, next_k)
            .map_err(|e| e.to_string())?;
        self.builder
            .build_unconditional_branch(cond_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(done_bb);
        // Release source array if it was an OWNED temporary (all copied RC elements already retained).
        self.arc_release_if_owned(av, at, &sl.array);
        Ok((dst_base.into(), at))
    }

    /// `arr[idx] = 值` → 越界检查 + GEP(idx+1) + store，返回存入的值。
    /// 越界检查与下标读取一致（越界抛异常，不写内存）。
    /// ARC：元素是 RC 类型（字符串/结构体等）时 retain 新值 → release 槽旧值 →
    /// store（与 结构体.rs 字段覆写同款顺序，自赋值安全）。
    pub(super) fn emit_array_elem_assign(
        &mut self,
        acc: &ArrayAccessExpression,
        value: &AstNode,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        // 链式下标赋值 甲[i][j] = x / 甲[i][j][k] = x / 字典[k] = x：先求值内层表达式得到真实类型，
        // 若是字典或数组则原地写槽，否则由下面的 reject_non_indexable / as_array_pointer 报错。
        let (av, at) = self
            .emit_expr(&acc.array)?
            .ok_or_else(|| "数组表达式无值".to_string())?;
        if let Some((ke, ve)) = at.dict_key_val() {
            return self.emit_dict_set(av.into_pointer_value(), ke, ve, &acc.index, value);
        }
        reject_non_indexable(at)?;
        let elem = at.array_elem().unwrap_or(ElemType::Int);
        let base = as_array_pointer(av)?;
        let (iv, _) = self
            .emit_expr(&acc.index)?
            .ok_or_else(|| "数组下标无值".to_string())?;
        let index = self.emit_index_check(base, index_as_int(iv)?)?;

        let elem_llvm = self.elem_llvm_type(elem);
        let slot = self.elem_slot_ptr_dyn(base, elem, index)?;

        let (mut v, vt) = self
            .emit_expr(value)?
            .ok_or_else(|| "下标赋值右值无值".to_string())?;
        let elem_qi = elem.scalar();
        // 隐式协调：整数→浮点提升、布尔(i1)→整数(i64) 加宽
        v = self.coerce_to_type(v, vt, elem_qi)?;
        // ARC：RC 元素槽覆写 —— 先 retain 新值（BORROWED 时；自赋值安全的
        // 关键顺序），再释放槽内旧值，最后 store。
        if self.arc_enabled() && v.is_pointer_value() {
            self.arc_store_rc_slot(v, value, elem_qi);
            self.arc_release_old_rc_slot(slot, elem_qi)?;
        }
        let st = self
            .builder
            .build_store(slot, v)
            .map_err(|e| e.to_string())?;
        self.tag_array_elem_tbaa(st);
        Ok((v, elem_qi))
    }

    /// `arr.长度` → 读长度头（i64）。
    pub(super) fn emit_array_len(
        &mut self,
        base: PointerValue<'ctx>,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let i64t = self.ctx.i64_type();
        let head = self.slot_ptr(base, i64t.into(), 0)?;
        let v = self
            .builder
            .build_load(i64t, head, "arrlen")
            .map_err(|e| e.to_string())?;
        if let Some(inst) = v.as_instruction_value() {
            self.tag_array_len_tbaa(inst);
        }
        Ok((v, QiType::Int))
    }

    /// 元素的 LLVM 类型。
    pub(super) fn elem_llvm_type(&self, e: ElemType) -> inkwell::types::BasicTypeEnum<'ctx> {
        match e {
            ElemType::Float => self.ctx.f64_type().into(),
            ElemType::Bool => self.ctx.bool_type().into(),
            ElemType::Pointer
            | ElemType::Struct(_)
            | ElemType::Nested(_)
            | ElemType::Dict(_)
            | ElemType::FnValue(_) => self.ctx.ptr_type(inkwell::AddressSpace::default()).into(),
            ElemType::Int => self.ctx.i64_type().into(),
        }
    }

    /// 常量槽号的指针（inbounds GEP）。
    /// 第 idx 个槽的地址。**每槽固定 8 字节**，步长跟元素类型无关。
    ///
    /// 以前按 `elem_ty` 做 GEP：x86_64/aarch64 上指针也是 8 字节，看不出区别；
    /// wasm32 上指针 4 字节，`数组<字符串>` 的第 1 个元素就压在长度头的高 32 位上
    /// （`长度(k)` 读出 `(指针<<32)|2`，释放时按这个「长度」越界读 → 崩）。
    /// `elem_ty` 参数保留给调用方随后的 load/store 用，这里不再拿它算地址。
    pub(super) fn slot_ptr(
        &self,
        base: PointerValue<'ctx>,
        _elem_ty: inkwell::types::BasicTypeEnum<'ctx>,
        idx: u64,
    ) -> Result<PointerValue<'ctx>, String> {
        let i64t = self.ctx.i64_type();
        let i = i64t.const_int(idx, false);
        unsafe {
            self.builder
                .build_in_bounds_gep(i64t, base, &[i], "arrslot")
                .map_err(|e| e.to_string())
        }
    }

    /// 动态槽号的指针。
    pub(super) fn slot_ptr_dyn(
        &self,
        base: PointerValue<'ctx>,
        _elem_ty: inkwell::types::BasicTypeEnum<'ctx>,
        idx: IntValue<'ctx>,
    ) -> Result<PointerValue<'ctx>, String> {
        // 同 槽指针：固定 8 字节步长
        unsafe {
            self.builder
                .build_in_bounds_gep(self.ctx.i64_type(), base, &[idx], "arrslot")
                .map_err(|e| e.to_string())
        }
    }

    /// 0-based 数组元素地址（常量下标）：`ElemType::Bool` 用 1 字节紧凑步长（`8 + idx`），
    /// 其余元素沿用 8 字节槽步长（`(idx + 1) * 8`）。
    pub(super) fn elem_slot_ptr(
        &self,
        base: PointerValue<'ctx>,
        elem: ElemType,
        idx: u64,
    ) -> Result<PointerValue<'ctx>, String> {
        if elem == ElemType::Bool {
            let off = self.ctx.i64_type().const_int(8 + idx, false);
            unsafe {
                self.builder
                    .build_in_bounds_gep(self.ctx.i8_type(), base, &[off], "boolslot")
                    .map_err(|e| e.to_string())
            }
        } else {
            let i64t = self.ctx.i64_type();
            self.slot_ptr(base, i64t.into(), idx + 1)
        }
    }

    /// 0-based 数组元素地址（动态下标）：`ElemType::Bool` 用 1 字节紧凑步长（`8 + idx`），
    /// 其余元素沿用 8 字节槽步长（`(idx + 1) * 8`）。
    pub(super) fn elem_slot_ptr_dyn(
        &self,
        base: PointerValue<'ctx>,
        elem: ElemType,
        idx: IntValue<'ctx>,
    ) -> Result<PointerValue<'ctx>, String> {
        let i64t = self.ctx.i64_type();
        if elem == ElemType::Bool {
            let off = self
                .builder
                .build_int_add(idx, i64t.const_int(8, false), "bidx")
                .map_err(|e| e.to_string())?;
            unsafe {
                self.builder
                    .build_in_bounds_gep(self.ctx.i8_type(), base, &[off], "boolslot")
                    .map_err(|e| e.to_string())
            }
        } else {
            let off = self
                .builder
                .build_int_add(idx, i64t.const_int(1, false), "idx1")
                .map_err(|e| e.to_string())?;
            self.slot_ptr_dyn(base, i64t.into(), off)
        }
    }
}

/// 明确不是数组的值不许下标：以前 `"abc"[1]` 把字符串字节当数组槽读，
/// 读出 4294967297 这类垃圾（还会越过字符串末尾）。
fn reject_non_indexable(t: QiType) -> Result<(), String> {
    let kind = match t {
        QiType::String => "字符串",
        QiType::Float => "浮点数",
        QiType::Bool => "布尔",
        QiType::Struct(_) => "结构体",
        _ => return Ok(()),
    };
    let hint = if kind == "字符串" {
        "；取第 i 个字符用 字符串.字符取(串, i)，取字节用 字符串.字节(串, i)"
    } else {
        ""
    };
    Err(format!(
        "{}不能用下标 [ ] 取值或赋值（只有数组或字典可以）{}",
        kind, hint
    ))
}

/// 数组值 → 指针。非指针值（类型丢失时会出现 i64）报人话错误，
/// 不再在 into_pointer_value 处 panic。
fn as_array_pointer(v: BasicValueEnum<'_>) -> Result<PointerValue<'_>, String> {
    match v {
        BasicValueEnum::PointerValue(p) => Ok(p),
        _ => Err("下标的对象不是数组（取到的是一个非指针值）".to_string()),
    }
}

/// 下标必须是整数。
fn index_as_int(v: BasicValueEnum<'_>) -> Result<IntValue<'_>, String> {
    match v {
        BasicValueEnum::IntValue(i) => Ok(i),
        _ => Err("数组下标必须是整数".to_string()),
    }
}
