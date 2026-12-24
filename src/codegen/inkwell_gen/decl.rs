//! 函数声明降级 —— 用户函数（非 入口）定义为类型化 LLVM function。
//!
//! 两趟：先登记所有函数签名（供前向调用 / 类型检查），再逐个生成函数体。
//! 参数用 alloca+store 落地成局部变量，body 内当普通变量读写，语义与旧后端一致。

use super::type_check::FnSignature;
use super::types::QiType;
use super::CodegenBackend;
use crate::parser::ast::{FunctionDeclaration, Program};
use inkwell::types::BasicType;
use inkwell::values::FunctionValue;

impl<'ctx> CodegenBackend<'ctx> {
    /// 第一趟：登记所有顶层函数签名 + 声明 LLVM function 原型。
    /// 泛型函数（带 <T>）不声明原型 —— AST 模板进注册表，按调用点单态实例化。
    ///
    /// 分两轮：先登记所有文件的公开函数，再登记私有函数。
    pub(super) fn register_fns(&mut self, program: &Program, public: bool) -> Result<(), String> {
        for stmt in &program.statements {
            if let crate::parser::ast::AstNode::FnDecl(f) = stmt {
                if public != matches!(f.visibility, crate::parser::ast::Visibility::Public) {
                    continue;
                }
                if f.name == "入口" {
                    continue; // 入口单独变 main
                }
                if !f.type_params.is_empty() {
                    self.register_generic_fn_template(f)?;
                    continue;
                }
                // 特性作参数类型（impl-Trait 式）：`函数 让它叫(动物: 会叫)` →
                // 隐式泛型化成 `让它叫<__T0: 会叫>(动物: __T0)`，复用泛型单态化全套机制。
                if let Some(g) = self.try_implicit_genericize(f)? {
                    self.register_generic_fn_template(&g)?;
                    continue;
                }
                self.declare_fn_proto(f)?;
                // 预登记「函数名当值」的签名索引，供函数值传递
                self.symbol.preregister_fn_value(&f.name);
            }
        }
        Ok(())
    }

    /// 登记一个泛型函数模板（AST 原样入表，供调用点单态化）。
    /// type_params 里可能带编码的特性约束（`"T:可比较"`，见 grammar TypeParamDecl）：
    /// 此处拆成 裸名 + 约束表，约束必须是已声明的特性；存表的 声明.type_params 只留裸名。
    fn register_generic_fn_template(&mut self, f: &FunctionDeclaration) -> Result<(), String> {
        if f.type_params.len() > 2 {
            return Err(format!(
                "泛型函数 {} 声明了 {} 个类型参数，最多支持 2 个（<T> 或 <T, E>）",
                f.name,
                f.type_params.len()
            ));
        }
        if super::enum_gen::is_reserved_ctor(&f.name) {
            return Err(format!(
                "「{}」是奇语内建构造子（选项/结果），不能用作函数名。请换一个名字。",
                f.name
            ));
        }
        if self.symbol.has_fn(&f.name) {
            return Err(format!(
                "泛型函数 {} 与同名非泛型函数冲突，请改名其一",
                f.name
            ));
        }
        // 拆约束：`T:可比较` → (T, Some(可比较))；裸 `T` → (T, None)
        let mut name_table: Vec<String> = Vec::new();
        let mut constraint_table: Vec<Option<String>> = Vec::new();
        for tp in &f.type_params {
            match tp.split_once(':') {
                Some((n, b)) => {
                    if !self.symbol.trait_def.contains_key(b) {
                        return Err(format!(
                            "泛型函数 {} 的类型参数 {} 的约束「{}」不是已声明的特性。约束只能写特性名，如 <{}: 某特性>",
                            f.name, n, b, n
                        ));
                    }
                    name_table.push(n.to_string());
                    constraint_table.push(Some(b.to_string()));
                }
                None => {
                    name_table.push(tp.clone());
                    constraint_table.push(None);
                }
            }
        }
        let mut decl = f.clone();
        decl.type_params = name_table;
        self.symbol.generic_fn_templates.insert(
            f.name.clone(),
            super::type_check::GenericFnTemplate {
                decl,
                pkg: self.current_pkg.clone(),
                file: self.current_file.clone(),
                constraints: constraint_table,
            },
        );
        Ok(())
    }

