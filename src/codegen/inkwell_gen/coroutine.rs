//! 协程 —— 真协程变换（Plan A：LLVM 21 `llvm.coro.*` stackless 状态机）。
//! Round 1：标量协程 + 最小 executor；Round 2：ARC 跨挂起点（RC 局部/参数/返回值）。
//!
//! ## 门控
//! `QI_CORO=1` 时启用。**不设时默认路径逐字节不变**（走 异步.rs 的 eager future
//! 老路，所有存量测试/示例零影响）。编译器在 `后端::new` 读一次 env 存 `后端.协程`。
//!
//! ## 变换范围
//! `QI_CORO=1` 下，「返回类型是 `未来<T>` **且**函数体内含 `等待`」的用户函数走 coro
//! 变换；不含 `等待` 的返回 `未来<T>` 函数保持 eager（语义等价、省事）。合成函数
//! （询问家族）本轮不动。判定见 `收集协程函数` / `含等待`。
//!
//! ## 变换形状（switched-resume ABI）
//! 用户函数
//! ```text
//! 函数 甲() : 未来<整数> { 打印行("A1"); 等待 让出(); 打印行("A2"); 返回 42; }
//! ```
//! 编译成一个带 `presplitcoroutine` 属性的 ramp 函数（LLVM CoroSplit 会自动把它
//! 拆成 `甲` / `甲.resume` / `甲.destroy` 三份，并把跨挂起的标量 alloca 搬进 frame）：
//! ```text
//! entry:
//!   %promise = alloca i64                       ; 存返回值（标量位模式）
//!   %id  = llvm.coro.id(8, %promise, null, null)
//!   %sz  = llvm.coro.size.i64()
//!   %mem = malloc(%sz)                          ; frame 堆分配（不做 elision）
//!   %hdl = llvm.coro.begin(%id, %mem)
//!   … 打印行("A1") …
//!   ; 等待 让出():
//!   call qi_coro_yield_ready()                  ; 告知 executor：下次立即就绪
//!   %s = llvm.coro.save(null)
//!   %c = llvm.coro.suspend(%s, false)
//!   switch %c, susp [0->resume1, 1->cleanup]    ; 挂起点：控制权回 executor
//! resume1:
//!   … 打印行("A2") …
//!   ; 返回 42:
//!   store i64 42, %promise
//!   %fs = llvm.coro.save(null)
//!   %fc = llvm.coro.suspend(%fs, true)          ; final suspend → done()=true
//!   switch %fc, susp [0->unreachable, 1->cleanup]
//! cleanup:
//!   %m = llvm.coro.free(%id, %hdl); free(%m); br susp
//! susp:
//!   llvm.coro.end(%hdl, false, none); ret ptr %hdl   ; 初始挂起返回**裸 handle**
//! ```
//! ramp 返回**裸 coroutine handle**；`qi_coro_spawn(handle)` 在**调用点**把它包成
//! coro future（`QiCoro*`，见 qi-runtime/async_runtime/coro.rs）——不在 `susp` 块里
//! 包，因为 CoroSplit 会把 `susp` 克隆进 resume/destroy，在那里包会重复 spawn。
//!
//! ## frame 布局
//! 完全交给 LLVM CoroSplit：入口块 alloca（含 %promise、跨挂起的局部槽）自动
//! 搬进堆 frame。整数/浮点直接跨挂起；返回值经 %promise（i64 位模式）交回。
//!
//! ## R2：ARC 跨挂起点（RC 局部/参数/返回值）
//! RC 释放从普通函数的 per-exit `弧释放局部` 模型改挂到 **coroutine cleanup 路径**
//! （见 填协程cleanup）：cleanup 块是 destroy 克隆的唯一路径 —— 正常完成（final
//! suspend 后 executor destroy）与提前 destroy（`取消未来`，停在中途挂起点）都走它，
//! frame 内每个 RC 槽在 coro.free 之前恰好释放一次。三条纪律：
//! 1. **槽**：RC 参数落地 retain +1、RC 局部按既有声明/赋值纪律持 +1；每个 RC 槽的
//!    alloca 后紧跟 `store null`（destroy 早于声明执行时 cleanup 读 null 安全跳过）；
//!    cleanup 逐槽 load + release（null 安全）。cleanup 引用槽也迫使 CoroSplit 把
//!    它们搬进 frame。
//! 2. **返回值**：`返回 rc值` 与普通返回同纪律（BORROWED retain / OWNED 转移），
//!    promise 持 +1；executor 在 destroy **之前**把 promise 读进 coro future 值槽，
//!    `等待` 时 take（+1 移交调用方，二次 take 得 null，杜绝双释放）。
//! 3. **等待 RC payload**：qi_future_await_ptr/string 按 magic 分发到
//!    qi_coro_take_ptr（take 语义）；`等待 未来<结构体>` 的延迟解码分支
//!    （qi_rc_is_string）对协程结构体指针天然走直通路，不受影响。
//!
//! ## executor 协议（与 qi-runtime/async_runtime/coro.rs 对接）
//! - runtime 无法直接发 `llvm.coro.*` intrinsic，故 codegen emit 四个薄封装
//!   `__qi_coro_resume/done/destroy/promise_i64`，`入口` 序言 `qi_coro_register_ops`
//!   注册其地址。
//! - `等待 让出()`   → `qi_coro_yield_ready()` + 普通挂起（下次立即就绪）。
//! - `等待 异步睡眠(ms)` → `qi_coro_sleep(ms)` + 普通挂起（睡到 now+ms 恢复）。
//! - `执行器运行全部()` → `qi_coro_run_all()`（轮转驱动所有排队 coroutine 到完成）。
//! - 同步上下文 `等待 <coro future>` → 老 `qi_future_await_T` 里按 magic 分发到
//!   `qi_coro_await_i64`（未完成先驱动 executor，再取 %promise 值）。
//!
//! ## 剩余限制（R2 后的能力边界，如实文档化）
//! - **已支持**：标量 + RC 对象（字符串/结构体/数组/闭包/装箱枚举**槽**）跨挂起；
//!   协程返回 字符串/结构体（经 promise +1 take）；提前 destroy 释放 frame 内 RC 槽。
//! - **表达式临时值跨挂起不覆盖**：`等待` 出现在复合表达式中间时（如
//!   `f(拼接串, 等待 让出())`），挂起前算出的 OWNED 临时不在任何槽里 ——
//!   提前 destroy 会漏。写法上把临时先落变量即可。
//! - **取消后勿再 等待 该未来**：`取消未来` 后值槽为 0/null，await 得空值。
//! - **同名遮蔽**：循环内重声明同名 RC 变量产生的旧 alloca 不再被追踪（与
//!   变量表 flat 语义一致），旧槽值可能泄漏（宁泄漏不双释放）。
//! - 协程体内 `尝试/抛出`（setjmp 跨 coroutine frame）未定义；QI_PROF 不注入。
//! - `未来<数组>` 返回值未验证（内部元素类型经 指针 退化为 字符串 语义，与 eager 同）。
//!
//! ## Round 3：goroutine / future 统一到一个 M:N 执行器（QI_CORO=1）
//! - **启动 = 调度协程**：`启动 <协程函数调用>`（返回 未来 且含 等待/挂起）不再丢
//!   tokio 池，而是走调用点的 ramp+`qi_coro_spawn` 排进同一执行器（见 并发.rs
//!   生成协程启动 + `调用是协程`）。非协程表达式的 `启动` 仍走 tokio（真线程）。
//! - **通道可挂起**：QI_CORO=1 下 `通道<T>/发送/接收` 走**协程原生通道**
//!   （coro.rs `qi_coro_chan_*`，单线程执行器内、i64 直传不 box）。协程体内 `<- ch`
//!   编译成「try_recv；空→`qi_coro_yield_ready`+`生成挂起点(false)`；resume 再试」的
//!   **协作式挂起**循环 —— 收空通道让出而非占线程；同步顶层 `<- ch` 则单步驱动执行器
//!   （`qi_coro_step_once`）等发送方产出。RC 值经通道：发送端 retain、接收端 OWNED 接管。
//! - 铁证：示例/高级/协程/通道统一测 —— `启动` 生产者+消费者到同一执行器，
//!   经可挂起通道通信，交错时序 + RC 全 0。
//!
//! ## Round 4：协作式 await（协程内 await 另一协程 + 真 IO 上车）
//! 协程体内 `等待 <future>` 不再走 eager 嵌套驱动，改**协作式轮询**（见 异步.rs
//! 协程等待轮询 + coro.rs `qi_coro_await_poll`）：poll 未就绪 → `qi_coro_yield_ready`
//! +挂起（控制权回执行器）；resume 再 poll；就绪后走既有取值（此刻立即返回、协程
//! future 也不再 re-entrant 驱动）。一个循环同时覆盖两类 future：
//! - **协程内 await 另一协程**：poll 看被等协程 `done`；未完成则让出，执行器驱动
//!   被等协程（甚至多层嵌套 主→子→孙）到完成再唤醒。R3 的 re-entrant 崩溃消除。
//!   铁证：示例/高级/协程/嵌套等待测（两层嵌套返回 17，RC 0）。
//! - **真 IO 上车**：poll 看 eager `Future` 的 state（`异步询问`/`异步对话` 的 HTTP
//!   pending future）；在飞则让出 → 同执行器上别的协程照跑 → future 完成（后台线程）
//!   后原协程被唤醒取结构化结果。铁证：示例/高级/协程/真IO上车测（问询员 await 真 API
//!   期间，计算员 tick 0-5 跑完，IO 回来问询员拿到「北京(明朝)」，RC 0）。
//!
//! ## Round 5：通道 park-wake（真挂起唤醒 + 背压 + 死锁检测）
//! 通道从 R3/R4 的「协作式 spin-yield」升级为**真 park-wake**：
//! - **含挂起点判定扩展**：`含等待` 现也认 `<- ch` / `ch <- v`（通道收发是挂起点）——
//!   含通道操作的函数即协程化，否则 `启动` 误走 tokio 池与协程原生通道冲突（本轮根因）。
//! - **park-wake**（coro.rs）：收空通道 → 协程摘出就绪队列、挂进 `recv_waiters`（`park_recv`）；
//!   发满有界通道 → 连同值挂进 `send_waiters`（`park_send`）。对端 try_send/try_recv 成功时
//!   `wake` 一个等待者移回 PENDING。免 R3/R4 的空转轮询。
//! - **延迟 park**（本轮关键修复，R5 第一版回退的根因）：顶层 `启动` 跑 ramp 时 CURRENT=null，
//!   协程首次 park 还没 QiCoro 对象 → park_recv/send 记 `PARK_INTENT`，`qi_coro_spawn` 建出
//!   对象后据此挂到通道等待者列表（而非 PENDING）。
//! - **背压**：有界通道满 → 发送方 park，接收方腾空位时补值+唤醒（真流控）。
//! - **死锁检测**：`执行器运行全部` 结束时 `PARKED_COUNT>0`（协程挂通道无人唤醒）→ 告警不 hang。
//! - 铁证：通道背压测（cap2 发送方被节流到消费者节奏）、死锁检测测（报错不 hang）；
//!   另 100 消费者阻塞单通道全唤醒和=4950、3 消费者 cap1 全收到，均 RC 0。吞吐不退（9M 切换/s）。
//!
//! ## 剩余边界（R5 后）
//! - `启动 <非协程表达式>` 仍走 tokio 池，与协程原生通道不互通（跨世界，设计取舍）。
//! - `异步对话`→`未来<字符串>` 的直接 `等待` 取值是既有 await 类型问题（qi_future_await_ptr
//!   不匹配 String 变体，返 null）—— 与协程无关；结构化用 `异步询问::<T>`（已验）。
//! - 死锁时 parked 协程 frame 不主动回收（死锁是程序 bug，告警为主）。

