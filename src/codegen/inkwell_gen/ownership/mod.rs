//! QI_ARC=1 门控的保守字符串 ARC —— 所有权判定 + retain/release 插桩工具。
//!
//! 纪律（宁泄漏，绝不 over-release）：每个字符串表达式值静态标注
//! OWNED（+1，我方持有）或 BORROWED（0）：
//!   - 字面量 → BORROWED（immortal，retain/release 皆 no-op）
//!   - runtime FFI 返回串 → OWNED（rc=1 交出）；**例外**见 借用串FFI 名单
//!   - Qi 用户函数 / 闭包 / 方法调用返回 → OWNED（返回约定 +1，全程序同 flag 自洽）
//!   - 变量 / 全局 / 结构体字段 / 数组元素 load、函数参数 → BORROWED
//!   - 拼接（qi_runtime_string_concat）结果 → OWNED
//!
//! 判定是**纯语法 + 符号表**的（不产生 IR）。它必须精确于「说 OWNED 必真 OWNED」；
//! 说 BORROWED 只可能多泄漏（store 时 retain 一次），永远安全。所有插桩点都
//! 先检查实际生成类型是 字符串 才动作，其余类型零影响。
//!
//! 关键机械保证：ARC 开时所有字符串局部槽都在函数 entry 块 alloca + null 初始化
//! （见 弧字符串槽），因此任意 return 点统一 load+release 全部字符串局部
//! 都满足 LLVM 支配关系，且 release(null) 安全。

pub(super) mod cycle;
use super::import::registry_type_to_qi;
use super::type_check::infer_expr_type;
use super::types::{ElemType, QiType};
use super::CodegenBackend;
use crate::parser::ast::{AstNode, BinaryOperator};
use inkwell::module::Linkage;
use inkwell::values::{BasicValue, BasicValueEnum, FunctionValue, PointerValue};
use inkwell::{AtomicOrdering, AtomicRMWBinOp, IntPredicate};

/// 该 Qi 类型的值是否受 RC 管理（字符串 / 结构体本体 / 数组本体 / 闭包 fat obj）。
/// 未来 句柄本轮不管（保持泄漏；其 Pointer payload 由 await take / future_free 归还）。
///
/// Round E1：函数值（闭包 fat obj）纳入 RC —— 闭包值本质是 {fn, env} 单指针
/// 对象，retain/release 闭包值 = retain/release env 指针（qi_closure_retain /
/// qi_closure_release，按 magic 动态派发，裸句柄误入时静默 no-op）。
#[allow(non_snake_case)]
pub(super) fn is_rc_type(t: QiType) -> bool {
    matches!(
        t,
        QiType::String
            | QiType::Struct(_)
            | QiType::Array(_)
            | QiType::Dict(_)
            | QiType::FnValue(_)
            | QiType::BoxedEnum(_)
    )
}

/// 返回「借用串」的 runtime FFI 名单：这些函数返回的指针是内部借用 / 透传，
/// **不是** rc=1 交出的新串。判为 BORROWED（store 时 retain，绝不按 OWNED release）。
///   - qi_web_request_*  / qi_web_match_params：RequestParts / MatchResult 内部
///     RC 串的借引用（parts 持有一份引用，parts_free 释放那份）
///   - qi_future_value_ptr：future 内部指针透传（非 take，仍借用）
///   - qi_future_await_ptr **不在**名单（Round E3）：await 是 take 语义，
///     Pointer payload +1 移交调用方；String payload 每次新分配 → OWNED
const BORROWED_STR_FFIS: &[&str] = &[
    "qi_web_request_method",
    "qi_web_request_path",
    "qi_web_request_query",
    "qi_web_request_headers",
    "qi_web_request_body",
    "qi_web_match_params",
    "qi_future_value_ptr",
];

/// 「借用读对象」的 runtime FFI：RC 对象（数组/结构体）入参只**借用读**
/// （内部拷贝数据、不私藏指针、不释放）。调用点不做「发送即转移」retain，
/// OWNED 临时实参在调用结束后释放（与 借用串FFI 的字符串语义对称）。
/// 目前：向量模块全家（qi_vector_dot/add/magnitude/normalize/scale/cosine_similarity）、
/// 张量模块全家（qi_tensor_from_array/one_hot/gather_rows/cross_entropy… 只读数组）。
#[allow(non_snake_case)]
pub(super) fn is_borrowed_read_obj_ffi(runtime_name: &str) -> bool {
    runtime_name.starts_with("qi_vector_") || runtime_name.starts_with("qi_tensor_")
}

impl<'ctx> CodegenBackend<'ctx> {
    /// ARC 是否开启（QI_ARC=1）。
    pub(super) fn arc_enabled(&self) -> bool {
        self.arc_val
    }