    /// 特性作参数类型的隐式泛型化：参数注解是**裸特性名**（不与结构体/枚举撞名）
    /// 的非泛型函数，改写成带约束的泛型模板 —— 每个特性参数一个独立类型参数
    /// `__T0: 特性`（多个特性参数各自独立，互不要求同型）。
    /// 无特性参数 → Ok(None)（走普通函数登记）。
    /// 返回类型是特性名 → v1 明确报错（不静默生成错误代码）。
    fn try_implicit_genericize(
        &mut self,
        f: &FunctionDeclaration,
    ) -> Result<Option<FunctionDeclaration>, String> {
        use crate::parser::ast::TypeNode;
        // 有没有特性参数？（先扫一遍，多数函数在此直接出去）
        let has_trait_param = f.parameters.iter().any(|p| {
            matches!(&p.type_annotation, Some(TypeNode::CustomType(n)) if self.symbol.is_trait_name(n))
        });
        // 返回类型是特性名：v1 不支持（无论有没有特性参数都要拦）
        if let Some(TypeNode::CustomType(n)) = &f.return_type {
            if self.symbol.is_trait_name(n) {
                return Err(format!(
                    "函数 {} 的返回类型是特性「{}」—— 暂不支持特性作返回类型（需要装箱/存在类型，Phase 2）。请改成具体类型或泛型 <T: {}>",
                    f.name, n, n
                ));
            }
        }
        if !has_trait_param {
            return Ok(None);
        }
        // 改写：特性参数 → 合成类型参数 __TN（编码约束 "__TN:特性"，登记泛型函数模板 拆）
        let mut g = f.clone();
        let mut n = 0usize;
        for p in g.parameters.iter_mut() {
            let Some(TypeNode::CustomType(nm)) = &p.type_annotation else {
                continue;
            };
            if !self.symbol.is_trait_name(nm) {
                continue;
            }
            let tp = format!("__T{}", n);
            n += 1;
            g.type_params.push(format!("{}:{}", tp, nm));
            p.type_annotation = Some(TypeNode::CustomType(tp));
        }
        Ok(Some(g))
    }

    /// 声明单个用户函数的 LLVM 原型，并把签名存入符号表。
    pub(super) fn declare_fn_proto(
        &mut self,
        f: &FunctionDeclaration,
    ) -> Result<FunctionValue<'ctx>, String> {
        // 保留构造子名（有/无/成/败）：选项/结果 的内建构造子，用户不能定义同名函数。
        if super::enum_gen::is_reserved_ctor(&f.name) {
            return Err(format!(
                "「{}」是奇语内建构造子（选项/结果），不能用作函数名。请换一个名字。",
                f.name
            ));
        }
        let param_types: Vec<QiType> = f
            .parameters
            .iter()
            .map(|p| {
                let t = p
                    .type_annotation
                    .as_ref()
                    .map(|t| self.symbol.resolve_type(t))
                    .unwrap_or(QiType::Int);
                if p.is_variadic {
                    // 变参 `名字...: T` 在签名/函数体内是 数组(T)：
                    // 调用点把尾实参打包成数组传入（见 表达式.rs 生成函数调用）。
                    QiType::Array(super::types::ElemType::from_scalar(t))
                } else {
                    t
                }
            })
            .collect();
        let ret_type = f
            .return_type
            .as_ref()
            .map(|t| self.symbol.resolve_type(t))
            .unwrap_or(QiType::Void);
        self.note_return_type(&f.name, f.return_type.as_ref());

        // 构造 LLVM 函数类型
        let param_llvm: Vec<inkwell::types::BasicMetadataTypeEnum> = param_types
            .iter()
            .map(|t| {
                self.llvm_basic_type(*t)
                    .map(|b| b.into())
                    .unwrap_or_else(|| self.ctx.i64_type().into())
            })
            .collect();

        let fn_type = match self.llvm_basic_type(ret_type) {
            Some(rt) => rt.fn_type(&param_llvm, false),
            None => self.ctx.void_type().fn_type(&param_llvm, false),
        };

        let arity = param_types.len();