use super::types::{ElemType, QiType};
use super::CodegenBackend;
use crate::parser::ast::{AstNode, FunctionDeclaration, MethodDeclaration, Program};
use inkwell::attributes::AttributeLoc;
use inkwell::basic_block::BasicBlock;
use inkwell::context::AsContextRef;
use inkwell::llvm_sys::core::{
    LLVMAddFunction, LLVMBuildCall2, LLVMConstNull, LLVMFunctionType, LLVMGetIntrinsicDeclaration,
    LLVMGetNamedFunction, LLVMGetReturnType, LLVMIntrinsicGetType, LLVMLookupIntrinsicID,
    LLVMTokenTypeInContext, LLVMVoidTypeInContext,
};
use inkwell::llvm_sys::prelude::{LLVMTypeRef, LLVMValueRef};
use inkwell::types::AsTypeRef;
use inkwell::values::{AsValueRef, BasicValueEnum, IntValue, PointerValue};
use inkwell::AddressSpace;
use std::ffi::CString;

/// 一个正在生成的 coroutine 的上下文（frame handle / promise / 公共块）。
/// 仅在 `生成协程函数体` 期间为 `Some`；`等待 让出/睡眠` 与 `返回` 据此发挂起点。
pub(super) struct CoroContext<'ctx> {
    /// `llvm.coro.id` 返回的 token（裸 ref；供 coro.free）。
    id_token: LLVMValueRef,
    /// `llvm.coro.begin` 返回的 frame handle（裸 ref；ptr）。
    hdl: LLVMValueRef,
    /// promise alloca（i64；存标量返回值位模式）。
    promise: PointerValue<'ctx>,
    /// 公共 cleanup 块（coro.free + free + br suspend）。
    cleanup_bb: BasicBlock<'ctx>,
    /// 公共 suspend 块（coro.end + ret 裸 handle）。
    suspend_bb: BasicBlock<'ctx>,
    /// 公共 final suspend 块（LLVM 协程要求全函数至多一个 final suspend，所有 `返回` 跳此块）。
    final_bb: BasicBlock<'ctx>,
    /// 挂起点计数（生成唯一 resume 块名）。
    count: u32,
    /// 当前协程体内活跃的 `尝试` 块对应的 `catch_bb` 栈（外层→内层）。
    /// 挂起前全部弹出线程异常栈，恢复后在新的活栈帧上逐层重装 setjmp，避免 longjmp 跳回死帧。
    pub(super) try_catch_stack: Vec<BasicBlock<'ctx>>,
}

impl<'ctx> CodegenBackend<'ctx> {
    // ───────────────────────── 协程函数集合收集 ─────────────────────────

    /// 扫描全部顶层用户函数，把「返回 `未来<T>` 且含 `等待`」的填进 `协程函数集`
    /// （mangled 名）。QI_CORO 关时直接返回（集合恒空）。须在 登记函数 之后、
    /// 生成任何函数体之前调（调用点据此包装 spawn）。
    pub(super) fn collect_coro_fns(&mut self, programs: &[Program]) {
        if !self.coro_enabled() {
            return;
        }
        for p in programs {
            self.set_current_pkg(p.package_name.clone());
            self.set_current_file(p.source_path.clone());
            for stmt in &p.statements {
                if let AstNode::FnDecl(f) = stmt {
                    if self.fn_should_coroutinize(f) {
                        let arity = f.parameters.len();
                        let mangled = if self.uses_file_scoped_symbol(&f.name, arity) {
                            self.private_symbol_name(&f.name, arity)
                        } else {
                            super::pkg_symbol_name(p.package_name.as_deref(), &f.name, arity)
                        };
                        self.coro_fns.insert(mangled);
                    }
                }
            }
            for m in super::method::collect_methods(p, &self.symbol) {
                if let Ok((recv_idx, recv_pkg, recv_name)) = self.resolve_method_receiver(&m) {
                    let is_future = self
                        .symbol
                        .method
                        .get(&(recv_idx, m.method_name.clone(), m.parameters.len()))
                        .map(|s| s.ret.future_inner().is_some())
                        .unwrap_or(false);
                    if is_future && stmts_contain_await(&m.body) {
                        let sym = super::method::method_symbol(
                            recv_pkg.as_deref(),
                            &recv_name,
                            &m.method_name,
                            m.parameters.len(),
                        );
                        self.coro_fns.insert(sym);
                    }
                }
            }
        }
    }

