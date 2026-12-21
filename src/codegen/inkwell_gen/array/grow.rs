//! 可增长数组：`数组<T>()` 空数组 + `甲.添加(x)` / `甲.弹出()`。
//!
//! 布局不变（`[len, e0, e1, …]`，每槽 8 字节）。对象 header 的 size 就是容量，
//! 所以不用给数组加字段，现有的下标、`.长度`、`对于`、释放函数全都照旧。
//!
//! 「能不能原地改」交给运行时 `qi_array_prepare_mut`：唯一持有就原地（不够就
//! realloc 扩容，翻倍增长），被共享就写时复制。它可能换掉数组指针，所以
//! **接收者必须是能写回的位置**（变量 / 结构体字段），返回的新指针原样写回 ——
//! 旧指针的那份引用已经被运行时转给了新指针（realloc 搬家 / 复制后减一），
//! 这里不再 retain/release 它。
//!
//! 元素本身的读写和 ARC 仍在这里做：添加 = 新值按「存入槽」规矩 retain 后写进
//! 第 len 号元素槽；弹出 = 读出末槽、把槽清零（释放函数不会再放它），值的那份
//! 引用随返回值移交（所有权判定侧把 `甲.弹出()` 判成 OWNED）。

use super::super::ownership::is_rc_type;
use super::super::types::QiType;
use super::super::CodegenBackend;
use crate::parser::ast::{AstNode, LiteralExpression, LiteralValue, ThrowStatement};
use inkwell::values::{BasicValue, BasicValueEnum, PointerValue};
use inkwell::AddressSpace;

impl<'ctx> CodegenBackend<'ctx> {
    /// 接收者是数组时的内建方法分发。不是 添加/弹出 → Ok(None)，交回调用方继续。
    pub(in crate::codegen::inkwell_gen) fn try_array_method(
        &mut self,
        recv: &AstNode,
        method: &str,
        args: &[AstNode],
    ) -> Result<Option<Option<(BasicValueEnum<'ctx>, QiType)>>, String> {
        if method != "添加" && method != "弹出" {
            return Ok(None);
        }
        let rt = super::super::type_check::infer_expr_type(recv, &self.symbol);
        let Some(elem) = rt.array_elem() else {
            return Ok(None);
        };
        let elem_qi = elem.scalar();
        if method == "添加" {
            if args.len() != 1 {
                return Err(format!(
                    "数组的 添加 要 1 个参数（要追加的元素），这里给了 {} 个",
                    args.len()
                ));
            }
            self.emit_array_push(recv, elem_qi, &args[0])?;
            Ok(Some(None))
        } else {
            if !args.is_empty() {
                return Err(format!(
                    "数组的 弹出 不带参数（总是取走最后一个），这里给了 {} 个",
                    args.len()
                ));
            }
            Ok(Some(Some(self.emit_array_pop(recv, elem_qi)?)))
        }
    }

