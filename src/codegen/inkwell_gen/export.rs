//! 反向 FFI —— 把 Qi 函数以 C ABI 导出为库符号，供 C / Rust / Go 等外部语言调用。
//!
//! `外部` 让 Qi 调 C；本模块做反方向：`导出 函数 加法(...)` 生成一个 C ABI 符号，
//! 转发到正常 mangle 的内部 Qi 函数。这样 Qi 函数体照常享有全部特性
//! （ARC / 异常 / 协程 / 调用其他 Qi 函数），C-ABI 的类型与所有权处理全部收在
//! 薄包装里，与 `外部` 的降级逻辑镜像对称。
//!
//! 设计要点：
//!   - C 符号名：`导出 "qi_add" 函数 ...` 显式指定；缺省用函数原名当符号
//!     （clang/gcc/rustc 均接受 UTF-8 标识符，中文名可直接从 C 侧调用）。
//!   - C ABI 类型（v1）：整数↔int64_t、浮点数↔double、布尔↔int64（0/1）、
//!     字符串↔const char*、指针↔void*。
//!   - 字符串参数：C 的 char* → qi_string_from_cstr 拷进 Qi 拥有堆串（rc=1），全程 ARC 安全。
//!   - 字符串返回：Qi 拥有串 → strdup 一份交给 C（C 负责 free()），随后 ARC 释放 Qi 串。
//!     strdup 复制永不 UAF（无论 Qi 侧 ARC 何时回收）；ARC 开时不泄漏，关时与普通 Qi 同基线。
//!   - 运行时初始化：emit 一个 @llvm.global_ctors 项，库加载时自动 qi_runtime_initialize()，
//!     使导出函数首次被 C 调用前协程/ARC/打印全部就绪（无需 C 侧手动 init）。

use super::types::QiType;
use super::CodegenBackend;
use crate::parser::ast::{AstNode, ExportFunction, Program};
use inkwell::module::Linkage;
use inkwell::types::BasicType;
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, FunctionValue};
use inkwell::AddressSpace;

/// 一条导出记录：C 符号 + 内部 Qi 符号 + C ABI 签名（用于生成包装 + 头文件）。
#[derive(Clone)]
pub(crate) struct ExportRecord {
    /// 对外 C 符号名（显式或函数原名）。
    pub c_sym: String,
    /// 内部 Qi 函数的 mangle 符号（包内符号名），包装转发到它。
    pub qi_internal_sym: String,
    /// 函数中文原名（生成头文件注释用）。
    pub orig_name: String,
    pub param_name: Vec<String>,
    pub params: Vec<QiType>,
    /// C ABI 返回类型。异步导出时是 `未来<T>` 里的 **T**（已解包），
    /// 因此头文件 / 包装的返回类型都是标量（int64_t / double / char* …）。
    pub ret: QiType,
    /// 内部 Qi 函数是否返回 `未来<T>`（async 桥）。为真时包装在转发调用后
    /// 追加一次阻塞 `qi_future_await_*`，把 future 解包成 T 再按 C ABI 返回。
    pub is_async: bool,
}

impl<'ctx> CodegenBackend<'ctx> {
    /// 扫一个模块登记所有 `导出 函数`：建内部 Qi 原型（供 Qi 内部调用 + 附着函数体）
    /// + 记录导出元数据（供包装 / 头文件生成）。
    pub(super) fn register_exports(&mut self, program: &Program) -> Result<(), String> {
        for stmt in &program.statements {
            if let AstNode::ExportFn(ef) = stmt {
                self.register_export_fn(ef)?;
            }
        }
        Ok(())
    }