    /// 判定一个函数是否应走 coro 变换：返回 `未来<T>`（据已登记签名）且体含 `等待`。
    fn fn_should_coroutinize(&self, f: &FunctionDeclaration) -> bool {
        if !f.type_params.is_empty() {
            return false; // 泛型模板不直接协程化（按实例化处理，Round 1 不涉及）
        }
        let arity = f.parameters.len();
        let is_future = self
            .symbol
            .resolve_overload(&f.name, arity)
            .map(|s| s.ret.future_inner().is_some())
            .unwrap_or(false);
        is_future && stmts_contain_await(&f.body)
    }

    /// R3：判定一个「函数调用表达式」是否调用协程函数（供 `启动` 决定入执行器还是 tokio）。
    /// 按当前包 + 元数 mangling 查 协程函数集（同一文件的调用命中；跨模块限定留 R4）。
    pub(super) fn call_is_coro(&self, call: &crate::parser::ast::FunctionCallExpression) -> bool {
        if !self.coro_enabled() || call.module_qualifier.is_some() {
            return false;
        }
        let mangled = super::pkg_symbol_name(
            self.current_pkg.as_deref(),
            &call.callee,
            call.arguments.len(),
        );
        self.coro_fns.contains(&mangled)
    }

    /// 判定一个方法调用表达式是否调用协程方法（供 `启动 x.异步方法()` 走 M:N 执行器）。
    pub(super) fn method_call_is_coro(
        &self,
        mc: &crate::parser::ast::MethodCallExpression,
    ) -> bool {
        if !self.coro_enabled() {
            return false;
        }
        let recv_type = super::type_check::infer_expr_type(&mc.object, &self.symbol);
        let Some(idx) = recv_type.struct_index() else {
            return false;
        };
        let Some((struct_name, struct_pkg)) = self
            .symbol
            .struct_info(idx)
            .map(|s| (s.name.clone(), s.pkg.clone()))
        else {
            return false;
        };
        let sym = super::method::method_symbol(
            struct_pkg.as_deref(),
            &struct_name,
            &mc.method_name,
            mc.arguments.len(),
        );
        self.coro_fns.contains(&sym)
    }

    /// 调用点判定：`f`（LLVM 函数）是否 coroutine（其返回 handle 需包成 coro future）。
    pub(super) fn is_coro_fn(&self, f: inkwell::values::FunctionValue<'ctx>) -> bool {
        if !self.coro_enabled() {
            return false;
        }
        f.get_name()
            .to_str()
            .map(|n| self.coro_fns.contains(n))
            .unwrap_or(false)
    }

    // ───────────────────────── 协程函数体生成 ─────────────────────────

    /// 生成一个 coroutine ramp 函数体（switched-resume）。仅 QI_CORO=1 且
    /// `是协程函数` 时由 `生成函数体` 分派进来。
    pub(super) fn emit_coro_fn_body(&mut self, f: &FunctionDeclaration) -> Result<(), String> {
        let arity = f.parameters.len();
        let mangled = if self.uses_file_scoped_symbol(&f.name, arity) {
            self.private_symbol_name(&f.name, arity)
        } else {
            super::pkg_symbol_name(self.current_pkg.as_deref(), &f.name, arity)
        };
        let func = self
            .module
            .get_function(&mangled)
            .ok_or_else(|| format!("协程函数原型缺失: {}", f.name))?;
        let sig = self
            .symbol
            .resolve_overload(&f.name, arity)
            .cloned()
            .ok_or_else(|| format!("协程函数签名缺失: {}", f.name))?;

        self.var_table.clear();
        self.scope_shadow_stack.clear();
        self.arc_hidden_rc_slots.clear();
        self.symbol.enter_scope();
        self.current_ret_type = sig.ret;
        self.try_depth = 0;
        self.fn_used_try = false;

        // presplitcoroutine 属性 —— 触发默认 PM 管线的 CoroEarly/CoroSplit/CoroCleanup。
        let kind = inkwell::attributes::Attribute::get_named_enum_kind_id("presplitcoroutine");
        let attr = self.ctx.create_enum_attribute(kind, 0);
        func.add_attribute(AttributeLoc::Function, attr);

        let entry = self.ctx.append_basic_block(func, "entry");
        self.builder.position_at_end(entry);

        // 调试信息：协程也是用户写的函数，跟普通函数同待遇。必须**先于** coro
        // 序言设位置 —— 序言里的 llvm.coro.id/size/begin 是 call 指令，
        // 有 DISubprogram 的函数里裸 call 会被 verifier 挑刺。
        //
        // CoroSplit 之后这个函数会被拆成 ramp/.resume/.destroy 三个 LLVM 函数，
        // 克隆体各自继承（LLVM 自己复制）DISubprogram 和每条指令的 !dbg，
        // 所以 `等待` 之后那些行的断点最终落在 .resume 里 —— 照样命中，
        // backtrace 里的函数名也还是这个中文名。
        self.dbg_enter_fn(func, &f.name, &mangled, f.span, &sig.params, sig.ret);

        // promise alloca（i64）—— 存标量返回值位模式；先清零（无显式返回时默认 0）。
        let i64t = self.ctx.i64_type();
        let promise = self
            .builder
            .build_alloca(i64t, "coro.promise")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_store(promise, i64t.const_zero())
            .map_err(|e| e.to_string())?;

        // coro 序言：id / size / malloc / begin
        let (hdl, id_token) = unsafe { self.coro_prologue(promise)? };

        // 公共块：cleanup + suspend + final（先建，供各挂起点/返回分支）。
        let cleanup_bb = self.ctx.append_basic_block(func, "coro.cleanup");
        let suspend_bb = self.ctx.append_basic_block(func, "coro.susp");
        let final_bb = self.ctx.append_basic_block(func, "coro.final");

        // 填 suspend 块：coro.end + ret 裸 handle。
        self.builder.position_at_end(suspend_bb);
        unsafe { self.coro_end(hdl)? };
        let hdl_ptr = unsafe { PointerValue::new(hdl) };
        self.builder
            .build_return(Some(&hdl_ptr))
            .map_err(|e| e.to_string())?;

        // cleanup 块**延后填充**（体生成完才知道全部 RC 槽）——见 填协程cleanup。
        // 它是正常完成（final suspend 后 destroy）与提前 destroy 共用的唯一销毁路径。

        self.coro_curr = Some(CoroContext {
            id_token,
            hdl,
            promise,
            cleanup_bb,
            suspend_bb,
            final_bb,
            count: 0,
            try_catch_stack: Vec::new(),
        });

        // 回到 entry：形参落地 + 生成体（挂起点/返回由 生成语句 分派回本模块）。
        self.builder.position_at_end(entry);
        for (i, p) in f.parameters.iter().enumerate() {
            let t = sig.params.get(i).copied().unwrap_or(QiType::Int);
            let llvmt = self
                .llvm_basic_type(t)
                .ok_or_else(|| format!("协程参数 {} 类型无效", p.name))?;
            let ptr = self
                .builder
                .build_alloca(llvmt, &p.name)
                .map_err(|e| e.to_string())?;
            let arg = func
                .get_nth_param(i as u32)
                .ok_or_else(|| format!("协程缺少第 {} 个形参", i))?;
            self.builder
                .build_store(ptr, arg)
                .map_err(|e| e.to_string())?;
            // R2：RC 参数与普通函数同纪律 —— 落地进槽 retain 一次；
            // 与 cleanup 路径「释放所有 RC 槽」平衡（正常完成与提前 destroy 共用）。
            self.arc_retain_any(arg, t);
            // 调试信息：形参序号 1-based，与普通函数同款。CoroSplit 会把跨挂起
            // 存活的槽搬进 coro frame，dbg.declare 跟着走，`frame variable` 仍读得到。
            self.dbg_local_var(&p.name, t, ptr, p.span, Some(i as u32 + 1));
            if super::char_display::is_char_annotation(p.type_annotation.as_ref()) {
                self.mark_char_slot(ptr);
            }
            self.var_table.insert(p.name.clone(), (ptr, t));
            self.symbol.declare_var(&p.name, t);
        }

        for stmt in &f.body {
            self.emit_stmt(stmt, func)?;
            if self.cur_block_terminated() {
                break;
            }
        }

        // 体落底无显式返回：补默认协程返回（跳到公共 final suspend）。
        if !self.cur_block_terminated() {
            self.emit_coro_return(None)?;
        }

        // 填全函数唯一的 final suspend 块（各 `返回` 在跳来前已写 promise 并弹完 try 帧）。
        self.try_depth = 0;
        self.builder.position_at_end(final_bb);
        self.emit_suspend_point(true)?;

        // R2：体生成完毕，RC 槽全部已知 —— 现在填 cleanup 块（释放所有 RC 槽 +
        // coro.free）并给每个 RC 槽在 alloca 后补 null 初始化。
        self.fill_coro_cleanup(cleanup_bb, suspend_bb, id_token, hdl)?;

        if self.fn_used_try {
            self.protect_setjmp_locals(func);
        }

        self.coro_curr = None;
        self.symbol.exit_scope();
        // 与普通函数体一样收尾：清作用域 + 清 builder 位置，别漏给下一个函数。
        self.dbg_leave_fn();
        Ok(())
    }

