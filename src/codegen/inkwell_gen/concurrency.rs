//! 通道 + 协程启动（阶段10 退化实现，够让 harness/工具.qi 编译并功能正确）。
//!
//! - `通道<整数>(cap)` → `qi_runtime_create_channel(cap)`，返回 ptr（当整数句柄）。
//! - `ch <- v`         → `qi_runtime_channel_send(ch, v_i64)`。
//! - `<- ch`           → 存 slot，`qi_runtime_channel_receive(ch, &slot)`，load slot(i64)。
//! - `启动 表达式`    → **真并发**：把表达式包成 nullary 闭包（fat obj），经共享
//!   trampoline 丢到 `qi_runtime_spawn_goroutine_with_args` 的 tokio 线程池执行。
//!   fire-and-forget，同步靠通道 / 等待组。见 生成协程启动。

use super::types::QiType;
use super::CodegenBackend;
use crate::parser::ast::{
    AstNode, ChannelCreateExpression, ChannelReceiveExpression, ChannelSendExpression,
    ExpressionStatement, GoroutineSpawnExpression,
};
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, FunctionValue, PointerValue};
use inkwell::AddressSpace;
use inkwell::IntPredicate;

/// 无限定并发原语表：名字 → (FFI 名, 参数种类, 返回是否句柄ptr)。
/// 种类：'h'=句柄ptr、'i'=i32 整数、'l'=i64 整数。
///
/// ⚠ 表里有 `完成` / `加锁` / `解锁` / `获取时间` / `设置超时` 这类**极短的裸名字**，
/// 用户随手就会撞上。调用点（表达式.rs 生成函数调用）已经用 用户定义了同名函数
/// 挡在前面：本编译单元声明过同名函数就根本不查这张表。往表里加名字时请掂量一下：
/// 撞上的代价曾经是段错误，不是报错。
///
/// 单独抽成自由函数，是为了让「实参个数不符」的诊断（表达式.rs 未定义分支）
/// 跟生成走**同一张表**，不会各抄一份然后漂移。
pub(super) fn sync_builtin_table(callee: &str) -> Option<(&'static str, &'static [char], bool)> {
    let r: (&'static str, &'static [char], bool) = match callee {
        "创建等待组" | "新建等待组" => ("qi_runtime_waitgroup_create", &[], true),
        "等待组增加" | "等待组添加" | "添加等待" => {
            ("qi_runtime_waitgroup_add", &['h', 'i'], false)
        }
        "等待组完成" | "完成" => ("qi_runtime_waitgroup_done", &['h'], false),
        "等待组等待" => ("qi_runtime_waitgroup_wait", &['h'], false),
        "创建互斥锁" | "新建互斥锁" => ("qi_runtime_mutex_create", &[], true),
        "互斥锁加锁" | "互斥锁锁定" | "加锁" => {
            ("qi_runtime_mutex_lock", &['h'], false)
        }
        "互斥锁解锁" | "解锁" => ("qi_runtime_mutex_unlock", &['h'], false),
        "尝试加锁" => ("qi_runtime_mutex_trylock", &['h'], false),
        "获取时间" => ("qi_runtime_get_time_ms", &[], false),
        "设置超时" => ("qi_runtime_set_timeout", &['l'], false),
        "创建定时器" => ("qi_runtime_timer_create", &['l'], true),
        "定时器过期" => ("qi_runtime_timer_expired", &['h'], false),
        "停止定时器" => ("qi_runtime_timer_stop", &['h'], false),
        _ => return None,
    };
    Some(r)
}

