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
    pub sym_name: String,
    pub param_types: Vec<QiType>,
    pub param_name: Vec<String>,
    pub ret_type: QiType,
    pub captures: Vec<(String, QiType)>,
    /// 弱捕获名单（`闭包 [弱 x]`）：这些名字的捕获走 unowned 语义 ——
    /// 不 retain、env dtor 不 release、闭包体出口不 release，用于打破引用环。
    pub weak_set: std::collections::HashSet<String>,
    pub body: Vec<AstNode>,
    /// 登记闭包时所在的包（体在末尾统一合成，须还原包上下文才能解析本包结构体/函数）。
    pub pkg: Option<String>,
    /// 闭包表达式在源码里的位置（DISubprogram 的声明行）。
    pub span: crate::lexer::tokens::Span,
    /// 登记闭包时所在的源文件。体在所有函数之后统一合成，那时 后端.当前文件
    /// 早已翻到别的文件了 —— 不带着走，行号会算到另一个文件的同一行上去。
    pub file: Option<String>,
    /// 调试用显示名，形如 `累加·闭包3`。backtrace 里只看到 `__closure_3`
    /// 是查不出「这是谁的闭包」的，尤其一个函数里挂了好几个回调时。
    pub display_name: String,
}

impl<'ctx> CodegenBackend<'ctx> {
    /// 标识符作为函数值：不是变量但是顶层函数 → box 成 fat obj（带 trampoline）。
    pub(super) fn ident_as_fn_value(
        &mut self,
        name: &str,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        if self.var_table.contains_key(name) || self.global_vars.contains_key(name) {
            return Ok(None);
        }
        let t = match self.symbol.fn_as_value(name) {
            Some(t) => t,
            None => return Ok(None),
        };
        // 重载函数当值会有歧义（不知道取哪个元数的那个）—— 直接报错。
        let own = t
            .fn_value_index()
            .and_then(|i| self.symbol.fn_value_sig(i))
            .is_some_and(|s| self.symbol.own_private_sig(name, s.params.len()) == Some(s));
        if let Some(set_items) = self.symbol.overload_set(name) {
            if set_items.len() > 1 && !own {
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
            .symbol
            .fn_value_sig(idx)
            .cloned()
            .ok_or_else(|| "函数值签名缺失".to_string())?;
        // 目标真函数符号：当前包优先，否则任意包，否则裸符号（按该函数形参个数 mangle）
        let mangled = self.resolve_fn_symbol_name(name, sig.params.len());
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
    fn resolve_fn_symbol_name(&self, name: &str, arity: usize) -> String {
        if self.symbol.own_private_sig(name, arity).is_some() {
            return self.private_symbol_name(name, arity);
        }
        let curr = super::pkg_symbol_name(self.current_pkg.as_deref(), name, arity);
        if self.module.get_function(&curr).is_some() {
            return curr;
        }
        // 模块路径 ≠ 真实包名（见 符号表::导入来源候选），全路径/各段逐个试
        for src in self.symbol.import_source_candidates(name) {
            let sym = super::pkg_symbol_name(Some(&src), name, arity);
            if self.module.get_function(&sym).is_some() {
                return sym;
            }
        }
        if let [unique] = self.symbol.fn_candidate_pkgs(name).as_slice() {
            let sym = super::pkg_symbol_name(Some(unique), name, arity);
            if self.module.get_function(&sym).is_some() {
                return sym;
            }
        }
        super::pkg_symbol_name(None, name, arity)
    }

    /// 闭包的调试显示名：`<外层函数中文名>·闭包<编号>`。
    /// 外层名取自调试上下文（关调试信息时没有）—— 那种情况下退回合成符号，
    /// 反正也不生成 DISubprogram。
    fn closure_display_name(&self, id_num: u32) -> String {
        match self.dbg_current_fn_name() {
            Some(outer) => format!("{}·闭包{}", outer, id_num),
            None => format!("__closure_{}", id_num),
        }
    }

    /// 真闭包表达式 → 合成函数 + fat obj + 填捕获。
    pub(super) fn emit_closure_expr(
        &mut self,
        c: &ClosureExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        self.emit_closure_expr_with_expected(c, None, None)
    }

    /// 带上下文期望类型的闭包表达式生成：省略参数类型注解时按 `expected_params[i]` 定型，
    /// 否则回退 `QiType::Int`；返回类型按注解 → `expected_ret` → 闭包体推导解析。
    pub(super) fn emit_closure_expr_with_expected(
        &mut self,
        c: &ClosureExpression,
        expected_params: Option<&[QiType]>,
        expected_ret: Option<QiType>,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        // 参数类型/名
        let param_types: Vec<QiType> = c
            .parameters
            .iter()
            .enumerate()
            .map(|(i, p)| {
                if let Some(t) = p.type_annotation.as_ref() {
                    self.symbol.resolve_type(t)
                } else if let Some(exp) = expected_params
                    .and_then(|ps| ps.get(i).copied())
                    .filter(|t| *t != QiType::Unknown)
                {
                    exp
                } else {
                    QiType::Int
                }
            })
            .collect();
        let param_name: Vec<String> = c.parameters.iter().map(|p| p.name.clone()).collect();
        let ret_type = if let Some(t) = c.return_type.as_ref() {
            self.symbol.resolve_type(t)
        } else if let Some(exp_ret) = expected_ret.filter(|t| *t != QiType::Unknown) {
            exp_ret
        } else {
            // 无返回类型注解且无期望返回类型时，用推断出的 param_types 自动从闭包体中的 `返回 <值>` 推导返回类型
            // （同时覆盖单表达式箭头闭包 `=> expr` 与多语句块闭包 `{ ... 返回 v; }`）；
            // 无带值返回语句时仍默认 空，完全兼容现有无返回值闭包。
            self.infer_closure_ret_type(&c.body, &param_name, &param_types)
        };

        // 扫自由变量（捕获）：body 里引用、且当前 变量表 有记录、非参数/非 body 内声明/非函数/非模块。
        let mut param_set: HashSet<String> = param_name.iter().cloned().collect();
        let mut local_decls: HashSet<String> = HashSet::new();
        for s in &c.body {
            self.collect_local_decls(s, &mut local_decls);
        }
        let mut free_vars: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for s in &c.body {
            self.collect_free_idents(s, &param_set, &local_decls, &mut free_vars, &mut seen);
        }
        param_set.clear();
        // 只保留当前作用域里确有记录的（捕获值）
        let captures: Vec<(String, QiType)> = free_vars
            .into_iter()
            .filter_map(|n| self.var_table.get(&n).map(|(_, t)| (n, *t)))
            .collect();

        // 弱捕获名单（用户 `[弱 x]` 标注且确实被自动捕获的）。
        let weak_set: std::collections::HashSet<String> = c
            .weak_captures
            .iter()
            .filter(|n| captures.iter().any(|(nm, _)| nm == *n))
            .cloned()
            .collect();

        // 登记函数值签名
        let sig = FnSignature {
            params: param_types.clone(),
            ret: ret_type,
        };
        let idx = self.symbol.register_fn_value_sig(sig);

        // 生成唯一符号，登记到待合成列表
        let id_num = self.closure_count;
        let sym_name = format!("__closure_{}", id_num);
        self.closure_count += 1;
        let display_name = self.closure_display_name(id_num);
        self.pending_closures.push(PendingClosure {
            sym_name: sym_name.clone(),
            param_types,
            param_name,
            ret_type,
            captures: captures.clone(),
            weak_set: weak_set.clone(),
            body: c.body.clone(),
            pkg: self.current_pkg.clone(),
            span: c.span,
            file: self.current_file.clone(),
            display_name,
        });

        // 声明合成函数原型（body 稍后生成），建 fat obj
        let fn_val = self.declare_closure_proto(
            &sym_name,
            &captures,
            self.pending_closures.last().unwrap(),
        )?;
        // 0 捕获闭包 = 无状态单例（如 工具适配 生成的适配器）→ 走不朽单例缓存，
        // 免「存进注册表/列表无人释放」的闭包泄漏；带捕获的按实例正常建。
        let obj = if captures.is_empty() {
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
            self.create_closure_obj(fn_val, captures.len() as u64)?
        };

        // 填捕获：从当前作用域 load 值 → qi_closure_set_int/set_ptr
        for (i, (nm, t)) in captures.iter().enumerate() {
            let (ptr, _) = self
                .var_table
                .get(nm)
                .cloned()
                .ok_or_else(|| format!("捕获变量 {} 缺失", nm))?;
            let llvmt = self
                .llvm_basic_type(*t)
                .unwrap_or_else(|| self.ctx.i64_type().into());
            let v = self
                .builder
                .build_load(llvmt, ptr, nm)
                .map_err(|e| e.to_string())?;
            // ARC：RC 值（字符串/结构体/数组/闭包）捕获进闭包 env（借用 load）
            // → retain（env 持有一份；env 归零时由下面挂的 dtor 级联归还）。
            // 弱捕获（RC）：包装为受活检的 WeakCell 句柄，打破循环且杜绝悬垂 UAF。
            let mut stored_v = v;
            if weak_set.contains(nm) {
                if super::ownership::is_rc_type(*t) && self.arc_enabled() && v.is_pointer_value() {
                    let wcreate = self.weak_runtime_fn("qi_weak_create");
                    stored_v = self
                        .builder
                        .build_call(wcreate, &[v.into()], "cap.wcell")
                        .map_err(|e| e.to_string())?
                        .try_as_basic_value()
                        .basic()
                        .ok_or_else(|| "qi_weak_create 未返回值".to_string())?;
                }
            } else {
                self.arc_retain_any(v, *t);
            }
            self.closure_store_slot(obj, i as u64, stored_v, *t)?;
        }
        // ARC（E1）：有 强 RC 捕获 → 合成 env dtor 并挂到 fat obj（refcount 归零
        // 时 runtime 调 dtor 释放捕获，再 free env 本体）。弱捕获不入 dtor（未 retain）。
        self.arc_attach_env_dtor(obj, &sym_name, &captures, &weak_set)?;

        Ok((obj.into(), QiType::FnValue(idx)))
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
        let empty_args: HashSet<String> = HashSet::new();
        let mut local_decls: HashSet<String> = HashSet::new();
        for s in &body {
            self.collect_local_decls(s, &mut local_decls);
        }
        let mut free_vars: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for s in &body {
            self.collect_free_idents(s, &empty_args, &local_decls, &mut free_vars, &mut seen);
        }
        let captures: Vec<(String, QiType)> = free_vars
            .into_iter()
            .filter_map(|n| self.var_table.get(&n).map(|(_, t)| (n, *t)))
            .collect();

        let id_num = self.closure_count;
        let sym_name = format!("__closure_{}", id_num);
        self.closure_count += 1;
        let display_name = self.closure_display_name(id_num);
        self.pending_closures.push(PendingClosure {
            sym_name: sym_name.clone(),
            param_types: Vec::new(),
            param_name: Vec::new(),
            ret_type: QiType::Void,
            captures: captures.clone(),
            weak_set: std::collections::HashSet::new(), // nullary 协程闭包无捕获列表语法
            body,
            pkg: self.current_pkg.clone(),
            span,
            file: self.current_file.clone(),
            display_name,
        });

        let fn_val = self.declare_closure_proto(
            &sym_name,
            &captures,
            self.pending_closures.last().unwrap(),
        )?;
        let obj = self.create_closure_obj(fn_val, captures.len() as u64)?;

        for (i, (nm, t)) in captures.iter().enumerate() {
            let (ptr, _) = self
                .var_table
                .get(nm)
                .cloned()
                .ok_or_else(|| format!("捕获变量 {} 缺失", nm))?;
            let llvmt = self
                .llvm_basic_type(*t)
                .unwrap_or_else(|| self.ctx.i64_type().into());
            let v = self
                .builder
                .build_load(llvmt, ptr, nm)
                .map_err(|e| e.to_string())?;
            // ARC：RC 捕获（含 spawn/协程捕获 —— 发送即转移）→ retain，
            // 同 生成闭包表达式
            self.arc_retain_any(v, *t);
            self.closure_store_slot(obj, i as u64, v, *t)?;
        }
        // ARC（E1）：挂 env dtor（goroutine 跑完 qi_go_tramp 尾部 release env
        // → 归零时级联释放捕获）。nullary 闭包无弱捕获。
        self.arc_attach_env_dtor(obj, &sym_name, &captures, &std::collections::HashSet::new())?;
        Ok(obj)
    }

    /// ARC（E1）：为闭包 env 合成析构函数 `qi.env.drop.<闭包符号名>` 并挂到
    /// fat obj 末槽（qi_closure_set_dtor）。dtor 只负责释放 RC 捕获槽 ——
    /// dec / free 本体由 runtime 的 qi_closure_release 统一管。
    /// 无 RC 捕获 / ARC 关 → 不合成不挂（dtor 槽保持 0，release 直接 free）。
    fn arc_attach_env_dtor(
        &mut self,
        obj: PointerValue<'ctx>,
        closure_sym_name: &str,
        captures: &[(String, QiType)],
        weak_set: &std::collections::HashSet<String>,
    ) -> Result<(), String> {
        if !self.arc_enabled() {
            return Ok(());
        }
        // Strong RC captures release the target; weak RC captures release the WeakCell handle.
        let rc_captures: Vec<(usize, QiType, bool)> = captures
            .iter()
            .enumerate()
            .filter(|(_, (_, t))| super::ownership::is_rc_type(*t))
            .map(|(i, (nm, t))| (i, *t, weak_set.contains(nm)))
            .collect();
        if rc_captures.is_empty() {
            return Ok(());
        }

        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let i64t = self.ctx.i64_type();
        let dtor_name = format!("qi.env.drop.{}", closure_sym_name);
        let dtor = match self.module.get_function(&dtor_name) {
            Some(f) => f,
            None => {
                let f = self.module.add_function(
                    &dtor_name,
                    self.ctx.void_type().fn_type(&[ptrt.into()], false),
                    None,
                );
                // 生成 dtor 体（保存/恢复 builder 插入点，与 生成trampoline 同法）
                let saved = self.builder.get_insert_block();
                // 合成函数无 DISubprogram，位置要摘下再放回（见 调试信息.rs）
                let debug_loc = self.dbg_suspend_loc();
                let entry = self.ctx.append_basic_block(f, "entry");
                self.builder.position_at_end(entry);
                let env = f.get_nth_param(0).unwrap().into_pointer_value();
                let getp = self.module.get_function("qi_closure_get_ptr").unwrap();
                for (i, t, is_weak) in &rc_captures {
                    let idxv = i64t.const_int(*i as u64, false);
                    let v = self
                        .builder
                        .build_call(getp, &[env.into(), idxv.into()], "cap")
                        .map_err(|e| e.to_string())?
                        .try_as_basic_value()
                        .basic()
                        .ok_or_else(|| "get_ptr 未返回".to_string())?;
                    if *is_weak {
                        let wrel = self.weak_runtime_fn("qi_weak_release");
                        self.builder
                            .build_call(wrel, &[v.into()], "")
                            .map_err(|e| e.to_string())?;
                    } else {
                        self.arc_release_any(v, *t);
                    }
                }
                self.builder.build_return(None).map_err(|e| e.to_string())?;
                if let Some(bb) = saved {
                    self.builder.position_at_end(bb);
                }
                self.dbg_restore_loc(debug_loc);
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
        let (obj_ptr, sig) = if let Some((ptr, t)) = self.var_table.get(callee).cloned() {
            match t.fn_value_index() {
                Some(idx) => {
                    let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
                    let obj = self
                        .builder
                        .build_load(ptrt, ptr, callee)
                        .map_err(|e| e.to_string())?
                        .into_pointer_value();
                    (obj, self.symbol.fn_value_sig(idx).cloned().unwrap())
                }
                None => return Ok(None),
            }
        } else if let Some((g, t)) = self.global_vars.get(callee).map(|(g, t)| (*g, *t)) {
            match t.fn_value_index() {
                Some(idx) => {
                    let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
                    let obj = self
                        .builder
                        .build_load(ptrt, g.as_pointer_value(), callee)
                        .map_err(|e| e.to_string())?
                        .into_pointer_value();
                    (obj, self.symbol.fn_value_sig(idx).cloned().unwrap())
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
        let mut param_llvm: Vec<BasicMetadataTypeEnum> = vec![ptrt.into()];
        for t in &sig.params {
            param_llvm.push(
                self.llvm_basic_type(*t)
                    .map(|b| b.into())
                    .unwrap_or_else(|| self.ctx.i64_type().into()),
            );
        }
        let fn_type = match self.llvm_basic_type(sig.ret) {
            Some(rt) => rt.fn_type(&param_llvm, false),
            None => self.ctx.void_type().fn_type(&param_llvm, false),
        };

        let mut args: Vec<BasicMetadataValueEnum> = vec![obj.into()];
        let mut arc_pending_free: Vec<(BasicValueEnum, QiType)> = Vec::new();
        for (i, a) in arguments.iter().enumerate() {
            let (mut v, at) = self
                .emit_expr(a)?
                .ok_or_else(|| "fat 调用实参无值".to_string())?;
            // ARC：实参借用传递，OWNED RC 临时调用后释放。结构体/数组要求
            // 形参声明类型也是 RC（否则被调方不套 retain 纪律 —— 保守不释放）。
            let param_rc = sig
                .params
                .get(i)
                .map(|pt| super::ownership::is_rc_type(*pt))
                .unwrap_or(false);
            let releasable = match at {
                QiType::String => self.expr_owns_str(a),
                QiType::Struct(_) | QiType::Array(_) | QiType::Dict(_) | QiType::FnValue(_) => {
                    param_rc && self.expr_owns_rc(a, at)
                }
                _ => false,
            };
            if self.arc_enabled() && v.is_pointer_value() && releasable {
                arc_pending_free.push((v, at));
            }
            if let Some(pt) = sig.params.get(i) {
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
        for (v, vt) in arc_pending_free {
            self.arc_release_any(v, vt);
        }
        match cs.try_as_basic_value().basic() {
            Some(v) => Ok(Some((v, sig.ret))),
            None => Ok(None),
        }
    }

    /// 用已求值的 `(BasicValueEnum, QiType)` 列表调用闭包/函数值对象（供数组 `.映射`/`.过滤`/`.折叠` 等高阶循环复用）。
    pub(super) fn emit_fat_call_values(
        &mut self,
        obj: PointerValue<'ctx>,
        sig: &FnSignature,
        arg_vals: &[(BasicValueEnum<'ctx>, QiType)],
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

        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let mut param_llvm: Vec<BasicMetadataTypeEnum> = vec![ptrt.into()];
        for t in &sig.params {
            param_llvm.push(
                self.llvm_basic_type(*t)
                    .map(|b| b.into())
                    .unwrap_or_else(|| self.ctx.i64_type().into()),
            );
        }
        let fn_type = match self.llvm_basic_type(sig.ret) {
            Some(rt) => rt.fn_type(&param_llvm, false),
            None => self.ctx.void_type().fn_type(&param_llvm, false),
        };

        let mut args: Vec<BasicMetadataValueEnum> = vec![obj.into()];
        for (i, (v, at)) in arg_vals.iter().enumerate() {
            let mut v = *v;
            if let Some(pt) = sig.params.get(i) {
                v = self.coerce_to_type(v, *at, *pt)?;
            }
            args.push(v.into());
        }

        let cs = self
            .builder
            .build_indirect_call(fn_type, fptr, &args, "fatcall.v")
            .map_err(|e| e.to_string())?;
        match cs.try_as_basic_value().basic() {
            Some(v) => Ok(Some((v, sig.ret))),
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
        let mut param_llvm: Vec<BasicMetadataTypeEnum> = vec![ptrt.into()];
        for t in &sig.params {
            param_llvm.push(
                self.llvm_basic_type(*t)
                    .map(|b| b.into())
                    .unwrap_or_else(|| self.ctx.i64_type().into()),
            );
        }
        let fn_type = match self.llvm_basic_type(sig.ret) {
            Some(rt) => rt.fn_type(&param_llvm, false),
            None => self.ctx.void_type().fn_type(&param_llvm, false),
        };
        let tramp = self.module.add_function(&tramp_name, fn_type, None);

        // 保存 builder 位置，生成 tramp 体，再恢复
        let saved = self.builder.get_insert_block();
        // 合成函数无 DISubprogram，位置要摘下再放回（见 调试信息.rs）
        let debug_loc = self.dbg_suspend_loc();
        let entry = self.ctx.append_basic_block(tramp, "entry");
        self.builder.position_at_end(entry);

        // 转发 args（跳过 env=param0）
        let mut fwd: Vec<BasicMetadataValueEnum> = Vec::new();
        for i in 0..sig.params.len() {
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

        if let Some(bb) = saved {
            self.builder.position_at_end(bb);
        }
        self.dbg_restore_loc(debug_loc);
        Ok(tramp.as_global_value().as_pointer_value())
    }

    /// 声明闭包合成函数原型：ret (ptr env, 参数...)。
    fn declare_closure_proto(
        &self,
        sym_name: &str,
        _captures: &[(String, QiType)],
        cl: &PendingClosure,
    ) -> Result<PointerValue<'ctx>, String> {
        if let Some(f) = self.module.get_function(sym_name) {
            return Ok(f.as_global_value().as_pointer_value());
        }
        let ptrt = self.ctx.ptr_type(inkwell::AddressSpace::default());
        let mut param_llvm: Vec<BasicMetadataTypeEnum> = vec![ptrt.into()];
        for t in &cl.param_types {
            param_llvm.push(
                self.llvm_basic_type(*t)
                    .map(|b| b.into())
                    .unwrap_or_else(|| self.ctx.i64_type().into()),
            );
        }
        let fn_type = match self.llvm_basic_type(cl.ret_type) {
            Some(rt) => rt.fn_type(&param_llvm, false),
            None => self.ctx.void_type().fn_type(&param_llvm, false),
        };
        let f = self.module.add_function(sym_name, fn_type, None);
        Ok(f.as_global_value().as_pointer_value())
    }

    /// 生成一个闭包的函数体（序言从 env 读捕获注入同名局部 + body）。
    fn synth_one_closure(&mut self, cl: PendingClosure) -> Result<(), String> {
        let func = self
            .module
            .get_function(&cl.sym_name)
            .ok_or_else(|| format!("闭包原型缺失: {}", cl.sym_name))?;

        // 保存 builder / 变量表 / 返回类型 / try 深度 / 包上下文（合成函数独立环境）
        let saved_pos = self.builder.get_insert_block();
        let saved_vars = std::mem::take(&mut self.var_table);
        let saved_weak_locals = std::mem::take(&mut self.weak_locals);
        let saved_shadow_stack = std::mem::take(&mut self.scope_shadow_stack);
        let saved_hidden_slots = std::mem::take(&mut self.arc_hidden_rc_slots);
        let saved_defers = std::mem::take(&mut self.defer_stack);
        let saved_in_defer = self.in_defer;
        self.in_defer = false;
        let saved_ret = self.current_ret_type;
        let saved_try_depth = self.try_depth;
        let saved_pkg = self.current_pkg.clone();
        let saved_file = self.current_file.clone();
        // 还原包、文件与该文件的导入别名表（体是在所有函数之后统一合成的）。
        self.activate_program_context(cl.pkg.clone(), cl.file.clone());

        self.symbol.enter_scope();
        self.current_ret_type = cl.ret_type;
        self.try_depth = 0; // E4：闭包体的异常 frame 独立平衡

        let entry = self.ctx.append_basic_block(func, "entry");
        self.builder.position_at_end(entry);

        // 调试信息：闭包体也是用户写的代码，凭什么断不进去。DW_AT_name 用
        // 「外层·闭包N」这种人能读的形式，linkage name 仍是 __closure_N。
        // 这一句同时把 builder 的调试位置设到闭包声明行 —— 下面 剖析入口 /
        // 闭包读槽 里的 call 靠它满足 verifier 的「有 dbg 的函数里调用要带 !dbg」。
        self.dbg_enter_fn(
            func,
            &cl.display_name,
            &cl.sym_name,
            cl.span,
            &cl.param_types,
            cl.ret_type,
        );

        // 剖析：序言计时（QI_PROF 关时空操作），显示名 = 闭包合成符号（__closure_N，天然唯一）
        let prof_display_name = cl.sym_name.clone();
        self.prof_enter(&prof_display_name)?;

        let env = func.get_nth_param(0).unwrap().into_pointer_value();

        // 从 env 读捕获 → alloca 同名局部
        for (i, (nm, t)) in cl.captures.iter().enumerate() {
            let is_weak = cl.weak_set.contains(nm);
            let mut v = self.closure_load_slot(env, i as u64, *t)?;
            let llvmt = self
                .llvm_basic_type(*t)
                .unwrap_or_else(|| self.ctx.i64_type().into());
            // Weak RC capture: upgrade WeakCell into an owned (+1) strong local ref
            // (throws cleanly if target was already freed). Normal closure exit releases it.
            let upgraded_weak_rc = is_weak
                && super::ownership::is_rc_type(*t)
                && self.arc_enabled()
                && v.is_pointer_value();
            if upgraded_weak_rc {
                v = self
                    .emit_weak_upgrade_checked(v.into_pointer_value())?
                    .into();
            }
            let a = self
                .builder
                .build_alloca(llvmt, nm)
                .map_err(|e| e.to_string())?;
            self.builder.build_store(a, v).map_err(|e| e.to_string())?;
            if upgraded_weak_rc {
                // Already holds +1 strong ref from qi_weak_upgrade; let closure exit release it.
            } else if is_weak {
                self.weak_locals.insert(nm.clone());
            } else {
                self.arc_retain_any(v, *t);
            }
            // 捕获在 lldb 里当普通局部变量看 —— 它确实就是个局部槽，
            // 只是初值来自 env。不登记的话闭包帧里空空如也。
            self.dbg_local_var(nm, *t, a, cl.span, None);
            self.var_table.insert(nm.clone(), (a, *t));
            self.symbol.declare_var(nm, *t);
        }

        // 参数（从 param1.. 落地）
        for (i, nm) in cl.param_name.iter().enumerate() {
            let t = cl.param_types.get(i).copied().unwrap_or(QiType::Int);
            let llvmt = self
                .llvm_basic_type(t)
                .unwrap_or_else(|| self.ctx.i64_type().into());
            let a = self
                .builder
                .build_alloca(llvmt, nm)
                .map_err(|e| e.to_string())?;
            let p = func
                .get_nth_param((i + 1) as u32)
                .ok_or_else(|| "闭包缺形参".to_string())?;
            self.builder.build_store(a, p).map_err(|e| e.to_string())?;
            // ARC：RC 参数（借用）→ retain，与出口释放平衡
            self.arc_retain_any(p, t);
            // 形参序号是 1-based（env 是隐藏首参，不算用户形参）。
            self.dbg_local_var(nm, t, a, cl.span, Some(i as u32 + 1));
            self.var_table.insert(nm.clone(), (a, t));
            self.symbol.declare_var(nm, t);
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
            match self.llvm_basic_type(cl.ret_type) {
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

        self.symbol.exit_scope();
        self.var_table = saved_vars;
        self.weak_locals = saved_weak_locals;
        self.scope_shadow_stack = saved_shadow_stack;
        self.arc_hidden_rc_slots = saved_hidden_slots;
        self.defer_stack = saved_defers;
        self.in_defer = saved_in_defer;
        self.current_ret_type = saved_ret;
        self.try_depth = saved_try_depth;
        self.activate_program_context(saved_pkg, saved_file);
        if let Some(bb) = saved_pos {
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
            if t == QiType::Bool {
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
        if let AstNode::VarDecl(vd) = node {
            out.insert(vd.name.clone());
        }
    }

    #[allow(clippy::only_used_in_recursion)]
    fn collect_free_idents(
        &self,
        node: &AstNode,
        params: &HashSet<String>,
        local: &HashSet<String>,
        out: &mut Vec<String>,
        seen: &mut HashSet<String>,
    ) {
        match node {
            AstNode::IdentExpr(id) => {
                let n = &id.name;
                if params.contains(n) || local.contains(n) || seen.contains(n) {
                    return;
                }
                // 只捕获当前作用域里确有的局部变量（函数名/模块名不捕获）
                if self.var_table.contains_key(n) {
                    seen.insert(n.clone());
                    out.push(n.clone());
                } else if n.contains('的') {
                    // 中文属格成员访问（如 `客人的年龄`）：捕获其根变量 `客人`
                    if let Some((rewritten, _)) = self.symbol.resolve_possessive_chain(n, id.span) {
                        self.collect_free_idents(&rewritten, params, local, out, seen);
                    }
                }
            }
            AstNode::BinaryExpr(b) => {
                self.collect_free_idents(&b.left, params, local, out, seen);
                self.collect_free_idents(&b.right, params, local, out, seen);
            }
            AstNode::UnaryExpr(u) => self.collect_free_idents(&u.operand, params, local, out, seen),
            AstNode::StringConcatExpr(s) => {
                self.collect_free_idents(&s.left, params, local, out, seen);
                self.collect_free_idents(&s.right, params, local, out, seen);
            }
            AstNode::AssignExpr(a) => {
                self.collect_free_idents(&a.target, params, local, out, seen);
                self.collect_free_idents(&a.value, params, local, out, seen);
            }
            AstNode::CallExpr(c) => {
                // callee 也可能是被捕获的函数值变量，或是中文属格单层方法调用（如 `客人的简介()` → 捕获 `客人`）
                if self.var_table.contains_key(&c.callee)
                    && !params.contains(&c.callee)
                    && !local.contains(&c.callee)
                    && !seen.contains(&c.callee)
                {
                    seen.insert(c.callee.clone());
                    out.push(c.callee.clone());
                } else if c.module_qualifier.is_none()
                    && c.callee.contains('的')
                    && !self.symbol.has_fn(&c.callee)
                {
                    if let Some((obj, _, _)) =
                        self.symbol
                            .resolve_possessive_method(&c.callee, c.arguments.len(), c.span)
                    {
                        self.collect_free_idents(&obj, params, local, out, seen);
                    }
                }
                for a in &c.arguments {
                    self.collect_free_idents(a, params, local, out, seen);
                }
            }
            AstNode::MethodCallExpr(m) => {
                self.collect_free_idents(&m.object, params, local, out, seen);
                for a in &m.arguments {
                    self.collect_free_idents(a, params, local, out, seen);
                }
            }
            AstNode::IndirectCallExpr(ic) => {
                self.collect_free_idents(&ic.callee, params, local, out, seen);
                for a in &ic.arguments {
                    self.collect_free_idents(a, params, local, out, seen);
                }
            }
            AstNode::TryPropagateExpr(tp) => {
                self.collect_free_idents(&tp.expression, params, local, out, seen);
            }
            AstNode::NullCoalesceExpr(nc) => {
                self.collect_free_idents(&nc.left, params, local, out, seen);
                self.collect_free_idents(&nc.right, params, local, out, seen);
            }
            AstNode::DeferStmt(d) => {
                for s in &d.body {
                    self.collect_free_idents(s, params, local, out, seen);
                }
            }
            AstNode::TupleLiteralExpr(tup) => {
                for e in &tup.elements {
                    self.collect_free_idents(e, params, local, out, seen);
                }
            }
            AstNode::SliceExpr(sl) => {
                self.collect_free_idents(&sl.array, params, local, out, seen);
                if let Some(s) = &sl.start {
                    self.collect_free_idents(s, params, local, out, seen);
                }
                if let Some(e) = &sl.end {
                    self.collect_free_idents(e, params, local, out, seen);
                }
            }
            AstNode::TupleDestructureDecl(td) => {
                self.collect_free_idents(&td.initializer, params, local, out, seen);
            }
            AstNode::FieldAccessExpr(f) => {
                self.collect_free_idents(&f.object, params, local, out, seen)
            }
            AstNode::ExprStmt(e) => {
                self.collect_free_idents(&e.expression, params, local, out, seen)
            }
            AstNode::ReturnStmt(r) => {
                if let Some(v) = &r.value {
                    self.collect_free_idents(v, params, local, out, seen);
                }
            }
            AstNode::VarDecl(vd) => {
                if let Some(init) = &vd.initializer {
                    self.collect_free_idents(init, params, local, out, seen);
                }
            }
            AstNode::IfStmt(i) => {
                self.collect_free_idents(&i.condition, params, local, out, seen);
                for s in &i.then_branch {
                    self.collect_free_idents(s, params, local, out, seen);
                }
                if let Some(e) = &i.else_branch {
                    self.collect_free_idents(e, params, local, out, seen);
                }
            }
            AstNode::WhileStmt(w) => {
                self.collect_free_idents(&w.condition, params, local, out, seen);
                for s in &w.body {
                    self.collect_free_idents(s, params, local, out, seen);
                }
            }
            AstNode::ForStmt(f) => {
                self.collect_free_idents(&f.range, params, local, out, seen);
                for s in &f.body {
                    self.collect_free_idents(s, params, local, out, seen);
                }
            }
            AstNode::BlockStmt(b) => {
                for s in &b.statements {
                    self.collect_free_idents(s, params, local, out, seen);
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
            AstNode::FormatStringExpr(f) => {
                for part in &f.parts {
                    if let crate::parser::ast::FormatStringPart::Expr { expr, .. } = part {
                        self.collect_free_idents(expr, params, local, out, seen);
                    }
                }
            }
            AstNode::CastExpr(t) => {
                self.collect_free_idents(&t.expression, params, local, out, seen)
            }
            AstNode::IndexExpr(a) => {
                self.collect_free_idents(&a.array, params, local, out, seen);
                self.collect_free_idents(&a.index, params, local, out, seen);
            }
            AstNode::ArrayLiteralExpr(a) => {
                for e in &a.elements {
                    self.collect_free_idents(e, params, local, out, seen);
                }
            }
            AstNode::StructInitExpr(s) => {
                for f in &s.fields {
                    self.collect_free_idents(&f.value, params, local, out, seen);
                }
                if let Some(base) = &s.spread_base {
                    self.collect_free_idents(base, params, local, out, seen);
                }
            }
            AstNode::ArrayNewExpr(a) => {
                self.collect_free_idents(&a.length, params, local, out, seen)
            }
            AstNode::DictNewExpr(d) => {
                for (k, v) in &d.entries {
                    self.collect_free_idents(k, params, local, out, seen);
                    self.collect_free_idents(v, params, local, out, seen);
                }
            }
            AstNode::RangeExpr(r) => {
                self.collect_free_idents(&r.start, params, local, out, seen);
                self.collect_free_idents(&r.end, params, local, out, seen);
            }
            AstNode::LoopStmt(l) => {
                for s in &l.body {
                    self.collect_free_idents(s, params, local, out, seen);
                }
            }
            AstNode::TryStmt(t) => {
                for s in &t.try_body {
                    self.collect_free_idents(s, params, local, out, seen);
                }
                for c in &t.catch_clauses {
                    for s in &c.body {
                        self.collect_free_idents(s, params, local, out, seen);
                    }
                }
                if let Some(fin) = &t.finally_body {
                    for s in fin {
                        self.collect_free_idents(s, params, local, out, seen);
                    }
                }
            }
            AstNode::ThrowStmt(t) => {
                self.collect_free_idents(&t.expression, params, local, out, seen)
            }
            AstNode::AwaitExpr(a) => {
                self.collect_free_idents(&a.expression, params, local, out, seen)
            }
            AstNode::SpawnExpr(g) => {
                self.collect_free_idents(&g.expression, params, local, out, seen)
            }
            AstNode::AsyncBlockExpr(a) => {
                for s in &a.body {
                    self.collect_free_idents(s, params, local, out, seen);
                }
            }
            AstNode::AddrOfExpr(a) => {
                self.collect_free_idents(&a.expression, params, local, out, seen)
            }
            AstNode::DerefExpr(d) => {
                self.collect_free_idents(&d.expression, params, local, out, seen)
            }
            AstNode::ChannelSendExpr(c) => {
                self.collect_free_idents(&c.channel, params, local, out, seen);
                self.collect_free_idents(&c.value, params, local, out, seen);
            }
            AstNode::ChannelRecvExpr(c) => {
                self.collect_free_idents(&c.channel, params, local, out, seen)
            }
            AstNode::MatchExpr(m) => {
                self.collect_free_idents(&m.value, params, local, out, seen);
                for arm in &m.arms {
                    if let Some(g) = &arm.guard {
                        self.collect_free_idents(g, params, local, out, seen);
                    }
                    for s in &arm.body {
                        self.collect_free_idents(s, params, local, out, seen);
                    }
                }
            }
            AstNode::SelectExpr(sel) => {
                for c in sel
                    .cases
                    .iter()
                    .chain(sel.default_case.iter())
                    .chain(sel.timeout_case.iter())
                {
                    for s in &c.body {
                        self.collect_free_idents(s, params, local, out, seen);
                    }
                }
            }
            // 嵌套闭包：内层用到的外层局部变量，外层闭包也得先捕获进来，
            // 内层才有东西可捕。内层自己的形参不算自由变量。
            AstNode::ClosureExpr(c) => {
                let mut inner_param = params.clone();
                for p in &c.parameters {
                    inner_param.insert(p.name.clone());
                }
                for s in &c.body {
                    self.collect_free_idents(s, &inner_param, local, out, seen);
                }
            }
            _ => {}
        }
    }

    /// 推导无返回注解闭包的返回类型（支持单表达式箭头闭包和多语句块闭包）。
    /// 遍历闭包体内的 `返回 <值>` 语句，同时跟踪体内的局部 `变量` 声明以便推断返回表达式类型；
    /// 不深入嵌套闭包 / 嵌套函数体。未找到带值 `返回` 时回退 `QiType::Void`。
    fn infer_closure_ret_type(
        &mut self,
        body: &[AstNode],
        param_names: &[String],
        param_types: &[QiType],
    ) -> QiType {
        self.symbol.enter_scope();
        for (nm, ty) in param_names.iter().zip(param_types.iter()) {
            self.symbol.declare_var(nm, *ty);
        }
        let mut found: Option<QiType> = None;
        self.scan_block_return_types(body, &mut found);
        self.symbol.exit_scope();
        match found {
            Some(t) if t != QiType::Unknown => t,
            _ => QiType::Void,
        }
    }

    fn scan_block_return_types(&mut self, stmts: &[AstNode], found: &mut Option<QiType>) {
        for s in stmts {
            match s {
                AstNode::VarDecl(vd) => {
                    if vd.name != "_" {
                        let annot = vd
                            .type_annotation
                            .as_ref()
                            .map(|a| self.symbol.resolve_type(a))
                            .filter(|t| *t != QiType::Unknown);
                        let ty = annot.unwrap_or_else(|| {
                            vd.initializer
                                .as_deref()
                                .map(|e| super::type_check::infer_expr_type(e, &self.symbol))
                                .unwrap_or(QiType::Unknown)
                        });
                        if ty != QiType::Unknown {
                            self.symbol.declare_var(&vd.name, ty);
                        }
                    }
                }
                AstNode::ReturnStmt(ret) => {
                    if let Some(expr) = &ret.value {
                        let t = super::type_check::infer_expr_type(expr, &self.symbol);
                        if t != QiType::Unknown
                            && t != QiType::Void
                            && (found.is_none() || *found == Some(QiType::Unknown))
                        {
                            *found = Some(t);
                        }
                    }
                }
                AstNode::IfStmt(ifs) => {
                    self.symbol.enter_scope();
                    self.scan_block_return_types(&ifs.then_branch, found);
                    self.symbol.exit_scope();
                    if let Some(el) = &ifs.else_branch {
                        self.symbol.enter_scope();
                        match el.as_ref() {
                            AstNode::BlockStmt(b) => {
                                self.scan_block_return_types(&b.statements, found);
                            }
                            other => {
                                self.scan_block_return_types(std::slice::from_ref(other), found)
                            }
                        }
                        self.symbol.exit_scope();
                    }
                }
                AstNode::WhileStmt(w) => {
                    self.symbol.enter_scope();
                    self.scan_block_return_types(&w.body, found);
                    self.symbol.exit_scope();
                }
                AstNode::LoopStmt(l) => {
                    self.symbol.enter_scope();
                    self.scan_block_return_types(&l.body, found);
                    self.symbol.exit_scope();
                }
                AstNode::ForStmt(f) => {
                    self.symbol.enter_scope();
                    self.scan_block_return_types(&f.body, found);
                    self.symbol.exit_scope();
                }
                AstNode::BlockStmt(b) => {
                    self.symbol.enter_scope();
                    self.scan_block_return_types(&b.statements, found);
                    self.symbol.exit_scope();
                }
                AstNode::MatchExpr(m) => {
                    for arm in &m.arms {
                        self.symbol.enter_scope();
                        self.scan_block_return_types(&arm.body, found);
                        self.symbol.exit_scope();
                    }
                }
                AstNode::TryStmt(t) => {
                    self.symbol.enter_scope();
                    self.scan_block_return_types(&t.try_body, found);
                    self.symbol.exit_scope();
                    for cc in &t.catch_clauses {
                        self.symbol.enter_scope();
                        self.scan_block_return_types(&cc.body, found);
                        self.symbol.exit_scope();
                    }
                    if let Some(fin) = &t.finally_body {
                        self.symbol.enter_scope();
                        self.scan_block_return_types(fin, found);
                        self.symbol.exit_scope();
                    }
                }
                // 不深入嵌套闭包 / 嵌套函数（其 返回 属于内层函数）
                AstNode::FnDecl(_) | AstNode::ClosureExpr(_) => {}
                _ => {}
            }
        }
    }
}

/// 该类型是否按指针存进 fat 槽（字符串/结构体/函数值/未知句柄按 ptr；整数/布尔按 int）。
fn is_ptr_semantics(t: QiType) -> bool {
    matches!(
        t,
        QiType::String
            | QiType::Struct(_)
            | QiType::FnValue(_)
            | QiType::Array(_)
            | QiType::Dict(_)
            | QiType::BoxedEnum(_)
            | QiType::Channel(_)
            | QiType::Future(_)
    )
}