    /// 生成一个协程方法体（结构体方法返回 `未来<T>` 且含挂起点）。
    /// 与 `生成协程函数体` 对称：param 0 为接收者 `m.receiver_name`，用户形参从 1 起。
    pub(super) fn emit_coro_method_body(&mut self, m: &MethodDeclaration) -> Result<(), String> {
        let (recv_idx, recv_pkg, recv_name) = self.resolve_method_receiver(m)?;
        let sym = super::method::method_symbol(
            recv_pkg.as_deref(),
            &recv_name,
            &m.method_name,
            m.parameters.len(),
        );
        let func = self
            .module
            .get_function(&sym)
            .ok_or_else(|| format!("协程方法原型缺失: {}", sym))?;
        let sig = self
            .symbol
            .method
            .get(&(recv_idx, m.method_name.clone(), m.parameters.len()))
            .cloned()
            .ok_or_else(|| format!("协程方法签名缺失: {}", m.method_name))?;

        let recv_type = QiType::Struct(recv_idx);

        self.var_table.clear();
        self.scope_shadow_stack.clear();
        self.arc_hidden_rc_slots.clear();
        self.symbol.enter_scope();
        self.current_ret_type = sig.ret;
        self.try_depth = 0;
        self.fn_used_try = false;

        let kind = inkwell::attributes::Attribute::get_named_enum_kind_id("presplitcoroutine");
        let attr = self.ctx.create_enum_attribute(kind, 0);
        func.add_attribute(AttributeLoc::Function, attr);

        let entry = self.ctx.append_basic_block(func, "entry");
        self.builder.position_at_end(entry);

        let display_name = format!("{}.{}", m.receiver_type, m.method_name);
        let mut debug_param = vec![recv_type];
        debug_param.extend_from_slice(&sig.params);
        self.dbg_enter_fn(func, &display_name, &sym, m.span, &debug_param, sig.ret);

        let i64t = self.ctx.i64_type();
        let promise = self
            .builder
            .build_alloca(i64t, "coro.promise")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_store(promise, i64t.const_zero())
            .map_err(|e| e.to_string())?;

        let (hdl, id_token) = unsafe { self.coro_prologue(promise)? };

        let cleanup_bb = self.ctx.append_basic_block(func, "coro.cleanup");
        let suspend_bb = self.ctx.append_basic_block(func, "coro.susp");
        let final_bb = self.ctx.append_basic_block(func, "coro.final");

        self.builder.position_at_end(suspend_bb);
        unsafe { self.coro_end(hdl)? };
        let hdl_ptr = unsafe { PointerValue::new(hdl) };
        self.builder
            .build_return(Some(&hdl_ptr))
            .map_err(|e| e.to_string())?;

        self.coro_curr = Some(CoroContext {
            id_token,
            hdl,
            promise,
            cleanup_bb,
            suspend_bb,
            final_bb,
            count: 0,
            try_catch_stack: Vec::new(),
        });

        self.builder.position_at_end(entry);
        let ptrt = self.ctx.ptr_type(AddressSpace::default());
        let recv_ptr = self
            .builder
            .build_alloca(ptrt, &m.receiver_name)
            .map_err(|e| e.to_string())?;
        let recv_arg = func
            .get_nth_param(0)
            .ok_or_else(|| "协程方法缺少接收者参数".to_string())?;
        self.builder
            .build_store(recv_ptr, recv_arg)
            .map_err(|e| e.to_string())?;
        self.arc_retain_any(recv_arg, recv_type);
        self.dbg_local_var(&m.receiver_name, recv_type, recv_ptr, m.span, Some(1));
        self.var_table
            .insert(m.receiver_name.clone(), (recv_ptr, recv_type));
        self.symbol.declare_var(&m.receiver_name, recv_type);

        for (i, p) in m.parameters.iter().enumerate() {
            let t = sig.params.get(i).copied().unwrap_or(QiType::Int);
            let llvmt = self
                .llvm_basic_type(t)
                .ok_or_else(|| format!("协程方法参数 {} 类型无效", p.name))?;
            let ptr = self
                .builder
                .build_alloca(llvmt, &p.name)
                .map_err(|e| e.to_string())?;
            let arg = func
                .get_nth_param((i + 1) as u32)
                .ok_or_else(|| format!("协程方法缺少第 {} 个形参", i))?;
            self.builder
                .build_store(ptr, arg)
                .map_err(|e| e.to_string())?;
            self.arc_retain_any(arg, t);
            self.dbg_local_var(&p.name, t, ptr, p.span, Some(i as u32 + 2));
            if super::char_display::is_char_annotation(p.type_annotation.as_ref()) {
                self.mark_char_slot(ptr);
            }
            self.var_table.insert(p.name.clone(), (ptr, t));
            self.symbol.declare_var(&p.name, t);
        }

        for stmt in &m.body {
            self.emit_stmt(stmt, func)?;
            if self.cur_block_terminated() {
                break;
            }
        }

        if !self.cur_block_terminated() {
            self.emit_coro_return(None)?;
        }

        self.try_depth = 0;
        self.builder.position_at_end(final_bb);
        self.emit_suspend_point(true)?;

        self.fill_coro_cleanup(cleanup_bb, suspend_bb, id_token, hdl)?;

        if self.fn_used_try {
            self.protect_setjmp_locals(func);
        }

        self.coro_curr = None;
        self.symbol.exit_scope();
        self.dbg_leave_fn();
        Ok(())
    }