    fn register_export_fn(&mut self, ef: &ExportFunction) -> Result<(), String> {
        let f =
            match ef.decl.as_ref() {
                AstNode::FnDecl(f) => f,
                _ => return Err(
                    "只能导出普通函数（`导出 函数 名(...)`）—— 方法 / 内联函数不可导出为 C 符号"
                        .to_string(),
                ),
            };
        // 泛型 / 异步 / 变参 无法映射到固定 C ABI
        if !f.type_params.is_empty() {
            return Err(format!(
                "导出函数 {} 不能是泛型 —— C ABI 需要单一固定签名，请写具体类型。",
                f.name
            ));
        }
        if f.parameters.iter().any(|p| p.is_variadic) {
            return Err(format!(
                "导出函数 {} 使用了变参 `...` —— C ABI 导出暂不支持变参。",
                f.name
            ));
        }

        // 参数 / 返回类型校验（限 C ABI 可映射子集）
        let mut param_types: Vec<QiType> = Vec::new();
        let mut param_name: Vec<String> = Vec::new();
        for p in &f.parameters {
            let t = p
                .type_annotation
                .as_ref()
                .map(|t| self.symbol.resolve_type(t))
                .ok_or_else(|| format!("导出函数 {} 的参数 {} 缺少类型注解", f.name, p.name))?;
            self.validate_export_type(&f.name, t, false)?;
            param_types.push(t);
            param_name.push(p.name.clone());
        }
        let decl_ret = f
            .return_type
            .as_ref()
            .map(|t| self.symbol.resolve_type(t))
            .unwrap_or(QiType::Void);
        // async 桥：返回 `未来<T>` 的函数（不管有没有 `异步` 关键字）导出为
        // 「同步拿到 T」的 C 符号 —— 包装内部 spawn/调用后阻塞 await 出 T。
        // C ABI 返回类型是解包后的标量 T。
        let (ret, is_async) = match decl_ret.future_inner() {
            Some(elem) => {
                let inner = elem.scalar();
                if !matches!(
                    inner,
                    QiType::Int | QiType::Float | QiType::Bool | QiType::String
                ) {
                    return Err(format!(
                        "导出异步函数 {} 的 未来<T> 内部类型不被 C ABI 支持 —— \
                         v1 支持 未来<整数/浮点数/布尔/字符串>。",
                        f.name
                    ));
                }
                (inner, true)
            }
            None => (decl_ret, false),
        };
        self.validate_export_type(&f.name, ret, true)?;

        // 建内部 Qi 函数原型（正常 mangle，Qi 内部可调用；导出包装再转发到它）。
        self.declare_fn_proto(f)?;
        self.symbol.preregister_fn_value(&f.name);

        let c_sym = ef.c_name.clone().unwrap_or_else(|| f.name.clone());
        if self.export_table.iter().any(|r| r.c_sym == c_sym) {
            return Err(format!(
                "C 导出符号 `{}` 重复 —— 每个导出符号只能定义一次。",
                c_sym
            ));
        }
        let qi_internal_sym =
            super::pkg_symbol_name(self.current_pkg.as_deref(), &f.name, f.parameters.len());
        self.export_table.push(ExportRecord {
            c_sym,
            qi_internal_sym,
            orig_name: f.name.clone(),
            param_name,
            params: param_types,
            ret,
            is_async,
        });
        Ok(())
    }

    fn validate_export_type(
        &self,
        fn_name: &str,
        t: QiType,
        is_return: bool,
    ) -> Result<(), String> {
        match t {
            QiType::Int | QiType::Float | QiType::Bool | QiType::String | QiType::Pointer => Ok(()),
            QiType::Void if is_return => Ok(()),
            _ => Err(format!(
                "导出函数 {} 的{}类型不被 C ABI 导出支持 —— \
                 v1 支持 整数/浮点数/布尔/字符串/指针{}。更复杂的数据请用 指针 传句柄。",
                fn_name,
                if is_return { "返回" } else { "参数" },
                if is_return { "/空" } else { "" }
            )),
        }
    }