        // 重载校验（同一 (包,名) 下按元数区分多个签名）。不改状态，先查后建。
        // 本定义是否带默认参数 / 变参 —— 这两者会让「按元数解析」产生歧义，故重载集内禁用。
        let def_has_default = f.parameters.iter().any(|p| p.default_value.is_some());
        let def_is_variadic = f.parameters.last().map(|p| p.is_variadic).unwrap_or(false);
        // 私有函数按文件消歧：同名同元数但**在不同文件**、且都不是 公开 的，
        // 那是两个各自的局部助手，谁也没打算给别人用 —— 不该逼人改名。
        //
        // 这里先判一下要不要走文件作用域符号，下面 mangle 时用。
        let def_is_private = !matches!(f.visibility, crate::parser::ast::Visibility::Public);
        let mut use_file_sym = false;
        if let (Some(pkg), true) = (self.current_pkg.clone(), def_is_private) {
            let key = (pkg.clone(), f.name.clone(), arity);
            match self.private_placeholder.get(&key) {
                // 这个 (包,名,元数) 已经被**别的文件**的私有函数占了 → 我用文件符号
                Some(occupant) if Some(occupant.as_str()) != self.current_file.as_deref() => {
                    use_file_sym = true;
                }
                Some(_) => {}
                None => {
                    // 头一个占位的保持原样符号 —— 同包别的文件对它的调用
                    // （Qi 允许私有跨文件调用）一个字都不用改，纯增量。
                    self.private_placeholder
                        .insert(key, self.current_file.clone().unwrap_or_default());
                }
            }
        }

        // If another file already declared a function with the same name in this package and
        // cannot share an overload set (same arity, different return type, or default/variadic),
        // isolate this private function under a file-scoped symbol.
        if let (Some(pkg), true, false) = (self.current_pkg.clone(), def_is_private, use_file_sym) {
            let clashes = self
                .symbol
                .fns_by_pkg
                .get(&(pkg.clone(), f.name.clone()))
                .is_some_and(|v| {
                    v.iter().any(|s| {
                        s.params.len() == arity
                            || s.ret != ret_type
                            || def_has_default
                            || def_is_variadic
                            || self.symbol.fn_defaults.contains_key(&f.name)
                            || self.symbol.fn_variadic.contains(&f.name)
                    })
                });
            let same_file = self
                .fn_first_file
                .get(&(pkg, f.name.clone()))
                .is_some_and(|x| Some(x.as_str()) == self.current_file.as_deref());
            if clashes && !same_file {
                use_file_sym = true;
            }
        }
        if let Some(pkg) = self.current_pkg.clone() {
            let file = self.current_file.clone().unwrap_or_default();
            self.fn_first_file
                .entry((pkg, f.name.clone()))
                .or_insert(file);
        }

        if let Some(pkg) = self.current_pkg.clone() {
            if let Some(existing) = self.symbol.fns_by_pkg.get(&(pkg.clone(), f.name.clone())) {
                if !existing.is_empty() && !use_file_sym {
                    // 1) 同元数 —— 无法区分
                    if existing.iter().any(|s| s.params.len() == arity) {
                        return Err(format!(
                            "函数「{name}」在包「{pkg}」里有两个形参个数都是 {n} 的定义，无法按元数区分。\n                               （都是 公开 时必须改名；都是私有且在不同文件时本可自动按文件区分，\n                               说明这两个定义在同一个文件里，或者其中至少一个是 公开）",
                            name = f.name, pkg = pkg, n = arity
                        ));
                    }
                    // 2) 返回类型须一致（简化返回类型推断：任一重载的返回类型都通用）
                    if existing[0].ret != ret_type {
                        return Err(format!(
                            "重载函数「{name}」各定义的返回类型必须一致（现有 {a:?}，新增 {b:?}）。",
                            name = f.name, a = existing[0].ret, b = ret_type
                        ));
                    }
                    // 3) 重载禁默认参数 / 变参
                    if def_has_default
                        || def_is_variadic
                        || self.symbol.fn_defaults.contains_key(&f.name)
                        || self.symbol.fn_variadic.contains(&f.name)
                    {
                        return Err(format!(
                            "重载函数「{name}」不支持默认参数或变参（会让按元数解析产生歧义）。请去掉默认/变参，或改名。",
                            name = f.name
                        ));
                    }
                }
            }
        }

        if use_file_sym && self.symbol.own_private_sig(&f.name, arity).is_some() {
            let pkg = self.current_pkg.as_deref().unwrap_or("");
            return Err(format!(
                "函数「{name}」在包「{pkg}」的同一文件里重复定义了形参个数为 {arity} 的私有函数。",
                name = f.name,
            ));
        }

        // 包内唯一符号：把元数纳入 mangle —— 不同元数的重载得到互异 LLVM 符号，
        // 同元数已在上面报错。跨包同名（主程序.注册 vs Harness.注册）也天然分开。
        let mangled = if use_file_sym {
            self.private_symbol_name(&f.name, arity)
        } else {
            super::pkg_symbol_name(self.current_pkg.as_deref(), &f.name, arity)
        };
        let func = self.module.add_function(&mangled, fn_type, None);

