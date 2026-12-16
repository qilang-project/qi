//! 函数值 / 函数指针 / 真闭包 / 间接调用 —— fat 对象 ABI（与 closure_ffi.rs 一致）。
//!
//! 统一表示：**所有函数值都是 fat 对象指针** `[fn_ptr@slot0, cap@slot1..]`。
//! 调用约定：`f = qi_closure_get_fn(obj); f(obj, 用户参数...)`（obj 恒为首参）。
//!
//! - 顶层函数当值：生成 trampoline `__tramp_<mangled>(env, args...) { call <mangled>(args...) }`
//!   吃掉首个 env 参，再 `qi_closure_create(tramp, 0)`。
//! - 真闭包 `闭包(...)`：扫自由变量 → 合成 `__closure_N(env, args...)`（序言从 env 读捕获注入
//!   同名局部）→ `qi_closure_create(__closure_N, num_caps)` + 逐个 set 捕获值。
//! - 间接调用：局部/全局/参数变量持 fat obj → fat call。

pub(super) mod cycle;
use super::type_check::FnSignature;
use super::types::QiType;
use super::CodegenBackend;
use crate::parser::ast::{AstNode, ClosureExpression};
use inkwell::types::{BasicMetadataTypeEnum, BasicType};
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, PointerValue};
use std::collections::HashSet;

/// 待合成的闭包：合成函数所需的全部信息（表达式位置先登记，末尾统一生成体）。
pub(super) struct PendingClosure {
    pub 符号名: String,
    pub 参数类型: Vec<QiType>,
    pub 参数名: Vec<String>,
    pub 返回类型: QiType,
    pub 捕获: Vec<(String, QiType)>,
    /// 弱捕获名单（`闭包 [弱 x]`）：这些名字的捕获走 unowned 语义 ——
    /// 不 retain、env dtor 不 release、闭包体出口不 release，用于打破引用环。
    pub 弱名单: std::collections::HashSet<String>,
    pub body: Vec<AstNode>,
    /// 登记闭包时所在的包（体在末尾统一合成，须还原包上下文才能解析本包结构体/函数）。
    pub 包: Option<String>,
    /// 闭包表达式在源码里的位置（DISubprogram 的声明行）。
    pub span: crate::lexer::tokens::Span,
    /// 登记闭包时所在的源文件。体在所有函数之后统一合成，那时 后端.当前文件
    /// 早已翻到别的文件了 —— 不带着走，行号会算到另一个文件的同一行上去。
    pub 文件: Option<String>,
    /// 调试用显示名，形如 `累加·闭包3`。backtrace 里只看到 `__closure_3`
    /// 是查不出「这是谁的闭包」的，尤其一个函数里挂了好几个回调时。
    pub 显示名: String,
}

impl<'ctx> CodegenBackend<'ctx> {
    /// 标识符作为函数值：不是变量但是顶层函数 → box 成 fat obj（带 trampoline）。
    pub(super) fn ident_as_fn_value(
        &mut self,
        name: &str,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        if self.变量表.contains_key(name) || self.全局变量表.contains_key(name) {
            return Ok(None);
        }
        let t = match self.符号.fn_as_value(name) {
            Some(t) => t,
            None => return Ok(None),
        };
        // 重载函数当值会有歧义（不知道取哪个元数的那个）—— 直接报错。
        if let Some(集) = self.符号.overload_set(name) {
            if 集.len() > 1 {
                return Err(format!(
                    "重载函数「{}」不能作为函数值/指针传递（有多个元数版本，无法确定取哪个）。请改名区分，或包装成闭包。",
                    name
                ));
            }
        }
        let idx = t
            .fn_value_index()
            .ok_or_else(|| "函数值索引缺失".to_string())?;
        let sig = self
            .符号
            .fn_value_sig(idx)
            .cloned()
            .ok_or_else(|| "函数值签名缺失".to_string())?;
        // 目标真函数符号：当前包优先，否则任意包，否则裸符号（按该函数形参个数 mangle）
        let mangled = self.resolve_fn_symbol_name(name, sig.参数.len());
        let tramp = self.emit_trampoline(&mangled, &sig)?;
        // 顶层函数无捕获 → 走不朽单例缓存（qi_closure_intern）：同一函数全程序共享一个
        // 闭包、不重复分配、不朽不计泄漏。免了「存进指针列表(图/工具注册表)漏闭包」。
        let intern = self.module.get_function("qi_closure_intern").unwrap();
        let cs = self
            .builder
            .build_call(intern, &[tramp.into()], "clo.intern")
            .map_err(|e| e.to_string())?;
        let obj = cs
            .try_as_basic_value()
            .basic()
            .map(|v| v.into_pointer_value())
            .ok_or_else(|| "closure_intern 未返回".to_string())?;
        Ok(Some((obj.into(), t)))
    }

    /// 找一个顶层函数的实际 LLVM 符号名（当前包 → destructure 导入来源包 →
    /// 全局唯一定义包 → 裸）。多包同名不猜（与 尝试解析用户函数 同规则）。
    fn resolve_fn_symbol_name(&self, name: &str, 元数: usize) -> String {
        let 当前 = super::pkg_symbol_name(self.当前包.as_deref(), name, 元数);
        if self.module.get_function(&当前).is_some() {
            return 当前;
        }
        // 模块路径 ≠ 真实包名（见 符号表::导入来源候选），全路径/各段逐个试
        for src in self.符号.import_source_candidates(name) {
            let sym = super::pkg_symbol_name(Some(&src), name, 元数);
            if self.module.get_function(&sym).is_some() {
                return sym;
            }
        }
        if let [唯一] = self.符号.fn_candidate_pkgs(name).as_slice() {
            let sym = super::pkg_symbol_name(Some(唯一), name, 元数);
            if self.module.get_function(&sym).is_some() {
                return sym;
            }
        }
        super::pkg_symbol_name(None, name, 元数)
    }

