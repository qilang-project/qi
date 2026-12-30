//! 异常处理 —— `尝试 / 捕获 / 最终 / 抛出` 降级（setjmp/longjmp ABI）。
//!
//! runtime ABI（qi-runtime stdlib/exception_ffi.rs）：
//!   qi_exc_alloc_frame() -> ptr    分配 jmp_buf 并 push 到 thread-local 栈
//!   qi_exc_pop()                   弹栈（正常退出 / 进入 catch 时都要弹）
//!   qi_exc_throw(ptr msg) -> !     记录消息 + longjmp 到栈顶 frame
//!   qi_exc_message() -> ptr        取最近一次异常消息（rc 字符串）
//!   qi_exc_clear()                 清空消息
//!
//! setjmp 必须由**生成代码直接调用**（declare i32 @setjmp(ptr) returns_twice）：
//! 若经 Rust 薄 wrapper（qi_exc_setjmp）调用，wrapper 返回后其栈帧死亡，
//! longjmp 回跳时 wrapper 的尾声从被覆写的栈里重载 fp/lr → 段错误。
//! 直接调用则 setjmp 捕获的是当前 Qi 函数的活帧，longjmp 合法回跳。
//!
//! 布局：
//!   entry:  buf = alloc_frame(); rc = setjmp(buf); br rc==0, try, catch
//!   try:    <try body>; pop(); br finally
//!   catch:  pop(); 错误 = message(); <catch body>; clear(); br finally
//!   finally:<finally body>; （后续语句继续在此块）
//!
//! 注意：catch 先 pop 再跑 body —— catch 体内再 `抛出` 会传播到外层 frame。
//! try 体内 `返回`（Round E4）：codegen 跟踪 try 嵌套深度（后端.try深度），
//! `返回` 在 ret 前补 qi_exc_pop × 当前深度（嵌套 try 弹多层）——返回后外层
//! 再 throw 不会 longjmp 到已失效帧。catch/finally 体在外层深度生成（frame
//! 已在 catch 入口弹掉），其内 `返回` 只弹外层帧，自然正确。

use super::CodegenBackend;
use crate::parser::ast::{ThrowStatement, TryStatement};
use inkwell::values::FunctionValue;
use inkwell::AddressSpace;

impl<'ctx> CodegenBackend<'ctx> {
    /// Emits `i32 qi_wasm_try_call(ptr f, ptr arg, ptr buf)` for Wasm targets so
    /// `qi-runtime-wasm`'s coroutine executor can catch Qi throws via LLVM's Wasm SjLj pass.
    pub(super) fn emit_wasm_try_call_helper(&mut self) -> Result<(), String> {
        if self.module.get_function("qi_wasm_try_call").is_some() {
            return Ok(());
        }
        let i32t = self.ctx.i32_type();
        let ptrt = self.ctx.ptr_type(AddressSpace::default());
        let voidt = self.ctx.void_type();
        let fn_ty = i32t.fn_type(&[ptrt.into(), ptrt.into(), ptrt.into()], false);
        let f = self.module.add_function("qi_wasm_try_call", fn_ty, None);
        let saved_bb = self.builder.get_insert_block();
        let saved_loc = self.dbg_suspend_loc();

        let entry = self.ctx.append_basic_block(f, "entry");
        let ok_bb = self.ctx.append_basic_block(f, "ok");
        let catch_bb = self.ctx.append_basic_block(f, "catch");
        self.builder.position_at_end(entry);

        let cb = f.get_nth_param(0).unwrap().into_pointer_value();
        let arg = f.get_nth_param(1).unwrap().into_pointer_value();
        let buf = f.get_nth_param(2).unwrap().into_pointer_value();
        let setjmp_fn = self.get_setjmp_fn();
        let rc = self
            .builder
            .build_call(setjmp_fn, &[buf.into()], "rc")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "setjmp 未返回值".to_string())?
            .into_int_value();
        let is_zero = self
            .builder
            .build_int_compare(inkwell::IntPredicate::EQ, rc, i32t.const_zero(), "is0")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(is_zero, ok_bb, catch_bb)
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(ok_bb);
        let cb_ty = voidt.fn_type(&[ptrt.into()], false);
        self.builder
            .build_indirect_call(cb_ty, cb, &[arg.into()], "")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_return(Some(&i32t.const_zero()))
            .map_err(|e| e.to_string())?;