    /// 拿 retain/free 声明（声明运行时 已注册，这里兜底幂等）。
    pub(super) fn arc_runtime_fn(&mut self, name: &str) -> FunctionValue<'ctx> {
        match self.module.get_function(name) {
            Some(f) => f,
            None => {
                let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
                self.module.add_function(
                    name,
                    self.ctx.void_type().fn_type(&[ptrt.into()], false),
                    None,
                )
            }
        }
    }

    /// Declares or retrieves weak-reference runtime helpers (`qi_weak_*`).
    pub(super) fn weak_runtime_fn(&mut self, name: &str) -> FunctionValue<'ctx> {
        if let Some(f) = self.module.get_function(name) {
            return f;
        }
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let ty = match name {
            "qi_weak_create" | "qi_weak_upgrade" => ptrt.fn_type(&[ptrt.into()], false),
            _ => self.ctx.void_type().fn_type(&[ptrt.into()], false),
        };
        self.module.add_function(name, ty, None)
    }

    /// True if `fa` accesses a `弱` RC field on a struct (whose read upgrades the
    /// `WeakCell` into an owned +1 strong reference).
    pub(super) fn field_access_is_weak_rc(
        &self,
        fa: &crate::parser::ast::FieldAccessExpression,
    ) -> bool {
        if !self.arc_val {
            return false;
        }
        let bt = infer_expr_type(&fa.object, &self.symbol);
        if let Some(idx) = bt.struct_index() {
            if let Some(s) = self.symbol.struct_info(idx) {
                if let Some((fi, ft)) = s.lookup_field(&fa.field) {
                    return s.field_weak.get(fi as usize).copied().unwrap_or(false)
                        && is_rc_type(ft);
                }
            }
        }
        false
    }

    /// 合成或复用内联友好的字符串 retain 辅助函数 `qi.arc.str_retain(ptr)`：
    /// null / immortal 字面量零 FFI 直接返回；普通 RC 串原地 monotonic atomicrmw +1；
    /// 非 STR magic（跨 magic 对象/闭包/字典/外部指针）走冷路径 `qi_string_retain`。
    fn arc_str_retain_helper(&mut self) -> FunctionValue<'ctx> {
        const NAME: &str = "qi.arc.str_retain";
        if let Some(f) = self.module.get_function(NAME) {
            return f;
        }
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let i64t = self.ctx.i64_type();
        let i8t = self.ctx.i8_type();
        let f = self.module.add_function(
            NAME,
            self.ctx.void_type().fn_type(&[ptrt.into()], false),
            Some(Linkage::Internal),
        );
        let saved_bb = self.builder.get_insert_block();
        let saved_loc = self.dbg_suspend_loc();

        let entry = self.ctx.append_basic_block(f, "entry");
        let check_bb = self.ctx.append_basic_block(f, "check");
        let rc_bb = self.ctx.append_basic_block(f, "rc");
        let inc_bb = self.ctx.append_basic_block(f, "inc");
        let slow_bb = self.ctx.append_basic_block(f, "slow");
        let ret_bb = self.ctx.append_basic_block(f, "ret");

        let p = f.get_nth_param(0).unwrap().into_pointer_value();
        self.builder.position_at_end(entry);
        let is_null = self.builder.build_is_null(p, "isnull").unwrap();
        let _ = self
            .builder
            .build_conditional_branch(is_null, ret_bb, check_bb);

        self.builder.position_at_end(check_bb);
        let magic_ptr = unsafe {
            self.builder
                .build_gep(i8t, p, &[i64t.const_int((-24i64) as u64, true)], "mp")
                .unwrap()
        };
        let magic = self
            .builder
            .build_load(i64t, magic_ptr, "magic")
            .unwrap()
            .into_int_value();
        let is_str = self
            .builder
            .build_int_compare(
                IntPredicate::EQ,
                magic,
                i64t.const_int(0x5149_5352_4331_0001u64, false),
                "isstr",
            )
            .unwrap();
        let _ = self
            .builder
            .build_conditional_branch(is_str, rc_bb, slow_bb);

        self.builder.position_at_end(rc_bb);
        let rc_ptr = unsafe {
            self.builder
                .build_gep(i8t, p, &[i64t.const_int((-16i64) as u64, true)], "rcp")
                .unwrap()
        };
        let rc_val = self.builder.build_load(i64t, rc_ptr, "rc").unwrap();
        if let Some(inst) = rc_val.as_instruction_value() {
            let _ = inst.set_alignment(8);
            let _ = inst.set_atomic_ordering(AtomicOrdering::Monotonic);
        }
        let is_imm = self
            .builder
            .build_int_compare(
                IntPredicate::SGE,
                rc_val.into_int_value(),
                i64t.const_int(1u64 << 61, false),
                "isimm",
            )
            .unwrap();
        let _ = self
            .builder
            .build_conditional_branch(is_imm, ret_bb, inc_bb);

        self.builder.position_at_end(inc_bb);
        let _ = self.builder.build_atomicrmw(
            AtomicRMWBinOp::Add,
            rc_ptr,
            i64t.const_int(1, false),
            AtomicOrdering::Monotonic,
        );
        let _ = self.builder.build_unconditional_branch(ret_bb);

        self.builder.position_at_end(slow_bb);
        let slow = self.arc_runtime_fn("qi_string_retain");
        let call = self.builder.build_call(slow, &[p.into()], "").unwrap();
        call.set_tail_call(true);
        let _ = self.builder.build_unconditional_branch(ret_bb);

        self.builder.position_at_end(ret_bb);
        let _ = self.builder.build_return(None);

        if let Some(b) = saved_bb {
            self.builder.position_at_end(b);
        }
        self.dbg_restore_loc(saved_loc);
        f
    }

    /// 合成或复用内联友好的字符串 release 辅助函数 `qi.arc.str_free(ptr)`：
    /// - null / immortal 字面量零 FFI 直接返回；
    /// - 唯一持有者（Acquire 读到 rc == 1）跳过原子 RMW，直调 `qi_string_free_unique` 归还本地池；
    /// - 共享持有者（rc > 1）原地 `atomicrmw sub acq_rel`，仅归零时调 `qi_string_free_unique`；
    /// - 非 STR magic 走冷路径 `qi_string_free`。
    fn arc_str_free_helper(&mut self) -> FunctionValue<'ctx> {
        const NAME: &str = "qi.arc.str_free";
        if let Some(f) = self.module.get_function(NAME) {
            return f;
        }
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let i64t = self.ctx.i64_type();
        let i8t = self.ctx.i8_type();
        let f = self.module.add_function(
            NAME,
            self.ctx.void_type().fn_type(&[ptrt.into()], false),
            Some(Linkage::Internal),
        );
        let saved_bb = self.builder.get_insert_block();
        let saved_loc = self.dbg_suspend_loc();

        let entry = self.ctx.append_basic_block(f, "entry");
        let check_bb = self.ctx.append_basic_block(f, "check");
        let rc_bb = self.ctx.append_basic_block(f, "rc");
        let non_imm_bb = self.ctx.append_basic_block(f, "nonimm");
        let dec_bb = self.ctx.append_basic_block(f, "dec");
        let free_bb = self.ctx.append_basic_block(f, "free");
        let slow_bb = self.ctx.append_basic_block(f, "slow");
        let ret_bb = self.ctx.append_basic_block(f, "ret");

        let p = f.get_nth_param(0).unwrap().into_pointer_value();
        self.builder.position_at_end(entry);
        let is_null = self.builder.build_is_null(p, "isnull").unwrap();
        let _ = self
            .builder
            .build_conditional_branch(is_null, ret_bb, check_bb);

        self.builder.position_at_end(check_bb);
        let magic_ptr = unsafe {
            self.builder
                .build_gep(i8t, p, &[i64t.const_int((-24i64) as u64, true)], "mp")
                .unwrap()
        };
        let magic = self
            .builder
            .build_load(i64t, magic_ptr, "magic")
            .unwrap()
            .into_int_value();
        let is_str = self
            .builder
            .build_int_compare(
                IntPredicate::EQ,
                magic,
                i64t.const_int(0x5149_5352_4331_0001u64, false),
                "isstr",
            )
            .unwrap();
        let _ = self
            .builder
            .build_conditional_branch(is_str, rc_bb, slow_bb);

        self.builder.position_at_end(rc_bb);
        let rc_ptr = unsafe {
            self.builder
                .build_gep(i8t, p, &[i64t.const_int((-16i64) as u64, true)], "rcp")
                .unwrap()
        };
        let rc_val = self.builder.build_load(i64t, rc_ptr, "rc").unwrap();
        if let Some(inst) = rc_val.as_instruction_value() {
            let _ = inst.set_alignment(8);
            let _ = inst.set_atomic_ordering(AtomicOrdering::Acquire);
        }
        let rc_i = rc_val.into_int_value();
        let is_imm = self
            .builder
            .build_int_compare(
                IntPredicate::SGE,
                rc_i,
                i64t.const_int(1u64 << 61, false),
                "isimm",
            )
            .unwrap();
        let _ = self
            .builder
            .build_conditional_branch(is_imm, ret_bb, non_imm_bb);

        self.builder.position_at_end(non_imm_bb);
        let is_unique = self
            .builder
            .build_int_compare(IntPredicate::EQ, rc_i, i64t.const_int(1, false), "uniq")
            .unwrap();
        let _ = self
            .builder
            .build_conditional_branch(is_unique, free_bb, dec_bb);

        self.builder.position_at_end(dec_bb);
        let old = self
            .builder
            .build_atomicrmw(
                AtomicRMWBinOp::Sub,
                rc_ptr,
                i64t.const_int(1, false),
                AtomicOrdering::AcquireRelease,
            )
            .unwrap();
        let old_cnt = self
            .builder
            .build_and(old, i64t.const_int((1u64 << 60) - 1, false), "oldcnt")
            .unwrap();
        let was_last = self
            .builder
            .build_int_compare(IntPredicate::EQ, old_cnt, i64t.const_int(1, false), "last")
            .unwrap();
        let _ = self
            .builder
            .build_conditional_branch(was_last, free_bb, ret_bb);

        self.builder.position_at_end(free_bb);
        let uniq_free = self.arc_runtime_fn("qi_string_free_unique");
        let call = self.builder.build_call(uniq_free, &[p.into()], "").unwrap();
        call.set_tail_call(true);
        let _ = self.builder.build_unconditional_branch(ret_bb);

        self.builder.position_at_end(slow_bb);
        let slow = self.arc_runtime_fn("qi_string_free");
        let call = self.builder.build_call(slow, &[p.into()], "").unwrap();
        call.set_tail_call(true);
        let _ = self.builder.build_unconditional_branch(ret_bb);

        self.builder.position_at_end(ret_bb);
        let _ = self.builder.build_return(None);

        if let Some(b) = saved_bb {
            self.builder.position_at_end(b);
        }
        self.dbg_restore_loc(saved_loc);
        f
    }

    /// 对指针值发字符串 retain（ARC 关 / 非指针值 → 不动作）。
    pub(super) fn arc_retain_str(&mut self, v: BasicValueEnum<'ctx>) {
        if self.arc_val && v.is_pointer_value() {
            let f = self.arc_str_retain_helper();
            let _ = self
                .builder
                .build_call(f, &[v.into_pointer_value().into()], "");
        }
    }

    /// 对指针值发字符串 release（ARC 关 / 非指针值 → 不动作）。
    pub(super) fn arc_release_str(&mut self, v: BasicValueEnum<'ctx>) {
        if self.arc_val && v.is_pointer_value() {
            let f = self.arc_str_free_helper();
            let _ = self
                .builder
                .build_call(f, &[v.into_pointer_value().into()], "");
        }
    }

    /// 值 v（由表达式 值node 生成，目标槽类型 字符串）即将存入槽位：
    /// BORROWED → retain（+1 归槽）；OWNED → 直接转移，不动作。
    pub(super) fn arc_store_str_slot(&mut self, v: BasicValueEnum<'ctx>, val_node: &AstNode) {
        if self.arc_val && !self.expr_owns_str(val_node) {
            self.arc_retain_str(v);
        }
    }

    /// 释放字符串槽位的旧值：load + release。槽必须已初始化
    /// （entry null 初始化 / 全局 zeroinit / 已存过值），release(null) 安全。
    pub(super) fn arc_release_old_str_slot(
        &mut self,
        slot: PointerValue<'ctx>,
    ) -> Result<(), String> {
        if !self.arc_val {
            return Ok(());
        }
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let old = self
            .builder
            .build_load(ptrt, slot, "arc.old")
            .map_err(|e| e.to_string())?;
        self.arc_release_str(old);
        Ok(())
    }

    /// 一个已在本语句内被消费完毕（打印实参 / FFI 借用实参 / 比较操作数 / 表达式
    /// 语句丢弃）的字符串值：OWNED → release；BORROWED → 不动作。
    pub(super) fn arc_release_str_if_owned(
        &mut self,
        v: BasicValueEnum<'ctx>,
        t: QiType,
        node: &AstNode,
    ) {
        if self.arc_val && t == QiType::String && self.expr_owns_str(node) {
            self.arc_release_str(v);
        }
    }

    // ───────────── RC 对象（结构体本体 / 数组本体）类型感知工具 ─────────────

    /// 合成或复用内联友好的对象 retain 辅助函数 `qi.arc.obj_retain(ptr)`：
    /// null / immortal 零 FFI 直接返回；普通 RC 对象（结构体/数组/装箱枚举，QI_OBJ_MAGIC）
    /// 原地 monotonic atomicrmw +1；非 OBJ magic 走冷路径 `qi_obj_retain`（跨 magic 委托）。
    pub(super) fn arc_obj_retain_helper(&mut self) -> FunctionValue<'ctx> {
        const NAME: &str = "qi.arc.obj_retain";
        if let Some(f) = self.module.get_function(NAME) {
            return f;
        }
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let i64t = self.ctx.i64_type();
        let i8t = self.ctx.i8_type();
        let f = self.module.add_function(
            NAME,
            self.ctx.void_type().fn_type(&[ptrt.into()], false),
            Some(Linkage::Internal),
        );
        let saved_bb = self.builder.get_insert_block();
        let saved_loc = self.dbg_suspend_loc();

        let entry = self.ctx.append_basic_block(f, "entry");
        let check_bb = self.ctx.append_basic_block(f, "check");
        let rc_bb = self.ctx.append_basic_block(f, "rc");
        let inc_bb = self.ctx.append_basic_block(f, "inc");
        let slow_bb = self.ctx.append_basic_block(f, "slow");
        let ret_bb = self.ctx.append_basic_block(f, "ret");

        let p = f.get_nth_param(0).unwrap().into_pointer_value();
        self.builder.position_at_end(entry);
        let is_null = self.builder.build_is_null(p, "isnull").unwrap();
        let _ = self
            .builder
            .build_conditional_branch(is_null, ret_bb, check_bb);

        self.builder.position_at_end(check_bb);
        let magic_ptr = unsafe {
            self.builder
                .build_gep(i8t, p, &[i64t.const_int((-24i64) as u64, true)], "mp")
                .unwrap()
        };
        let magic = self
            .builder
            .build_load(i64t, magic_ptr, "magic")
            .unwrap()
            .into_int_value();
        let is_obj = self
            .builder
            .build_int_compare(
                IntPredicate::EQ,
                magic,
                i64t.const_int(0x5149_4F42_4A43_0001u64, false),
                "isobj",
            )
            .unwrap();
        let _ = self
            .builder
            .build_conditional_branch(is_obj, rc_bb, slow_bb);

        self.builder.position_at_end(rc_bb);
        let rc_ptr = unsafe {
            self.builder
                .build_gep(i8t, p, &[i64t.const_int((-16i64) as u64, true)], "rcp")
                .unwrap()
        };
        let rc_val = self.builder.build_load(i64t, rc_ptr, "rc").unwrap();
        if let Some(inst) = rc_val.as_instruction_value() {
            let _ = inst.set_alignment(8);
            let _ = inst.set_atomic_ordering(AtomicOrdering::Monotonic);
        }
        let is_imm = self
            .builder
            .build_int_compare(
                IntPredicate::SGE,
                rc_val.into_int_value(),
                i64t.const_int(1u64 << 61, false),
                "isimm",
            )
            .unwrap();
        let _ = self
            .builder
            .build_conditional_branch(is_imm, ret_bb, inc_bb);

        self.builder.position_at_end(inc_bb);
        let _ = self.builder.build_atomicrmw(
            AtomicRMWBinOp::Add,
            rc_ptr,
            i64t.const_int(1, false),
            AtomicOrdering::Monotonic,
        );
        let _ = self.builder.build_unconditional_branch(ret_bb);

        self.builder.position_at_end(slow_bb);
        let slow = self.arc_runtime_fn("qi_obj_retain");
        let call = self.builder.build_call(slow, &[p.into()], "").unwrap();
        call.set_tail_call(true);
        let _ = self.builder.build_unconditional_branch(ret_bb);

        self.builder.position_at_end(ret_bb);
        let _ = self.builder.build_return(None);

        if let Some(b) = saved_bb {
            self.builder.position_at_end(b);
        }
        self.dbg_restore_loc(saved_loc);
        f
    }

    /// 合成或复用内联友好的对象 dec 辅助函数 `qi.arc.obj_dec(ptr) -> i64`：
    /// - null → 0；
    /// - QI_OBJ_MAGIC：Acquire 读 rc，若 `rc == 1`（唯一持有者）或 `rc >= IMMORTAL_RC` 直接返回 `rc`（免原子 RMW）；
    ///   否则原地 `atomicrmw sub acq_rel` 返回旧值；
    /// - 非 OBJ magic 走冷路径 `qi_obj_dec`（跨 magic 委托）。
    pub(super) fn arc_obj_dec_helper(&mut self) -> FunctionValue<'ctx> {
        const NAME: &str = "qi.arc.obj_dec";
        if let Some(f) = self.module.get_function(NAME) {
            return f;
        }
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let i64t = self.ctx.i64_type();
        let i8t = self.ctx.i8_type();
        let f = self.module.add_function(
            NAME,
            i64t.fn_type(&[ptrt.into()], false),
            Some(Linkage::Internal),
        );
        let saved_bb = self.builder.get_insert_block();
        let saved_loc = self.dbg_suspend_loc();

        let entry = self.ctx.append_basic_block(f, "entry");
        let check_bb = self.ctx.append_basic_block(f, "check");
        let rc_bb = self.ctx.append_basic_block(f, "rc");
        let fast_ret_bb = self.ctx.append_basic_block(f, "fastret");
        let dec_bb = self.ctx.append_basic_block(f, "dec");
        let slow_bb = self.ctx.append_basic_block(f, "slow");
        let null_bb = self.ctx.append_basic_block(f, "null");

        let p = f.get_nth_param(0).unwrap().into_pointer_value();
        self.builder.position_at_end(entry);
        let is_null = self.builder.build_is_null(p, "isnull").unwrap();
        let _ = self
            .builder
            .build_conditional_branch(is_null, null_bb, check_bb);

        self.builder.position_at_end(null_bb);
        let _ = self.builder.build_return(Some(&i64t.const_zero()));

        self.builder.position_at_end(check_bb);
        let magic_ptr = unsafe {
            self.builder
                .build_gep(i8t, p, &[i64t.const_int((-24i64) as u64, true)], "mp")
                .unwrap()
        };
        let magic = self
            .builder
            .build_load(i64t, magic_ptr, "magic")
            .unwrap()
            .into_int_value();
        let is_obj = self
            .builder
            .build_int_compare(
                IntPredicate::EQ,
                magic,
                i64t.const_int(0x5149_4F42_4A43_0001u64, false),
                "isobj",
            )
            .unwrap();
        let _ = self
            .builder
            .build_conditional_branch(is_obj, rc_bb, slow_bb);

        self.builder.position_at_end(rc_bb);
        let rc_ptr = unsafe {
            self.builder
                .build_gep(i8t, p, &[i64t.const_int((-16i64) as u64, true)], "rcp")
                .unwrap()
        };
        let rc_val = self.builder.build_load(i64t, rc_ptr, "rc").unwrap();
        if let Some(inst) = rc_val.as_instruction_value() {
            let _ = inst.set_alignment(8);
            let _ = inst.set_atomic_ordering(AtomicOrdering::Acquire);
        }
        let rc_i = rc_val.into_int_value();
        let is_imm = self
            .builder
            .build_int_compare(
                IntPredicate::SGE,
                rc_i,
                i64t.const_int(1u64 << 61, false),
                "isimm",
            )
            .unwrap();
        let is_uniq = self
            .builder
            .build_int_compare(IntPredicate::EQ, rc_i, i64t.const_int(1, false), "uniq")
            .unwrap();
        let fast_ret = self.builder.build_or(is_imm, is_uniq, "fastret").unwrap();
        let _ = self
            .builder
            .build_conditional_branch(fast_ret, fast_ret_bb, dec_bb);

        self.builder.position_at_end(fast_ret_bb);
        let _ = self.builder.build_return(Some(&rc_i));

        self.builder.position_at_end(dec_bb);
        let old = self
            .builder
            .build_atomicrmw(
                AtomicRMWBinOp::Sub,
                rc_ptr,
                i64t.const_int(1, false),
                AtomicOrdering::AcquireRelease,
            )
            .unwrap();
        let weak_last = self
            .builder
            .build_int_compare(
                IntPredicate::EQ,
                old,
                i64t.const_int((1u64 << 60) | 1, false),
                "wlast",
            )
            .unwrap();
        let weak_inv_bb = self.ctx.append_basic_block(f, "weakinv");
        let ret_old_bb = self.ctx.append_basic_block(f, "retold");
        let _ = self
            .builder
            .build_conditional_branch(weak_last, weak_inv_bb, ret_old_bb);

        self.builder.position_at_end(weak_inv_bb);
        let inv = self.weak_runtime_fn("qi_weak_invalidate");
        let _ = self.builder.build_call(inv, &[p.into()], "");
        let _ = self.builder.build_return(Some(&i64t.const_int(1, false)));

        self.builder.position_at_end(ret_old_bb);
        let _ = self.builder.build_return(Some(&old));

        self.builder.position_at_end(slow_bb);
        let slow = match self.module.get_function("qi_obj_dec") {
            Some(df) => df,
            None => {
                self.module
                    .add_function("qi_obj_dec", i64t.fn_type(&[ptrt.into()], false), None)
            }
        };
        let call = self
            .builder
            .build_call(slow, &[p.into()], "slowdec")
            .unwrap();
        call.set_tail_call(true);
        let slow_v = call.try_as_basic_value().basic().unwrap();
        let _ = self.builder.build_return(Some(&slow_v));

        if let Some(b) = saved_bb {
            self.builder.position_at_end(b);
        }
        self.dbg_restore_loc(saved_loc);
        f
    }

    /// 类型感知 retain：字符串 → qi.arc.str_retain；结构体/数组/装箱枚举 → qi.arc.obj_retain；
    /// 函数值（闭包 fat obj）→ qi_closure_retain（跨 magic 互认；全不符静默/警告
    /// 后泄漏）。其余类型不动作。
    pub(super) fn arc_retain_any(&mut self, v: BasicValueEnum<'ctx>, t: QiType) {
        if !self.arc_val || !v.is_pointer_value() {
            return;
        }
        match t {
            QiType::String => self.arc_retain_str(v),
            QiType::Struct(_) | QiType::Array(_) | QiType::BoxedEnum(_) => {
                let f = self.arc_obj_retain_helper();
                let _ = self
                    .builder
                    .build_call(f, &[v.into_pointer_value().into()], "");
            }
            QiType::Dict(_) => {
                let f = self.arc_runtime_fn("qi_dict_retain");
                let _ = self
                    .builder
                    .build_call(f, &[v.into_pointer_value().into()], "");
            }
            QiType::FnValue(_) => {
                let f = self.arc_runtime_fn("qi_closure_retain");
                let _ = self
                    .builder
                    .build_call(f, &[v.into_pointer_value().into()], "");
            }
            _ => {}
        }
    }

    /// 类型感知 release：字符串 → qi_string_free；结构体(i) → qi.release.s<i>
    /// （每类型释放函数：dec 归零时递归释放字段再 free 本体）；
    /// 数组(e) → qi.release.arr.{v|p|s<i>}；函数值 → qi_closure_release
    /// （归零时调 env dtor 级联释放捕获，再 free 本体）。其余类型不动作。
    pub(super) fn arc_release_any(&mut self, v: BasicValueEnum<'ctx>, t: QiType) {
        if !self.arc_val || !v.is_pointer_value() {
            return;
        }
        match t {
            QiType::String => self.arc_release_str(v),
            QiType::Struct(idx) => {
                let f = self.arc_runtime_fn(&struct_release_name(idx));
                let _ = self
                    .builder
                    .build_call(f, &[v.into_pointer_value().into()], "");
            }
            QiType::Array(e) => {
                let f = self.arc_runtime_fn(&array_release_name(e));
                let _ = self
                    .builder
                    .build_call(f, &[v.into_pointer_value().into()], "");
            }
            QiType::Dict(_) => {
                let f = self.arc_runtime_fn("qi_dict_release");
                let _ = self
                    .builder
                    .build_call(f, &[v.into_pointer_value().into()], "");
            }
            QiType::BoxedEnum(idx) => {
                let f = self.arc_runtime_fn(&super::enum_gen::enum_release_name(idx));
                let _ = self
                    .builder
                    .build_call(f, &[v.into_pointer_value().into()], "");
            }
            QiType::FnValue(_) => {
                let f = self.arc_runtime_fn("qi_closure_release");
                let _ = self
                    .builder
                    .build_call(f, &[v.into_pointer_value().into()], "");
            }
            _ => {}
        }
    }

    /// 值 v（表达式 值node 生成，目标槽/字段声明类型 t）即将存入：
    /// BORROWED → retain（+1 归槽）；OWNED → 转移，不动作。t 非 RC 类型不动作。
    pub(super) fn arc_store_rc_slot(
        &mut self,
        v: BasicValueEnum<'ctx>,
        val_node: &AstNode,
        t: QiType,
    ) {
        if self.arc_val && is_rc_type(t) && !self.expr_owns_rc(val_node, t) {
            self.arc_retain_any(v, t);
        }
    }

    /// 释放 RC 槽位的旧值（类型感知）：load + release任意。
    /// 槽必须已初始化（entry null / zeroinit / 已存过值），release(null) 安全。
    pub(super) fn arc_release_old_rc_slot(
        &mut self,
        slot: PointerValue<'ctx>,
        t: QiType,
    ) -> Result<(), String> {
        if !self.arc_val || !is_rc_type(t) {
            return Ok(());
        }
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let old = self
            .builder
            .build_load(ptrt, slot, "arc.old")
            .map_err(|e| e.to_string())?;
        self.arc_release_any(old, t);
        Ok(())
    }

    /// 类型感知的"消费完毕释放"：OWNED 的 RC 值（字符串/结构体/数组）→ release。
    /// 仅用于已审计"值确实被丢弃/拷贝完毕"的调用点（表达式语句丢弃、实参消费）。
    pub(super) fn arc_release_if_owned(
        &mut self,
        v: BasicValueEnum<'ctx>,
        t: QiType,
        node: &AstNode,
    ) {
        if self.arc_val && is_rc_type(t) && self.expr_owns_rc(node, t) {
            self.arc_release_any(v, t);
        }
    }

    /// 在函数 entry 块建一个字符串局部槽：alloca + store null 都插在 entry 块
    /// （若 entry 已有终结指令则插在它之前）。保证槽支配所有 return 点，
    /// 出口统一释放合法；首次 release 旧值时 load 到 null（release(null) no-op）。
    pub(super) fn arc_rc_slot(
        &mut self,
        func: FunctionValue<'ctx>,
        name: &str,
    ) -> Result<PointerValue<'ctx>, String> {
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let curr = self.builder.get_insert_block();
        let entry = func
            .get_first_basic_block()
            .ok_or_else(|| "函数缺 entry 块".to_string())?;
        match entry.get_terminator() {
            Some(term) => self.builder.position_before(&term),
            None => self.builder.position_at_end(entry),
        }
        let p = self
            .builder
            .build_alloca(ptrt, name)
            .map_err(|e| e.to_string())?;
        self.builder
            .build_store(p, ptrt.const_null())
            .map_err(|e| e.to_string())?;
        if let Some(bb) = curr {
            self.builder.position_at_end(bb);
        }
        Ok(p)
    }

    /// 函数出口（每个 return 点、以及落底默认返回处，ret 之前）：
    /// release 所有 RC 类型（字符串/结构体/数组）局部槽。参数也在内 ——
    /// 序言已对 RC 参数 retain 一次，净额平衡（参数对调用方仍是借用）。
    /// 所有 RC 槽都保证 entry 块 alloca + null/立即初始化，release(null) 安全。
    pub(super) fn arc_release_locals(&mut self) -> Result<(), String> {
        if !self.arc_val {
            return Ok(());
        }
        // 弱捕获局部（unowned）不 release —— 填槽/落地时都未 retain。
        // 弧隐藏引用计数槽：内层块遮蔽变量出块后被移出 变量表，但槽仍是 entry 块
        // alloca + null 初始化 —— 出口一并释放（未执行到声明时读 null，安全）。
        let slots = self.rc_local_slots();
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        for (p, t) in slots {
            let v = self
                .builder
                .build_load(ptrt, p, "arc.exit")
                .map_err(|e| e.to_string())?;
            self.arc_release_any(v, t);
        }
        Ok(())
    }

    /// 当前函数所有要在出口释放的 RC 局部槽：变量表里的 RC 变量（弱捕获除外）
    /// 加上弧隐藏引用计数槽。函数出口（弧释放局部）和协程提前销毁的 cleanup 块
    /// （协程.rs）都用它 —— 原来两处各抄一份，只修一处就会漂。
    ///
    /// **顺序是确定的**：变量表是 HashMap，直接 iter() 的顺序跟着进程的随机哈希
    /// 种子走，同一个文件连编两次 release 序列就不同，产物不可复现。这里按名字
    /// 排序；隐藏槽本来就是 Vec，按登记顺序。各槽独立 release，顺序不影响语义。
    pub(super) fn rc_local_slots(&self) -> Vec<(PointerValue<'ctx>, QiType)> {
        let mut named: Vec<(&String, PointerValue<'ctx>, QiType)> = self
            .var_table
            .iter()
            .filter(|(nm, (_, t))| is_rc_type(*t) && !self.weak_locals.contains(*nm))
            .map(|(nm, (p, t))| (nm, *p, *t))
            .collect();
        named.sort_by(|a, b| a.0.cmp(b.0));
        named
            .into_iter()
            .map(|(_, p, t)| (p, t))
            .chain(
                self.arc_hidden_rc_slots
                    .iter()
                    .filter(|(nm, _, t)| is_rc_type(*t) && !self.weak_locals.contains(nm))
                    .map(|(_, p, t)| (*p, *t)),
            )
            .collect()
    }

    // ───────────────── 所有权判定（纯语法 + 符号表，不产生 IR）─────────────────

    /// 该表达式的结果（若为字符串）是否 OWNED（+1 交到我手上）。
    /// 铁律：说 true 必须结构上 100% 确定；一切拿不准 → false（BORROWED，宁泄漏）。
    /// 分发逻辑逐条镜像 生成表达式 / 生成函数调用 的解析顺序。
    pub(super) fn expr_owns_str(&self, node: &AstNode) -> bool {
        if !self.arc_val {
            return false;
        }
        match node {
            // 拼接产物：qi_runtime_string_concat 刚 alloc 的新串
            AstNode::StringConcatExpr(_) => true,
            AstNode::BinaryExpr(b) => {
                b.operator == BinaryOperator::Add
                    && (infer_expr_type(&b.left, &self.symbol) == QiType::String
                        || infer_expr_type(&b.right, &self.symbol) == QiType::String)
            }

            // 格式字符串：含插值 → qi_string_format_parts 的新串（OWNED，见 format_string.rs）；
            // 纯文本 → 字面量（immortal，BORROWED）
            AstNode::FormatStringExpr(fs) => fs
                .parts
                .iter()
                .any(|p| matches!(p, crate::parser::ast::FormatStringPart::Expr { .. })),

            // 填充模板：内建分发排在用户函数之前（见 生成函数调用），有洞 → 与格式字符串
            // 同走 qi_string_format_parts，结果是新串（OWNED）；无洞 → 字面量（BORROWED）。
            // 以前落到 调用拥有字符串 → false，`打印行(填充模板(…))` 每次漏一条串。
            AstNode::CallExpr(call) if call.callee == "填充模板" && call.arguments.len() > 1 => {
                true
            }
            AstNode::CallExpr(call) => {
                if self.call_owns_str(&call.callee) {
                    return true;
                }
                if call.module_qualifier.is_none()
                    && !self.var_table.contains_key(&call.callee)
                    && !self.global_vars.contains_key(&call.callee)
                    && !self.symbol.has_fn(&call.callee)
                {
                    if let Some((obj, method, _)) = self.symbol.resolve_possessive_method(
                        &call.callee,
                        call.arguments.len(),
                        call.span,
                    ) {
                        let mc =
                            AstNode::MethodCallExpr(crate::parser::ast::MethodCallExpression {
                                object: Box::new(obj),
                                method_name: method,
                                arguments: call.arguments.clone(),
                                span: call.span,
                            });
                        return self.expr_owns_str(&mc);
                    }
                }
                false
            }
            AstNode::IndirectCallExpr(_) => true,
            AstNode::TryPropagateExpr(_) | AstNode::NullCoalesceExpr(_) => true,

            AstNode::MethodCallExpr(mc) => {
                // 0) 未来:: 静态方法 → 返回 future 指针，非字符串
                if matches!(mc.object.as_ref(), AstNode::IdentExpr(id) if id.name == "未来") {
                    return false;
                }
                // `甲.弹出()` / `甲.归约(...)`：结果所有权随返回值移交 → OWNED
                if let Some(elem) = infer_expr_type(&mc.object, &self.symbol).array_elem() {
                    if mc.method_name == "弹出" {
                        return elem.scalar() == QiType::String;
                    }
                    if mc.method_name == "归约" {
                        return infer_expr_type(&AstNode::MethodCallExpr(mc.clone()), &self.symbol)
                            == QiType::String;
                    }
                }
                // `d.获取(k, 默认)`：返回 OWNED(+1) 字符串
                if let Some((_, ve)) = infer_expr_type(&mc.object, &self.symbol).dict_key_val() {
                    if mc.method_name == "获取" {
                        return ve.scalar() == QiType::String;
                    }
                }
                // 原生字符串方法（替换/去空白/转大写/转小写/取字）→ OWNED 新串
                let recv = infer_expr_type(&mc.object, &self.symbol);
                if recv == QiType::String {
                    return matches!(
                        mc.method_name.trim_start_matches(':'),
                        "替换" | "去空白" | "转大写" | "转小写" | "取字"
                    );
                }
                // 1) 结构体方法（返回约定 +1）；函数值字段以方法语法调用（fat call）同约定
                if let Some(idx) = recv.struct_index() {
                    if let Some(sig) =
                        self.symbol
                            .lookup_method(idx, &mc.method_name, mc.arguments.len())
                    {
                        return sig.ret == QiType::String;
                    }
                    if let Some((_, QiType::FnValue(fi))) = self
                        .symbol
                        .struct_info(idx)
                        .and_then(|s| s.lookup_field(&mc.method_name))
                    {
                        return self
                            .symbol
                            .fn_value_sig(fi)
                            .map(|s| s.ret == QiType::String)
                            .unwrap_or(false);
                    }
                    return false;
                }
                // 1.5 / 4) 打印族无返回值
                if matches!(
                    mc.method_name.as_str(),
                    "打印行" | "打印" | "println" | "print" | "printf"
                ) {
                    return false;
                }
                // 2) 标准库分发 / 用户包限定调用（镜像 生成表达式 与 类型检查 的分发顺序）
                if let AstNode::IdentExpr(id) = mc.object.as_ref() {
                    if !self.var_table.contains_key(&id.name) {
                        let m = mc.method_name.trim_start_matches(':');
                        // 2.0) 显式导入的用户包（如 `导入 CLI;` / `导入 命名空间甲;`）优先于同名标准库裸名回退
                        if !self.import_alias.contains_key(&id.name)
                            && self.symbol.pkg_alias.contains_key(&id.name)
                        {
                            if let Some(pkg) = self.symbol.resolve_pkg_for_fn(&id.name, m) {
                                return self
                                    .symbol
                                    .overload_set_in_pkg(&pkg, m)
                                    .and_then(|v| v.first())
                                    .map(|s| s.ret == QiType::String)
                                    .unwrap_or(false);
                            }
                        }
                        let module_name = self
                            .import_alias
                            .get(&id.name)
                            .cloned()
                            .unwrap_or_else(|| id.name.clone());
                        let mf = self.registry_map.get_function(&module_name, m).or_else(|| {
                            self.registry_map
                                .get_function(&format!("标准库.{}", module_name), m)
                        });
                        if let Some(mf) = mf {
                            return registry_type_to_qi(&mf.return_type) == QiType::String
                                && !BORROWED_STR_FFIS.contains(&mf.runtime_name.as_str());
                        }
                        // 3) 用户模块限定调用 别名.函数(...)（镜像分发条件）
                        if !self.global_vars.contains_key(&id.name)
                            && self.symbol.lookup_fn_ret(m).is_some()
                        {
                            return self.call_owns_str(m);
                        }
                    }
                }
                false
            }

            // 临时基的字段访问（`新名片(i).姓名`）或弱引用字符串字段读取（`x.弱名`）均返回 OWNED(+1)
            AstNode::FieldAccessExpr(fa) => {
                self.field_base_is_temp(&fa.object) || self.field_access_is_weak_rc(fa)
            }
            // 中文属格成员访问（`客人的弱名`）镜像 expr/mod.rs 重写
            AstNode::IdentExpr(id) => {
                if !self.var_table.contains_key(&id.name)
                    && !self.global_vars.contains_key(&id.name)
                {
                    if let Some((rewritten, _)) =
                        self.symbol.resolve_possessive_chain(&id.name, id.span)
                    {
                        return self.expr_owns_str(&rewritten);
                    }
                }
                false
            }

            // 等待：Round E3 起 qi_future_await_ptr 是 take/新分配语义 → OWNED
            // （Pointer payload +1 移交；String payload 每次 rc_cstr 新分配）。
            // 数值 future 的 await 结果非指针，插桩点先验类型，不受影响。
            AstNode::AwaitExpr(_) => true,
            // 通道接收：发送即转移 —— 发端 retain/转移的那 +1 随值移交接收方
            AstNode::ChannelRecvExpr(_) => true,
            // 匹配/如果值表达式：各分支 RC 返回值统一在分支内 retain/转移，PHI 结果恒 OWNED(+1)
            AstNode::MatchExpr(_) | AstNode::IfStmt(_) => true,
            AstNode::TupleLiteralExpr(_) | AstNode::SliceExpr(_) => true,
            // 其余（字面量 / 标识符 / 字段 / 数组元素 / 赋值值 …）→ BORROWED
            _ => false,
        }
    }

    /// 按名字的调用（函数调用表达式 / 用户模块限定调用）是否返回 OWNED 字符串。
    /// 镜像 生成函数调用 的分发顺序。
    fn call_owns_str(&self, callee: &str) -> bool {
        // 外部 C 函数：char* 返回在调用点拷贝成 Qi 拥有的堆串（rc=1）→ OWNED。
        // 其余外部返回（整数/浮点/布尔/指针）非字符串，与此判定无关。
        if self.symbol.extern_fn.contains(callee) {
            return self
                .symbol
                .func
                .get(callee)
                .map(|s| s.ret == QiType::String)
                .unwrap_or(false);
        }
        // 1) 间接调用：callee 是函数值局部/全局 → 合成闭包 / trampoline 均遵守
        //    返回约定 +1
        if let Some((_, t)) = self.var_table.get(callee) {
            if let Some(idx) = t.fn_value_index() {
                return self
                    .symbol
                    .fn_value_sig(idx)
                    .map(|s| s.ret == QiType::String)
                    .unwrap_or(false);
            }
            // 是变量但不是函数值：生成函数调用 会继续按名字分发，镜像继续。
        } else if let Some((_, t)) = self.global_vars.get(callee) {
            if let Some(idx) = t.fn_value_index() {
                return self
                    .symbol
                    .fn_value_sig(idx)
                    .map(|s| s.ret == QiType::String)
                    .unwrap_or(false);
            }
        }
        // 2) 打印族：无返回值
        if matches!(callee, "打印行" | "println" | "打印" | "print" | "printf") {
            return false;
        }
        // 2.1) 工具模式(f) / 工具描述(f) / JSON编码(v) / 询问 / JSON解码 / 解码为：返回 rc=1 新字符串，自有。
        if matches!(
            callee,
            "工具模式" | "工具描述" | "JSON编码" | "询问" | "JSON解码" | "解码为"
        ) {
            return true;
        }
        // HTML 模板值包装器会拼出带内部类型标签的新字符串，返回 +1 OWNED。
        if matches!(
            callee,
            "__qi_html正文值" | "__qi_html属性值" | "__qi_html条件值" | "__qi_html键值"
        ) {
            return true;
        }
        // 2.5) 泛型函数模板：实例是普通用户函数，遵守返回约定 +1（插桩点先验
        //      实际类型是 字符串 才动作，非字符串实例不受影响）
        if self.symbol.generic_fn_templates.contains_key(callee) {
            return true;
        }
        // 3) 内建类型转换：int/float→string 是 rc=1 新串；其余非字符串
        match callee {
            "整数转字符串" | "int_to_string" | "浮点数转字符串" | "float_to_string" => {
                return true
            }
            "字符串转整数"
            | "string_to_int"
            | "字符串转浮点数"
            | "string_to_float"
            | "整数转浮点数"
            | "int_to_float"
            | "浮点数转整数"
            | "float_to_int" => return false,
            _ => {}
        }
        // 4) 同步/定时器内建都返回整数句柄，非字符串 —— 若命中同名用户函数下面
        //    误判也无妨：插桩点都先验实际类型是 字符串 才动作。
        // 5) 用户函数（返回约定 +1）—— 只看返回类型，重载各版本返回类型一致，取任一即可
        if let Some(s) = self.symbol.resolve_fn(callee) {
            return s.ret == QiType::String;
        }
        // 6) 无模块限定标准库（镜像 尝试无限定标准库）
        if let Some(mf) = self.lookup_any_module_fn(callee.trim_start_matches(':')) {
            return registry_type_to_qi(&mf.return_type) == QiType::String
                && !BORROWED_STR_FFIS.contains(&mf.runtime_name.as_str());
        }
        false
    }

    // ───────────── RC 对象所有权判定（结构体本体 / 数组本体） ─────────────

    /// 统一入口：该表达式的结果（其类型为 t）是否 OWNED（+1 交到我手上）。
    /// t 为字符串走字符串判定；结构体/数组/函数值走对象判定；其余恒 false。
    #[allow(non_snake_case)]
    pub(super) fn expr_owns_rc(&self, node: &AstNode, t: QiType) -> bool {
        match t {
            QiType::String => self.expr_owns_str(node),
            QiType::Struct(_)
            | QiType::Array(_)
            | QiType::Dict(_)
            | QiType::FnValue(_)
            | QiType::BoxedEnum(_) => self.expr_owns_obj(node),
            _ => false,
        }
    }

    /// `基.字段` 里的**基**是不是一次性临时（本表达式内新建、除本次求值外
    /// 无人持有）—— 例如 `新建 点{…}.横`、`新点(i).纵`、`c.加一().值`。
    ///
    /// 判 true 时 生成字段访问 会在 load 完字段后**释放基本体**；若字段本身也是
    /// RC，先 retain 字段再放基（否则基归零 → 释放函数级联回收字段 → 刚 load
    /// 出来的字段指针当场悬垂），于是**该字段访问的结果对 RC 字段而言是 OWNED**。
    ///
    /// 所以本判定同时被 表达式拥有字符串 / 表达式拥有对象 引用，且必须与
    /// 生成字段访问 的插桩条件**逐字一致**：只改判定不改 codegen = 双放，
    /// 只改 codegen 不改判定 = 那份 retain 没人放（漏）。
    pub(super) fn field_base_is_temp(&self, object: &AstNode) -> bool {
        if !self.arc_val {
            return false;
        }
        let bt = infer_expr_type(object, &self.symbol);
        matches!(bt, QiType::Struct(_)) && self.expr_owns_rc(object, bt)
    }

    /// 该表达式是否为「装箱枚举构造」（`形状.圆(x)` 方法式 / `形状.点` 字段式）。
    /// 装箱枚举构造 = qi_obj_alloc rc=1 新对象 → OWNED。
    pub(super) fn enum_construct_is_boxed(&self, object: &AstNode, variant: &str) -> bool {
        if let AstNode::IdentExpr(id) = object {
            if !self.var_table.contains_key(&id.name) && !self.global_vars.contains_key(&id.name) {
                if let Some(idx) = self.symbol.enum_index(&id.name) {
                    if let Some(info) = self.symbol.enum_info(idx) {
                        return info.boxed && info.lookup_variant(variant).is_some();
                    }
                }
            }
        }
        false
    }

    /// 结构体/数组/闭包值的 OWNED 判定。铁律同字符串：说 true 必须结构上 100% 确定；
    /// 拿不准 → false（BORROWED，宁泄漏）。OWNED 来源：
    ///   - 结构体字面量 / 数组字面量（qi_obj_alloc 刚分配，rc=1）
    ///   - 闭包字面量（qi_closure_create 刚分配，rc=1）
    ///   - 顶层函数名当值（每次提及新建 trampoline fat obj，rc=1）
    ///   - Qi 用户函数 / 方法 / 闭包（fat call）返回（返回约定 +1）
    ///   - `等待`（Round E3 take 语义：future 持有的 +1 移交）
    ///   - runtime FFI 永远不按 +1 交出对象 → false
    fn expr_owns_obj(&self, node: &AstNode) -> bool {
        if !self.arc_val {
            return false;
        }
        // 内建构造子（有/无/成/败）→ qi_obj_alloc rc=1 新装箱枚举 → OWNED
        if self.recognize_ctor_call(node).is_some() {
            return true;
        }
        // 用户泛型枚举构造（盒装.满(x) / 盒装.空盒）→ 同上 rc=1 新装箱枚举
        if self.recognize_generic_enum_construct(node).is_some() {
            return true;
        }
        match node {
            AstNode::StructInitExpr(_) => true,
            AstNode::ArrayLiteralExpr(_) => true,
            // `数组<T>(n)` / `数组<T>()`：qi_obj_alloc rc=1 新本体 → OWNED
            AstNode::ArrayNewExpr(_) => true,
            // `新建 字典<K, V> { ... }`：qi_dict_new rc=1 新本体 → OWNED
            AstNode::DictNewExpr(_) => true,
            // 闭包字面量：qi_closure_create rc=1 交出
            AstNode::ClosureExpr(_) => true,
            // `等待 fut`：take 语义，future 内那份 +1 移交（见 表达式拥有字符串 同款注释）
            AstNode::AwaitExpr(_) => true,
            // 通道接收：发送即转移，+1 随值移交接收方
            AstNode::ChannelRecvExpr(_) => true,
            // 匹配/如果值表达式：各分支 RC 返回值统一为 OWNED(+1)
            AstNode::MatchExpr(_) | AstNode::IfStmt(_) => true,
            AstNode::TupleLiteralExpr(_) | AstNode::SliceExpr(_) => true,
            // 顶层函数名当值：镜像 生成表达式 的标识符分发 —— 变量/全局优先
            // （load → BORROWED），都不是且确是已登记函数 → 每次新建 fat obj（OWNED）；
            // 中文属格成员访问（`孩子的父节点`）递归复用重写后的表达式判定。
            AstNode::IdentExpr(id) => {
                if !self.var_table.contains_key(&id.name)
                    && !self.global_vars.contains_key(&id.name)
                {
                    if self.symbol.fn_as_value(&id.name).is_some() {
                        return true;
                    }
                    if let Some((rewritten, _)) =
                        self.symbol.resolve_possessive_chain(&id.name, id.span)
                    {
                        return self.expr_owns_obj(&rewritten);
                    }
                }
                false
            }

            AstNode::CallExpr(call) => {
                if self.call_owns_obj(&call.callee) {
                    return true;
                }
                if call.module_qualifier.is_none()
                    && !self.var_table.contains_key(&call.callee)
                    && !self.global_vars.contains_key(&call.callee)
                    && !self.symbol.has_fn(&call.callee)
                {
                    if let Some((obj, method, _)) = self.symbol.resolve_possessive_method(
                        &call.callee,
                        call.arguments.len(),
                        call.span,
                    ) {
                        let mc =
                            AstNode::MethodCallExpr(crate::parser::ast::MethodCallExpression {
                                object: Box::new(obj),
                                method_name: method,
                                arguments: call.arguments.clone(),
                                span: call.span,
                            });
                        return self.expr_owns_obj(&mc);
                    }
                }
                false
            }
            AstNode::IndirectCallExpr(_) => true,
            AstNode::TryPropagateExpr(_) | AstNode::NullCoalesceExpr(_) => true,

            // 装箱枚举字段式构造 `形状.点`（无载荷变体仍是装箱指针）→ OWNED；
            // 临时基的字段访问（`新盒(i).内层`）与弱引用字段升级读取（`子.父`）同理 → OWNED(+1)
            AstNode::FieldAccessExpr(fa) => {
                self.enum_construct_is_boxed(&fa.object, &fa.field)
                    || self.field_base_is_temp(&fa.object)
                    || self.field_access_is_weak_rc(fa)
            }

            AstNode::MethodCallExpr(mc) => {
                // 装箱枚举方法式构造 `形状.圆(x)` → OWNED
                if self.enum_construct_is_boxed(&mc.object, &mc.method_name) {
                    return true;
                }
                // `甲.弹出()` / `甲.映射(f)` / `甲.过滤(p)` / `甲.归约(初, f)` → OWNED
                if let Some(elem) = infer_expr_type(&mc.object, &self.symbol).array_elem() {
                    match mc.method_name.as_str() {
                        "弹出" => return is_obj_type(elem.scalar()),
                        "映射" | "过滤" => return true,
                        "归约" => {
                            let r =
                                infer_expr_type(&AstNode::MethodCallExpr(mc.clone()), &self.symbol);
                            return is_obj_type(r);
                        }
                        _ => {}
                    }
                }
                // `d.键()` / `d.值()` 返回新分配 OWNED 数组；`d.获取(k, 默认)` 返回 OWNED 值
                if let Some((_, ve)) = infer_expr_type(&mc.object, &self.symbol).dict_key_val() {
                    return match mc.method_name.as_str() {
                        "键" | "值" => true,
                        "获取" => is_obj_type(ve.scalar()),
                        _ => false,
                    };
                }
                // 原生字符串 `s.切分(sep)` / `s.字符数组()` 返回新分配 OWNED `数组<字符串>`
                let recv = infer_expr_type(&mc.object, &self.symbol);
                if recv == QiType::String {
                    return matches!(mc.method_name.trim_start_matches(':'), "切分" | "字符数组");
                }
                // 未来:: 静态方法 → future 指针，非对象
                if matches!(mc.object.as_ref(), AstNode::IdentExpr(id) if id.name == "未来") {
                    return false;
                }
                // 结构体方法（返回约定 +1）；函数值字段以方法语法调用（fat call）同约定
                if let Some(idx) = recv.struct_index() {
                    if let Some(sig) =
                        self.symbol
                            .lookup_method(idx, &mc.method_name, mc.arguments.len())
                    {
                        return is_obj_type(sig.ret);
                    }
                    if let Some((_, QiType::FnValue(fi))) = self
                        .symbol
                        .struct_info(idx)
                        .and_then(|s| s.lookup_field(&mc.method_name))
                    {
                        return self
                            .symbol
                            .fn_value_sig(fi)
                            .map(|s| is_obj_type(s.ret))
                            .unwrap_or(false);
                    }
                    return false;
                }
                // 标准库分发：FFI 一般不交对象所有权 → false；**例外**：注册表
                // 返回类型为 浮点数组 的 FFI（向量.加/归一化/数乘）按约定
                // qi_obj_alloc rc=1 新数组交出 → OWNED。
                // 用户模块限定调用 别名.函数(...)（镜像 生成表达式 的分发顺序：
                // 注册表两种 key 形式都命中不了才轮到用户函数）
                if let AstNode::IdentExpr(id) = mc.object.as_ref() {
                    if !self.var_table.contains_key(&id.name) {
                        let m = mc.method_name.trim_start_matches(':');
                        // 显式导入的用户包（如 `导入 CLI;` / `导入 命名空间甲;`）优先于同名标准库裸名回退
                        if !self.import_alias.contains_key(&id.name)
                            && self.symbol.pkg_alias.contains_key(&id.name)
                        {
                            if let Some(pkg) = self.symbol.resolve_pkg_for_fn(&id.name, m) {
                                return self
                                    .symbol
                                    .overload_set_in_pkg(&pkg, m)
                                    .and_then(|v| v.first())
                                    .map(|s| is_obj_type(s.ret))
                                    .unwrap_or(false);
                            }
                        }
                        if !self.global_vars.contains_key(&id.name) {
                            let module_name = self
                                .import_alias
                                .get(&id.name)
                                .cloned()
                                .unwrap_or_else(|| id.name.clone());
                            let mf =
                                self.registry_map.get_function(&module_name, m).or_else(|| {
                                    self.registry_map
                                        .get_function(&format!("标准库.{}", module_name), m)
                                });
                            if let Some(mf) = mf {
                                return matches!(
                                    registry_type_to_qi(&mf.return_type),
                                    QiType::Array(_)
                                );
                            }
                            if self.symbol.lookup_fn_ret(m).is_some() {
                                return self.call_owns_obj(m);
                            }
                        }
                    }
                }
                false
            }

            // 其余（标识符 / 字段 / 数组元素 / 等待 / 赋值值 …）→ BORROWED
            _ => false,
        }
    }

    /// 按名字的调用是否返回 OWNED 对象（结构体/数组）。镜像 调用拥有字符串。
    fn call_owns_obj(&self, callee: &str) -> bool {
        // 外部 C 函数：小结构体按值返回在调用点 store 进新 qi_obj 堆结构体（rc=1）→ OWNED。
        if self.symbol.extern_fn.contains(callee) {
            return self
                .symbol
                .func
                .get(callee)
                .map(|s| is_obj_type(s.ret))
                .unwrap_or(false);
        }
        // 1) 间接调用：函数值变量 → fat call 遵守返回约定 +1
        if let Some((_, t)) = self.var_table.get(callee) {
            if let Some(idx) = t.fn_value_index() {
                return self
                    .symbol
                    .fn_value_sig(idx)
                    .map(|s| is_obj_type(s.ret))
                    .unwrap_or(false);
            }
        } else if let Some((_, t)) = self.global_vars.get(callee) {
            if let Some(idx) = t.fn_value_index() {
                return self
                    .symbol
                    .fn_value_sig(idx)
                    .map(|s| is_obj_type(s.ret))
                    .unwrap_or(false);
            }
        }
        // 2) 打印族 / 内建转换 / 同步内建：不返回对象
        if matches!(callee, "打印行" | "println" | "打印" | "print" | "printf") {
            return false;
        }
        // 2.1) 询问::<结构体>(...)：脱糖后返回一个 rc=1 的新结构体（自有），赋值不应再 retain。
        //      尝试询问::<T>(...)：改写为合成包装函数调用，返回自有 结果<T,字符串>（装箱枚举）
        //      —— 匹配/赋值按自有处理，否则匹配临时不释放，枚举本体+载荷级联泄漏。
        if matches!(
            callee,
            "询问" | "尝试询问" | "解码为" | "JSON解码" | "尝试JSON解码"
        ) {
            return true;
        }
        // 2.5) 泛型函数模板：实例是普通用户函数，遵守返回约定 +1（插桩点先验
        //      实际类型是 RC 才动作）
        if self.symbol.generic_fn_templates.contains_key(callee) {
            return true;
        }
        // 3) 用户函数（返回约定 +1）—— 只看返回类型，重载各版本返回类型一致，取任一即可
        if let Some(s) = self.symbol.resolve_fn(callee) {
            return is_obj_type(s.ret);
        }
        // 4) 标准库 FFI：一般不交对象所有权；例外：返回 浮点数组 的 FFI
        //    （向量.*）按约定 rc=1 新数组交出 → OWNED（镜像 调用拥有字符串 6）
        if let Some(mf) = self.lookup_any_module_fn(callee.trim_start_matches(':')) {
            return matches!(registry_type_to_qi(&mf.return_type), QiType::Array(_));
        }
        false
    }

    // ───────────── 每类型释放函数 emit（QI_ARC=1 专用） ─────────────

    /// 为所有已登记结构体类型 + 两类数组 emit 释放函数（先全部声明再定义，
    /// 递归/互引用类型自然可用；循环引用会泄漏 —— 已知限制，接受）。
    /// 在 建结构体llvm类型 之后、任何函数体生成之前调用一次；
    /// 末尾再跑一次（幂等）为迟到的泛型结构体实例补定义。
    pub(super) fn arc_emit_release_fns(&mut self) -> Result<(), String> {
        if !self.arc_val {
            return Ok(());
        }
        // 合成函数无 DISubprogram：进来前先摘掉可能残留的调试位置。
        let _ = self.dbg_suspend_loc();
        // 泛型结构体实例迟到登记：先补齐 LLVM 类型（释放函数体要做 typed GEP）
        self.ensure_struct_llvm_types();
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let voidt = self.ctx.void_type();
        let sig = voidt.fn_type(&[ptrt.into()], false);

        // 先声明全部（结构体 n 个 + 数组 2+n 个），定义体内可互相引用
        let n = self.symbol.struct_def.len();
        for i in 0..n {
            let name = struct_release_name(i as u32);
            if self.module.get_function(&name).is_none() {
                self.module.add_function(&name, sig, None);
            }
        }
        for name in ["qi.release.arr.v", "qi.release.arr.p"] {
            if self.module.get_function(name).is_none() {
                self.module.add_function(name, sig, None);
            }
        }
        // E2：每个结构体类型一个类型化数组释放函数 qi.release.arr.s<i>
        for i in 0..n {
            let name = array_release_name(ElemType::Struct(i as u32));
            if self.module.get_function(&name).is_none() {
                self.module.add_function(&name, sig, None);
            }
        }

        for i in 0..n {
            self.arc_define_struct_release(i as u32)?;
        }
        self.arc_define_array_release(ArrayElemRelease::None)?; //   标量元素：只释放本体
        self.arc_define_array_release(ArrayElemRelease::Dynamic)?; // 指针元素：逐槽 qi_rc_release_any
        for i in 0..n {
            // 结构体元素：逐槽 qi.release.s<i> 类型化级联
            self.arc_define_array_release(ArrayElemRelease::Struct(i as u32))?;
        }
        Ok(())
    }

    /// 定义 qi.release.s<idx>：
    ///   null → ret；qi_obj_dec(p) 旧值 != 1 → ret；
    ///   逐 RC 字段（字符串/嵌套结构体/数组）load + release；qi_obj_free(p)。
    fn arc_define_struct_release(&mut self, idx: u32) -> Result<(), String> {
        let func = self
            .module
            .get_function(&struct_release_name(idx))
            .ok_or_else(|| "释放函数原型缺失".to_string())?;
        if func.get_first_basic_block().is_some() {
            return Ok(()); // 已定义（幂等）
        }
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let i64t = self.ctx.i64_type();
        let p = func.get_nth_param(0).unwrap().into_pointer_value();

        let entry = self.ctx.append_basic_block(func, "entry");
        let body = self.ctx.append_basic_block(func, "dec");
        let free_bb = self.ctx.append_basic_block(func, "free");
        let ret_bb = self.ctx.append_basic_block(func, "ret");

        self.builder.position_at_end(entry);
        let isnull = self
            .builder
            .build_is_null(p, "isnull")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(isnull, ret_bb, body)
            .map_err(|e| e.to_string())?;

        // dec：旧值 == 1 才走释放路径
        // dec：旧值 == 1 才走释放路径（内联快路径，免 FFI 与唯一持有者原子 RMW）
        self.builder.position_at_end(body);
        let dec = self.arc_obj_dec_helper();
        let old = self
            .builder
            .build_call(dec, &[p.into()], "old")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or("qi.arc.obj_dec 未返回")?
            .into_int_value();
        let last = self
            .builder
            .build_int_compare(
                inkwell::IntPredicate::EQ,
                old,
                i64t.const_int(1, false),
                "last",
            )
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(last, free_bb, ret_bb)
            .map_err(|e| e.to_string())?;

        // free：释放 RC 字段 → 释放本体
        self.builder.position_at_end(free_bb);
        let st = self.struct_llvm[idx as usize];
        let field_types = self.symbol.struct_def[idx as usize].field_types.clone();
        let field_weak = self.symbol.struct_def[idx as usize].field_weak.clone();
        for (fi, ft) in field_types.iter().enumerate() {
            if !is_rc_type(*ft) {
                continue;
            }
            let fptr = self
                .builder
                .build_struct_gep(st, p, fi as u32, "f")
                .map_err(|_| "释放函数字段 GEP 失败".to_string())?;
            let fv = self
                .builder
                .build_load(ptrt, fptr, "fv")
                .map_err(|e| e.to_string())?;
            if field_weak.get(fi).copied().unwrap_or(false) {
                let wrel = self.weak_runtime_fn("qi_weak_release");
                self.builder
                    .build_call(wrel, &[fv.into()], "")
                    .map_err(|e| e.to_string())?;
            } else {
                self.arc_release_any(fv, *ft);
            }
        }
        let free = self
            .module
            .get_function("qi_obj_free")
            .ok_or("qi_obj_free 未声明")?;
        self.builder
            .build_call(free, &[p.into()], "")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_unconditional_branch(ret_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(ret_bb);
        self.builder.build_return(None).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 定义 qi.release.arr.{v|p|s<i>}：
    ///   null → ret；dec 旧值 != 1 → ret；
    ///   指针元素时按长度头逐槽释放（动态 → qi_rc_release_any：串→完整、
    ///   对象→浅、闭包→完整、其它→静默；结构体元素 → qi.release.s<i> 级联）；
    ///   qi_obj_free(p)。
    fn arc_define_array_release(&mut self, mode: ArrayElemRelease) -> Result<(), String> {
        let name = match mode {
            ArrayElemRelease::None => "qi.release.arr.v".to_string(),
            ArrayElemRelease::Dynamic => "qi.release.arr.p".to_string(),
            ArrayElemRelease::Struct(i) => array_release_name(ElemType::Struct(i)),
        };
        let func = self
            .module
            .get_function(&name)
            .ok_or_else(|| "数组释放原型缺失".to_string())?;
        if func.get_first_basic_block().is_some() {
            return Ok(());
        }
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let i64t = self.ctx.i64_type();
        let p = func.get_nth_param(0).unwrap().into_pointer_value();

        let entry = self.ctx.append_basic_block(func, "entry");
        let body = self.ctx.append_basic_block(func, "dec");
        let free_bb = self.ctx.append_basic_block(func, "free");
        let ret_bb = self.ctx.append_basic_block(func, "ret");

        self.builder.position_at_end(entry);
        let isnull = self
            .builder
            .build_is_null(p, "isnull")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(isnull, ret_bb, body)
            .map_err(|e| e.to_string())?;

        // dec：旧值 == 1 才走释放路径（内联快路径，免 FFI 与唯一持有者原子 RMW）
        self.builder.position_at_end(body);
        let dec = self.arc_obj_dec_helper();
        let old = self
            .builder
            .build_call(dec, &[p.into()], "old")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or("qi.arc.obj_dec 未返回")?
            .into_int_value();
        let last = self
            .builder
            .build_int_compare(
                inkwell::IntPredicate::EQ,
                old,
                i64t.const_int(1, false),
                "last",
            )
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(last, free_bb, ret_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(free_bb);
        if !matches!(mode, ArrayElemRelease::None) {
            // len = p[0]; for i in 0..len { 元素release(p[i+1]) }
            let head = self.slot_ptr(p, i64t.into(), 0)?;
            let len = self
                .builder
                .build_load(i64t, head, "len")
                .map_err(|e| e.to_string())?
                .into_int_value();
            let ivar = self
                .builder
                .build_alloca(i64t, "i")
                .map_err(|e| e.to_string())?;
            self.builder
                .build_store(ivar, i64t.const_zero())
                .map_err(|e| e.to_string())?;
            let cond_bb = self.ctx.append_basic_block(func, "loop.cond");
            let loop_bb = self.ctx.append_basic_block(func, "loop.body");
            let done_bb = self.ctx.append_basic_block(func, "loop.done");
            self.builder
                .build_unconditional_branch(cond_bb)
                .map_err(|e| e.to_string())?;

            self.builder.position_at_end(cond_bb);
            let i = self
                .builder
                .build_load(i64t, ivar, "iv")
                .map_err(|e| e.to_string())?
                .into_int_value();
            let c = self
                .builder
                .build_int_compare(inkwell::IntPredicate::SLT, i, len, "c")
                .map_err(|e| e.to_string())?;
            self.builder
                .build_conditional_branch(c, loop_bb, done_bb)
                .map_err(|e| e.to_string())?;

            self.builder.position_at_end(loop_bb);
            let off = self
                .builder
                .build_int_add(i, i64t.const_int(1, false), "off")
                .map_err(|e| e.to_string())?;
            let slot = self.slot_ptr_dyn(p, ptrt.into(), off)?;
            let ev = self
                .builder
                .build_load(ptrt, slot, "ev")
                .map_err(|e| e.to_string())?;
            let elem_release = match mode {
                ArrayElemRelease::Struct(si) => self.arc_runtime_fn(&struct_release_name(si)),
                _ => self.arc_runtime_fn("qi_rc_release_any"),
            };
            self.builder
                .build_call(elem_release, &[ev.into_pointer_value().into()], "")
                .map_err(|e| e.to_string())?;
            let inext = self
                .builder
                .build_int_add(i, i64t.const_int(1, false), "inext")
                .map_err(|e| e.to_string())?;
            self.builder
                .build_store(ivar, inext)
                .map_err(|e| e.to_string())?;
            self.builder
                .build_unconditional_branch(cond_bb)
                .map_err(|e| e.to_string())?;

            self.builder.position_at_end(done_bb);
        }
        let free = self
            .module
            .get_function("qi_obj_free")
            .ok_or("qi_obj_free 未声明")?;
        self.builder
            .build_call(free, &[p.into()], "")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_unconditional_branch(ret_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(ret_bb);
        self.builder.build_return(None).map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// 结构体类型 idx 的释放函数符号名。
pub(super) fn struct_release_name(idx: u32) -> String {
    format!("qi.release.s{}", idx)
}

/// 数组释放函数符号名（按元素类别分派）：
///   标量元素 → arr.v（只回收本体）
///   指针元素（类型不明）→ arr.p（逐槽 qi_rc_release_any 动态释放）
///   结构体元素（E2 类型化）→ arr.s<idx>（逐槽 qi.release.s<idx> 级联）
pub(super) fn array_release_name(e: ElemType) -> String {
    match e {
        // 嵌套数组 / 字典 / 函数值元素走动态释放（qi_rc_release_any 认得数组、字典与闭包对象）
        ElemType::Pointer | ElemType::Nested(_) | ElemType::Dict(_) | ElemType::FnValue(_) => {
            "qi.release.arr.p".to_string()
        }
        ElemType::Struct(i) => format!("qi.release.arr.s{}", i),
        _ => "qi.release.arr.v".to_string(),
    }
}

/// 数组释放函数的元素处理模式。
#[derive(Clone, Copy)]
enum ArrayElemRelease {
    /// 标量元素：不逐槽，只回收本体。
    None,
    /// 指针元素（类型不明）：逐槽 qi_rc_release_any 动态派发。
    Dynamic,
    /// 结构体元素（类型已知）：逐槽 qi.release.s<idx> 类型化级联。
    Struct(u32),
}

/// 返回类型是否对象（结构体/数组/闭包/装箱枚举）—— 返回约定 +1 的判定用。
/// 装箱枚举（选项/结果 及带载荷用户枚举）是 qi_obj_alloc rc=1 对象，返回同约定。
fn is_obj_type(t: QiType) -> bool {
    matches!(
        t,
        QiType::Struct(_)
            | QiType::Array(_)
            | QiType::Dict(_)
            | QiType::FnValue(_)
            | QiType::BoxedEnum(_)
    )
}

/// 静态判定：函数/方法体是否能安全采用「借用 RC 形参」（省去序言 retain + 出口 release）。
///
/// 严格满足以下全部条件才返回 true（绝对无 UAF 风险）：
/// 1. 不含任意普通函数/方法/间接调用、闭包、协程 spawn、await、defer、try/throw；
///    （仅放行纯标量内建转换与纯只读数学/字符串长度）
/// 2. 不修改目标形参变量本身（无 `param = ...`、无 `&param`、无 `param.添加/弹出`）；
/// 3. 不写任何全局/字段/数组元素的 RC 槽（只允许给非目标局部变量或纯标量数组/字段槽赋值），
///    保证不会通过别名释放调用方持有的唯一引用。
pub(super) fn body_can_borrow_rc_param(body: &[AstNode], param_name: &str) -> bool {
    body.iter().all(|n| node_borrow_safe(n, param_name))
}

fn node_borrow_safe(node: &AstNode, param: &str) -> bool {
    match node {
        AstNode::LiteralExpr(_)
        | AstNode::IdentExpr(_)
        | AstNode::BreakStmt(_)
        | AstNode::ContinueStmt(_) => true,
        AstNode::AddrOfExpr(a) => match a.expression.as_ref() {
            AstNode::IdentExpr(id) => id.name != param,
            _ => false,
        },
        AstNode::UnaryExpr(u) => node_borrow_safe(&u.operand, param),
        AstNode::BinaryExpr(b) => {
            node_borrow_safe(&b.left, param) && node_borrow_safe(&b.right, param)
        }
        AstNode::CastExpr(c) => node_borrow_safe(&c.expression, param),
        AstNode::FieldAccessExpr(fa) => node_borrow_safe(&fa.object, param),
        AstNode::IndexExpr(ix) => {
            node_borrow_safe(&ix.array, param) && node_borrow_safe(&ix.index, param)
        }
        AstNode::VarDecl(vd) => {
            vd.name != param
                && vd
                    .initializer
                    .as_ref()
                    .is_none_or(|e| node_borrow_safe(e, param))
        }
        AstNode::AssignExpr(a) => {
            if !node_borrow_safe(&a.value, param) {
                return false;
            }
            match a.target.as_ref() {
                AstNode::IdentExpr(id) => id.name != param && is_pure_scalar_expr(&a.value),
                AstNode::IndexExpr(ix) => {
                    node_borrow_safe(&ix.array, param)
                        && node_borrow_safe(&ix.index, param)
                        && is_pure_scalar_expr(&a.value)
                }
                AstNode::FieldAccessExpr(fa) => {
                    node_borrow_safe(&fa.object, param) && is_pure_scalar_expr(&a.value)
                }
                _ => false,
            }
        }
        AstNode::CallExpr(c) => {
            let pure_builtin = matches!(
                c.callee.as_str(),
                "整数转浮点数" | "int_to_float" | "浮点数转整数" | "float_to_int" | "字节长度"
            );
            pure_builtin && c.arguments.iter().all(|a| node_borrow_safe(a, param))
        }
        AstNode::MethodCallExpr(mc) => {
            let pure_method = matches!(
                mc.method_name.trim_start_matches(':'),
                "字节长度"
                    | "开方"
                    | "绝对值"
                    | "向上取整"
                    | "向下取整"
                    | "四舍五入"
                    | "正弦"
                    | "余弦"
                    | "指数"
                    | "自然对数"
                    | "最大"
                    | "最小"
            );
            pure_method
                && node_borrow_safe(&mc.object, param)
                && mc.arguments.iter().all(|a| node_borrow_safe(a, param))
        }
        AstNode::ReturnStmt(r) => r.value.as_ref().is_none_or(|e| node_borrow_safe(e, param)),
        AstNode::ExprStmt(es) => node_borrow_safe(&es.expression, param),
        AstNode::BlockStmt(b) => b.statements.iter().all(|s| node_borrow_safe(s, param)),
        AstNode::IfStmt(i) => {
            node_borrow_safe(&i.condition, param)
                && i.then_branch.iter().all(|s| node_borrow_safe(s, param))
                && i.else_branch
                    .as_ref()
                    .is_none_or(|e| node_borrow_safe(e, param))
        }
        AstNode::WhileStmt(w) => {
            node_borrow_safe(&w.condition, param)
                && w.body.iter().all(|s| node_borrow_safe(s, param))
        }
        AstNode::LoopStmt(l) => l.body.iter().all(|s| node_borrow_safe(s, param)),
        AstNode::ForStmt(f) => {
            f.variable != param
                && node_borrow_safe(&f.range, param)
                && f.body.iter().all(|s| node_borrow_safe(s, param))
        }
        _ => false,
    }
}

/// 表达式在求值结果上一定是标量（整数/浮点/布尔），不会产生需要 RC 释放的旧槽值。
fn is_pure_scalar_expr(node: &AstNode) -> bool {
    match node {
        AstNode::LiteralExpr(l) => !matches!(l.value, crate::parser::ast::LiteralValue::String(_)),
        AstNode::UnaryExpr(u) => is_pure_scalar_expr(&u.operand),
        AstNode::BinaryExpr(b) => {
            !matches!(b.operator, BinaryOperator::Add)
                || (is_pure_scalar_expr(&b.left) && is_pure_scalar_expr(&b.right))
        }
        AstNode::CastExpr(c) => matches!(
            c.target_type,
            crate::parser::ast::TypeNode::BasicType(
                crate::parser::ast::BasicType::Int
                    | crate::parser::ast::BasicType::Long
                    | crate::parser::ast::BasicType::Float
                    | crate::parser::ast::BasicType::Bool
            )
        ),
        AstNode::CallExpr(c) => matches!(
            c.callee.as_str(),
            "整数转浮点数" | "int_to_float" | "浮点数转整数" | "float_to_int"
        ),
        _ => false,
    }
}