    /// R2 核心：填 coroutine 的公共 cleanup 块 + RC 槽 null 初始化。
    ///
    /// cleanup 是 destroy 克隆的唯一路径：**正常完成**（final suspend 后 executor
    /// destroy）与**提前 destroy**（`取消未来`，停在中途挂起点）都走它 —— RC 释放
    /// 挂在这里恰好各执行一次，替代普通函数的 per-exit `弧释放局部` 模型。
    ///
    /// 形状：
    /// ```text
    /// coro.cleanup:
    ///   %v = load ptr, %rc槽_i      ; 逐个 RC 槽（frame 内）
    ///   call release(%v)            ; null 安全（qi_string_free 判 header /
    ///                               ;  qi.release.sN 带 is_null 检查）
    ///   …
    ///   %mem = llvm.coro.free(%id, %hdl)
    ///   call free(%mem)
    ///   br coro.susp
    /// ```
    /// null 初始化：每个 RC 槽的 alloca 之后立刻插 `store null` —— 提前 destroy
    /// 发生在声明语句执行之前时，cleanup 读到 null 安全跳过（不释放垃圾指针）。
    /// null store 紧跟 alloca，先于任何真实 store，不覆盖已赋的值。
    /// cleanup 引用这些槽也迫使 CoroSplit 把它们搬进 frame（跨挂起存活）。
    fn fill_coro_cleanup(
        &mut self,
        cleanup_bb: BasicBlock<'ctx>,
        suspend_bb: BasicBlock<'ctx>,
        id_token: LLVMValueRef,
        hdl: LLVMValueRef,
    ) -> Result<(), String> {
        let saved = self.builder.get_insert_block();
        let ptrt = self.ctx.ptr_type(AddressSpace::default());

        // RC 槽收集（同 弧释放局部 的过滤：RC 类型且非弱局部）。QI_ARC=0 时不收集
        // （与普通函数「关 ARC 不释放」一致）。弧隐藏引用计数槽：内层块遮蔽变量
        // 出块后移出 变量表 的槽，cleanup 一并释放（不再「宁泄漏」）。
        let slots: Vec<(PointerValue<'ctx>, QiType)> = if self.arc_enabled() {
            self.rc_local_slots() // 与函数出口共用，顺序确定（见 所有权.rs）
        } else {
            Vec::new()
        };

        // 每个 RC 槽：alloca 后紧跟 store null（见函数注释）。
        for (p, _) in &slots {
            if let Some(inst) = p.as_instruction() {
                match inst.get_next_instruction() {
                    Some(next) => self.builder.position_before(&next),
                    None => {
                        let bb = inst
                            .get_parent()
                            .ok_or_else(|| "RC 槽 alloca 无所在块".to_string())?;
                        self.builder.position_at_end(bb);
                    }
                }
                self.builder
                    .build_store(*p, ptrt.const_null())
                    .map_err(|e| e.to_string())?;
            }
        }

        // 填 cleanup：释放所有 RC 槽 → coro.free → free → br suspend。
        self.builder.position_at_end(cleanup_bb);
        for (p, t) in slots {
            let v = self
                .builder
                .build_load(ptrt, p, "coro.rc")
                .map_err(|e| e.to_string())?;
            self.arc_release_any(v, t);
        }
        unsafe { self.coro_free(id_token, hdl)? };
        self.builder
            .build_unconditional_branch(suspend_bb)
            .map_err(|e| e.to_string())?;

        if let Some(b) = saved {
            self.builder.position_at_end(b);
        }
        Ok(())
    }

    // ───────────────────────── 挂起点 / 返回 ─────────────────────────

    /// `等待 让出()` / `等待 异步睡眠(ms)` 在协程体内的真挂起点。返回 `Some` 表示
    /// 已处理（是挂起原语）；`None` 表示不是（交回 生成等待 的 eager 路径）。
    pub(super) fn try_coro_suspend(
        &mut self,
        expr: &AstNode,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        let AstNode::CallExpr(call) = expr else {
            return Ok(None);
        };
        if call.module_qualifier.is_some() {
            return Ok(None);
        }
        match call.callee.as_str() {
            "让出" | "yield" => {
                self.emit_coro_intrinsic("qi_coro_yield_ready", &[])?;
                self.emit_suspend_point(false)?;
                // 等待 让出() 无有意义返回值 —— 占位空值（调用处一般作表达式语句丢弃）。
                Ok(Some((self.ctx.i64_type().const_zero().into(), QiType::Int)))
            }
            "异步睡眠" | "睡眠" | "sleep" => {
                let ms = if call.arguments.is_empty() {
                    self.ctx.i64_type().const_zero().into()
                } else {
                    let (v, _t) = self
                        .emit_expr(&call.arguments[0])?
                        .ok_or_else(|| "异步睡眠 实参无值".to_string())?;
                    v
                };
                self.emit_coro_intrinsic("qi_coro_sleep", &[ms])?;
                self.emit_suspend_point(false)?;
                Ok(Some((self.ctx.i64_type().const_zero().into(), QiType::Int)))
            }
            _ => Ok(None),
        }
    }