        let sig = FnSignature {
            params: param_types,
            ret: ret_type,
        };
        // 包内签名（重载集）+ 扁平签名（fallback / 未标包时）
        //
        // 走文件符号的那个**不进包级重载集** —— 它是文件私有的，进去就又跟
        // 头一个占位者撞元数了。它的签名单独记在 私有签名 里，调用点先查那儿。
        if use_file_sym {
            if let Some(pkg) = self.current_pkg.clone() {
                // 当函数值用时要能按签名找到索引
                self.symbol.register_fn_value_sig(sig.clone());
                self.symbol
                    .private_sigs
                    .entry((
                        pkg,
                        self.current_file.clone().unwrap_or_default(),
                        f.name.clone(),
                    ))
                    .or_default()
                    .push(sig.clone());
            }
        } else if let Some(pkg) = self.current_pkg.clone() {
            self.symbol
                .add_package_function(pkg, f.name.clone(), sig.clone());
        }
        self.symbol.func.entry(f.name.clone()).or_insert(sig);
        // 记录形参名（`工具模式` 生成 tool schema 时需要参数名）
        self.symbol
            .fn_param_names
            .entry(f.name.clone())
            .or_insert_with(|| f.parameters.iter().map(|p| p.name.clone()).collect());
        // 记录函数与形参的编译期注解（@工具/@描述/@只读/@需审批/@禁止/@可选）
        let mut meta = super::type_check::FnMetadata::default();
        for a in &f.annotations {
            match a.name.as_str() {
                "工具" | "描述" | "说明" => {
                    if a.arg.is_some() {
                        meta.desc = a.arg.clone();
                    }
                }
                "只读" => meta.risk = 0,
                "需审批" | "写操作" => meta.risk = 1,
                "禁止" | "危险" => meta.risk = 2,
                _ => {}
            }
        }
        for p in &f.parameters {
            let p_desc = p
                .annotations
                .iter()
                .find(|a| a.name == "描述" || a.name == "说明")
                .and_then(|a| a.arg.clone());
            let p_opt = p.annotations.iter().any(|a| a.name == "可选") || p.default_value.is_some();
            meta.param_descs.push(p_desc);
            meta.param_optional.push(p_opt);
        }
        self.symbol
            .fn_annotations
            .entry(f.name.clone())
            .or_insert(meta);
        // 记录默认参数值（供调用少传时补齐）
        let default_val: Vec<Option<crate::parser::ast::AstNode>> = f
            .parameters
            .iter()
            .map(|p| p.default_value.as_ref().map(|b| (**b).clone()))
            .collect();
        if default_val.iter().any(|d| d.is_some()) {
            self.symbol
                .fn_defaults
                .entry(f.name.clone())
                .or_insert(default_val);
        }
        // 记录变参函数（末位形参带 `...`），调用点据此打包尾实参
        if f.parameters.last().map(|p| p.is_variadic).unwrap_or(false) {
            self.symbol.fn_variadic.insert(f.name.clone());
        }
        Ok(func)
    }

    /// 这个 (当前包, 当前文件, 名, 元数) 是不是走文件作用域符号。
    /// 登记那一趟往 私有签名 里塞过就是。
    pub(super) fn uses_file_scoped_symbol(&self, nm: &str, arity: usize) -> bool {
        self.symbol.own_private_sig(nm, arity).is_some()
    }

    /// 第二趟：生成一个用户函数的函数体。
    pub(super) fn emit_fn_body(&mut self, f: &FunctionDeclaration) -> Result<(), String> {
        // mangle / 签名都按本定义的形参个数取 —— 精确对应本 f（重载各元数独立符号）。
        let arity = f.parameters.len();
        // 登记那一趟给这个 (包,文件,名,元数) 记了私有签名 → 说明它走的是文件符号，
        // 函数体也必须挂到同一个符号上，否则生成的是一个没人调用的孤儿函数。
        let mangled = if self.uses_file_scoped_symbol(&f.name, arity) {
            self.private_symbol_name(&f.name, arity)
        } else {
            super::pkg_symbol_name(self.current_pkg.as_deref(), &f.name, arity)
        };
        // 上一个函数留下的调试位置在这里彻底清掉：协程分支下面就 return 了，
        // 它生成的函数没有 DISubprogram，继承到位置就是 verifier 错。
        self.dbg_leave_fn();
        // QI_CORO：协程函数（返回 未来<T> 且含 等待）走 coro 变换（llvm.coro.*）。
        if self.coro_fns.contains(&mangled) {
            return self.emit_coro_fn_body(f);
        }
        let func = self
            .module
            .get_function(&mangled)
            .ok_or_else(|| format!("函数原型缺失: {}", f.name))?;

        let sig = self
            .symbol
            .resolve_overload(&f.name, arity)
            .cloned()
            .ok_or_else(|| format!("函数签名缺失: {}", f.name))?;

        // 每个函数独立的局部变量表 / 作用域 / 返回类型 / try 深度
        self.var_table.clear();
        self.scope_shadow_stack.clear();
        self.arc_hidden_rc_slots.clear();
        self.defer_stack.clear();
        self.in_defer = false;
        self.symbol.enter_scope();
        self.current_ret_type = sig.ret;
        self.try_depth = 0; // E4：异常 frame 栈按函数平衡，跨函数不串
        self.fn_used_try = false;

        let entry = self.ctx.append_basic_block(func, "entry");
        self.builder.position_at_end(entry);

        // 调试信息：DW_AT_name 用中文原名（lldb 显示 / backtrace 可读），
        // DW_AT_linkage_name 用 mangled 符号（对得回 nm 看到的东西）。
        self.dbg_enter_fn(func, &f.name, &mangled, f.span, &sig.params, sig.ret);

        // 剖析：序言计时（QI_PROF 关时空操作），用中文原名当显示名
        self.prof_enter(&f.name)?;

        // 形参落地为 alloca 局部变量
        let saved_weak_locals = std::mem::take(&mut self.weak_locals);
        for (i, p) in f.parameters.iter().enumerate() {
            let t = sig.params.get(i).copied().unwrap_or(QiType::Int);
            let llvmt = self
                .llvm_basic_type(t)
                .ok_or_else(|| format!("参数 {} 类型无效", p.name))?;
            let ptr = self
                .builder
                .build_alloca(llvmt, &p.name)
                .map_err(|e| e.to_string())?;
            let arg = func
                .get_nth_param(i as u32)
                .ok_or_else(|| format!("缺少第 {} 个形参", i))?;
            self.builder
                .build_store(ptr, arg)
                .map_err(|e| e.to_string())?;
            // ARC：若函数体可证明对本 RC 形参只借用（无覆写、无别名释放风险），
            // 则跳过序言 retain 与出口 release（零原子开销）；否则按保守路径 retain + 出口 release。
            if self.arc_enabled()
                && super::ownership::is_rc_type(t)
                && super::ownership::body_can_borrow_rc_param(&f.body, &p.name)
            {
                self.weak_locals.insert(p.name.clone());
            } else {
                self.arc_retain_any(arg, t);
            }
            // 调试信息：形参序号 1-based，lldb `frame variable` 据此列参数。
            self.dbg_local_var(&p.name, t, ptr, p.span, Some(i as u32 + 1));
            if super::char_display::is_char_annotation(p.type_annotation.as_ref()) {
                self.mark_char_slot(ptr);
            }
            self.var_table.insert(p.name.clone(), (ptr, t));
            self.symbol.declare_var(&p.name, t);
        }

        let body_res: Result<(), String> = (|| {
            for stmt in &f.body {
                self.emit_stmt(stmt, func)?;
                if self.cur_block_terminated() {
                    break;
                }
            }

            // body 未显式 return 时补默认返回
            if !self.cur_block_terminated() {
                self.emit_defers(func)?;
                self.prof_exit()?; // 剖析：落底出口计时
                self.arc_release_locals()?; // ARC：落底出口释放字符串局部
                if sig.ret.future_inner().is_some() {
                    let fut = self
                        .wrap_ready_future(self.ctx.i64_type().const_zero().into(), QiType::Int)?;
                    self.builder
                        .build_return(Some(&fut))
                        .map_err(|e| e.to_string())?;
                } else {
                    match self.llvm_basic_type(sig.ret) {
                        Some(rt) => {
                            let zero = rt.const_zero();
                            self.builder
                                .build_return(Some(&zero))
                                .map_err(|e| e.to_string())?;
                        }
                        None => {
                            self.builder.build_return(None).map_err(|e| e.to_string())?;
                        }
                    }
                }
            }
            Ok(())
        })();
        self.weak_locals = saved_weak_locals;
        body_res?;

        if self.fn_used_try {
            self.protect_setjmp_locals(func);
        }
        self.dbg_leave_fn(); // 位置粘性，见 调试信息.rs 模块头
        self.symbol.exit_scope();
        Ok(())
    }
}