    /// 接收者存放数组指针的那个位置（alloca / 全局 / 结构体字段）。
    fn array_receiver_slot(&mut self, recv: &AstNode) -> Result<PointerValue<'ctx>, String> {
        match recv {
            AstNode::IdentExpr(id) => {
                if let Some((p, _)) = self.var_table.get(&id.name) {
                    return Ok(*p);
                }
                if let Some((g, _)) = self.global_vars.get(&id.name) {
                    return Ok(g.as_pointer_value());
                }
                Err(format!("未声明的变量 {}", id.name))
            }
            AstNode::FieldAccessExpr(fa) => {
                if self.field_base_is_temp(&fa.object) {
                    return Err(format!(
                        "对临时值的字段 `{}` 调 添加/弹出 没有意义（改完就丢了）。先存进变量再改",
                        fa.field
                    ));
                }
                let (base, idx) = self.eval_struct_ptr(&fa.object)?;
                let st = self.get_struct_llvm(idx)?;
                let (fidx, _) = self
                    .symbol
                    .struct_info(idx)
                    .and_then(|s| s.lookup_field(&fa.field))
                    .ok_or_else(|| format!("结构体无字段 {}", fa.field))?;
                self.field_ptr(base, st, fidx, &fa.field)
            }
            _ => Err(
                "添加 / 弹出 可能要搬动数组存储，接收者必须是变量或结构体字段\
                 （如 `列表.添加(x)`、`自己.点们.添加(p)`）。\
                 数组元素里的数组请先取出：`变量 行 = 表[i]; 行.添加(x); 表[i] = 行;`"
                    .to_string(),
            ),
        }
    }

    /// `qi_array_prepare_mut(arr, extra, elem_rc, arc) -> arr'`，并把结果写回槽。
    /// ARC 开启时内联快路径：唯一持有（`rc == 1`）且容量足够（`(len + extra + 1) * 8 <= size`）
    /// 直接复用原指针，免跨 FFI 调用；扩容或写时复制才走冷路径 `qi_array_prepare_mut`。
    fn array_prepare_mut(
        &mut self,
        slot: PointerValue<'ctx>,
        extra: u64,
        elem_qi: QiType,
    ) -> Result<PointerValue<'ctx>, String> {
        let ptrt = self.ctx.ptr_type(AddressSpace::default());
        let i64t = self.ctx.i64_type();
        let is_bool = elem_qi == QiType::Bool;
        let f = if is_bool {
            match self.module.get_function("qi_array_prepare_mut_bool") {
                Some(f) => f,
                None => self.module.add_function(
                    "qi_array_prepare_mut_bool",
                    ptrt.fn_type(&[ptrt.into(), i64t.into(), i64t.into()], false),
                    None,
                ),
            }
        } else {
            match self.module.get_function("qi_array_prepare_mut") {
                Some(f) => f,
                None => self.module.add_function(
                    "qi_array_prepare_mut",
                    ptrt.fn_type(&[ptrt.into(), i64t.into(), i64t.into(), i64t.into()], false),
                    None,
                ),
            }
        };
        let old = self
            .builder
            .build_load(ptrt, slot, "arr.old")
            .map_err(|e| e.to_string())?
            .into_pointer_value();
        let elem_rc = u64::from(self.arc_enabled() && is_rc_type(elem_qi));
        let arc = u64::from(self.arc_enabled());

        if !self.arc_enabled() {
            let call_args: Vec<inkwell::values::BasicMetadataValueEnum<'ctx>> = if is_bool {
                vec![
                    old.into(),
                    i64t.const_int(extra, false).into(),
                    i64t.const_int(arc, false).into(),
                ]
            } else {
                vec![
                    old.into(),
                    i64t.const_int(extra, false).into(),
                    i64t.const_int(elem_rc, false).into(),
                    i64t.const_int(arc, false).into(),
                ]
            };
            let new = self
                .builder
                .build_call(f, &call_args, "arr.mut")
                .map_err(|e| e.to_string())?
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| "qi_array_prepare_mut 未返回".to_string())?
                .into_pointer_value();
            self.builder
                .build_store(slot, new)
                .map_err(|e| e.to_string())?;
            return Ok(new);
        }

        let func = self
            .builder
            .get_insert_block()
            .and_then(|bb| bb.get_parent())
            .ok_or_else(|| "array_prepare_mut：不在函数体内".to_string())?;
        let i8t = self.ctx.i8_type();
        let check_hdr_bb = self.ctx.append_basic_block(func, "arr.pm.hdr");
        let check_cap_bb = self.ctx.append_basic_block(func, "arr.pm.cap");
        let slow_bb = self.ctx.append_basic_block(func, "arr.pm.slow");
        let done_bb = self.ctx.append_basic_block(func, "arr.pm.done");

        let is_null = self
            .builder
            .build_is_null(old, "arr.isnull")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(is_null, slow_bb, check_hdr_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(check_hdr_bb);
        let magic_ptr = unsafe {
            self.builder
                .build_gep(i8t, old, &[i64t.const_int((-24i64) as u64, true)], "arr.mp")
                .map_err(|e| e.to_string())?
        };
        let magic = self
            .builder
            .build_load(i64t, magic_ptr, "arr.magic")
            .map_err(|e| e.to_string())?
            .into_int_value();
        let is_obj = self
            .builder
            .build_int_compare(
                inkwell::IntPredicate::EQ,
                magic,
                i64t.const_int(0x5149_4F42_4A43_0001u64, false),
                "arr.isobj",
            )
            .map_err(|e| e.to_string())?;
        let rc_ptr = unsafe {
            self.builder
                .build_gep(
                    i8t,
                    old,
                    &[i64t.const_int((-16i64) as u64, true)],
                    "arr.rcp",
                )
                .map_err(|e| e.to_string())?
        };
        let rc_val = self
            .builder
            .build_load(i64t, rc_ptr, "arr.rc")
            .map_err(|e| e.to_string())?;
        if let Some(inst) = rc_val.as_instruction_value() {
            let _ = inst.set_alignment(8);
            let _ = inst.set_atomic_ordering(inkwell::AtomicOrdering::Acquire);
        }
        let is_uniq = self
            .builder
            .build_int_compare(
                inkwell::IntPredicate::EQ,
                rc_val.into_int_value(),
                i64t.const_int(1, false),
                "arr.uniq",
            )
            .map_err(|e| e.to_string())?;
        let uniq_obj = self
            .builder
            .build_and(is_obj, is_uniq, "arr.uniqobj")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(uniq_obj, check_cap_bb, slow_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(check_cap_bb);
        let head = self.slot_ptr(old, i64t.into(), 0)?;
        let len_val = self
            .builder
            .build_load(i64t, head, "arr.pm.len")
            .map_err(|e| e.to_string())?;
        if let Some(inst) = len_val.as_instruction_value() {
            self.tag_array_len_tbaa(inst);
        }
        let len = len_val.into_int_value();
        let len_ok = self
            .builder
            .build_int_compare(
                inkwell::IntPredicate::SGE,
                len,
                i64t.const_zero(),
                "arr.lenok",
            )
            .map_err(|e| e.to_string())?;
        let need_bytes = if is_bool {
            self.builder
                .build_int_add(len, i64t.const_int(extra + 8, false), "arr.nbytes")
                .map_err(|e| e.to_string())?
        } else {
            let need_slots = self
                .builder
                .build_int_add(len, i64t.const_int(extra + 1, false), "arr.nslots")
                .map_err(|e| e.to_string())?;
            self.builder
                .build_left_shift(need_slots, i64t.const_int(3, false), "arr.nbytes")
                .map_err(|e| e.to_string())?
        };
        let cap_ptr = unsafe {
            self.builder
                .build_gep(
                    i8t,
                    old,
                    &[i64t.const_int((-8i64) as u64, true)],
                    "arr.capp",
                )
                .map_err(|e| e.to_string())?
        };
        let cap_bytes = self
            .builder
            .build_load(i64t, cap_ptr, "arr.cap")
            .map_err(|e| e.to_string())?
            .into_int_value();
        let cap_ok = self
            .builder
            .build_int_compare(
                inkwell::IntPredicate::SGE,
                cap_bytes,
                need_bytes,
                "arr.capok",
            )
            .map_err(|e| e.to_string())?;
        let fast_ok = self
            .builder
            .build_and(len_ok, cap_ok, "arr.fastok")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(fast_ok, done_bb, slow_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(slow_bb);
        let slow_args: Vec<inkwell::values::BasicMetadataValueEnum<'ctx>> = if is_bool {
            vec![
                old.into(),
                i64t.const_int(extra, false).into(),
                i64t.const_int(arc, false).into(),
            ]
        } else {
            vec![
                old.into(),
                i64t.const_int(extra, false).into(),
                i64t.const_int(elem_rc, false).into(),
                i64t.const_int(arc, false).into(),
            ]
        };
        let new = self
            .builder
            .build_call(f, &slow_args, "arr.mut")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "qi_array_prepare_mut 未返回".to_string())?
            .into_pointer_value();
        self.builder
            .build_store(slot, new)
            .map_err(|e| e.to_string())?;
        self.builder
            .build_unconditional_branch(done_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(done_bb);
        let phi = self
            .builder
            .build_phi(ptrt, "arr.ready")
            .map_err(|e| e.to_string())?;
        phi.add_incoming(&[(&old, check_cap_bb), (&new, slow_bb)]);
        Ok(phi.as_basic_value().into_pointer_value())
    }

    /// `甲.添加(x)`：先求值（从左到右的直觉，也让 x 里读 甲 时看到的是旧样子），
    /// 再准备存储、写进第 len 号元素槽、长度 +1。
    fn emit_array_push(
        &mut self,
        recv: &AstNode,
        elem_qi: QiType,
        val: &AstNode,
    ) -> Result<(), String> {
        let (mut v, vt) = self
            .emit_expr(val)?
            .ok_or_else(|| "添加 的参数没有值".to_string())?;
        Self::check_elem_type(elem_qi, vt)?;
        v = self.coerce_to_type(v, vt, elem_qi)?;
        if elem_qi == QiType::Bool && v.is_int_value() {
            // 数组里的布尔按 i1 存（元素llvm类型）；整数/比较结果收窄成 i1
            let iv = v.into_int_value();
            if iv.get_type().get_bit_width() != 1 {
                let zero = iv.get_type().const_zero();
                v = self
                    .builder
                    .build_int_compare(inkwell::IntPredicate::NE, iv, zero, "tobool")
                    .map_err(|e| e.to_string())?
                    .into();
            }
        }
        // ARC：BORROWED 的 RC 值进槽前 retain 一次；OWNED 直接转移
        if self.arc_enabled() && v.is_pointer_value() {
            self.arc_store_rc_slot(v, val, elem_qi);
        }
        let slot = self.array_receiver_slot(recv)?;
        let arr = self.array_prepare_mut(slot, 1, elem_qi)?;
        let i64t = self.ctx.i64_type();
        let head = self.slot_ptr(arr, i64t.into(), 0)?;
        let len_val = self
            .builder
            .build_load(i64t, head, "arr.len")
            .map_err(|e| e.to_string())?;
        if let Some(inst) = len_val.as_instruction_value() {
            self.tag_array_len_tbaa(inst);
        }
        let len = len_val.into_int_value();
        let new_len = self
            .builder
            .build_int_add(len, i64t.const_int(1, false), "arr.len1")
            .map_err(|e| e.to_string())?;
        // 第 len 个元素（0-based 下标 = len）
        let elem = super::super::types::ElemType::from_scalar(elem_qi);
        let slot = self.elem_slot_ptr_dyn(arr, elem, len)?;
        let est = self
            .builder
            .build_store(slot, v)
            .map_err(|e| e.to_string())?;
        self.tag_array_elem_tbaa(est);
        let hst = self
            .builder
            .build_store(head, new_len)
            .map_err(|e| e.to_string())?;
        self.tag_array_len_tbaa(hst);
        Ok(())
    }

    /// `甲.弹出()`：空数组抛异常（可被 尝试/捕获 接住）；否则取末槽、清槽、长度 -1。
    fn emit_array_pop(
        &mut self,
        recv: &AstNode,
        elem_qi: QiType,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let slot = self.array_receiver_slot(recv)?;
        let arr = self.array_prepare_mut(slot, 0, elem_qi)?;
        let i64t = self.ctx.i64_type();
        let head = self.slot_ptr(arr, i64t.into(), 0)?;
        let len_val = self
            .builder
            .build_load(i64t, head, "arr.len")
            .map_err(|e| e.to_string())?;
        if let Some(inst) = len_val.as_instruction_value() {
            self.tag_array_len_tbaa(inst);
        }
        let len = len_val.into_int_value();
        let func = self
            .builder
            .get_insert_block()
            .and_then(|bb| bb.get_parent())
            .ok_or_else(|| "弹出：不在函数体内".to_string())?;
        let empty_bb = self.ctx.append_basic_block(func, "pop.empty");
        let take_bb = self.ctx.append_basic_block(func, "pop.take");
        let is_empty = self
            .builder
            .build_int_compare(
                inkwell::IntPredicate::SLE,
                len,
                i64t.const_zero(),
                "pop.isempty",
            )
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(is_empty, empty_bb, take_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(empty_bb);
        let msg = ThrowStatement {
            expression: Box::new(AstNode::LiteralExpr(LiteralExpression {
                value: LiteralValue::String("弹出：数组是空的".to_string()),
                span: Default::default(),
            })),
            span: Default::default(),
        };
        self.emit_throw(&msg)?;

        self.builder.position_at_end(take_bb);
        let elem = super::super::types::ElemType::from_scalar(elem_qi);
        let elem_llvm = self.elem_llvm_type(elem);
        let new_len = self
            .builder
            .build_int_sub(len, i64t.const_int(1, false), "arr.len0")
            .map_err(|e| e.to_string())?;
        // 末元素（0-based 下标 = len - 1）
        let slot = self.elem_slot_ptr_dyn(arr, elem, new_len)?;
        let v = self
            .builder
            .build_load(elem_llvm, slot, "arr.pop")
            .map_err(|e| e.to_string())?;
        if let Some(inst) = v.as_instruction_value() {
            self.tag_array_elem_tbaa(inst);
        }
        if self.arc_enabled() && is_rc_type(elem_qi) {
            // 引用随返回值移交：槽清零，数组释放时不会再放它一次
            let ptrt = self.ctx.ptr_type(AddressSpace::default());
            let cst = self
                .builder
                .build_store(slot, ptrt.const_null())
                .map_err(|e| e.to_string())?;
            self.tag_array_elem_tbaa(cst);
        }
        let hst = self
            .builder
            .build_store(head, new_len)
            .map_err(|e| e.to_string())?;
        self.tag_array_len_tbaa(hst);
        Ok((v, elem_qi))
    }

    /// 明显放错类型的元素直接报错（例：往 数组<点> 里添加 整数）。
    /// 只拦有把握的组合；未知类型放行，交给类型检查器。
    fn check_elem_type(elem_qi: QiType, actual: QiType) -> Result<(), String> {
        let nm = |t: QiType| match t {
            QiType::Int => "整数",
            QiType::Float => "浮点数",
            QiType::Bool => "布尔",
            QiType::String => "字符串",
            QiType::Struct(_) => "结构体",
            _ => "其它类型",
        };
        let conflict = match (elem_qi, actual) {
            (_, QiType::Unknown) => false,
            (QiType::Struct(a), QiType::Struct(b)) => a != b,
            (QiType::Struct(_), QiType::Int | QiType::Float | QiType::String | QiType::Bool) => {
                true
            }
            (QiType::Int | QiType::Float | QiType::Bool, QiType::String | QiType::Struct(_)) => {
                true
            }
            (QiType::Int, QiType::Float) => true,
            (QiType::String, QiType::Int | QiType::Float | QiType::Struct(_)) => true,
            _ => false,
        };
        if conflict {
            let note = if matches!((elem_qi, actual), (QiType::Struct(a), QiType::Struct(b)) if a != b)
            {
                "（另一种结构体）"
            } else {
                ""
            };
            return Err(format!(
                "添加 的元素类型不对：数组元素是 {}，这里给的是 {}{}",
                nm(elem_qi),
                nm(actual),
                note
            ));
        }
        Ok(())
    }
}