    /// 闭包的调试显示名：`<外层函数中文名>·闭包<编号>`。
    /// 外层名取自调试上下文（关调试信息时没有）—— 那种情况下退回合成符号，
    /// 反正也不生成 DISubprogram。
    fn closure_display_name(&self, 编号: u32) -> String {
        match self.dbg_current_fn_name() {
            Some(外) => format!("{}·闭包{}", 外, 编号),
            None => format!("__closure_{}", 编号),
        }
    }

    /// 真闭包表达式 → 合成函数 + fat obj + 填捕获。
    pub(super) fn emit_closure_expr(
        &mut self,
        c: &ClosureExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        // 参数类型/名
        let 参数类型: Vec<QiType> = c
            .parameters
            .iter()
            .map(|p| {
                p.type_annotation
                    .as_ref()
                    .map(|t| self.符号.resolve_type(t))
                    .unwrap_or(QiType::整数)
            })
            .collect();
        let 参数名: Vec<String> = c.parameters.iter().map(|p| p.name.clone()).collect();
        let 返回类型 = c
            .return_type
            .as_ref()
            .map(|t| self.符号.resolve_type(t))
            .unwrap_or(QiType::空);

        // 扫自由变量（捕获）：body 里引用、且当前 变量表 有记录、非参数/非 body 内声明/非函数/非模块。
        let mut 参数集: HashSet<String> = 参数名.iter().cloned().collect();
        let mut 本地声明: HashSet<String> = HashSet::new();
        for s in &c.body {
            self.collect_local_decls(s, &mut 本地声明);
        }
        let mut 自由: Vec<String> = Vec::new();
        let mut 已见: HashSet<String> = HashSet::new();
        for s in &c.body {
            self.collect_free_idents(s, &参数集, &本地声明, &mut 自由, &mut 已见);
        }
        参数集.clear();
        // 只保留当前作用域里确有记录的（捕获值）
        let 捕获: Vec<(String, QiType)> = 自由
            .into_iter()
            .filter_map(|n| self.变量表.get(&n).map(|(_, t)| (n, *t)))
            .collect();

        // 弱捕获名单（用户 `[弱 x]` 标注且确实被自动捕获的）。
        let 弱名单: std::collections::HashSet<String> = c
            .weak_captures
            .iter()
            .filter(|n| 捕获.iter().any(|(名, _)| 名 == *n))
            .cloned()
            .collect();

        // 登记函数值签名
        let sig = FnSignature {
            参数: 参数类型.clone(),
            返回: 返回类型,
        };
        let idx = self.符号.register_fn_value_sig(sig);

        // 生成唯一符号，登记到待合成列表
        let 编号 = self.闭包计数;
        let 符号名 = format!("__closure_{}", 编号);
        self.闭包计数 += 1;
        let 显示名 = self.closure_display_name(编号);
        self.pending_closures.push(PendingClosure {
            符号名: 符号名.clone(),
            参数类型,
            参数名,
            返回类型,
            捕获: 捕获.clone(),
            弱名单: 弱名单.clone(),
            body: c.body.clone(),
            包: self.当前包.clone(),
            span: c.span,
            文件: self.当前文件.clone(),
            显示名,
        });

        // 声明合成函数原型（body 稍后生成），建 fat obj
        let fn_val =
            self.declare_closure_proto(&符号名, &捕获, self.pending_closures.last().unwrap())?;
        // 0 捕获闭包 = 无状态单例（如 工具适配 生成的适配器）→ 走不朽单例缓存，
        // 免「存进注册表/列表无人释放」的闭包泄漏；带捕获的按实例正常建。
        let obj = if 捕获.is_empty() {
            let intern = self.module.get_function("qi_closure_intern").unwrap();
            let cs = self
                .builder
                .build_call(intern, &[fn_val.into()], "clo.intern")
                .map_err(|e| e.to_string())?;
            cs.try_as_basic_value()
                .basic()
                .map(|v| v.into_pointer_value())
                .ok_or_else(|| "closure_intern 未返回".to_string())?
        } else {
            self.create_closure_obj(fn_val, 捕获.len() as u64)?
        };

        // 填捕获：从当前作用域 load 值 → qi_closure_set_int/set_ptr
        for (i, (名, t)) in 捕获.iter().enumerate() {
            let (ptr, _) = self
                .变量表
                .get(名)
                .cloned()
                .ok_or_else(|| format!("捕获变量 {} 缺失", 名))?;
            let llvmt = self
                .llvm_basic_type(*t)
                .unwrap_or_else(|| self.ctx.i64_type().into());
            let v = self
                .builder
                .build_load(llvmt, ptr, 名)
                .map_err(|e| e.to_string())?;
            // ARC：RC 值（字符串/结构体/数组/闭包）捕获进闭包 env（借用 load）
            // → retain（env 持有一份；env 归零时由下面挂的 dtor 级联归还）。
            // 弱捕获（unowned）：不 retain —— env 不顶住对象计数，环被打破。
            if !弱名单.contains(名) {
                self.arc_retain_any(v, *t);
            }
            self.closure_store_slot(obj, i as u64, v, *t)?;
        }
        // ARC（E1）：有 强 RC 捕获 → 合成 env dtor 并挂到 fat obj（refcount 归零
        // 时 runtime 调 dtor 释放捕获，再 free env 本体）。弱捕获不入 dtor（未 retain）。
        self.arc_attach_env_dtor(obj, &符号名, &捕获, &弱名单)?;

        Ok((obj.into(), QiType::函数值(idx)))
    }