    /// 协程体内的 `返回 [expr]`：把值编码进 promise，再发 final suspend。
    /// 由 语句.rs 的 返回语句 分派进来（当 `协程当前.is_some()`）。
    ///
    /// R2 RC 返回值：与普通 返回 同纪律 —— promise 持有 +1（BORROWED 先 retain，
    /// OWNED 直接转移）。final suspend 后 executor 把 promise 读进 coro future 的
    /// 值槽；cleanup 释放的是各 RC **槽**（局部/参数），promise 的 +1 不受影响，
    /// 随 `等待` 的 take 语义移交调用方。
    pub(super) fn emit_coro_return(&mut self, expr: Option<&AstNode>) -> Result<(), String> {
        if let Some(e) = expr {
            let internal = self
                .current_ret_type
                .future_inner()
                .unwrap_or(ElemType::Int);
            let expected = internal.scalar();
            let (v, vt) = self
                .emit_with_expected(e, Some(expected))?
                .ok_or_else(|| "协程返回表达式无值".to_string())?;
            // RC 值 → promise 收 +1（镜像 语句.rs 普通返回的 该retain 判定）
            let should_retain = if expected == QiType::String {
                vt == QiType::String && !self.expr_owns_str(e)
            } else {
                super::ownership::is_rc_type(expected) && !self.expr_owns_rc(e, expected)
            };
            if self.arc_enabled() && should_retain && v.is_pointer_value() {
                self.arc_retain_any(v, expected);
            }
            let i64v = self.encode_scalar_i64(v, vt)?;
            let promise = self.coro_curr.as_ref().unwrap().promise;
            self.builder
                .build_store(promise, i64v)
                .map_err(|e| e.to_string())?;
        }
        // 离开当前所有 enclosing `尝试` 帧，再跳往全函数唯一的 final suspend 块。
        self.pop_try_frames()?;
        let final_bb = self.coro_curr.as_ref().unwrap().final_bb;
        self.builder
            .build_unconditional_branch(final_bb)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 发一个挂起点：coro.save + coro.suspend + switch。
    /// `is_final=false`：普通挂起，`0→resume（续接体）, 1→cleanup, default→suspend`。
    /// `is_final=true` ：final suspend，`0→unreachable, 1→cleanup, default→suspend`。
    /// R3：通道协作式挂起（生成通道接收）也复用此挂起点，故 pub(super)。
    pub(super) fn emit_suspend_point(&mut self, is_final: bool) -> Result<(), String> {
        let (cleanup_bb, suspend_bb) = {
            let c = self
                .coro_curr
                .as_ref()
                .ok_or_else(|| "挂起点：不在协程体内".to_string())?;
            (c.cleanup_bb, c.suspend_bb)
        };
        let seq_idx = {
            let c = self.coro_curr.as_mut().unwrap();
            c.count += 1;
            c.count
        };
        let func = self
            .builder
            .get_insert_block()
            .and_then(|b| b.get_parent())
            .ok_or_else(|| "挂起点：无当前函数".to_string())?;

        // 挂起（或 final suspend 提前返回）前先弹出当前协程压在线程异常栈上的所有 try 帧，
        // 避免挂起后在当前线程留悬垂 jmp_buf，也避免被取消时泄漏。
        self.pop_try_frames()?;

        let susp_i8 = unsafe { self.coro_suspend(is_final)? };
        let i8t = self.ctx.i8_type();

        // 0-case 目标块：普通挂起 → 续接体块；final suspend → trap（final 后被 resume 非法）。
        let case0 = self.ctx.append_basic_block(
            func,
            &if is_final {
                format!("coro.final_trap{}", seq_idx)
            } else {
                format!("coro.resume{}", seq_idx)
            },
        );

        self.builder
            .build_switch(
                susp_i8,
                suspend_bb,
                &[
                    (i8t.const_int(0, false), case0),
                    (i8t.const_int(1, false), cleanup_bb),
                ],
            )
            .map_err(|e| e.to_string())?;

        // 定位到 0-case 块续接：普通挂起是续接体；final 则填 unreachable（体已尽）。
        self.builder.position_at_end(case0);
        if is_final {
            self.builder
                .build_unreachable()
                .map_err(|e| e.to_string())?;
        } else {
            // 恢复后已在新的活栈帧（甚至另一条 worker 线程）上运行：
            // 从外到内逐层重装 setjmp 帧，使恢复后抛出的异常跳回正确的活栈帧 catch 块。
            let catches = self
                .coro_curr
                .as_ref()
                .map(|c| c.try_catch_stack.clone())
                .unwrap_or_default();
            for (idx, catch_bb) in catches.into_iter().enumerate() {
                let next_bb = self
                    .ctx
                    .append_basic_block(func, &format!("coro.rearm{}_{}", seq_idx, idx));
                self.emit_setjmp_branch(next_bb, catch_bb)?;
                self.builder.position_at_end(next_bb);
            }
        }
        Ok(())
    }

    // ───────────────────────── 运行时封装 / 注册 ─────────────────────────

    /// emit 四个 coro intrinsic 薄封装（供 runtime executor 注册后回调）。幂等。
    /// `__qi_coro_resume/done/destroy` 与 `__qi_coro_promise_i64`。
    pub(super) fn emit_coro_runtime(&mut self) -> Result<(), String> {
        if self.module.get_function("__qi_coro_resume").is_some() {
            return Ok(());
        }
        let voidt = self.ctx.void_type();
        let i1t = self.ctx.bool_type();
        let i32t = self.ctx.i32_type();
        let i64t = self.ctx.i64_type();
        let ptrt = self.ctx.ptr_type(AddressSpace::default());

        // 非 token intrinsic：直接 inkwell 声明。
        let resume_i =
            self.get_or_declare_coro_fn("llvm.coro.resume", voidt.fn_type(&[ptrt.into()], false));
        let done_i =
            self.get_or_declare_coro_fn("llvm.coro.done", i1t.fn_type(&[ptrt.into()], false));
        let destroy_i =
            self.get_or_declare_coro_fn("llvm.coro.destroy", voidt.fn_type(&[ptrt.into()], false));
        let promise_i = self.get_or_declare_coro_fn(
            "llvm.coro.promise",
            ptrt.fn_type(&[ptrt.into(), i32t.into(), i1t.into()], false),
        );

        let saved = self.builder.get_insert_block();

        // __qi_coro_resume(ptr) { call llvm.coro.resume(ptr); ret }
        {
            let w = self.module.add_function(
                "__qi_coro_resume",
                voidt.fn_type(&[ptrt.into()], false),
                None,
            );
            let bb = self.ctx.append_basic_block(w, "e");
            self.builder.position_at_end(bb);
            let h = w.get_nth_param(0).unwrap();
            self.builder
                .build_call(resume_i, &[h.into()], "")
                .map_err(|e| e.to_string())?;
            self.builder.build_return(None).map_err(|e| e.to_string())?;
        }
        // __qi_coro_done(ptr) -> i1
        {
            let w = self.module.add_function(
                "__qi_coro_done",
                i1t.fn_type(&[ptrt.into()], false),
                None,
            );
            let bb = self.ctx.append_basic_block(w, "e");
            self.builder.position_at_end(bb);
            let h = w.get_nth_param(0).unwrap();
            let d = self
                .builder
                .build_call(done_i, &[h.into()], "d")
                .map_err(|e| e.to_string())?
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| "coro.done 无返回".to_string())?;
            self.builder
                .build_return(Some(&d))
                .map_err(|e| e.to_string())?;
        }
        // __qi_coro_destroy(ptr)
        {
            let w = self.module.add_function(
                "__qi_coro_destroy",
                voidt.fn_type(&[ptrt.into()], false),
                None,
            );
            let bb = self.ctx.append_basic_block(w, "e");
            self.builder.position_at_end(bb);
            let h = w.get_nth_param(0).unwrap();
            self.builder
                .build_call(destroy_i, &[h.into()], "")
                .map_err(|e| e.to_string())?;
            self.builder.build_return(None).map_err(|e| e.to_string())?;
        }
        // __qi_coro_promise_i64(ptr) -> i64 { p=coro.promise(h,8,false); load i64,p }
        {
            let w = self.module.add_function(
                "__qi_coro_promise_i64",
                i64t.fn_type(&[ptrt.into()], false),
                None,
            );
            let bb = self.ctx.append_basic_block(w, "e");
            self.builder.position_at_end(bb);
            let h = w.get_nth_param(0).unwrap();
            let p = self
                .builder
                .build_call(
                    promise_i,
                    &[
                        h.into(),
                        i32t.const_int(8, false).into(),
                        i1t.const_zero().into(),
                    ],
                    "p",
                )
                .map_err(|e| e.to_string())?
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| "coro.promise 无返回".to_string())?
                .into_pointer_value();
            let v = self
                .builder
                .build_load(i64t, p, "pv")
                .map_err(|e| e.to_string())?;
            self.builder
                .build_return(Some(&v))
                .map_err(|e| e.to_string())?;
        }