    /// Qi 类型 → C ABI LLVM 类型（布尔按 i64，字符串/指针按 ptr）。
    fn export_c_type(&self, t: QiType) -> inkwell::types::BasicTypeEnum<'ctx> {
        match t {
            QiType::Int | QiType::Bool => self.ctx.i64_type().into(),
            QiType::Float => self.ctx.f64_type().into(),
            _ => self.ctx.ptr_type(AddressSpace::default()).into(),
        }
    }

    /// 为所有导出函数生成 C ABI 包装 + 库加载构造器（运行时自初始化）。
    /// 在所有 Qi 函数体生成完毕后调用（转发目标已就位）。
    pub(super) fn emit_export_wrappers(&mut self) -> Result<(), String> {
        if self.export_table.is_empty() {
            return Ok(());
        }
        // C ABI 包装 / 构造器都是合成函数，无 DISubprogram：先摘掉残留位置。
        let _ = self.dbg_suspend_loc();
        let record: Vec<ExportRecord> = self.export_table.clone();
        for r in &record {
            self.emit_one_export_wrapper(r)?;
        }
        self.emit_runtime_ctor()?;
        Ok(())
    }

    fn emit_one_export_wrapper(&mut self, r: &ExportRecord) -> Result<(), String> {
        // 幂等（跨模块同符号只生成一次）
        if self.module.get_function(&r.c_sym).is_some() {
            return Ok(());
        }
        let i64t = self.ctx.i64_type();

        let inner = self
            .module
            .get_function(&r.qi_internal_sym)
            .ok_or_else(|| format!("导出内部函数原型缺失: {}", r.orig_name))?;

        let param_c: Vec<inkwell::types::BasicMetadataTypeEnum> = r
            .params
            .iter()
            .map(|t| self.export_c_type(*t).into())
            .collect();
        let fn_type = match r.ret {
            QiType::Void => self.ctx.void_type().fn_type(&param_c, false),
            other => self.export_c_type(other).fn_type(&param_c, false),
        };
        let wrapper = self
            .module
            .add_function(&r.c_sym, fn_type, Some(Linkage::External));
        if self.is_wasm_target() {
            let attr = self
                .ctx
                .create_string_attribute("wasm-export-name", &r.c_sym);
            wrapper.add_attribute(inkwell::attributes::AttributeLoc::Function, attr);
        }
        let bb = self.ctx.append_basic_block(wrapper, "entry");
        self.builder.position_at_end(bb);

        // C 实参 → Qi 值
        let mut forwarded: Vec<BasicMetadataValueEnum> = Vec::new();
        // 字符串形参在 C→Qi 时拷成 wrapper 拥有的 rc=1 堆串（qi_string_from_cstr）。
        // wrapper 是这些拷贝的所有者：inner 只借用，调用结束后须 ARC 释放，否则每次
        // 带字符串参数的导出调用泄漏一条串（QI_RC_REPORT 会看到 活跃字符串 累积）。
        let mut str_param_copies: Vec<BasicValueEnum> = Vec::new();
        for (i, pt) in r.params.iter().enumerate() {
            let a = wrapper
                .get_nth_param(i as u32)
                .ok_or_else(|| "缺导出形参".to_string())?;
            let v: BasicValueEnum = match pt {
                // C i64 → i1（内部 布尔 是 i1）
                QiType::Bool => {
                    let iv = a.into_int_value();
                    self.builder
                        .build_int_compare(inkwell::IntPredicate::NE, iv, i64t.const_zero(), "c2b")
                        .map_err(|e| e.to_string())?
                        .into()
                }
                // C char* → 拷进 Qi 拥有堆串（rc=1，带 magic header）
                QiType::String => {
                    let copyf = self
                        .module
                        .get_function("qi_string_from_cstr")
                        .ok_or_else(|| "运行时函数未声明: qi_string_from_cstr".to_string())?;
                    let copy = self
                        .builder
                        .build_call(copyf, &[a.into()], "cstr2qi")
                        .map_err(|e| e.to_string())?
                        .try_as_basic_value()
                        .basic()
                        .ok_or_else(|| "qi_string_from_cstr 未返回".to_string())?;
                    str_param_copies.push(copy);
                    copy
                }
                // 整数 / 浮点数 / 指针：原样
                _ => a,
            };
            forwarded.push(v.into());
        }

        let call = self
            .builder
            .build_call(inner, &forwarded, "qicall")
            .map_err(|e| e.to_string())?;

        // async 桥：inner 返回 `未来<T>`（future 指针）。阻塞 await 出 T 值，
        // 再走下面与同步完全一致的 C ABI 返回转换。await 在**外部宿主线程**上
        // 阻塞（qi_future_await_* → 全局 tokio block_on / block_in_place），
        // 外部线程阻塞自己无害；多外部线程各 await 各的 future，互不干扰。
        // 归一化到「同步 inner 返回」的表示：布尔→i1、字符串→Qi 拥有 rc 串、
        // 整数/浮点数→原值，好让后面的 match 分支原样复用。
        let res_val: Option<BasicValueEnum> = if r.is_async && r.ret != QiType::Void {
            let fut = call
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| "导出异步内部应返回未来指针".to_string())?;
            let unwrapped = self.export_await_unwrap(r.ret, fut)?;
            Some(unwrapped)
        } else {
            None
        };

        // wrapper 拥有的字符串形参拷贝：调用结束即释放（inner 若私藏会先 retain，
        // 释放的是 wrapper 这一份所有权）。字符串返回场景在 strdup 取出返回值**之后**
        // 再释放，规避「函数直接返回入参串」时提前归零导致 strdup 读已释放内存。
        macro_rules! free_str_args {
            () => {
                for c in &str_param_copies {
                    self.arc_release_str(*c);
                }
            };
        }

        // 同步取 inner 返回值；异步时已 await 解包到 结果值。
        macro_rules! take_ret {
            ($e:expr) => {
                match res_val {
                    Some(v) => v,
                    None => call
                        .try_as_basic_value()
                        .basic()
                        .ok_or_else(|| $e.to_string())?,
                }
            };
        }

        match r.ret {
            QiType::Void => {
                free_str_args!();
                self.builder.build_return(None).map_err(|e| e.to_string())?;
            }
            // 内部 i1 → C i64
            QiType::Bool => {
                let rv = take_ret!("导出内部应返回布尔").into_int_value();
                let w = self
                    .builder
                    .build_int_z_extend(rv, i64t, "b2i64")
                    .map_err(|e| e.to_string())?;
                free_str_args!();
                self.builder
                    .build_return(Some(&w))
                    .map_err(|e| e.to_string())?;
            }
            // Qi 拥有串 → strdup 交给 C（C free），再 ARC 释放 Qi 串。
            QiType::String => {
                let qs = take_ret!("导出内部应返回字符串");
                let strdup = self.get_strdup_fn();
                let cptr = self
                    .builder
                    .build_call(strdup, &[qs.into()], "strdup")
                    .map_err(|e| e.to_string())?
                    .try_as_basic_value()
                    .basic()
                    .ok_or_else(|| "strdup 未返回".to_string())?;
                self.arc_release_str(qs); // ARC 关时 no-op
                free_str_args!(); // strdup 已取出返回值，此刻释放入参拷贝安全
                self.builder
                    .build_return(Some(&cptr))
                    .map_err(|e| e.to_string())?;
            }
            // 整数 / 浮点数 / 指针：原样
            _ => {
                let rv = take_ret!("导出内部应有返回值");
                free_str_args!();
                self.builder
                    .build_return(Some(&rv))
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    /// async 桥：阻塞 await 一个 future 指针，取回标量 T，并 free 掉 future 本体。
    /// 返回值归一化到「同步 inner 返回」的表示（布尔→i1，其余原样），供包装的
    /// C ABI 返回转换原样复用。
    fn export_await_unwrap(
        &mut self,
        scalar: QiType,
        fut: BasicValueEnum<'ctx>,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        let ffi = match scalar {
            QiType::Int => "qi_future_await_i64",
            QiType::Float => "qi_future_await_f64",
            QiType::Bool => "qi_future_await_bool",
            QiType::String => "qi_future_await_string",
            _ => return Err("导出异步返回类型无对应 await".to_string()),
        };
        let awaitf = self
            .module
            .get_function(ffi)
            .ok_or_else(|| format!("future 运行时未声明: {}", ffi))?;
        let mut v = self
            .builder
            .build_call(awaitf, &[fut.into()], "await")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "await 未返回".to_string())?;
        // await_bool 回来是 i32，截回 i1 以复用同步 布尔 分支（它再 zext 到 i64）
        if scalar == QiType::Bool {
            v = self
                .builder
                .build_int_truncate(v.into_int_value(), self.ctx.bool_type(), "b2i1")
                .map_err(|e| e.to_string())?
                .into();
        }
        // await 出值后 free future 本体（避免每次异步导出调用泄漏一个 Future Box）。
        // 字符串 payload 已被 await_string 拷成新 rc 串；ptr payload 我们没用
        // await_ptr（未 take），此处按 future_free 内部逻辑安全回收。
        let freef = self.get_future_free_fn();
        self.builder
            .build_call(freef, &[fut.into()], "")
            .map_err(|e| e.to_string())?;
        Ok(v)
    }

    fn get_future_free_fn(&self) -> FunctionValue<'ctx> {
        if let Some(f) = self.module.get_function("qi_future_free") {
            return f;
        }
        let ptrt = self.ctx.ptr_type(AddressSpace::default());
        self.module.add_function(
            "qi_future_free",
            self.ctx.void_type().fn_type(&[ptrt.into()], false),
            None,
        )
    }

    fn get_strdup_fn(&self) -> FunctionValue<'ctx> {
        if let Some(f) = self.module.get_function("strdup") {
            return f;
        }
        let ptrt = self.ctx.ptr_type(AddressSpace::default());
        self.module
            .add_function("strdup", ptrt.fn_type(&[ptrt.into()], false), None)
    }

    /// emit 一个 @llvm.global_ctors 项：库加载时自动 qi_runtime_initialize()。
    /// 使导出函数首次被 C 调用前运行时已就绪（协程/ARC/打印可用），C 侧无需手动 init。
    fn emit_runtime_ctor(&mut self) -> Result<(), String> {
        if self.module.get_function("qi_lib_ctor").is_some() {
            return Ok(());
        }
        let i32t = self.ctx.i32_type();
        let ptrt = self.ctx.ptr_type(AddressSpace::default());

        let initf = self
            .module
            .get_function("qi_runtime_initialize")
            .unwrap_or_else(|| {
                self.module
                    .add_function("qi_runtime_initialize", i32t.fn_type(&[], false), None)
            });

        // ctor 函数：void()（internal linkage，只被 global_ctors 引用）
        let ctor = self.module.add_function(
            "qi_lib_ctor",
            self.ctx.void_type().fn_type(&[], false),
            Some(Linkage::Internal),
        );
        let bb = self.ctx.append_basic_block(ctor, "entry");
        let stored = self.builder.get_insert_block();
        self.builder.position_at_end(bb);
        self.builder
            .build_call(initf, &[], "")
            .map_err(|e| e.to_string())?;
        self.builder.build_return(None).map_err(|e| e.to_string())?;
        if let Some(b) = stored {
            self.builder.position_at_end(b);
        }

        // @llvm.global_ctors = appending [ { i32 priority, void()* ctor, i8* data } ]
        let entry_ty = self
            .ctx
            .struct_type(&[i32t.into(), ptrt.into(), ptrt.into()], false);
        let entry_val = entry_ty.const_named_struct(&[
            i32t.const_int(65535, false).into(),
            ctor.as_global_value().as_pointer_value().into(),
            ptrt.const_null().into(),
        ]);
        let arr_ty = entry_ty.array_type(1);
        let arr_val = entry_ty.const_array(&[entry_val]);
        let g = self.module.add_global(arr_ty, None, "llvm.global_ctors");
        g.set_linkage(Linkage::Appending);
        g.set_initializer(&arr_val);
        Ok(())
    }
}