    /// 把一段语句体合成为 **nullary 闭包**（无参无返回），返回其 fat obj 指针。
    /// 复用闭包机制：扫自由变量 → 登记待合成闭包（body 稍后统一生成）→ 建 fat obj + 填捕获。
    /// 供 `启动`（协程）复用：协程体就是执行某表达式并丢弃结果。
    pub(super) fn synth_nullary_closure(
        &mut self,
        body: Vec<AstNode>,
        span: crate::lexer::tokens::Span,
    ) -> Result<PointerValue<'ctx>, String> {
        // 扫自由变量（捕获）：body 内引用、且当前作用域确有记录、非 body 内声明。
        let 空参: HashSet<String> = HashSet::new();
        let mut 本地声明: HashSet<String> = HashSet::new();
        for s in &body {
            self.collect_local_decls(s, &mut 本地声明);
        }
        let mut 自由: Vec<String> = Vec::new();
        let mut 已见: HashSet<String> = HashSet::new();
        for s in &body {
            self.collect_free_idents(s, &空参, &本地声明, &mut 自由, &mut 已见);
        }
        let 捕获: Vec<(String, QiType)> = 自由
            .into_iter()
            .filter_map(|n| self.变量表.get(&n).map(|(_, t)| (n, *t)))
            .collect();

        let 编号 = self.闭包计数;
        let 符号名 = format!("__closure_{}", 编号);
        self.闭包计数 += 1;
        let 显示名 = self.closure_display_name(编号);
        self.pending_closures.push(PendingClosure {
            符号名: 符号名.clone(),
            参数类型: Vec::new(),
            参数名: Vec::new(),
            返回类型: QiType::空,
            捕获: 捕获.clone(),
            弱名单: std::collections::HashSet::new(), // nullary 协程闭包无捕获列表语法
            body,
            包: self.当前包.clone(),
            span,
            文件: self.当前文件.clone(),
            显示名,
        });

        let fn_val =
            self.declare_closure_proto(&符号名, &捕获, self.pending_closures.last().unwrap())?;
        let obj = self.create_closure_obj(fn_val, 捕获.len() as u64)?;