impl<'ctx> CodegenBackend<'ctx> {
    /// 同步 / 定时器内建（无模块限定的并发原语，如 创建等待组()、等待组完成(wg)）。
    /// 返回 None 表示不是这类内建。句柄一律按 整数(i64) 暴露给 Qi；FFI 侧句柄参数用 ptr。
    /// 名字表见 同步内建表（含「短名字易撞」的告诫）。
    pub(super) fn emit_sync_builtin(
        &mut self,
        callee: &str,
        arguments: &[AstNode],
    ) -> Result<Option<Option<(BasicValueEnum<'ctx>, QiType)>>, String> {
        let Some((ffi, param_kinds, ret_handle)) = sync_builtin_table(callee) else {
            return Ok(None);
        };

        // 实参个数对不上就**不是**这个内建。以前直接 `arguments[i]` 索引，少传一个
        // 参数（`等待组增加(组)` 忘了第二个）就是编译器 panic：
        //   index out of bounds: the len is 1 but the index is 1
        // ——报错里连函数名和行号都没有。让路给后面的解析链（用户函数 / 无限定
        // 标准库回退，如 3 参的 工具控制.完成）；全都不认时，表达式.rs 的未定义
        // 分支会再查一次这张表，报出「需要 N 个实参」。
        if arguments.len() != param_kinds.len() {
            return Ok(None);
        }

        let i32t = self.ctx.i32_type();
        let i64t = self.ctx.i64_type();
        let ptrt = self.ctx.ptr_type(AddressSpace::default());

        // 声明原型（幂等）
        let func = match self.module.get_function(ffi) {
            Some(f) => f,
            None => {
                let mut ps: Vec<inkwell::types::BasicMetadataTypeEnum> = Vec::new();
                for k in param_kinds {
                    ps.push(match k {
                        'h' => ptrt.into(),
                        'i' => i32t.into(),
                        _ => i64t.into(), // 'l'
                    });
                }
                let ft = if ret_handle {
                    ptrt.fn_type(&ps, false)
                } else if matches!(
                    ffi,
                    "qi_runtime_get_time_ms"
                        | "qi_runtime_set_timeout"
                        | "qi_runtime_timer_expired"
                        | "qi_runtime_timer_stop"
                ) {
                    // get_time/set_timeout/timer 返回 i64
                    i64t.fn_type(&ps, false)
                } else {
                    // waitgroup/mutex 返回 i32
                    i32t.fn_type(&ps, false)
                };
                self.module.add_function(ffi, ft, None)
            }
        };

        // 实参
        let mut args: Vec<BasicMetadataValueEnum> = Vec::new();
        for (i, k) in param_kinds.iter().enumerate() {
            let (v, _t) = self
                .emit_expr(&arguments[i])?
                .ok_or_else(|| "同步内建实参无值".to_string())?;
            match k {
                'h' => {
                    // 句柄 i64 → ptr
                    let p = if v.is_pointer_value() {
                        v.into_pointer_value()
                    } else {
                        self.builder
                            .build_int_to_ptr(v.into_int_value(), ptrt, "h2p")
                            .map_err(|e| e.to_string())?
                    };
                    args.push(p.into());
                }
                'i' => {
                    let iv = v.into_int_value();
                    let iv = if iv.get_type().get_bit_width() != 32 {
                        self.builder
                            .build_int_truncate(iv, i32t, "t32")
                            .map_err(|e| e.to_string())?
                    } else {
                        iv
                    };
                    args.push(iv.into());
                }
                _ => args.push(v.into()),
            }
        }

        let cs = self
            .builder
            .build_call(func, &args, "syncbi")
            .map_err(|e| e.to_string())?;
        match cs.try_as_basic_value().basic() {
            Some(v) => {
                if ret_handle {
                    // ptr 句柄 → i64 暴露
                    let iv = self
                        .builder
                        .build_ptr_to_int(v.into_pointer_value(), i64t, "p2h")
                        .map_err(|e| e.to_string())?;
                    Ok(Some(Some((iv.into(), QiType::Int))))
                } else {
                    // i32/i64 返回 → 统一扩到 i64
                    let iv = v.into_int_value();
                    let iv = if iv.get_type().get_bit_width() < 64 {
                        self.builder
                            .build_int_z_extend(iv, i64t, "z64")
                            .map_err(|e| e.to_string())?
                    } else {
                        iv
                    };
                    Ok(Some(Some((iv.into(), QiType::Int))))
                }
            }
            None => Ok(Some(None)),
        }
    }