        self.builder.position_at_end(catch_bb);
        self.builder
            .build_return(Some(&i32t.const_int(1, false)))
            .map_err(|e| e.to_string())?;

        if let Some(bb) = saved_bb {
            self.builder.position_at_end(bb);
        }
        self.dbg_restore_loc(saved_loc);
        Ok(())
    }

    /// 幂等声明一个异常运行时函数。
    pub(super) fn get_exc_runtime(&mut self, name: &str) -> Result<FunctionValue<'ctx>, String> {
        if let Some(f) = self.module.get_function(name) {
            return Ok(f);
        }
        let ptrt = self.ctx.ptr_type(AddressSpace::default());
        let voidt = self.ctx.void_type();
        let ft = match name {
            "qi_exc_alloc_frame" => ptrt.fn_type(&[], false),
            "qi_exc_pop" | "qi_exc_clear" => voidt.fn_type(&[], false),
            "qi_exc_throw" | "qi_exc_stage" => voidt.fn_type(&[ptrt.into()], false),
            "qi_exc_throw_staged" => voidt.fn_type(&[], false),
            "qi_exc_message" => ptrt.fn_type(&[], false),
            _ => return Err(format!("未知异常运行时函数: {}", name)),
        };
        Ok(self.module.add_function(name, ft, None))
    }

    /// 幂等声明 libc `setjmp`（带 returns_twice —— LLVM 必须知道它会返回两次，
    /// 否则跨 setjmp 的寄存器缓存在 longjmp 回跳路径上是垃圾）。
    /// 目标是 Windows 吗（从 module 的 triple 判，交叉编译也对）。
    fn is_windows_target(&self) -> bool {
        self.module
            .get_triple()
            .as_str()
            .to_string_lossy()
            .contains("windows")
    }

    fn get_setjmp_fn(&mut self) -> FunctionValue<'ctx> {
        // ── Windows 上 setjmp 不是函数，是宏 ──────────────────────────
        //
        // MSVC 的 <setjmp.h> 里 setjmp(env) 展开成 _setjmp(env, _AddressOfReturnAddress())
        // —— **两个参数**。按 Unix 那样 declare i32 @setjmp(ptr) 发出去，
        // 第二个参数（帧指针）是寄存器里的垃圾，缓冲区里存的帧记录也就是垃圾；
        // 等到 longjmp 拿它去做 SEH unwind（RtlUnwindEx），进程当场死于
        // STATUS_INVALID_HANDLE (0xC0000008)。
        //
        // 症状：Windows 上任何 尝试/捕获 程序，`抛出` 那一刻进程消失，
        // 捕获块一次都没跑过，退出码 -1073741784。mac/Linux 一切正常。
        //
        // **帧指针传 NULL** 是 MSVC 有意支持的一条路：longjmp 见 Frame 为 0
        // 就跳过 unwind，只恢复寄存器。那正是这里要的语义 —— qi 的 抛出 是
        // 裸跳转，本来就没有 SEH 帧要展开（见 exception_ffi.rs 里
        // throw_with 的注释：longjmp 那条路径上一个拥有堆内存的局部都不许有）。
        let win = self.is_windows_target();
        let nm = if win { "_setjmp" } else { "setjmp" };
        if let Some(f) = self.module.get_function(nm) {
            return f;
        }
        let i32t = self.ctx.i32_type();
        let ptrt = self.ctx.ptr_type(AddressSpace::default());
        let sig = if win {
            i32t.fn_type(&[ptrt.into(), ptrt.into()], false)
        } else {
            i32t.fn_type(&[ptrt.into()], false)
        };
        let f = self.module.add_function(nm, sig, None);
        let kind = inkwell::attributes::Attribute::get_named_enum_kind_id("returns_twice");
        f.add_attribute(
            inkwell::attributes::AttributeLoc::Function,
            self.ctx.create_enum_attribute(kind, 0),
        );
        f
    }

    /// `抛出 表达式;` → qi_exc_throw(msg)。非字符串值先转成字符串。
    pub(super) fn emit_throw(&mut self, t: &ThrowStatement) -> Result<(), String> {
        let (v, vt) = self
            .emit_expr(&t.expression)?
            .ok_or_else(|| "抛出表达式无值".to_string())?;
        // 消息指针：字符串直接用；整数/浮点转成字符串
        let msg = if v.is_pointer_value() {
            v.into_pointer_value()
        } else if vt.is_float() {
            let f = match self.module.get_function("qi_runtime_float_to_string") {
                Some(f) => f,
                None => self.module.add_function(
                    "qi_runtime_float_to_string",
                    self.ctx
                        .ptr_type(AddressSpace::default())
                        .fn_type(&[self.ctx.f64_type().into()], false),
                    None,
                ),
            };
            self.builder
                .build_call(f, &[v.into()], "f2s")
                .map_err(|e| e.to_string())?
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| "float_to_string 未返回".to_string())?
                .into_pointer_value()
        } else {
            let mut iv = v.into_int_value();
            if iv.get_type().get_bit_width() < 64 {
                iv = self
                    .builder
                    .build_int_z_extend(iv, self.ctx.i64_type(), "z64")
                    .map_err(|e| e.to_string())?;
            }
            let f = match self.module.get_function("qi_runtime_int_to_string") {
                Some(f) => f,
                None => self.module.add_function(
                    "qi_runtime_int_to_string",
                    self.ctx
                        .ptr_type(AddressSpace::default())
                        .fn_type(&[self.ctx.i64_type().into()], false),
                    None,
                ),
            };
            self.builder
                .build_call(f, &[iv.into()], "i2s")
                .map_err(|e| e.to_string())?
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| "int_to_string 未返回".to_string())?
                .into_pointer_value()
        };

        // ARC：longjmp 把本帧整个跳过 —— 函数出口那段「释放全部 RC 局部」永远
        // 不会执行，于是每抛一次就漏一帧对象（度量：50 次抛出漏 50 个结构体）。
        //
        // 只有 try深度 == 0 才敢在这里补释放：那意味着本函数里没有正压着的
        // 异常帧，这次抛出**必然跳出本函数**，本帧局部再也不会被读到。反过来，
        // 若 catch 就在本函数内（深度 > 0），longjmp 回到 catch 之后代码还会
        // 继续读这些局部、函数出口还会再释放一次 —— 那就是 use-after-free
        // 叠加双放，比泄漏坏得多。宁可那种情形继续漏。
        //
        // 协程体（QI_CORO）也不动：它的"局部"在 coro frame 里，归状态机管。
        //
        // 顺序：stage 把消息**拷进** LAST_ERROR（此后消息指针死活无关）→
        // 释放本帧局部（消息本身可能就是其中一个 RC 局部）→ throw_staged。
        let release_before_throw = (self.arc_enabled() || !self.defer_stack.is_empty())
            && self.try_depth == 0
            && self.coro_curr.is_none();
        // A message made just for this throw (`"坏了：" + 话`, or a number turned into
        // a string) is freed once stage has copied it.
        let msg_is_temp = self.arc_enabled()
            && (!v.is_pointer_value()
                || (vt == super::types::QiType::String && self.expr_owns_str(&t.expression)));
        if release_before_throw || msg_is_temp {
            let stage_fn = self.get_exc_runtime("qi_exc_stage")?;
            self.builder
                .build_call(stage_fn, &[msg.into()], "")
                .map_err(|e| e.to_string())?;
            if msg_is_temp {
                self.arc_release_str(msg.into());
            }
            if release_before_throw {
                if let Some(cur_func) = self.builder.get_insert_block().and_then(|b| b.get_parent())
                {
                    self.emit_defers(cur_func)?;
                }
                self.arc_release_locals()?;
            }
            let throw_fn = self.get_exc_runtime("qi_exc_throw_staged")?;
            self.builder
                .build_call(throw_fn, &[], "")
                .map_err(|e| e.to_string())?;
        } else {
            let throw_fn = self.get_exc_runtime("qi_exc_throw")?;
            self.builder
                .build_call(throw_fn, &[msg.into()], "")
                .map_err(|e| e.to_string())?;
        }
        // qi_exc_throw 不返回（longjmp / panic）—— 终结当前块
        self.builder
            .build_unreachable()
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// E4：`返回` 前按当前 try 嵌套深度补弹异常 frame（qi_exc_pop × N）。
    /// 深度 0（不在 try 体内）时零 IR。catch/finally 体生成时深度已回落，
    /// 其内 `返回` 只弹真正还压着的外层帧。
    pub(super) fn pop_try_frames(&mut self) -> Result<(), String> {
        if self.try_depth == 0 {
            return Ok(());
        }
        let pop_fn = self.get_exc_runtime("qi_exc_pop")?;
        for _ in 0..self.try_depth {
            self.builder
                .build_call(pop_fn, &[], "")
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// 分配异常帧 + 调 setjmp + 按返回码分派到 `ok_bb`（正常=0）或 `catch_bb`（异常!=0）。
    /// 同时用于 `尝试` 入口与协程恢复后重装 enclosing `try` 帧。
    pub(super) fn emit_setjmp_branch(
        &mut self,
        ok_bb: inkwell::basic_block::BasicBlock<'ctx>,
        catch_bb: inkwell::basic_block::BasicBlock<'ctx>,
    ) -> Result<(), String> {
        let alloc_fn = self.get_exc_runtime("qi_exc_alloc_frame")?;
        let setjmp_fn = self.get_setjmp_fn();

        let buf = self
            .builder
            .build_call(alloc_fn, &[], "exc.buf")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "alloc_frame 未返回".to_string())?;
        // Windows 的 _setjmp 要第二个参数（帧指针），传 NULL = 不做 unwind
        let setjmp_args: Vec<inkwell::values::BasicMetadataValueEnum> = if self.is_windows_target()
        {
            let empty = self.ctx.ptr_type(AddressSpace::default()).const_null();
            vec![buf.into(), empty.into()]
        } else {
            vec![buf.into()]
        };
        let rc = self
            .builder
            .build_call(setjmp_fn, &setjmp_args, "exc.rc")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "setjmp 未返回".to_string())?
            .into_int_value();
        let normal = self
            .builder
            .build_int_compare(
                inkwell::IntPredicate::EQ,
                rc,
                rc.get_type().const_zero(),
                "exc.ok",
            )
            .map_err(|e| e.to_string())?;
        self.builder
            .build_conditional_branch(normal, ok_bb, catch_bb)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// setjmp/longjmp 安全：若函数内含 `尝试`，LLVM 的 `mem2reg` 会把局部 `alloca`
    /// 提升为 SSA 寄存器，导致 `try` 体内 `setjmp` 之后、`longjmp` 之前的赋值在
    /// `catch` 块里读回旧值（C 标准要求跨 setjmp 修改的局部必须是 volatile）。
    /// 不含 `尝试` 的函数不走此路径（零开销）。
    pub(super) fn protect_setjmp_locals(&self, func: FunctionValue<'ctx>) {
        use inkwell::values::{BasicValue, InstructionOpcode};
        for bb in func.get_basic_blocks() {
            for inst in bb.get_instructions() {
                let ptr_idx = match inst.get_opcode() {
                    InstructionOpcode::Load => 0,
                    InstructionOpcode::Store => 1,
                    _ => continue,
                };
                if let Some(inkwell::values::Operand::Value(op)) = inst.get_operand(ptr_idx) {
                    if let Some(def) = op.as_instruction_value() {
                        if def.get_opcode() == InstructionOpcode::Alloca {
                            let is_promise = def
                                .get_name()
                                .map(|n| n.to_string_lossy().starts_with("coro.promise"))
                                .unwrap_or(false);
                            if !is_promise {
                                let _ = inst.set_volatile(true);
                            }
                        }
                    }
                }
            }
        }
    }

    /// `尝试 { } 捕获 错误 { } 最终 { }` 降级。
    pub(super) fn emit_try(
        &mut self,
        t: &TryStatement,
        func: FunctionValue<'ctx>,
    ) -> Result<(), String> {
        self.fn_used_try = true;
        let pop_fn = self.get_exc_runtime("qi_exc_pop")?;

        let try_bb = self.ctx.append_basic_block(func, "try.body");
        let catch_bb = self.ctx.append_basic_block(func, "try.catch");
        let cont_bb = self.ctx.append_basic_block(func, "try.cont");

        self.emit_setjmp_branch(try_bb, catch_bb)?;

        // ── try 体：正常走完弹 frame ────────────────────────────────
        // E4：体内深度 +1 —— `返回` 语句据此在 ret 前补弹本帧（嵌套累加）
        // 协程体：同步记录 catch_bb，供挂起点前弹帧、恢复后在活栈帧上重装 setjmp。
        self.builder.position_at_end(try_bb);
        self.try_depth += 1;
        if let Some(c) = self.coro_curr.as_mut() {
            c.try_catch_stack.push(catch_bb);
        }
        let try_res = self.emit_block(&t.try_body, func);
        if let Some(c) = self.coro_curr.as_mut() {
            c.try_catch_stack.pop();
        }
        self.try_depth -= 1;
        try_res?;
        if !self.cur_block_terminated() {
            self.builder
                .build_call(pop_fn, &[], "")
                .map_err(|e| e.to_string())?;
            self.builder
                .build_unconditional_branch(cont_bb)
                .map_err(|e| e.to_string())?;
        }

        // ── catch：先弹 frame（体内再抛传播到外层），绑定错误变量 ──
        self.builder.position_at_end(catch_bb);
        self.builder
            .build_call(pop_fn, &[], "")
            .map_err(|e| e.to_string())?;
        self.prof_unwind()?;
        if let Some(clause) = t.catch_clauses.first() {
            self.symbol.enter_scope();
            // 错误变量自成一层作用域（同 对于 的循环变量）：出 catch 恢复外层同名
            // 变量，本 catch 的串槽记进隐藏槽由函数出口释放。以前直接覆盖 变量表，
            // 一个函数里几个 `捕获 错误` 用同一个名字时，先前几个槽从出口释放
            // 名单上掉了 —— N 个同名 catch 漏 N-1 条消息串。
            self.scope_shadow_stack.push(Vec::new());
            if let Some(var) = &clause.error_var {
                let msg_fn = self.get_exc_runtime("qi_exc_message")?;
                let msg = self
                    .builder
                    .build_call(msg_fn, &[], "exc.msg")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "exc_message 未返回".to_string())?;
                // entry 块 alloca:尝试/捕获 嵌在循环里时不随迭代吃栈。
                // ARC：错误变量是字符串局部槽，走 entry null 初始化 —— 函数从
                // 未进 catch 也会在出口统一释放该槽，未初始化读到垃圾会崩。
                let slot = if self.arc_enabled() {
                    self.arc_rc_slot(func, var)?
                } else {
                    self.entry_block_alloca(self.ctx.ptr_type(AddressSpace::default()).into(), var)?
                };
                // ARC：qi_exc_message 每次返回 rc=1 **新串**（OWNED，见 runtime
                // exception_ffi::qi_exc_message → rc_cstr_from_string），所以存进
                // 槽时不 retain（直接转移）；但覆写前必须释放旧值 —— 尝试/捕获 嵌在
                // 循环里时这条槽被反复覆写，不放旧值就是每轮漏一条串（度量：100 轮
                // 50 次捕获漏 49 条，最后一条由出口统一释放）。槽是 entry 块
                // null 初始化，首轮 release(null) 是 no-op。
                if self.arc_enabled() {
                    self.arc_release_old_str_slot(slot)?;
                }
                self.builder
                    .build_store(slot, msg)
                    .map_err(|e| e.to_string())?;
                self.declare_local_slot(var, slot, super::types::QiType::String);
                self.symbol.declare_var(var, super::types::QiType::String);
            }
            for s in &clause.body {
                self.emit_stmt(s, func)?;
                if self.cur_block_terminated() {
                    break;
                }
            }
            self.symbol.exit_scope();
            self.pop_scope_frame();
            if !self.cur_block_terminated() {
                let clear_fn = self.get_exc_runtime("qi_exc_clear")?;
                self.builder
                    .build_call(clear_fn, &[], "")
                    .map_err(|e| e.to_string())?;
            }
        }
        if !self.cur_block_terminated() {
            self.builder
                .build_unconditional_branch(cont_bb)
                .map_err(|e| e.to_string())?;
        }

        // ── 最终（有则生成），后续语句继续在 cont 块 ────────────────
        self.builder.position_at_end(cont_bb);
        if let Some(fin) = &t.finally_body {
            self.emit_block(fin, func)?;
        }
        Ok(())
    }
}