        if let Some(b) = saved {
            self.builder.position_at_end(b);
        }
        Ok(())
    }

    /// 在当前插入点 emit `qi_coro_register_ops(resume, done, destroy, promise)`。
    /// 由 `生成入口` 在 main 序言调（QI_CORO 且有协程函数时）。前置 `生成协程运行时`。
    pub(super) fn register_coro_ops(&mut self) -> Result<(), String> {
        self.emit_coro_runtime()?;
        let ptrt = self.ctx.ptr_type(AddressSpace::default());
        let reg = self.get_or_declare_coro_fn(
            "qi_coro_register_ops",
            self.ctx
                .void_type()
                .fn_type(&[ptrt.into(), ptrt.into(), ptrt.into(), ptrt.into()], false),
        );
        let fp = |b: &CodegenBackend<'ctx>, name: &str| {
            b.module
                .get_function(name)
                .unwrap()
                .as_global_value()
                .as_pointer_value()
        };
        let r = fp(self, "__qi_coro_resume");
        let d = fp(self, "__qi_coro_done");
        let de = fp(self, "__qi_coro_destroy");
        let p = fp(self, "__qi_coro_promise_i64");
        self.builder
            .build_call(reg, &[r.into(), d.into(), de.into(), p.into()], "")
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Call site, right before a coroutine ramp: `qi_coro_spawn` closes the scope,
    /// so task-local writes made during the ramp stay with the new coroutine.
    pub(super) fn coro_ramp_begin(&mut self) -> Result<(), String> {
        let begin = self.get_or_declare_coro_fn(
            "qi_task_ramp_begin",
            self.ctx.void_type().fn_type(&[], false),
        );
        self.builder
            .build_call(begin, &[], "")
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 调用点：把 coroutine ramp 返回的裸 handle 包成 coro future（`qi_coro_spawn`）。
    pub(super) fn coro_wrap_spawn(
        &mut self,
        hdl: BasicValueEnum<'ctx>,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        let ptrt = self.ctx.ptr_type(AddressSpace::default());
        let spawn =
            self.get_or_declare_coro_fn("qi_coro_spawn", ptrt.fn_type(&[ptrt.into()], false));
        let h = if hdl.is_pointer_value() {
            hdl
        } else {
            self.builder
                .build_int_to_ptr(hdl.into_int_value(), ptrt, "h2p")
                .map_err(|e| e.to_string())?
                .into()
        };
        let r = self
            .builder
            .build_call(spawn, &[h.into()], "coro.fut")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "qi_coro_spawn 无返回".to_string())?;
        Ok(r)
    }

    /// `执行器运行全部()` 等协程内建（无模块限定）。返回 `Some(...)` 表示已处理。
    /// QI_CORO 关时返回 `None`（回退普通函数解析 → 未定义函数）。
    ///
    /// 同 并发.rs 生成同步内建：这些也是无限定裸名，调用点先过
    /// 用户定义了同名函数 —— 用户声明过 `取消协程` / `协程单步` 之类的同名函数就不进来。
    pub(super) fn emit_coro_builtin(
        &mut self,
        callee: &str,
        arguments: &[AstNode],
    ) -> Result<Option<Option<(BasicValueEnum<'ctx>, QiType)>>, String> {
        if !self.coro_enabled() {
            return Ok(None);
        }
        let ptrt = self.ctx.ptr_type(AddressSpace::default());
        match callee {
            "执行器运行全部" | "运行执行器" | "协程运行全部" => {
                let run = self.get_or_declare_coro_fn(
                    "qi_coro_run_all",
                    self.ctx.void_type().fn_type(&[], false),
                );
                self.builder
                    .build_call(run, &[], "")
                    .map_err(|e| e.to_string())?;
                Ok(Some(None)) // void
            }
            // 单步驱动：resume 一个就绪协程一次。返回 1=还有排队协程 / 0=队列已空。
            "执行器单步" | "协程单步" => {
                let step = self.get_or_declare_coro_fn(
                    "qi_coro_step_once",
                    self.ctx.i64_type().fn_type(&[], false),
                );
                let r = self
                    .builder
                    .build_call(step, &[], "coro.step")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "qi_coro_step_once 无返回".to_string())?;
                Ok(Some(Some((r, QiType::Int))))
            }
            // 提前销毁：destroy 未完成的协程（走 cleanup 路径释放 frame 内 RC 槽）。
            // 已完成/已取消的 no-op。取消后勿再 等待 该未来（值槽为 0/null）。
            "取消未来" | "取消协程" => {
                if arguments.is_empty() {
                    return Err("取消未来 需要 1 个实参（协程未来）".to_string());
                }
                let (v, _t) = self
                    .emit_expr(&arguments[0])?
                    .ok_or_else(|| "取消未来 实参无值".to_string())?;
                let p = if v.is_pointer_value() {
                    v
                } else {
                    self.builder
                        .build_int_to_ptr(v.into_int_value(), ptrt, "f2p")
                        .map_err(|e| e.to_string())?
                        .into()
                };
                let cancel = self.get_or_declare_coro_fn(
                    "qi_coro_cancel",
                    self.ctx.void_type().fn_type(&[ptrt.into()], false),
                );
                self.builder
                    .build_call(cancel, &[p.into()], "")
                    .map_err(|e| e.to_string())?;
                Ok(Some(None)) // void
            }
            _ => Ok(None),
        }
    }

    // ───────────────────────── 底层辅助 ─────────────────────────

    /// 标量值 → i64 位模式（float bitcast / bool·小整数 zext / ptr ptrtoint / i64 原样）。
    fn encode_scalar_i64(
        &mut self,
        v: BasicValueEnum<'ctx>,
        _vt: QiType,
    ) -> Result<IntValue<'ctx>, String> {
        let i64t = self.ctx.i64_type();
        if v.is_float_value() {
            return self
                .builder
                .build_bit_cast(v.into_float_value(), i64t, "f2i")
                .map(|x| x.into_int_value())
                .map_err(|e| e.to_string());
        }
        if v.is_pointer_value() {
            return self
                .builder
                .build_ptr_to_int(v.into_pointer_value(), i64t, "p2i")
                .map_err(|e| e.to_string());
        }
        let iv = v.into_int_value();
        if iv.get_type().get_bit_width() < 64 {
            self.builder
                .build_int_z_extend(iv, i64t, "z64")
                .map_err(|e| e.to_string())
        } else {
            Ok(iv)
        }
    }

    /// 幂等取/声明模块级函数原型（inkwell）。
    fn get_or_declare_coro_fn(
        &self,
        name: &str,
        ft: inkwell::types::FunctionType<'ctx>,
    ) -> inkwell::values::FunctionValue<'ctx> {
        match self.module.get_function(name) {
            Some(f) => f,
            None => self.module.add_function(name, ft, None),
        }
    }

    /// 发一个无返回值的 runtime 原语调用（如 qi_coro_yield_ready / qi_coro_sleep(ms)）。
    fn emit_coro_intrinsic(
        &mut self,
        name: &str,
        args: &[BasicValueEnum<'ctx>],
    ) -> Result<(), String> {
        let i64t = self.ctx.i64_type();
        let param_types: Vec<inkwell::types::BasicMetadataTypeEnum> =
            args.iter().map(|_| i64t.into()).collect();
        let f =
            self.get_or_declare_coro_fn(name, self.ctx.void_type().fn_type(&param_types, false));
        let args: Vec<inkwell::values::BasicMetadataValueEnum> = args
            .iter()
            .map(|v| {
                // 睡眠毫秒按 i64 传；若非整数（不应发生）就原样。
                if v.is_int_value() {
                    let iv = v.into_int_value();
                    if iv.get_type().get_bit_width() < 64 {
                        self.builder
                            .build_int_s_extend(iv, i64t, "ms64")
                            .map(|x| x.into())
                            .unwrap_or((*v).into())
                    } else {
                        (*v).into()
                    }
                } else {
                    (*v).into()
                }
            })
            .collect();
        self.builder
            .build_call(f, &args, "")
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    // ── 以下用原始 llvm_sys API 发涉及 `token` 类型的 coro intrinsic ──
    // inkwell 0.8 对 token 类型会 panic（types/enums.rs），故 token 相关调用走裸 LLVM-C。

    /// coro 序言：id / size / malloc / begin。返回 (frame handle ref, id token ref)。
    unsafe fn coro_prologue(
        &mut self,
        promise: PointerValue<'ctx>,
    ) -> Result<(LLVMValueRef, LLVMValueRef), String> {
        let ctxref = self.ctx.as_ctx_ref();
        let token_ty = LLVMTokenTypeInContext(ctxref);
        let i32t = self.ctx.i32_type().as_type_ref();
        let i64t_ref = self.ctx.i64_type().as_type_ref();
        let ptrt_ref = self.ctx.ptr_type(AddressSpace::default()).as_type_ref();

        // llvm.coro.id : token (i32 align, ptr promise, ptr null, ptr null)
        let (id_f, id_ty) = self.declare_token_proto(
            "llvm.coro.id",
            token_ty,
            &mut [i32t, ptrt_ref, ptrt_ref, ptrt_ref],
        );
        let align = self.ctx.i32_type().const_int(8, false).as_value_ref();
        let promise_ref = promise.as_value_ref();
        let nullp = self
            .ctx
            .ptr_type(AddressSpace::default())
            .const_null()
            .as_value_ref();
        let id_token = self.raw_coro_call(
            id_f,
            id_ty,
            &mut [align, promise_ref, nullp, nullp],
            "coro.id",
        );

        // llvm.coro.size.i64 : i64 ()
        let size_f = self.get_or_declare_coro_fn(
            "llvm.coro.size.i64",
            self.ctx.i64_type().fn_type(&[], false),
        );
        let size = self
            .builder
            .build_call(size_f, &[], "coro.size")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "coro.size 无返回".to_string())?;

        // malloc(size_t) -> ptr —— size_t 按**目标**指针宽度声明，不是写死 i64。
        // wasm32 上 size_t 是 32 位：按 i64 声明会被 wasm-ld 判「签名不匹配」换成
        // unreachable 桩，每个协程程序一启动就 trap，还没有任何报错信息。
        let size_ty = match self.target_data.as_ref() {
            Some(td) => self.ctx.ptr_sized_int_type(td, None),
            None => self.ctx.i64_type(),
        };
        let malloc = self.get_or_declare_coro_fn(
            "malloc",
            self.ctx
                .ptr_type(AddressSpace::default())
                .fn_type(&[size_ty.into()], false),
        );
        let size_v = size.into_int_value();
        let size_arg = if size_v.get_type() == size_ty {
            size_v
        } else {
            self.builder
                .build_int_cast(size_v, size_ty, "coro.size.cast")
                .map_err(|e| e.to_string())?
        };
        let mem = self
            .builder
            .build_call(malloc, &[size_arg.into()], "coro.mem")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "malloc 无返回".to_string())?;

        // llvm.coro.begin : ptr (token, ptr)
        let (begin_f, begin_ty) =
            self.declare_token_proto("llvm.coro.begin", ptrt_ref, &mut [token_ty, ptrt_ref]);
        let hdl = self.raw_coro_call(
            begin_f,
            begin_ty,
            &mut [id_token, mem.as_value_ref()],
            "coro.hdl",
        );
        let _ = i64t_ref;
        Ok((hdl, id_token))
    }

    /// coro.save + coro.suspend。返回 i8 挂起结果（IntValue）。
    unsafe fn coro_suspend(&mut self, is_final: bool) -> Result<IntValue<'ctx>, String> {
        let ctxref = self.ctx.as_ctx_ref();
        let token_ty = LLVMTokenTypeInContext(ctxref);
        let i8t = self.ctx.i8_type().as_type_ref();
        let i1t = self.ctx.bool_type().as_type_ref();
        let ptrt_ref = self.ctx.ptr_type(AddressSpace::default()).as_type_ref();

        let (save_f, save_ty) =
            self.declare_token_proto("llvm.coro.save", token_ty, &mut [ptrt_ref]);
        let nullp = self
            .ctx
            .ptr_type(AddressSpace::default())
            .const_null()
            .as_value_ref();
        let save_tok = self.raw_coro_call(save_f, save_ty, &mut [nullp], "coro.save");

        let (susp_f, susp_ty) =
            self.declare_token_proto("llvm.coro.suspend", i8t, &mut [token_ty, i1t]);
        let fin = if is_final {
            self.ctx.bool_type().const_int(1, false)
        } else {
            self.ctx.bool_type().const_zero()
        }
        .as_value_ref();
        let c = self.raw_coro_call(susp_f, susp_ty, &mut [save_tok, fin], "coro.suspend");
        Ok(IntValue::new(c))
    }

    /// coro.end(hdl, false, none)。
    ///
    /// **返回类型不能写死**：LLVM 21 是 `i1 (ptr, i1, token)`，LLVM 22 改成了
    /// `void (ptr, i1, token)`，两边互斥 —— 拿 21 的签名喂 22 的校验器，
    /// 报的是 `Intrinsic has incorrect return type!`，而且只有真正走协程
    /// （返回 未来<T> 且含挂起点）的程序才炸，普通程序全绿，很难往这上面想。
    ///
    /// 所以不自己拼签名，直接问 LLVM 要它自己那份 intrinsic 原型：
    /// 查 ID → LLVMIntrinsicGetType 拿类型 → LLVMGetIntrinsicDeclaration 拿函数。
    /// 这样将来再改签名也不用动这里。查不到 ID 时退回旧的手拼路径（按链接进来的
    /// LLVM 主版本挑返回类型），保证至少不比原来差。
    unsafe fn coro_end(&mut self, hdl: LLVMValueRef) -> Result<(), String> {
        let ctxref = self.ctx.as_ctx_ref();
        let token_ty = LLVMTokenTypeInContext(ctxref);
        let i1t = self.ctx.bool_type().as_type_ref();
        let ptrt_ref = self.ctx.ptr_type(AddressSpace::default()).as_type_ref();

        let name = b"llvm.coro.end";
        let id = LLVMLookupIntrinsicID(name.as_ptr() as *const _, name.len());
        let (end_f, end_ty) = if id != 0 {
            // coro.end 不是 overloaded intrinsic，参数表传空即可
            let ty = LLVMIntrinsicGetType(ctxref, id, std::ptr::null_mut(), 0);
            let f =
                LLVMGetIntrinsicDeclaration(self.module.as_mut_ptr(), id, std::ptr::null_mut(), 0);
            (f, ty)
        } else {
            let ret = if super::coro_end_returns_void() {
                LLVMVoidTypeInContext(ctxref)
            } else {
                i1t
            };
            self.declare_token_proto("llvm.coro.end", ret, &mut [ptrt_ref, i1t, token_ty])
        };

        let false_v = self.ctx.bool_type().const_zero().as_value_ref();
        let none_tok = LLVMConstNull(token_ty);
        // 返回 void 的调用不能带名字，否则 LLVM 会给一个 void 值起名字而报错
        let has_ret_val = LLVMGetReturnType(end_ty) != LLVMVoidTypeInContext(ctxref);
        let callee_name = if has_ret_val { "coro.end" } else { "" };
        let _ = self.raw_coro_call(end_f, end_ty, &mut [hdl, false_v, none_tok], callee_name);
        Ok(())
    }

    /// coro.free(id, hdl) + free(mem)。
    unsafe fn coro_free(&mut self, id: LLVMValueRef, hdl: LLVMValueRef) -> Result<(), String> {
        let ctxref = self.ctx.as_ctx_ref();
        let token_ty = LLVMTokenTypeInContext(ctxref);
        let ptrt_ref = self.ctx.ptr_type(AddressSpace::default()).as_type_ref();
        let (free_f, free_ty) =
            self.declare_token_proto("llvm.coro.free", ptrt_ref, &mut [token_ty, ptrt_ref]);
        let mem = self.raw_coro_call(free_f, free_ty, &mut [id, hdl], "coro.free.mem");
        let freef = self.get_or_declare_coro_fn(
            "free",
            self.ctx
                .void_type()
                .fn_type(&[self.ctx.ptr_type(AddressSpace::default()).into()], false),
        );
        let mem_pv = PointerValue::new(mem);
        self.builder
            .build_call(freef, &[mem_pv.into()], "")
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 幂等声明一个 token 相关 intrinsic 原型（裸 LLVM-C，避开 inkwell token panic）。
    /// 返回 (函数 ref, 函数类型 ref)。
    unsafe fn declare_token_proto(
        &self,
        name: &str,
        ret: LLVMTypeRef,
        params: &mut [LLVMTypeRef],
    ) -> (LLVMValueRef, LLVMTypeRef) {
        let m = self.module.as_mut_ptr();
        let cname = CString::new(name).unwrap();
        let fnty = LLVMFunctionType(ret, params.as_mut_ptr(), params.len() as u32, 0);
        let existing = LLVMGetNamedFunction(m, cname.as_ptr());
        if !existing.is_null() {
            return (existing, fnty);
        }
        let f = LLVMAddFunction(m, cname.as_ptr(), fnty);
        (f, fnty)
    }

    /// 裸 LLVMBuildCall2。返回结果 value ref。
    unsafe fn raw_coro_call(
        &self,
        f: LLVMValueRef,
        fnty: LLVMTypeRef,
        args: &mut [LLVMValueRef],
        name: &str,
    ) -> LLVMValueRef {
        let b = self.builder.as_mut_ptr();
        let cname = CString::new(name).unwrap();
        LLVMBuildCall2(
            b,
            fnty,
            f,
            args.as_mut_ptr(),
            args.len() as u32,
            cname.as_ptr(),
        )
    }
}

/// 递归判定语句序列是否含**挂起点**：`等待` 或 通道收发（`<- ch` / `ch <- v`）。
/// 通道收发是协作式挂起点（收空/发满时让出+park）—— 含它们的函数必须协程化，
/// 否则 `启动` 会误走 tokio 池、与协程原生通道（单线程）冲突（R5 修）。
/// 不下钻闭包边界（闭包体的挂起点归内部）。
pub(super) fn stmts_contain_await(body: &[AstNode]) -> bool {
    body.iter().any(node_contains_await)
}

fn node_contains_await(n: &AstNode) -> bool {
    if matches!(
        n,
        AstNode::AwaitExpr(_) | AstNode::ChannelRecvExpr(_) | AstNode::ChannelSendExpr(_)
    ) {
        return true;
    }
    if matches!(n, AstNode::ClosureExpr(_)) {
        return false; // 闭包边界：内部挂起归内部（不协程化闭包）
    }
    super::closure::cycle::child_nodes(n)
        .iter()
        .any(|c| node_contains_await(c))
}