    /// `通道<T>(cap)` → 句柄指针（Qi类型::通道(元素)，收发两端据元素类型装/还原）。
    /// cap 缺省 0（无缓冲）。
    pub(super) fn emit_channel_create(
        &mut self,
        c: &ChannelCreateExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let cap = match &c.capacity {
            Some(e) => {
                let (v, _t) = self
                    .emit_expr(e)?
                    .ok_or_else(|| "通道容量无值".to_string())?;
                v.into_int_value()
            }
            None => self.ctx.i64_type().const_zero(),
        };
        let elem = super::types::ElemType::from_scalar(self.symbol.resolve_type(&c.element_type));
        // R3：协程模式用协程原生通道（单线程执行器内、非阻塞、i64 直传）。
        let ffi = if self.coro_enabled() {
            "qi_coro_chan_new"
        } else {
            "qi_runtime_create_channel"
        };
        let f = match self.module.get_function(ffi) {
            Some(f) => f,
            None => {
                let ptrt = self.ctx.ptr_type(AddressSpace::default());
                self.module.add_function(
                    ffi,
                    ptrt.fn_type(&[self.ctx.i64_type().into()], false),
                    None,
                )
            }
        };
        let cs = self
            .builder
            .build_call(f, &[cap.into()], "chan")
            .map_err(|e| e.to_string())?;
        let ptr = cs
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "create_channel 未返回".to_string())?;
        Ok((ptr, QiType::Channel(elem)))
    }

    /// `ch <- v` → qi_runtime_channel_send(ch_ptr, v_i64)。返回状态整数。
    /// 通道按值传输 i64：浮点 bitcast、字符串/结构体指针 ptr→int、布尔 zext ——
    /// 接收端按通道元素类型还原（生成通道接收）。
    pub(super) fn emit_channel_send(
        &mut self,
        s: &ChannelSendExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let ch = self.eval_channel_ptr(&s.channel)?;
        let (v, t) = self
            .emit_expr(&s.value)?
            .ok_or_else(|| "通道发送值无值".to_string())?;
        // ARC：发送即转移 —— BORROWED RC 值（字符串/结构体/数组）retain 后发；
        // OWNED 直接发。接收端把值当 OWNED 接收（表达式拥有RC 认 通道接收），
        // 净额平衡：发 +1（或转移），收端槽位/丢弃时 -1。
        if self.arc_enabled() && v.is_pointer_value() {
            self.arc_store_rc_slot(v, &s.value, t);
        }
        // 值 → i64 位模式（f64 bitcast / ptr ptrtoint / i1 zext）
        let i64t = self.ctx.i64_type();
        let v64: BasicValueEnum = self.value_to_channel_bits(v)?.into();
        // R3：协程模式走协程原生通道。签名同为 (ptr,i64)->i32。
        // - 协程体内：try_send，满返 1 → 下面 park 挂起；
        // - 非协程上下文（goroutine 线程 / 入口 / 普通函数）：阻塞发送，满了等接收方腾位。
        //   以前这里也是 try_send 且不看返回值：带缓冲通道一写满，后面的值就丢了，
        //   接收方永远等不到 → 整个程序挂住。
        let f = if self.coro_enabled() {
            let ptrt = self.ctx.ptr_type(AddressSpace::default());
            let ffi_name = if self.coro_curr.is_some() {
                "qi_coro_chan_try_send"
            } else {
                "qi_coro_chan_send_blocking"
            };
            self.get_or_declare_fn(
                ffi_name,
                self.ctx
                    .i32_type()
                    .fn_type(&[ptrt.into(), i64t.into()], false),
            )
        } else {
            self.module
                .get_function("qi_runtime_channel_send")
                .ok_or_else(|| "运行时函数未声明: qi_runtime_channel_send".to_string())?
        };
        let cs = self
            .builder
            .build_call(f, &[ch.into(), v64.into()], "chsend")
            .map_err(|e| e.to_string())?;
        let r = cs
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "channel_send 未返回".to_string())?;

        // R5 park-wake 背压：协程体内、有界通道满（try_send 返 1）→ 把当前协程连同值
        // park 进 send_waiters，挂起；接收方腾空位时补值并唤醒本协程（视作已发）。
        if self.coro_enabled() && self.coro_curr.is_some() {
            let ptrt = self.ctx.ptr_type(AddressSpace::default());
            let func = self
                .builder
                .get_insert_block()
                .and_then(|b| b.get_parent())
                .ok_or_else(|| "通道发送：无当前函数".to_string())?;
            let full = self
                .builder
                .build_int_compare(
                    IntPredicate::NE,
                    r.into_int_value(),
                    self.ctx.i32_type().const_zero(),
                    "chsend.full",
                )
                .map_err(|e| e.to_string())?;
            let park_bb = self.ctx.append_basic_block(func, "chsend.park");
            let done_bb = self.ctx.append_basic_block(func, "chsend.done");
            self.builder
                .build_conditional_branch(full, park_bb, done_bb)
                .map_err(|e| e.to_string())?;
            self.builder.position_at_end(park_bb);
            let park = self.get_or_declare_fn(
                "qi_coro_chan_park_send",
                self.ctx
                    .void_type()
                    .fn_type(&[ptrt.into(), i64t.into()], false),
            );
            self.builder
                .build_call(park, &[ch.into(), v64.into()], "")
                .map_err(|e| e.to_string())?;
            self.emit_suspend_point(false)?; // resume 后值已被接收方补进缓冲 → 视作已发送
            self.builder
                .build_unconditional_branch(done_bb)
                .map_err(|e| e.to_string())?;
            self.builder.position_at_end(done_bb);
            return Ok((self.ctx.i64_type().const_zero().into(), QiType::Int));
        }

        // i32 状态 → 扩到 i64
        let r64 = self
            .builder
            .build_int_z_extend(r.into_int_value(), self.ctx.i64_type(), "st")
            .map_err(|e| e.to_string())?;
        Ok((r64.into(), QiType::Int))
    }

    /// `<- ch` → runtime ABI：`receive(ch, &slot)` 把 slot 填成**指向 boxed i64 的指针**
    /// （send 侧 `Box::into_raw(Box::new(value))`）。故需两步 load：
    ///   1) slot(ptr) 里 load 出 boxed 指针 `p`；
    ///   2) 从 `p` load 出真正的 i64 值。
    ///
    /// 只 load 一层会得到 boxed 指针本身（垃圾整数）——这是历史 bug 的根因。
    pub(super) fn emit_channel_recv(
        &mut self,
        r: &ChannelReceiveExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        // 通道表达式先生成，其 Qi 类型携带元素类型（通道<字符串> 等按位模式还原）
        let (chv, cht) = self
            .emit_expr(&r.channel)?
            .ok_or_else(|| "通道表达式无值".to_string())?;
        let ch = self.channel_val_to_ptr(chv)?;
        let i64t = self.ctx.i64_type();
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());

        // ── R3：协程模式走协程原生通道 —— 值按 i64 单层直取（不 box）。空通道时：
        //    · 协程体内：让出+挂起（协作式，不占线程），resume 再试 → 唤醒语义；
        //    · 同步顶层：单步驱动执行器（qi_coro_step_once）让发送方协程产出后再试。
        let v: inkwell::values::IntValue<'ctx> = if self.coro_enabled() {
            let func = self
                .builder
                .get_insert_block()
                .and_then(|b| b.get_parent())
                .ok_or_else(|| "通道接收：无当前函数".to_string())?;
            let slot = self.entry_block_alloca(i64t.into(), "corecvslot")?;
            let try_recv = self.get_or_declare_fn(
                "qi_coro_chan_try_recv",
                self.ctx
                    .i32_type()
                    .fn_type(&[ptrt.into(), ptrt.into()], false),
            );
            let in_coro_body = self.coro_curr.is_some();

            let check_bb = self.ctx.append_basic_block(func, "corecv.check");
            let wait_bb = self.ctx.append_basic_block(func, "corecv.wait");
            let got_bb = self.ctx.append_basic_block(func, "corecv.got");
            self.builder
                .build_unconditional_branch(check_bb)
                .map_err(|e| e.to_string())?;

            // check：try_recv；0=取到→got，1=空→wait
            self.builder.position_at_end(check_bb);
            let rc = self
                .builder
                .build_call(try_recv, &[ch.into(), slot.into()], "corecv.try")
                .map_err(|e| e.to_string())?
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| "qi_coro_chan_try_recv 无返回".to_string())?
                .into_int_value();
            let fetched = self
                .builder
                .build_int_compare(
                    IntPredicate::EQ,
                    rc,
                    self.ctx.i32_type().const_zero(),
                    "corecv.ok",
                )
                .map_err(|e| e.to_string())?;
            self.builder
                .build_conditional_branch(fetched, got_bb, wait_bb)
                .map_err(|e| e.to_string())?;

            // wait：协程体内→让出+挂起；顶层→驱动执行器一步。都回 check 重试。
            self.builder.position_at_end(wait_bb);
            if in_coro_body {
                // R5 park-wake：把当前协程 park 进通道 recv_waiters（不空转），发送方
                // 到来时唤醒。挂起 → 控制权回 executor；resume 后回 check 重试 try_recv。
                let park = self.get_or_declare_fn(
                    "qi_coro_chan_park_recv",
                    self.ctx.void_type().fn_type(&[ptrt.into()], false),
                );
                self.builder
                    .build_call(park, &[ch.into()], "")
                    .map_err(|e| e.to_string())?;
                self.emit_suspend_point(false)?;
                self.builder
                    .build_unconditional_branch(check_bb)
                    .map_err(|e| e.to_string())?;
            } else {
                // 非协程上下文：阻塞到有值（内部会顺手驱动就绪协程，对端是协程也能产出）。
                // 以前是 step_once + try_recv 的忙等，对端是 goroutine 线程时空转吃满一核。
                let recv = self.get_or_declare_fn(
                    "qi_coro_chan_recv_blocking",
                    self.ctx
                        .i32_type()
                        .fn_type(&[ptrt.into(), ptrt.into()], false),
                );
                self.builder
                    .build_call(recv, &[ch.into(), slot.into()], "")
                    .map_err(|e| e.to_string())?;
                self.builder
                    .build_unconditional_branch(got_bb)
                    .map_err(|e| e.to_string())?;
            }

            // got：单层 load i64
            self.builder.position_at_end(got_bb);
            self.builder
                .build_load(i64t, slot, "corecv.val")
                .map_err(|e| e.to_string())?
                .into_int_value()
        } else {
            // slot 存 *mut i64（boxed 值的指针）。entry 块 alloca：循环里反复
            // 接收不吃栈；FFI 每次调用前后完整写/读该槽，复用安全。
            let slot = self.entry_block_alloca(ptrt.into(), "recvslot")?;
            let f = self
                .module
                .get_function("qi_runtime_channel_receive")
                .ok_or_else(|| "运行时函数未声明: qi_runtime_channel_receive".to_string())?;
            self.builder
                .build_call(f, &[ch.into(), slot.into()], "chrecv")
                .map_err(|e| e.to_string())?;
            // 1) load boxed 指针
            let boxed = self
                .builder
                .build_load(ptrt, slot, "recvbox")
                .map_err(|e| e.to_string())?
                .into_pointer_value();
            // 2) deref 得真正 i64 值
            self.builder
                .build_load(i64t, boxed, "recvval")
                .map_err(|e| e.to_string())?
                .into_int_value()
        };
        // 3) 按通道元素类型还原（send 侧按位模式装入 i64）
        self.channel_bits_to_value(v, cht.channel_elem())
    }

    /// 发送值 → 通道里传的 i64 位模式：f64 bitcast、指针 ptrtoint、窄整数（布尔 i1）zext。
    pub(super) fn value_to_channel_bits(
        &mut self,
        v: BasicValueEnum<'ctx>,
    ) -> Result<inkwell::values::IntValue<'ctx>, String> {
        let i64t = self.ctx.i64_type();
        if v.is_float_value() {
            return Ok(self
                .builder
                .build_bit_cast(v.into_float_value(), i64t, "f2bits")
                .map_err(|e| e.to_string())?
                .into_int_value());
        }
        if v.is_pointer_value() {
            return self
                .builder
                .build_ptr_to_int(v.into_pointer_value(), i64t, "p2i")
                .map_err(|e| e.to_string());
        }
        let iv = v.into_int_value();
        if iv.get_type().get_bit_width() < 64 {
            return self
                .builder
                .build_int_z_extend(iv, i64t, "zext")
                .map_err(|e| e.to_string());
        }
        Ok(iv)
    }

    /// 通道里收到的 i64 位模式 → 按元素类型还原成 Qi 值（value_to_channel_bits 的逆）。
    /// 元素类型未知（旧式整数句柄通道）保持 整数。
    pub(super) fn channel_bits_to_value(
        &mut self,
        v: inkwell::values::IntValue<'ctx>,
        element: Option<super::types::ElemType>,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        use super::types::ElemType;
        let ptrt = self.ctx.ptr_type(AddressSpace::default());
        let Some(element) = element else {
            return Ok((v.into(), QiType::Int));
        };
        let (rv, rt): (BasicValueEnum<'ctx>, QiType) = match element {
            ElemType::Int => (v.into(), QiType::Int),
            ElemType::Float => (
                self.builder
                    .build_bit_cast(v, self.ctx.f64_type(), "bits2f")
                    .map_err(|e| e.to_string())?,
                QiType::Float,
            ),
            ElemType::Bool => (
                self.builder
                    .build_int_truncate(v, self.ctx.bool_type(), "i2b")
                    .map_err(|e| e.to_string())?
                    .into(),
                QiType::Bool,
            ),
            ElemType::Pointer => (
                self.builder
                    .build_int_to_ptr(v, ptrt, "i2p")
                    .map_err(|e| e.to_string())?
                    .into(),
                QiType::String,
            ),
            ElemType::Struct(_)
            | ElemType::Nested(_)
            | ElemType::Dict(_)
            | ElemType::FnValue(_) => (
                self.builder
                    .build_int_to_ptr(v, ptrt, "i2p")
                    .map_err(|e| e.to_string())?
                    .into(),
                element.scalar(),
            ),
        };
        Ok((rv, rt))
    }

    /// `启动 表达式` —— 真并发：把表达式包成 nullary 闭包（fat obj），
    /// 经共享 trampoline 丢到 runtime 线程池执行。fire-and-forget，返回空。
    ///
    /// 步骤：
    /// 1. 把 `表达式` 当作 nullary 闭包体（表达式语句，求值即弃）→ fat obj 指针 `g`
    ///    （复用 闭包.rs：自由变量扫描 + 捕获 + 待合成）。
    /// 2. 取共享 trampoline `qi_go_tramp(args: *const i64)`：读 args[0] → inttoptr
    ///    成 fat obj → 从 fat[0] 取闭包 fn_ptr → 调 fn(fat)（无用户参）。
    /// 3. 栈上放 `[1 x i64] = [ ptrtoint(g) ]`，调
    ///    `qi_runtime_spawn_goroutine_with_args(qi_go_tramp, 数组指针, 1)`。
    pub(super) fn emit_goroutine_spawn(
        &mut self,
        g: &GoroutineSpawnExpression,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        // R3 统一：`启动 <协程函数调用>` → 入同一 M:N 协程执行器（而非 tokio 池）。
        // 调用点代码本身就会 ramp+qi_coro_spawn（把协程排进 PENDING），这里生成表达式
        // 并丢弃返回的 coro future 即完成「fire-and-forget 调度到执行器」。父协程之后
        // 让出（等待/通道挂起）时执行器轮转即会驱动它。非协程调用仍走下面的 tokio 路径。
        if let AstNode::CallExpr(call) = &*g.expression {
            if self.call_is_coro(call) {
                self.emit_expr(&g.expression)?;
                return Ok(None);
            }
        }
        if let AstNode::MethodCallExpr(mc) = &*g.expression {
            if self.method_call_is_coro(mc) {
                self.emit_expr(&g.expression)?;
                return Ok(None);
            }
        }

        let i64t = self.ctx.i64_type();
        let ptrt = self.ctx.ptr_type(AddressSpace::default());

        // 1. 表达式 → nullary 闭包体（一条表达式语句：求值并丢弃）
        let body = vec![AstNode::ExprStmt(ExpressionStatement {
            expression: g.expression.clone(),
            span: g.span,
        })];
        let closure_obj = self.synth_nullary_closure(body, g.span)?;

        // 2. 共享 trampoline
        let tramp = self.get_goroutine_trampoline()?;

        // 3. 栈上 i64 = ptrtoint(闭包obj)；其指针即 1 元素 args 数组（*const i64）。
        //    runtime 侧会把这 1 个 i64 拷贝走，故用栈 alloca 安全（spawn 时读取即拷贝）。
        //    entry 块 alloca：循环里反复 启动 不吃栈；spawn 调用即拷贝，复用安全。
        let arr = self.entry_block_alloca(i64t.into(), "go_args")?;
        let obj_i = self
            .builder
            .build_ptr_to_int(closure_obj, i64t, "obj2i")
            .map_err(|e| e.to_string())?;
        self.builder
            .build_store(arr, obj_i)
            .map_err(|e| e.to_string())?;

        // 4. spawn（fire-and-forget）
        let spawn = self
            .module
            .get_function("qi_runtime_spawn_goroutine_with_args")
            .ok_or_else(|| "运行时函数未声明: qi_runtime_spawn_goroutine_with_args".to_string())?;
        let one = i64t.const_int(1, false);
        self.builder
            .build_call(spawn, &[tramp.into(), arr.into(), one.into()], "go_spawn")
            .map_err(|e| e.to_string())?;
        Ok(None)
    }

    /// 共享协程 trampoline `fn qi_go_tramp(args: *const i64)`：
    /// 读 args[0] → inttoptr 成 fat obj → fat[0] 取闭包 fn_ptr → 调 fn(fat)。幂等。
    fn get_goroutine_trampoline(&mut self) -> Result<PointerValue<'ctx>, String> {
        const NAME: &str = "qi_go_tramp";
        if let Some(f) = self.module.get_function(NAME) {
            return Ok(f.as_global_value().as_pointer_value());
        }
        let i64t = self.ctx.i64_type();
        let ptrt = self.ctx.ptr_type(AddressSpace::default());
        let fn_type = self.ctx.void_type().fn_type(&[ptrt.into()], false);
        let tramp = self.module.add_function(NAME, fn_type, None);

        let saved = self.builder.get_insert_block();
        // 这个 trampoline 是在某条语句中途合成的：它没有 DISubprogram，
        // 继承外层的调试位置会被 verifier 拦下。摘下来、出去时放回去 ——
        // 只清不放回也不行，外层这条语句剩下的调用就没位置了。
        let debug_loc = self.dbg_suspend_loc();
        let entry = self.ctx.append_basic_block(tramp, "entry");
        self.builder.position_at_end(entry);

        // args: *const i64（形参0）
        let args_ptr = tramp.get_nth_param(0).unwrap().into_pointer_value();
        // 读 args[0]
        let obj_i = self
            .builder
            .build_load(i64t, args_ptr, "go_obj_i")
            .map_err(|e| e.to_string())?
            .into_int_value();
        // inttoptr → fat obj
        let obj = self
            .builder
            .build_int_to_ptr(obj_i, ptrt, "go_obj")
            .map_err(|e| e.to_string())?;
        // fat[0] 取闭包 fn_ptr（与 发射fat调用 一致）
        let getfn = self
            .module
            .get_function("qi_closure_get_fn")
            .ok_or_else(|| "运行时函数未声明: qi_closure_get_fn".to_string())?;
        let fptr = self
            .builder
            .build_call(getfn, &[obj.into()], "go_getfn")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "get_fn 未返回".to_string())?
            .into_pointer_value();
        // 调 fn(env=fat)（nullary 闭包：仅 env 参，void 返回）
        let closure_fn_ty = self.ctx.void_type().fn_type(&[ptrt.into()], false);
        self.builder
            .build_indirect_call(closure_fn_ty, fptr, &[obj.into()], "go_call")
            .map_err(|e| e.to_string())?;
        // ARC（E1）：spawn 是发送即转移 —— 闭包 obj 的 +1（创建时 rc=1）随
        // spawn 移交 goroutine；体跑完在此释放（归零调 env dtor 级联释放捕获）。
        // 跨线程 refcount 是 AtomicI64，安全。QI_ARC=0 不释放（与旧行为一致）。
        if self.arc_enabled() {
            if let Some(rel) = self.module.get_function("qi_closure_release") {
                self.builder
                    .build_call(rel, &[obj.into()], "")
                    .map_err(|e| e.to_string())?;
            }
        }
        self.builder.build_return(None).map_err(|e| e.to_string())?;

        if let Some(bb) = saved {
            self.builder.position_at_end(bb);
        }
        self.dbg_restore_loc(debug_loc);
        Ok(tramp.as_global_value().as_pointer_value())
    }

    /// 幂等取/声明模块级函数原型。
    pub(super) fn get_or_declare_fn(
        &mut self,
        name: &str,
        ft: inkwell::types::FunctionType<'ctx>,
    ) -> FunctionValue<'ctx> {
        match self.module.get_function(name) {
            Some(f) => f,
            None => self.module.add_function(name, ft, None),
        }
    }

    /// 求通道句柄的 ptr 值（通道值是 ptr；旧式整数句柄转回 ptr 传给运行时）。
    pub(super) fn eval_channel_ptr(
        &mut self,
        node: &AstNode,
    ) -> Result<inkwell::values::PointerValue<'ctx>, String> {
        let (v, _t) = self
            .emit_expr(node)?
            .ok_or_else(|| "通道表达式无值".to_string())?;
        self.channel_val_to_ptr(v)
    }

    /// 通道值 → ptr（ptr 原样；i64 句柄 int_to_ptr）。
    pub(super) fn channel_val_to_ptr(
        &mut self,
        v: BasicValueEnum<'ctx>,
    ) -> Result<inkwell::values::PointerValue<'ctx>, String> {
        if v.is_pointer_value() {
            Ok(v.into_pointer_value())
        } else {
            let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
            self.builder
                .build_int_to_ptr(v.into_int_value(), ptrt, "ch2ptr")
                .map_err(|e| e.to_string())
        }
    }
}