        for (i, (名, t)) in 捕获.iter().enumerate() {
            let (ptr, _) = self
                .变量表
                .get(名)
                .cloned()
                .ok_or_else(|| format!("捕获变量 {} 缺失", 名))?;
            let llvmt = self
                .llvm_basic_type(*t)
                .unwrap_or_else(|| self.ctx.i64_type().into());
            let v = self
                .builder
                .build_load(llvmt, ptr, 名)
                .map_err(|e| e.to_string())?;
            // ARC：RC 捕获（含 spawn/协程捕获 —— 发送即转移）→ retain，
            // 同 生成闭包表达式
            self.arc_retain_any(v, *t);
            self.closure_store_slot(obj, i as u64, v, *t)?;
        }
        // ARC（E1）：挂 env dtor（goroutine 跑完 qi_go_tramp 尾部 release env
        // → 归零时级联释放捕获）。nullary 闭包无弱捕获。
        self.arc_attach_env_dtor(obj, &符号名, &捕获, &std::collections::HashSet::new())?;
        Ok(obj)
    }

    /// ARC（E1）：为闭包 env 合成析构函数 `qi.env.drop.<闭包符号名>` 并挂到
    /// fat obj 末槽（qi_closure_set_dtor）。dtor 只负责释放 RC 捕获槽 ——
    /// dec / free 本体由 runtime 的 qi_closure_release 统一管。
    /// 无 RC 捕获 / ARC 关 → 不合成不挂（dtor 槽保持 0，release 直接 free）。
    fn arc_attach_env_dtor(
        &mut self,
        obj: PointerValue<'ctx>,
        闭包符号名: &str,
        捕获: &[(String, QiType)],
        弱名单: &std::collections::HashSet<String>,
    ) -> Result<(), String> {
        if !self.arc_enabled() {
            return Ok(());
        }
        // 弱捕获（unowned）不入 dtor —— 填槽时未 retain，dtor 释放会 over-release。
        let rc捕获: Vec<(usize, QiType)> = 捕获
            .iter()
            .enumerate()
            .filter(|(_, (名, t))| super::ownership::is_rc_type(*t) && !弱名单.contains(名))
            .map(|(i, (_, t))| (i, *t))
            .collect();
        if rc捕获.is_empty() {
            return Ok(());
        }

        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let i64t = self.ctx.i64_type();
        let dtor名 = format!("qi.env.drop.{}", 闭包符号名);
        let dtor = match self.module.get_function(&dtor名) {
            Some(f) => f,
            None => {
                let f = self.module.add_function(
                    &dtor名,
                    self.ctx.void_type().fn_type(&[ptrt.into()], false),
                    None,
                );
                // 生成 dtor 体（保存/恢复 builder 插入点，与 生成trampoline 同法）
                let 保存 = self.builder.get_insert_block();
                // 合成函数无 DISubprogram，位置要摘下再放回（见 调试信息.rs）
                let 调试位置 = self.dbg_suspend_loc();
                let entry = self.ctx.append_basic_block(f, "entry");
                self.builder.position_at_end(entry);
                let env = f.get_nth_param(0).unwrap().into_pointer_value();
                let getp = self.module.get_function("qi_closure_get_ptr").unwrap();
                for (i, t) in &rc捕获 {
                    let idxv = i64t.const_int(*i as u64, false);
                    let v = self
                        .builder
                        .build_call(getp, &[env.into(), idxv.into()], "cap")
                        .map_err(|e| e.to_string())?
                        .try_as_basic_value()
                        .basic()
                        .ok_or_else(|| "get_ptr 未返回".to_string())?;
                    self.arc_release_any(v, *t);
                }
                self.builder.build_return(None).map_err(|e| e.to_string())?;
                if let Some(bb) = 保存 {
                    self.builder.position_at_end(bb);
                }
                self.dbg_restore_loc(调试位置);
                f
            }
        };

        let set = self
            .module
            .get_function("qi_closure_set_dtor")
            .ok_or_else(|| "运行时函数未声明: qi_closure_set_dtor".to_string())?;
        self.builder
            .build_call(
                set,
                &[obj.into(), dtor.as_global_value().as_pointer_value().into()],
                "",
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 间接调用（fat call）：callee 是持 fat obj 的变量/全局/参数。
    pub(super) fn try_indirect_call(
        &mut self,
        callee: &str,
        arguments: &[AstNode],
    ) -> Result<Option<Option<(BasicValueEnum<'ctx>, QiType)>>, String> {
        // 定位 fat obj 指针 + 函数值签名
        let (obj_ptr, sig) = if let Some((ptr, t)) = self.变量表.get(callee).cloned() {
            match t.fn_value_index() {
                Some(idx) => {
                    let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
                    let obj = self
                        .builder
                        .build_load(ptrt, ptr, callee)
                        .map_err(|e| e.to_string())?
                        .into_pointer_value();
                    (obj, self.符号.fn_value_sig(idx).cloned().unwrap())
                }
                None => return Ok(None),
            }
        } else if let Some((g, t)) = self.全局变量表.get(callee).map(|(g, t)| (*g, *t)) {
            match t.fn_value_index() {
                Some(idx) => {
                    let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
                    let obj = self
                        .builder
                        .build_load(ptrt, g.as_pointer_value(), callee)
                        .map_err(|e| e.to_string())?
                        .into_pointer_value();
                    (obj, self.符号.fn_value_sig(idx).cloned().unwrap())
                }
                None => return Ok(None),
            }
        } else {
            return Ok(None);
        };

        let r = self.emit_fat_call(obj_ptr, &sig, arguments)?;
        Ok(Some(r))
    }

    /// fat 调用：`f = qi_closure_get_fn(obj); f(obj, args...)`。
    pub(super) fn emit_fat_call(
        &mut self,
        obj: PointerValue<'ctx>,
        sig: &FnSignature,
        arguments: &[AstNode],
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        let getfn = self.module.get_function("qi_closure_get_fn").unwrap();
        let fptr = self
            .builder
            .build_call(getfn, &[obj.into()], "getfn")
            .map_err(|e| e.to_string())?
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| "get_fn 未返回".to_string())?
            .into_pointer_value();

        // fn 类型：ret (ptr env, 参数...)
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let mut 参数llvm: Vec<BasicMetadataTypeEnum> = vec![ptrt.into()];
        for t in &sig.参数 {
            参数llvm.push(
                self.llvm_basic_type(*t)
                    .map(|b| b.into())
                    .unwrap_or_else(|| self.ctx.i64_type().into()),
            );
        }
        let fn_type = match self.llvm_basic_type(sig.返回) {
            Some(rt) => rt.fn_type(&参数llvm, false),
            None => self.ctx.void_type().fn_type(&参数llvm, false),
        };

        let mut args: Vec<BasicMetadataValueEnum> = vec![obj.into()];
        let mut 弧待释放: Vec<(BasicValueEnum, QiType)> = Vec::new();
        for (i, a) in arguments.iter().enumerate() {
            let (mut v, at) = self
                .emit_expr(a)?
                .ok_or_else(|| "fat 调用实参无值".to_string())?;
            // ARC：实参借用传递，OWNED RC 临时调用后释放。结构体/数组要求
            // 形参声明类型也是 RC（否则被调方不套 retain 纪律 —— 保守不释放）。
            let 形参rc = sig
                .参数
                .get(i)
                .map(|pt| super::ownership::is_rc_type(*pt))
                .unwrap_or(false);
            let 可释放 = match at {
                QiType::字符串 => self.expr_owns_str(a),
                QiType::结构体(_) | QiType::数组(_) | QiType::字典(_) | QiType::函数值(_) => {
                    形参rc && self.expr_owns_rc(a, at)
                }
                _ => false,
            };
            if self.arc_enabled() && v.is_pointer_value() && 可释放 {
                弧待释放.push((v, at));
            }
            if let Some(pt) = sig.参数.get(i) {
                if pt.is_float() && !at.is_float() {
                    v = self
                        .builder
                        .build_signed_int_to_float(
                            v.into_int_value(),
                            self.ctx.f64_type(),
                            "sitofp",
                        )
                        .map_err(|e| e.to_string())?
                        .into();
                }
            }
            args.push(v.into());
        }

        let cs = self
            .builder
            .build_indirect_call(fn_type, fptr, &args, "fatcall")
            .map_err(|e| e.to_string())?;
        for (v, vt) in 弧待释放 {
            self.arc_release_any(v, vt);
        }
        match cs.try_as_basic_value().basic() {
            Some(v) => Ok(Some((v, sig.返回))),
            None => Ok(None),
        }
    }

    /// 生成所有待合成闭包的函数体（循环到清空；闭包体内可能再产生闭包）。
    pub(super) fn synth_pending_closures(&mut self) -> Result<(), String> {
        while let Some(cl) = self.pending_closures.pop() {
            self.synth_one_closure(cl)?;
        }
        Ok(())
    }

    // ───────── 内部工具 ─────────

    /// 为顶层函数生成 trampoline（吃掉 env 首参，转发到真函数）。幂等。
    fn emit_trampoline(
        &mut self,
        mangled: &str,
        sig: &FnSignature,
    ) -> Result<PointerValue<'ctx>, String> {
        let tramp_name = format!("__tramp_{}", mangled);
        if let Some(f) = self.module.get_function(&tramp_name) {
            return Ok(f.as_global_value().as_pointer_value());
        }
        let real = self
            .module
            .get_function(mangled)
            .ok_or_else(|| format!("trampoline 目标缺失: {}", mangled))?;

        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let mut 参数llvm: Vec<BasicMetadataTypeEnum> = vec![ptrt.into()];
        for t in &sig.参数 {
            参数llvm.push(
                self.llvm_basic_type(*t)
                    .map(|b| b.into())
                    .unwrap_or_else(|| self.ctx.i64_type().into()),
            );
        }
        let fn_type = match self.llvm_basic_type(sig.返回) {
            Some(rt) => rt.fn_type(&参数llvm, false),
            None => self.ctx.void_type().fn_type(&参数llvm, false),
        };
        let tramp = self.module.add_function(&tramp_name, fn_type, None);

        // 保存 builder 位置，生成 tramp 体，再恢复
        let 保存 = self.builder.get_insert_block();
        // 合成函数无 DISubprogram，位置要摘下再放回（见 调试信息.rs）
        let 调试位置 = self.dbg_suspend_loc();
        let entry = self.ctx.append_basic_block(tramp, "entry");
        self.builder.position_at_end(entry);

        // 转发 args（跳过 env=param0）
        let mut fwd: Vec<BasicMetadataValueEnum> = Vec::new();
        for i in 0..sig.参数.len() {
            let p = tramp
                .get_nth_param((i + 1) as u32)
                .ok_or_else(|| "trampoline 缺形参".to_string())?;
            fwd.push(p.into());
        }
        let cs = self
            .builder
            .build_call(real, &fwd, "fwd")
            .map_err(|e| e.to_string())?;
        match cs.try_as_basic_value().basic() {
            Some(v) => {
                self.builder
                    .build_return(Some(&v))
                    .map_err(|e| e.to_string())?;
            }
            None => {
                self.builder.build_return(None).map_err(|e| e.to_string())?;
            }
        }

        if let Some(bb) = 保存 {
            self.builder.position_at_end(bb);
        }
        self.dbg_restore_loc(调试位置);
        Ok(tramp.as_global_value().as_pointer_value())
    }

    /// 声明闭包合成函数原型：ret (ptr env, 参数...)。
    fn declare_closure_proto(
        &self,
        符号名: &str,
        _捕获: &[(String, QiType)],
        cl: &PendingClosure,
    ) -> Result<PointerValue<'ctx>, String> {
        if let Some(f) = self.module.get_function(符号名) {
            return Ok(f.as_global_value().as_pointer_value());
        }
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let mut 参数llvm: Vec<BasicMetadataTypeEnum> = vec![ptrt.into()];
        for t in &cl.参数类型 {
            参数llvm.push(
                self.llvm_basic_type(*t)
                    .map(|b| b.into())
                    .unwrap_or_else(|| self.ctx.i64_type().into()),
            );
        }
        let fn_type = match self.llvm_basic_type(cl.返回类型) {
            Some(rt) => rt.fn_type(&参数llvm, false),
            None => self.ctx.void_type().fn_type(&参数llvm, false),
        };
        let f = self.module.add_function(符号名, fn_type, None);
        Ok(f.as_global_value().as_pointer_value())
    }

    /// 生成一个闭包的函数体（序言从 env 读捕获注入同名局部 + body）。
    fn synth_one_closure(&mut self, cl: PendingClosure) -> Result<(), String> {
        let func = self
            .module
            .get_function(&cl.符号名)
            .ok_or_else(|| format!("闭包原型缺失: {}", cl.符号名))?;

        // 保存 builder / 变量表 / 返回类型 / try 深度 / 包上下文（合成函数独立环境）
        let 保存位置 = self.builder.get_insert_block();
        let 保存变量 = std::mem::take(&mut self.变量表);
        let 保存弱局部 = std::mem::take(&mut self.弱局部);
        let 保存遮蔽栈 = std::mem::take(&mut self.作用域遮蔽栈);
        let 保存隐藏槽 = std::mem::take(&mut self.弧隐藏引用计数槽);
        let saved_defers = std::mem::take(&mut self.defer_stack);
        let saved_in_defer = self.in_defer;
        self.in_defer = false;
        let 保存返回 = self.当前返回类型;
        let 保存try深度 = self.try深度;
        let 保存包 = self.当前包.clone();
        let 保存文件 = self.当前文件.clone();
        self.set_current_pkg(cl.包.clone());
        // 调试信息按「登记闭包时那个文件」算行号 —— 体是在所有函数之后统一
        // 合成的，此刻 当前文件 指向最后处理的那个模块，用它算行号会串文件。
        self.当前文件 = cl.文件.clone();

        self.符号.enter_scope();
        self.当前返回类型 = cl.返回类型;
        self.try深度 = 0; // E4：闭包体的异常 frame 独立平衡

        let entry = self.ctx.append_basic_block(func, "entry");
        self.builder.position_at_end(entry);

        // 调试信息：闭包体也是用户写的代码，凭什么断不进去。DW_AT_name 用
        // 「外层·闭包N」这种人能读的形式，linkage name 仍是 __closure_N。
        // 这一句同时把 builder 的调试位置设到闭包声明行 —— 下面 剖析入口 /
        // 闭包读槽 里的 call 靠它满足 verifier 的「有 dbg 的函数里调用要带 !dbg」。
        self.dbg_enter_fn(
            func,
            &cl.显示名,
            &cl.符号名,
            cl.span,
            &cl.参数类型,
            cl.返回类型,
        );

        // 剖析：序言计时（QI_PROF 关时空操作），显示名 = 闭包合成符号（__closure_N，天然唯一）
        let 剖析显示名 = cl.符号名.clone();
        self.prof_enter(&剖析显示名)?;

        let env = func.get_nth_param(0).unwrap().into_pointer_value();

        // 从 env 读捕获 → alloca 同名局部
        for (i, (名, t)) in cl.捕获.iter().enumerate() {
            let 是弱 = cl.弱名单.contains(名);
            let v = self.closure_load_slot(env, i as u64, *t)?;
            let llvmt = self
                .llvm_basic_type(*t)
                .unwrap_or_else(|| self.ctx.i64_type().into());
            let a = self
                .builder
                .build_alloca(llvmt, 名)
                .map_err(|e| e.to_string())?;
            self.builder.build_store(a, v).map_err(|e| e.to_string())?;
            // ARC：RC 捕获（env 里的借用）落地进局部槽 → retain，与出口释放平衡。
            // 弱捕获（unowned）：不 retain，且记入 弱局部 让出口 弧释放局部 跳过它
            // —— 借裸指针用，不参与计数，对象存活由环结构（持有者活着闭包才被调）保证。
            if 是弱 {
                self.弱局部.insert(名.clone());
            } else {
                self.arc_retain_any(v, *t);
            }
            // 捕获在 lldb 里当普通局部变量看 —— 它确实就是个局部槽，
            // 只是初值来自 env。不登记的话闭包帧里空空如也。
            self.dbg_local_var(名, *t, a, cl.span, None);
            self.变量表.insert(名.clone(), (a, *t));
            self.符号.declare_var(名, *t);
        }

        // 参数（从 param1.. 落地）
        for (i, 名) in cl.参数名.iter().enumerate() {
            let t = cl.参数类型.get(i).copied().unwrap_or(QiType::整数);
            let llvmt = self
                .llvm_basic_type(t)
                .unwrap_or_else(|| self.ctx.i64_type().into());
            let a = self
                .builder
                .build_alloca(llvmt, 名)
                .map_err(|e| e.to_string())?;
            let p = func
                .get_nth_param((i + 1) as u32)
                .ok_or_else(|| "闭包缺形参".to_string())?;
            self.builder.build_store(a, p).map_err(|e| e.to_string())?;
            // ARC：RC 参数（借用）→ retain，与出口释放平衡
            self.arc_retain_any(p, t);
            // 形参序号是 1-based（env 是隐藏首参，不算用户形参）。
            self.dbg_local_var(名, t, a, cl.span, Some(i as u32 + 1));
            self.变量表.insert(名.clone(), (a, t));
            self.符号.declare_var(名, t);
        }

        for stmt in &cl.body {
            self.emit_stmt(stmt, func)?;
            if self.cur_block_terminated() {
                break;
            }
        }
        if !self.cur_block_terminated() {
            self.emit_defers(func)?;
            self.prof_exit()?; // 剖析：闭包落底出口计时
            self.arc_release_locals()?; // ARC：闭包落底出口释放字符串局部
            match self.llvm_basic_type(cl.返回类型) {
                Some(rt) => {
                    let z = rt.const_zero();
                    self.builder
                        .build_return(Some(&z))
                        .map_err(|e| e.to_string())?;
                }
                None => {
                    self.builder.build_return(None).map_err(|e| e.to_string())?;
                }
            }
        }

        // 调试位置必须在离开闭包体时清掉：下一个闭包/合成函数继承这个作用域，
        // verifier 会报「!dbg attachment points at wrong subprogram」。
        self.dbg_leave_fn();

        self.符号.exit_scope();
        self.变量表 = 保存变量;
        self.弱局部 = 保存弱局部;
        self.作用域遮蔽栈 = 保存遮蔽栈;
        self.弧隐藏引用计数槽 = 保存隐藏槽;
        self.defer_stack = saved_defers;
        self.in_defer = saved_in_defer;
        self.当前返回类型 = 保存返回;
        self.try深度 = 保存try深度;
        self.set_current_pkg(保存包);
        self.当前文件 = 保存文件;
        if let Some(bb) = 保存位置 {
            self.builder.position_at_end(bb);
        }
        Ok(())
    }

    /// qi_closure_create(fn_ptr, num_caps) → fat obj ptr。
    fn create_closure_obj(
        &mut self,
        fn_ptr: PointerValue<'ctx>,
        num_caps: u64,
    ) -> Result<PointerValue<'ctx>, String> {
        let create = self.module.get_function("qi_closure_create").unwrap();
        let n = self.ctx.i64_type().const_int(num_caps, false);
        let cs = self
            .builder
            .build_call(create, &[fn_ptr.into(), n.into()], "clo")
            .map_err(|e| e.to_string())?;
        cs.try_as_basic_value()
            .basic()
            .map(|v| v.into_pointer_value())
            .ok_or_else(|| "closure_create 未返回".to_string())
    }

    /// 往 fat obj 填一个捕获槽（int 走 set_int，ptr 语义走 set_ptr）。
    fn closure_store_slot(
        &mut self,
        obj: PointerValue<'ctx>,
        idx: u64,
        v: BasicValueEnum<'ctx>,
        t: QiType,
    ) -> Result<(), String> {
        let idxv = self.ctx.i64_type().const_int(idx, false);
        if is_ptr_semantics(t) {
            let set = self.module.get_function("qi_closure_set_ptr").unwrap();
            let pv = if v.is_pointer_value() {
                v.into_pointer_value()
            } else {
                self.builder
                    .build_int_to_ptr(
                        v.into_int_value(),
                        self.ctx.ptr_type(inkwell::AddressSpace::default()),
                        "i2p",
                    )
                    .map_err(|e| e.to_string())?
            };
            self.builder
                .build_call(set, &[obj.into(), idxv.into(), pv.into()], "setp")
                .map_err(|e| e.to_string())?;
        } else {
            let set = self.module.get_function("qi_closure_set_int").unwrap();
            let iv = if v.is_int_value() {
                let iv = v.into_int_value();
                if iv.get_type().get_bit_width() != 64 {
                    self.builder
                        .build_int_z_extend(iv, self.ctx.i64_type(), "z")
                        .map_err(|e| e.to_string())?
                } else {
                    iv
                }
            } else {
                return Err("非整数捕获走了 int 槽".to_string());
            };
            self.builder
                .build_call(set, &[obj.into(), idxv.into(), iv.into()], "seti")
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// 从 fat obj 读一个捕获槽。
    fn closure_load_slot(
        &mut self,
        env: PointerValue<'ctx>,
        idx: u64,
        t: QiType,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        let idxv = self.ctx.i64_type().const_int(idx, false);
        if is_ptr_semantics(t) {
            let get = self.module.get_function("qi_closure_get_ptr").unwrap();
            let cs = self
                .builder
                .build_call(get, &[env.into(), idxv.into()], "getp")
                .map_err(|e| e.to_string())?;
            Ok(cs.try_as_basic_value().basic().unwrap())
        } else {
            let get = self.module.get_function("qi_closure_get_int").unwrap();
            let cs = self
                .builder
                .build_call(get, &[env.into(), idxv.into()], "geti")
                .map_err(|e| e.to_string())?;
            let mut v = cs.try_as_basic_value().basic().unwrap().into_int_value();
            // 布尔捕获：截回 i1
            if t == QiType::布尔 {
                v = self
                    .builder
                    .build_int_truncate(v, self.ctx.bool_type(), "trunc")
                    .map_err(|e| e.to_string())?;
            }
            Ok(v.into())
        }
    }

    // ───────── 自由变量扫描 ─────────

    fn collect_local_decls(&self, node: &AstNode, out: &mut HashSet<String>) {
        if let AstNode::变量声明(vd) = node {
            out.insert(vd.name.clone());
        }
    }

    #[allow(clippy::only_used_in_recursion)]
    fn collect_free_idents(
        &self,
        node: &AstNode,
        参数: &HashSet<String>,
        本地: &HashSet<String>,
        out: &mut Vec<String>,
        已见: &mut HashSet<String>,
    ) {
        match node {
            AstNode::标识符表达式(id) => {
                let n = &id.name;
                if 参数.contains(n) || 本地.contains(n) || 已见.contains(n) {
                    return;
                }
                // 只捕获当前作用域里确有的局部变量（函数名/模块名不捕获）
                if self.变量表.contains_key(n) {
                    已见.insert(n.clone());
                    out.push(n.clone());
                }
            }
            AstNode::二元操作表达式(b) => {
                self.collect_free_idents(&b.left, 参数, 本地, out, 已见);
                self.collect_free_idents(&b.right, 参数, 本地, out, 已见);
            }
            AstNode::一元操作表达式(u) => {
                self.collect_free_idents(&u.operand, 参数, 本地, out, 已见)
            }
            AstNode::字符串连接表达式(s) => {
                self.collect_free_idents(&s.left, 参数, 本地, out, 已见);
                self.collect_free_idents(&s.right, 参数, 本地, out, 已见);
            }
            AstNode::赋值表达式(a) => {
                self.collect_free_idents(&a.target, 参数, 本地, out, 已见);
                self.collect_free_idents(&a.value, 参数, 本地, out, 已见);
            }
            AstNode::函数调用表达式(c) => {
                // callee 也可能是被捕获的函数值变量
                if self.变量表.contains_key(&c.callee)
                    && !参数.contains(&c.callee)
                    && !本地.contains(&c.callee)
                    && !已见.contains(&c.callee)
                {
                    已见.insert(c.callee.clone());
                    out.push(c.callee.clone());
                }
                for a in &c.arguments {
                    self.collect_free_idents(a, 参数, 本地, out, 已见);
                }
            }
            AstNode::方法调用表达式(m) => {
                self.collect_free_idents(&m.object, 参数, 本地, out, 已见);
                for a in &m.arguments {
                    self.collect_free_idents(a, 参数, 本地, out, 已见);
                }
            }
            AstNode::间接调用表达式(ic) => {
                self.collect_free_idents(&ic.callee, 参数, 本地, out, 已见);
                for a in &ic.arguments {
                    self.collect_free_idents(a, 参数, 本地, out, 已见);
                }
            }
            AstNode::尝试传播表达式(tp) => {
                self.collect_free_idents(&tp.expression, 参数, 本地, out, 已见);
            }
            AstNode::空合并表达式(nc) => {
                self.collect_free_idents(&nc.left, 参数, 本地, out, 已见);
                self.collect_free_idents(&nc.right, 参数, 本地, out, 已见);
            }
            AstNode::延迟语句(d) => {
                for s in &d.body {
                    self.collect_free_idents(s, 参数, 本地, out, 已见);
                }
            }
            AstNode::元组字面量表达式(tup) => {
                for e in &tup.elements {
                    self.collect_free_idents(e, 参数, 本地, out, 已见);
                }
            }
            AstNode::数组切片表达式(sl) => {
                self.collect_free_idents(&sl.array, 参数, 本地, out, 已见);
                if let Some(s) = &sl.start {
                    self.collect_free_idents(s, 参数, 本地, out, 已见);
                }
                if let Some(e) = &sl.end {
                    self.collect_free_idents(e, 参数, 本地, out, 已见);
                }
            }
            AstNode::元组解构声明(td) => {
                self.collect_free_idents(&td.initializer, 参数, 本地, out, 已见);
            }
            AstNode::字段访问表达式(f) => {
                self.collect_free_idents(&f.object, 参数, 本地, out, 已见)
            }
            AstNode::表达式语句(e) => {
                self.collect_free_idents(&e.expression, 参数, 本地, out, 已见)
            }
            AstNode::返回语句(r) => {
                if let Some(v) = &r.value {
                    self.collect_free_idents(v, 参数, 本地, out, 已见);
                }
            }
            AstNode::变量声明(vd) => {
                if let Some(init) = &vd.initializer {
                    self.collect_free_idents(init, 参数, 本地, out, 已见);
                }
            }
            AstNode::如果语句(i) => {
                self.collect_free_idents(&i.condition, 参数, 本地, out, 已见);
                for s in &i.then_branch {
                    self.collect_free_idents(s, 参数, 本地, out, 已见);
                }
                if let Some(e) = &i.else_branch {
                    self.collect_free_idents(e, 参数, 本地, out, 已见);
                }
            }
            AstNode::当语句(w) => {
                self.collect_free_idents(&w.condition, 参数, 本地, out, 已见);
                for s in &w.body {
                    self.collect_free_idents(s, 参数, 本地, out, 已见);
                }
            }
            AstNode::对于语句(f) => {
                self.collect_free_idents(&f.range, 参数, 本地, out, 已见);
                for s in &f.body {
                    self.collect_free_idents(s, 参数, 本地, out, 已见);
                }
            }
            AstNode::块语句(b) => {
                for s in &b.statements {
                    self.collect_free_idents(s, 参数, 本地, out, 已见);
                }
            }
            // ── 下面这些原来全落在 `_ => {}` 里被吞掉 ──
            //
            // 漏一种节点，那种节点里用到的外层变量就不会被捕获，闭包体生成时
            // 报「未声明的变量」。最先撞上的是插值串：`"${我号}"` 是
            // 格式字符串表达式，变量只在 ${} 里出现时就漏捕 —— 而字符串一律写
            // 模板串是硬规则，写闭包的人必撞。其余几种（数组下标、数组/结构体
            // 字面量、类型转换、匹配、尝试…）是同一个洞，一并补上。
            //
            // 模式 / catch 绑定的名字不单独建模：这里只捕获外层确有的局部变量，
            // 多捕一个按值拷进来是无害的，漏捕才是 bug。
            AstNode::格式字符串表达式(f) => {
                for part in &f.parts {
                    if let crate::parser::ast::FormatStringPart::表达式 { expr, .. } = part {
                        self.collect_free_idents(expr, 参数, 本地, out, 已见);
                    }
                }
            }
            AstNode::类型转换表达式(t) => {
                self.collect_free_idents(&t.expression, 参数, 本地, out, 已见)
            }
            AstNode::数组访问表达式(a) => {
                self.collect_free_idents(&a.array, 参数, 本地, out, 已见);
                self.collect_free_idents(&a.index, 参数, 本地, out, 已见);
            }
            AstNode::数组字面量表达式(a) => {
                for e in &a.elements {
                    self.collect_free_idents(e, 参数, 本地, out, 已见);
                }
            }
            AstNode::结构体实例化表达式(s) => {
                for f in &s.fields {
                    self.collect_free_idents(&f.value, 参数, 本地, out, 已见);
                }
                if let Some(base) = &s.spread_base {
                    self.collect_free_idents(base, 参数, 本地, out, 已见);
                }
            }
            AstNode::数组创建表达式(a) => {
                self.collect_free_idents(&a.length, 参数, 本地, out, 已见)
            }
            AstNode::字典创建表达式(d) => {
                for (k, v) in &d.entries {
                    self.collect_free_idents(k, 参数, 本地, out, 已见);
                    self.collect_free_idents(v, 参数, 本地, out, 已见);
                }
            }
            AstNode::区间表达式(r) => {
                self.collect_free_idents(&r.start, 参数, 本地, out, 已见);
                self.collect_free_idents(&r.end, 参数, 本地, out, 已见);
            }
            AstNode::循环语句(l) => {
                for s in &l.body {
                    self.collect_free_idents(s, 参数, 本地, out, 已见);
                }
            }
            AstNode::尝试语句(t) => {
                for s in &t.try_body {
                    self.collect_free_idents(s, 参数, 本地, out, 已见);
                }
                for c in &t.catch_clauses {
                    for s in &c.body {
                        self.collect_free_idents(s, 参数, 本地, out, 已见);
                    }
                }
                if let Some(fin) = &t.finally_body {
                    for s in fin {
                        self.collect_free_idents(s, 参数, 本地, out, 已见);
                    }
                }
            }
            AstNode::抛出语句(t) => {
                self.collect_free_idents(&t.expression, 参数, 本地, out, 已见)
            }
            AstNode::等待表达式(a) => {
                self.collect_free_idents(&a.expression, 参数, 本地, out, 已见)
            }
            AstNode::协程启动表达式(g) => {
                self.collect_free_idents(&g.expression, 参数, 本地, out, 已见)
            }
            AstNode::异步块表达式(a) => {
                for s in &a.body {
                    self.collect_free_idents(s, 参数, 本地, out, 已见);
                }
            }
            AstNode::取地址表达式(a) => {
                self.collect_free_idents(&a.expression, 参数, 本地, out, 已见)
            }
            AstNode::解引用表达式(d) => {
                self.collect_free_idents(&d.expression, 参数, 本地, out, 已见)
            }
            AstNode::通道发送表达式(c) => {
                self.collect_free_idents(&c.channel, 参数, 本地, out, 已见);
                self.collect_free_idents(&c.value, 参数, 本地, out, 已见);
            }
            AstNode::通道接收表达式(c) => {
                self.collect_free_idents(&c.channel, 参数, 本地, out, 已见)
            }
            AstNode::匹配表达式(m) => {
                self.collect_free_idents(&m.value, 参数, 本地, out, 已见);
                for arm in &m.arms {
                    if let Some(g) = &arm.guard {
                        self.collect_free_idents(g, 参数, 本地, out, 已见);
                    }
                    for s in &arm.body {
                        self.collect_free_idents(s, 参数, 本地, out, 已见);
                    }
                }
            }
            AstNode::选择表达式(sel) => {
                for c in sel
                    .cases
                    .iter()
                    .chain(sel.default_case.iter())
                    .chain(sel.timeout_case.iter())
                {
                    for s in &c.body {
                        self.collect_free_idents(s, 参数, 本地, out, 已见);
                    }
                }
            }
            // 嵌套闭包：内层用到的外层局部变量，外层闭包也得先捕获进来，
            // 内层才有东西可捕。内层自己的形参不算自由变量。
            AstNode::闭包表达式(c) => {
                let mut 内参 = 参数.clone();
                for p in &c.parameters {
                    内参.insert(p.name.clone());
                }
                for s in &c.body {
                    self.collect_free_idents(s, &内参, 本地, out, 已见);
                }
            }
            _ => {}
        }
    }
}

/// 该类型是否按指针存进 fat 槽（字符串/结构体/函数值/未知句柄按 ptr；整数/布尔按 int）。
fn is_ptr_semantics(t: QiType) -> bool {
    matches!(
        t,
        QiType::字符串
            | QiType::结构体(_)
            | QiType::函数值(_)
            | QiType::数组(_)
            | QiType::字典(_)
            | QiType::装箱枚举(_)
            | QiType::通道(_)
            | QiType::未来(_)
    )
}
