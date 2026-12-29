//! 标准库分发 + 导入别名。
//!
//! 模块限定调用 `IO.打印行(x)` / `字符串::字节长度(s)` / `J.解码(s)` / `时间.现在()`
//! → 通过 ModuleRegistry 查到「中文模块.方法 → qi_runtime_* + 签名」，据签名生成
//! 类型正确的 FFI call（参数/返回类型不再猜）。运行时符号按需 declare 一次。
//!
//! 导入别名：`导入 标准库.输入输出 作为 IO` 让 `IO` 解析到模块「输入输出」。

use super::types::QiType;
use super::CodegenBackend;
use crate::codegen::module_registry::ModuleFunction;
use crate::parser::ast::{AstNode, Program};
use inkwell::types::{BasicMetadataTypeEnum, BasicType, BasicTypeEnum};
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum};
use inkwell::AddressSpace;

impl<'ctx> CodegenBackend<'ctx> {
    /// 从一个模块的导入语句收集标准库别名（alias/末段名 → 中文模块名）。
    ///
    /// 顺带校验「标准库.X」里的 X 真的存在。以前不校验，后果比想象的隐蔽：
    /// `导入 标准库.日期时间 作为 时间;` 根本没有「日期时间」这个模块，但因为别名
    /// 恰好叫「时间」，`时间.睡眠毫秒()` 会经「别名当模块名」的回退路径解析到真正的
    /// 「时间」模块 —— **编译通过、运行正常**。换个别名（`作为 钟`）才会在 codegen
    /// 阶段报「模块没有这个函数」，而错误信息指着一个压根不存在的模块名，
    /// 让人以为是函数少了。在导入这一行就拦住，错在哪一目了然。
    pub(super) fn collect_import_aliases(&mut self, program: &Program) -> Result<(), String> {
        let key = (program.source_path.clone(), program.package_name.clone());
        let mut local = self.program_aliases.remove(&key).unwrap_or_default();

        for imp in &program.imports {
            let is_stdlib = imp.module_path.first().map(|s| s.as_str()) == Some("标准库");
            if !is_stdlib {
                // 用户包别名与命名空间导入：
                //   `导入 Web.持久会话 作为 会话存储` → 会话存储 → "Web.持久会话"
                //   `导入 Web;` / `导入 CLI;`         → Web → "Web" / CLI → "CLI"
                // 记下来让 `包名.函数()` 与 `包名.类型` 都能按来源包精确消歧。
                let pkg_name = imp.module_path.join(".");
                if let Some(alias) = &imp.alias {
                    local.pkg_alias.insert(alias.clone(), pkg_name.clone());
                    self.global_pkg_alias
                        .entry(alias.clone())
                        .or_insert(pkg_name);
                } else if imp.items.is_none() {
                    if let Some(last) = imp.module_path.last() {
                        if last != "." && last != ".." {
                            local.pkg_alias.insert(last.clone(), pkg_name.clone());
                            self.global_pkg_alias
                                .entry(last.clone())
                                .or_insert(pkg_name);
                        }
                    }
                }
                continue;
            }
            // 末段是中文模块名，如 标准库.输入输出 → 输入输出
            let module_name = match imp.module_path.last() {
                Some(m) => m.clone(),
                None => continue,
            };
            // qi 实现的模块（标准库/X.qi）不在 FFI 注册表里 —— 搬完一个模块就会把它
            // 的 FFI 条目撤掉，那之后 has_module 是 false，但导入完全合法。
            let has_qi_impl = crate::qi_stdlib::source(&module_name).is_some();
            if !has_qi_impl && !self.registry_map.has_module(&module_name) {
                self.program_aliases.insert(key, local);
                return Err(format!(
                    "标准库里没有模块「{}」{}",
                    module_name,
                    similar_module_hint(&self.registry_map, &module_name)
                ));
            }
            if has_qi_impl {
                // 别名要按**用户包**登记，`导入 标准库.JSON 作为 J` 之后
                // `J.编码(x)` 才走得到包限定解析（表达式.rs 分支 3）。
                let alias = imp.alias.clone().unwrap_or_else(|| module_name.clone());
                local.pkg_alias.insert(alias.clone(), module_name.clone());
                self.global_pkg_alias
                    .entry(alias)
                    .or_insert_with(|| module_name.clone());
                if !self.registry_map.has_module(&module_name) {
                    continue; // 纯 qi 实现，没有 FFI 别名可登记
                }
            }
            // 别名（作为 X）优先；否则用模块名自身
            let alias = imp.alias.clone().unwrap_or_else(|| module_name.clone());
            local
                .import_alias
                .insert(alias.clone(), module_name.clone());
            self.global_import_alias
                .entry(alias)
                .or_insert_with(|| module_name.clone());
            // 模块名本身也可直接用（无别名时的 IO.xxx / 时间.xxx）；
            // 用 entry().or_insert 避免覆盖本文件显式声明的同名别名。
            local
                .import_alias
                .entry(module_name.clone())
                .or_insert_with(|| module_name.clone());
            self.global_import_alias
                .entry(module_name.clone())
                .or_insert(module_name);
        }

        self.program_aliases.insert(key, local);
        self.activate_program_context(program.package_name.clone(), program.source_path.clone());
        Ok(())
    }

    /// 从一个模块的 destructure 导入收集「裸名 → 来源包」映射（结构体+函数共用）：
    /// `导入 Web::{应用, 创建应用}` → 本模块里裸名 `应用`/`创建应用` 优先解析到 Web 包。
    /// 项目里跨包同名符号（Web::应用 vs CLI::应用）靠这个消歧；
    /// 同一模块从多个来源导入同名符号 → 记歧义（解析时报编译错误）。
    pub(super) fn collect_symbol_imports(&mut self, program: &Program) {
        let caller = program.package_name.clone();
        for imp in &program.imports {
            let first_seg = match imp.module_path.first() {
                Some(s) => s.as_str(),
                None => continue,
            };
            // 标准库 / 相对路径导入没有跨包结构体归属问题
            if first_seg == "标准库" || first_seg == "." || first_seg == ".." {
                continue;
            }
            let items = match &imp.items {
                Some(v) if !v.is_empty() => v,
                _ => continue,
            };
            // 记**全路径**：这里还看不到被导入文件的 `包` 声明，而声明与路径没有
            // 固定关系（包 Web.持久会话; / 包 Web; / 包 账户; 三种写法并存）。
            // 真实包名由解析处按 符号表::导入来源候选（全路径 → 首段 → … → 末段）
            // 逐个试出来 —— 只有真的注册了该符号的候选会命中。
            let source_url = imp.module_path.join(".");
            for item in items {
                self.symbol
                    .register_symbol_import(caller.clone(), item, &source_url);
            }
        }
    }

    /// 校验：destructure 导入的名字必须真实存在。
    ///
    /// 之前 `导入 Web::{压根没有这个函数}` 编译通过、运行静默不工作 —— 写 AI 笔记
    /// 时用了 qi-harness 新版才有的 API，而 qi_packages 里是旧副本，编译一路绿灯，
    /// 跑起来检索永远空，排查了很久才发现函数根本不存在。
    ///
    /// 判定刻意保守：只要这个名字在**整个编译单元**里作为函数/结构体/枚举/枚举变体
    /// 存在，就放行 —— 包再导出（`公开 导入 X;`）会让符号的实际归属包与导入路径
    /// 不一致，按来源包严格比对必然误报。真正拦的是「整个程序里根本没有这个名字」。
    pub(super) fn check_imports_exist(&self, program: &Program) -> Result<(), String> {
        for imp in &program.imports {
            let first_seg = match imp.module_path.first() {
                Some(s) => s.as_str(),
                None => continue,
            };
            // 标准库走注册表，相对导入不做包级校验
            if first_seg == "标准库" || first_seg == "." || first_seg == ".." {
                continue;
            }
            let items = match &imp.items {
                Some(v) if !v.is_empty() => v,
                _ => continue,
            };
            for item in items {
                if self.symbol.name_exists_in_any_pkg(item) {
                    continue;
                }
                return Err(format!(
                    "导入的符号「{name}」不存在：`导入 {src}::{{{name}}}` 里没有这个名字。\n\
                     整个编译单元里都找不到叫「{name}」的函数/结构体/枚举/变体。\n\
                     常见原因：拼错了，或者 qi_packages 里的那份依赖是旧版本、还没有这个 API。",
                    name = item,
                    src = imp.module_path.join("."),
                ));
            }
        }
        Ok(())
    }

    /// 校验：本模块本地定义的函数名，不得与它 destructure 导入进来的同名**函数**冲突。
    ///
    /// Qi 目前**不按签名做重载解析**：当一个名字既有本地定义、又被导入时，本地定义会
    /// 遮蔽导入，调用点静默绑到本地那个。若你本想调导入的那个、实参却不匹配本地签名，
    /// 就会报成「参数个数错」或「结构体无字段 X」——伪装成别的错误，极难排查
    /// （qi-harness 的 `评估.运行` vs `代理.运行` 就踩过这个坑）。这里编译期直接拦下。
    ///
    /// 必须在 登记函数 之后调用（依赖 符号.函数按包 判定导入项是否为函数）。
    pub(super) fn check_import_shadowing(&self, program: &Program) -> Result<(), String> {
        use std::collections::HashSet;
        let mut local_fn: HashSet<&str> = HashSet::new();
        for stmt in &program.statements {
            if let crate::parser::ast::AstNode::FnDecl(f) = stmt {
                local_fn.insert(f.name.as_str());
            }
        }
        if local_fn.is_empty() {
            return Ok(());
        }
        for imp in &program.imports {
            let first_seg = match imp.module_path.first() {
                Some(s) => s.as_str(),
                None => continue,
            };
            if first_seg == "标准库" || first_seg == "." || first_seg == ".." {
                continue;
            }
            // 同包导入（来源包 == 本模块所属包）放行：同包内同名不同元数是合法重载，
            // 共用同一 (包,名) 重载集，不构成「本地遮蔽外部导入」。只拦真正的跨包遮蔽。
            if program.package_name.as_deref() == Some(first_seg) {
                continue;
            }
            let items = match &imp.items {
                Some(v) if !v.is_empty() => v,
                _ => continue,
            };
            for item in items {
                // 仅当：本地也定义同名函数，且该名字在来源包里确实是个函数
                if local_fn.contains(item.as_str())
                    && self
                        .symbol
                        .fns_by_pkg
                        .contains_key(&(first_seg.to_string(), item.clone()))
                {
                    return Err(format!(
                        "函数名冲突：本模块定义了函数「{name}」，又从 `{src}` 导入了同名函数。\n\
                         Qi 暂不按签名重载解析——本地定义会遮蔽导入，调用点会静默绑到本地那个，\n\
                         实参不符时报成「参数个数错」或「结构体无字段 X」，极难排查。\n\
                         修复：给本地函数改个名（如「{name}套件」之类），或删掉该导入项。",
                        name = item,
                        src = imp.module_path.join("."),
                    ));
                }
            }
        }
        Ok(())
    }

    /// 把「接收者(标识符) + 方法名」当作标准库调用尝试解析。
    /// 返回 Ok(None)：不是标准库调用；Ok(Some(...))：已生成调用（可能 void→None）。
    pub(super) fn try_stdlib_call(
        &mut self,
        object: &AstNode,
        method: &str,
        arguments: &[AstNode],
    ) -> Result<Option<Option<(BasicValueEnum<'ctx>, QiType)>>, String> {
        // 接收者必须是裸标识符（模块名或别名），且不是局部变量。
        let ident = match object {
            AstNode::IdentExpr(id) => &id.name,
            _ => return Ok(None),
        };
        if self.var_table.contains_key(ident) {
            return Ok(None); // 是个变量，不是模块
        }

        // `字符串::字节长度` 会带 :: 前缀
        let method = method.trim_start_matches(':');

        // 显式导入的用户包命名空间/别名（如 `导入 CLI;`、`导入 Web;`）优先于
        // 同名标准库模块的裸名回退（例如标准库注册表里也有 `"CLI"` 作为命令行别名）。
        // 若本文件显式导入了 `标准库.X`，`import_alias` 会包含它，不走此分支。
        if !self.import_alias.contains_key(ident)
            && self.symbol.pkg_alias.contains_key(ident)
            && self.symbol.resolve_pkg_for_fn(ident, method).is_some()
        {
            return Ok(None);
        }

        // 解析模块名：先查别名，否则直接把 ident 当模块名
        let module_name = self
            .import_alias
            .get(ident)
            .cloned()
            .unwrap_or_else(|| ident.clone());

        // 有 qi 实现的标准库模块：让路给用户模块解析（表达式.rs 的分支 3），
        // 不要在这儿命中 FFI 注册表。
        //
        // 两份实现会同时存在一段时间 —— 模块是一个一个搬过去的，FFI 表里那份
        // 还留着当逃生口（QI_STDLIB_FFI）。所以这里必须显式定优先级，否则
        // `导入 标准库.JSON` 之后 `JSON.编码(x)` 仍然会落到 qi_json_encode，
        // 搬过去的 qi 代码一行都不会被执行，而且毫无迹象。
        //
        // **必须同时满足「这个模块真有 qi 实现」**。只看 函数按包 里有没有同名
        // 函数是不够的：用户包完全可以跟标准库模块**重名**。qi-grpc 就是
        // `包 gRPC;` 外加 `导入 标准库.gRPC 作为 运行时`，两边还都有
        // `调用带元数据` / `开流`。只按名字让路的话，`运行时.调用带元数据(五个参数)`
        // 会被解析到本包那个签名不同的同名函数上，LLVM 模块校验当场报
        // 「Incorrect number of arguments」。
        if crate::qi_stdlib::source(&module_name).is_some()
            && (self
                .symbol
                .fns_by_pkg
                .contains_key(&(module_name.clone(), method.to_string()))
                || self
                    .symbol
                    .generic_fn_templates
                    .get(method)
                    .is_some_and(|t| t.pkg.as_deref() == Some(module_name.as_str())))
        {
            return Ok(None);
        }

        // 在注册表里找函数（中文模块名直接是 key）
        let mf = match self.registry_map.get_function(&module_name, method) {
            Some(f) => f.clone(),
            None => {
                // 试 "标准库.模块" 形式
                let alt = format!("标准库.{}", module_name);
                match self.registry_map.get_function(&alt, method) {
                    Some(f) => f.clone(),
                    None => {
                        // bug ② 修复：接收者确定是标准库模块（经 导入 标准库.X 登记的
                        // 别名）而模块里没有这个方法 → 直接报错。旧行为返回 None 后
                        // 落到「按名跨模块查找」，JSON.解析 会被随机分发到
                        // qi_datetime_parse / qi_multipart_parse（HashMap 序）。
                        if self.import_alias.contains_key(ident) {
                            let mut has_mod_name: Vec<String> = Vec::new();
                            let mut paths = self.registry_map.module_paths();
                            paths.sort();
                            for p in paths {
                                if p.starts_with("标准库.") {
                                    continue; // 双注册去重（只报短名）
                                }
                                if let Some(m) = self.registry_map.get_module(p) {
                                    if m.get_function(method).is_some() {
                                        has_mod_name.push(p.clone());
                                    }
                                }
                            }
                            let hint = if has_mod_name.is_empty() {
                                String::new()
                            } else {
                                format!(
                                    "（名为「{}」的函数定义在：{}）",
                                    method,
                                    has_mod_name.join("、")
                                )
                            };
                            return Err(format!(
                                "标准库模块「{}」没有函数「{}」{}",
                                module_name, method, hint
                            ));
                        }
                        return Ok(None);
                    }
                }
            }
        };

        self.emit_stdlib_call(&mf, arguments).map(Some)
    }

    /// 无模块限定的标准库调用：`MD5哈希(x)`、`创建等待组()` 等（导入了名字但不带模块前缀）。
    /// 在所有已注册模块里找同名函数，命中即按其签名发射。返回 None 表示不是 stdlib 函数。
    ///
    /// bug ② 修复：同名函数注册在多个模块（映射到**不同** runtime 符号，如 解析 →
    /// qi_multipart_parse / qi_cli_parse / qi_datetime_parse）时，旧实现按 HashMap
    /// 迭代序取首命中 —— 同一份源码每次编译分发目标都可能不同。现在：
    /// 歧义 → 直接报编译错误，要求写模块限定（时间.解析(x) 等）；
    /// 唯一 → 正常发射（多数无限定调用，如 MD5哈希）。
    pub(super) fn try_unqualified_stdlib(
        &mut self,
        name: &str,
        arguments: &[AstNode],
    ) -> Result<Option<Option<(BasicValueEnum<'ctx>, QiType)>>, String> {
        let name = name.trim_start_matches(':');
        // 收集全部候选（模块名排序保证确定性；"X" 与 "标准库.X" 是同一模块的
        // 双注册，按 runtime 符号去重后不构成歧义）
        let mut paths = self.registry_map.module_paths();
        paths.sort();
        let mut candidate: Vec<(String, ModuleFunction)> = Vec::new();
        for path in paths {
            if let Some(m) = self.registry_map.get_module(path) {
                if let Some(f) = m.get_function(name) {
                    if !candidate
                        .iter()
                        .any(|(_, g)| g.runtime_name == f.runtime_name)
                    {
                        candidate.push((path.clone(), f.clone()));
                    }
                }
            }
        }
        match candidate.len() {
            0 => Ok(None),
            1 => self.emit_stdlib_call(&candidate[0].1, arguments).map(Some),
            _ => {
                let modules: Vec<String> = candidate
                    .iter()
                    .map(|(p, _)| p.trim_start_matches("标准库.").to_string())
                    .collect();
                Err(format!(
                    "函数「{}」在多个标准库模块中都有定义（{}），无限定调用有歧义。\
                     请写模块限定形式，如 {}.{}(...)",
                    name,
                    modules.join("、"),
                    modules[0],
                    name
                ))
            }
        }
    }

    /// 在所有已注册模块里找一个同名函数（用于无限定 stdlib 调用），返回其 clone。
    /// 模块路径**排序后**遍历 —— HashMap 迭代序随机，否则同名函数（如 解析）
    /// 每次编译命中的模块都可能不同（bug ②：同源码随机行为）。
    pub(super) fn lookup_any_module_fn(&self, name: &str) -> Option<ModuleFunction> {
        let mut paths = self.registry_map.module_paths();
        paths.sort();
        for path in paths {
            if let Some(m) = self.registry_map.get_module(path) {
                if let Some(f) = m.get_function(name) {
                    return Some(f.clone());
                }
            }
        }
        None
    }

    /// 按（注册表模块名, 方法名）精确发射一次标准库调用 —— 供内建分发
    /// （如 `长度(字符串)` → 字符串.字符数量）等编译器内部改写用，
    /// 不经过任何按名跨模块查找。
    pub(super) fn emit_module_fn_call(
        &mut self,
        module: &str,
        method: &str,
        arguments: &[AstNode],
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        let mf = self
            .registry_map
            .get_function(module, method)
            .or_else(|| {
                self.registry_map
                    .get_function(&format!("标准库.{}", module), method)
            })
            .cloned()
            .ok_or_else(|| format!("标准库注册表缺 {}.{}", module, method))?;
        self.emit_stdlib_call(&mf, arguments)
    }

    /// 据 ModuleFunction 签名 declare（一次）+ call。
    fn emit_stdlib_call(
        &mut self,
        mf: &ModuleFunction,
        arguments: &[AstNode],
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        let ret = registry_type_to_qi(&mf.return_type);

        // 雷 B：实参个数必须与注册签名严格相等。少传 → 被调原生 FFI 读到未初始化
        // 寄存器（常是野指针）→ `CStr::from_ptr(garbage)` → **内容相关的偶发段错误**
        // （崩不崩取决于那个寄存器上次的残留值，极难定位）。多传 → 多余实参虽被忽略，
        // 但基本是调用点写错了，一并拦下。
        // 注册表里所有条目都是**定长签名**（ModuleFunction.param_types 是固定 Vec，
        // 无变参/可选参标记 —— 已核对全表 590 条，无同 runtime_name 多 arity 项），
        // 故此处要求 arguments.len() == param_types.len()。
        // 早于 LLVM 原型构建拦截：给出带函数名的清晰中文错误，而不是让 LLVM 校验器
        // 吐一句无源码定位的英文「Incorrect number of arguments」，也堵死「原型被
        // 别处以更低 arity 预声明 → 校验器放行 → 运行时踩野指针」的静默漏洞。
        if arguments.len() != mf.param_types.len() {
            return Err(format!(
                "标准库函数「{}」需要 {} 个实参，实际传了 {} 个。\n\
                 实参个数不符 —— 少传会让原生函数读到未初始化寄存器（野指针），\n\
                 引发内容相关的偶发段错误；请核对调用点的参数个数。",
                mf.name,
                mf.param_types.len(),
                arguments.len()
            ));
        }

        // 声明原型（幂等：已存在则复用）
        let func = match self.module.get_function(&mf.runtime_name) {
            Some(f) => f,
            None => {
                let param_llvm: Vec<BasicMetadataTypeEnum> = mf
                    .param_types
                    .iter()
                    .map(|t| self.registry_param_llvm_type(t))
                    .collect();
                let fn_type = if mf.return_type == "i32" {
                    // 同形参：Rust 返回 i32 就按 i32 声明，call 后再 sext 成 整数
                    self.ctx.i32_type().fn_type(&param_llvm, false)
                } else if registry_ret_is_raw_handle(&mf.return_type) {
                    // 未来<..> 等：Rust 返回裸指针、qi 侧当整数句柄用。wasm32 上指针 4 字节，
                    // 按 i64 声明是签名不匹配；按 ptr 声明、call 后 ptrtoint 两边都对。
                    self.ctx
                        .ptr_type(AddressSpace::default())
                        .fn_type(&param_llvm, false)
                } else {
                    match self.registry_llvm_ret(ret) {
                        Some(rt) => rt.fn_type(&param_llvm, false),
                        None => self.ctx.void_type().fn_type(&param_llvm, false),
                    }
                };
                self.module.add_function(&mf.runtime_name, fn_type, None)
            }
        };

        // 参数：按声明类型做隐式转换（int↔ptr 句柄、bool→i32、函数值/指针→ptr 等在此归一）
        let mut args: Vec<BasicMetadataValueEnum> = Vec::new();
        // ARC：runtime FFI 借用读入参（内部拷贝，不留指针）——OWNED 字符串
        // 临时在调用结束后释放。
        let mut arc_pending_free: Vec<BasicValueEnum> = Vec::new();
        // ARC：借用读 FFI（向量.* 等）的 OWNED 对象临时（数组字面量直传实参）
        // 同理调用结束后按类型释放。
        let mut arc_pending_obj: Vec<(BasicValueEnum, QiType)> = Vec::new();
        let borrowed_obj = super::ownership::is_borrowed_read_obj_ffi(&mf.runtime_name);
        for (i, a) in arguments.iter().enumerate() {
            let (v, vt) = self
                .emit_expr(a)?
                .ok_or_else(|| "标准库实参无值".to_string())?;
            if self.arc_enabled()
                && vt == QiType::String
                && v.is_pointer_value()
                && self.expr_owns_str(a)
            {
                arc_pending_free.push(v);
            }
            if self.arc_enabled()
                && matches!(
                    vt,
                    QiType::Struct(_) | QiType::Array(_) | QiType::Dict(_) | QiType::FnValue(_)
                )
                && v.is_pointer_value()
            {
                if borrowed_obj {
                    // 借用读 FFI（内部只拷贝数据，不私藏指针）：BORROWED 原样借出；
                    // OWNED 临时（如 向量.点积([1.0], [2.0]) 的字面量）调用后释放。
                    if self.expr_owns_rc(a, vt) {
                        arc_pending_obj.push((v, vt));
                    }
                } else if !self.expr_owns_rc(a, vt) {
                    // ARC：结构体/数组/闭包指针进 runtime FFI（列表::设置指针 / 网络::
                    // 异步服务 / 回调注册等可能**私藏**指针）→ 发送即转移：BORROWED 先
                    // retain（对应引用随藏点泄漏，宁泄漏不悬垂）；OWNED 直接转移，
                    // 不 retain 也不释放。
                    self.arc_retain_any(v, vt);
                }
            }
            let raw = mf.param_types.get(i).map(|s| s.as_str()).unwrap_or("整数");
            // 指针/ptr/数组 形参：实参统一按 ptr 传（fat obj 指针、句柄、字符串指针、
            // Qi 数组本体指针都可）
            if registry_type_is_ptr_param(raw) {
                let pv = if v.is_pointer_value() {
                    v.into_pointer_value()
                } else {
                    self.builder
                        .build_int_to_ptr(
                            v.into_int_value(),
                            self.ctx.ptr_type(AddressSpace::default()),
                            "i2p",
                        )
                        .map_err(|e| e.to_string())?
                };
                args.push(pv.into());
                continue;
            }
            let expected = registry_param_type_to_qi(raw);
            let cv = self.adapt_call_arg(v, vt, expected, &mf.name, i)?;
            if raw == "i32" {
                if let BasicMetadataValueEnum::IntValue(iv) = cv {
                    if iv.get_type().get_bit_width() != 32 {
                        let t = self
                            .builder
                            .build_int_cast(iv, self.ctx.i32_type(), "i64toi32")
                            .map_err(|e| e.to_string())?;
                        args.push(t.into());
                        continue;
                    }
                }
            }
            args.push(cv);
        }

        // 热路径内联：ARC 开启时，Qi 字符串在 ptr-24 处有 QI_STR_MAGIC、ptr-8 处有精确
        // 字节长度。`字符串::字节长度(s)` 直接 O(1) 读 header，免跨 FFI 调 strlen + UTF-8 重验；
        // null 返回 0，非 RC 外部 C 串回退调用 `qi_string_byte_length`。
        if self.arc_enabled()
            && mf.runtime_name == "qi_string_byte_length"
            && args.len() == 1
            && args[0].is_pointer_value()
        {
            let s_ptr = args[0].into_pointer_value();
            let i64t = self.ctx.i64_type();
            let i8t = self.ctx.i8_type();
            let cur_fn = self
                .builder
                .get_insert_block()
                .and_then(|b| b.get_parent())
                .ok_or_else(|| "qi_string_byte_length 内联不在函数体内".to_string())?;
            let null_bb = self.ctx.append_basic_block(cur_fn, "slen.null");
            let check_bb = self.ctx.append_basic_block(cur_fn, "slen.check");
            let fast_bb = self.ctx.append_basic_block(cur_fn, "slen.fast");
            let slow_bb = self.ctx.append_basic_block(cur_fn, "slen.slow");
            let done_bb = self.ctx.append_basic_block(cur_fn, "slen.done");

            let is_null = self
                .builder
                .build_is_null(s_ptr, "slen.isnull")
                .map_err(|e| e.to_string())?;
            self.builder
                .build_conditional_branch(is_null, null_bb, check_bb)
                .map_err(|e| e.to_string())?;

            self.builder.position_at_end(null_bb);
            self.builder
                .build_unconditional_branch(done_bb)
                .map_err(|e| e.to_string())?;

            self.builder.position_at_end(check_bb);
            let magic_ptr = unsafe {
                self.builder
                    .build_gep(
                        i8t,
                        s_ptr,
                        &[i64t.const_int((-24i64) as u64, true)],
                        "slen.mp",
                    )
                    .map_err(|e| e.to_string())?
            };
            let magic = self
                .builder
                .build_load(i64t, magic_ptr, "slen.magic")
                .map_err(|e| e.to_string())?
                .into_int_value();
            let is_rc = self
                .builder
                .build_int_compare(
                    inkwell::IntPredicate::EQ,
                    magic,
                    i64t.const_int(0x5149_5352_4331_0001u64, false),
                    "slen.isrc",
                )
                .map_err(|e| e.to_string())?;
            self.builder
                .build_conditional_branch(is_rc, fast_bb, slow_bb)
                .map_err(|e| e.to_string())?;

            self.builder.position_at_end(fast_bb);
            let cap_ptr = unsafe {
                self.builder
                    .build_gep(
                        i8t,
                        s_ptr,
                        &[i64t.const_int((-8i64) as u64, true)],
                        "slen.cp",
                    )
                    .map_err(|e| e.to_string())?
            };
            let fast_len = self
                .builder
                .build_load(i64t, cap_ptr, "slen.cap")
                .map_err(|e| e.to_string())?
                .into_int_value();
            self.builder
                .build_unconditional_branch(done_bb)
                .map_err(|e| e.to_string())?;

            self.builder.position_at_end(slow_bb);
            let slow_len = self
                .builder
                .build_call(func, &args, "slen.call")
                .map_err(|e| e.to_string())?
                .try_as_basic_value()
                .basic()
                .ok_or_else(|| "qi_string_byte_length 未返回值".to_string())?
                .into_int_value();
            self.builder
                .build_unconditional_branch(done_bb)
                .map_err(|e| e.to_string())?;

            self.builder.position_at_end(done_bb);
            let phi = self
                .builder
                .build_phi(i64t, "slen")
                .map_err(|e| e.to_string())?;
            let zero = i64t.const_zero();
            phi.add_incoming(&[(&zero, null_bb), (&fast_len, fast_bb), (&slow_len, slow_bb)]);
            for v in arc_pending_free {
                self.arc_release_str(v);
            }
            for (v, t) in arc_pending_obj {
                self.arc_release_any(v, t);
            }
            return Ok(Some((phi.as_basic_value(), ret)));
        }

        // 热路径内联：数学常量与基础数学运算直接降级成 LLVM 常量 / intrinsic，
        // 免跨 FFI 调用，并解锁常量折叠、死代码消除、硬件单指令（fsqrt/fabs/frint*/fmaxnm）与 SIMD 向量化。
        if let Some(inlined) = self.try_inline_math_stdlib(&mf.runtime_name, &args)? {
            for v in arc_pending_free {
                self.arc_release_str(v);
            }
            for (v, t) in arc_pending_obj {
                self.arc_release_any(v, t);
            }
            return Ok(Some((inlined, ret)));
        }

        let cs = self
            .builder
            .build_call(func, &args, "stdcall")
            .map_err(|e| e.to_string())?;
        for v in arc_pending_free {
            self.arc_release_str(v);
        }
        for (v, t) in arc_pending_obj {
            self.arc_release_any(v, t);
        }
        match cs.try_as_basic_value().basic() {
            Some(v) => {
                if mf.return_type == "i32" && v.is_int_value() {
                    let w = self
                        .builder
                        .build_int_s_extend(v.into_int_value(), self.ctx.i64_type(), "i32toi64")
                        .map_err(|e| e.to_string())?;
                    return Ok(Some((w.into(), ret)));
                }
                if registry_ret_is_raw_handle(&mf.return_type) && v.is_pointer_value() {
                    let iv = self
                        .builder
                        .build_ptr_to_int(v.into_pointer_value(), self.ctx.i64_type(), "p2i")
                        .map_err(|e| e.to_string())?;
                    return Ok(Some((iv.into(), ret)));
                }
                Ok(Some((v, ret)))
            }
            None => Ok(None),
        }
    }

    /// 把高频数学标准库调用直接降级为编译期常量或 LLVM intrinsic（`llvm.sqrt.f64` 等），
    /// 消除跨 FFI 开销并允许常量折叠、单指令降级与向量化。
    fn try_inline_math_stdlib(
        &self,
        runtime_name: &str,
        args: &[BasicMetadataValueEnum<'ctx>],
    ) -> Result<Option<BasicValueEnum<'ctx>>, String> {
        let f64t = self.ctx.f64_type();
        match (runtime_name, args.len()) {
            ("qi_math_pi", 0) => return Ok(Some(f64t.const_float(std::f64::consts::PI).into())),
            ("qi_math_e", 0) => return Ok(Some(f64t.const_float(std::f64::consts::E).into())),
            _ => {}
        }
        let unary_intrinsic = match runtime_name {
            "qi_math_sqrt" | "qi_runtime_math_sqrt" => Some("llvm.sqrt"),
            "qi_math_abs" | "qi_runtime_math_abs_float" => Some("llvm.fabs"),
            "qi_math_ceil" | "qi_runtime_math_ceil" => Some("llvm.ceil"),
            "qi_math_floor" | "qi_runtime_math_floor" => Some("llvm.floor"),
            "qi_math_round" | "qi_runtime_math_round" => Some("llvm.round"),
            "qi_math_exp" => Some("llvm.exp"),
            "qi_math_ln" => Some("llvm.log"),
            "qi_math_log10" => Some("llvm.log10"),
            "qi_math_log2" => Some("llvm.log2"),
            "qi_math_sin" | "qi_runtime_math_sin" => Some("llvm.sin"),
            "qi_math_cos" | "qi_runtime_math_cos" => Some("llvm.cos"),
            _ => None,
        };
        if let Some(iname) = unary_intrinsic {
            if args.len() == 1 && args[0].is_float_value() {
                if let Some(intr) = inkwell::intrinsics::Intrinsic::find(iname) {
                    if let Some(decl) = intr.get_declaration(&self.module, &[f64t.into()]) {
                        let cs = self
                            .builder
                            .build_call(decl, args, "math.intr")
                            .map_err(|e| e.to_string())?;
                        if let Some(v) = cs.try_as_basic_value().basic() {
                            return Ok(Some(v));
                        }
                    }
                }
            }
        }
        let binary_intrinsic = match runtime_name {
            "qi_math_pow" | "qi_runtime_math_pow" => Some("llvm.pow"),
            "qi_math_max" => Some("llvm.maxnum"),
            "qi_math_min" => Some("llvm.minnum"),
            _ => None,
        };
        if let Some(iname) = binary_intrinsic {
            if args.len() == 2 && args[0].is_float_value() && args[1].is_float_value() {
                if let Some(intr) = inkwell::intrinsics::Intrinsic::find(iname) {
                    if let Some(decl) = intr.get_declaration(&self.module, &[f64t.into()]) {
                        let cs = self
                            .builder
                            .build_call(decl, args, "math.intr2")
                            .map_err(|e| e.to_string())?;
                        if let Some(v) = cs.try_as_basic_value().basic() {
                            return Ok(Some(v));
                        }
                    }
                }
            }
        }
        Ok(None)
    }

    /// 实参适配：布尔→i32、整数↔浮点、指针句柄→i64、其它原样。
    fn adapt_call_arg(
        &self,
        v: BasicValueEnum<'ctx>,
        actual: QiType,
        expected: QiType,
        fn_name: &str,
        ordinal: usize,
    ) -> Result<BasicMetadataValueEnum<'ctx>, String> {
        // 布尔实参进 i64 整数参数：扩展
        if actual == QiType::Bool && (expected == QiType::Int || expected == QiType::Unknown) {
            let ext = self
                .builder
                .build_int_z_extend(v.into_int_value(), self.ctx.i64_type(), "b2i")
                .map_err(|e| e.to_string())?;
            return Ok(ext.into());
        }
        if expected.is_float() && !actual.is_float() && actual != QiType::String {
            let f = self
                .builder
                .build_signed_int_to_float(v.into_int_value(), self.ctx.f64_type(), "sitofp")
                .map_err(|e| e.to_string())?;
            return Ok(f.into());
        }
        // 期望整数(i64 句柄) 但实参是指针语义值（函数值/结构体/字符串误判）：ptr→int
        if expected == QiType::Int && v.is_pointer_value() {
            let iv = self
                .builder
                .build_ptr_to_int(v.into_pointer_value(), self.ctx.i64_type(), "p2i")
                .map_err(|e| e.to_string())?;
            return Ok(iv.into());
        }
        // 期望字符串(ptr)、实参却是整数 —— **这里以前是静默 int→ptr**。
        //
        // 那个转换几乎不可能是对的：形参声明成 字符串，被调的 Rust 侧就会
        // `CStr::from_ptr(它)`。把一个句柄/长度/下标当指针解引用 = 段错误，
        // 而且报出来只有一句「退出码 None」，源码里一个线索都没有。
        // 真正需要「整数当指针传」的形参在注册表里写的是 指针 / ptr / 数组，
        // 那几种在上面已经单独处理掉了。
        //
        // 实际踩到的：HTTP.获取状态码 收的是 URL 字符串，我按「句柄」传了个整数
        // 进去，编译一声不吭，运行直接崩。
        if expected == QiType::String && v.is_int_value() {
            return Err(format!(
                "标准库函数「{}」第 {} 个参数要 字符串，实际传的是 整数。\n\
                 整数当字符串指针传进原生函数会被 CStr::from_ptr 解引用 —— 段错误，\n\
                 而且没有任何源码线索。请核对参数顺序和类型。",
                fn_name,
                ordinal + 1
            ));
        }
        Ok(v.into())
    }

    /// 注册表参数类型字符串 → LLVM 元参数类型。
    fn registry_param_llvm_type(&self, t: &str) -> BasicMetadataTypeEnum<'ctx> {
        // 指针/ptr/数组 形参声明为 ptr（吃 fat obj 指针 / 字符串指针 / 句柄 / Qi 数组本体）
        if registry_type_is_ptr_param(t) {
            return self.ctx.ptr_type(AddressSpace::default()).into();
        }
        // 注册表写 i32 的形参：Rust 侧真的是 i32。以前一律按 i64 声明 —— x86_64 上
        // 被调方只读低 32 位所以看不出来，wasm 严格校验签名，i64 vs i32 直接被
        // wasm-ld 换成 unreachable 桩，一调用就 trap。call 前把 i64 实参 trunc 成 i32。
        if t == "i32" {
            return self.ctx.i32_type().into();
        }
        match registry_param_type_to_qi(t) {
            QiType::Float => self.ctx.f64_type().into(),
            QiType::String => self.ctx.ptr_type(AddressSpace::default()).into(),
            // 整数 / 句柄 / 布尔（运行时多收 i32/i64，这里统一按 i64 收，call 前已扩展）
            _ => self.ctx.i64_type().into(),
        }
    }

    /// 返回 Qi 类型 → LLVM 基础类型（用于 fn_type 返回）。
    fn registry_llvm_ret(&self, ret: QiType) -> Option<BasicTypeEnum<'ctx>> {
        match ret {
            QiType::Void => None,
            QiType::Float => Some(self.ctx.f64_type().into()),
            QiType::String | QiType::Array(_) => {
                Some(self.ctx.ptr_type(AddressSpace::default()).into())
            }
            _ => Some(self.ctx.i64_type().into()),
        }
    }
}

/// 注册表里按 ptr 收的形参：指针 / ptr / 各种 Qi 数组本体（都是 Rust 侧的裸指针）。
/// wasm32 上指针 4 字节、i64 8 字节，这些位置按 i64 声明就是签名不匹配。
pub(super) fn registry_type_is_ptr_param(t: &str) -> bool {
    matches!(
        t,
        "指针" | "ptr" | "数组" | "浮点数组" | "整数数组" | "字符串数组"
    )
}

/// 注册表写成 未来<..> 的返回：Rust 返回 `*mut Future`，qi 侧当整数句柄。
pub(super) fn registry_ret_is_raw_handle(t: &str) -> bool {
    t.starts_with("未来<")
}

/// 注册表返回类型字符串 → Qi 类型。
/// 关键（3-G）：裸 `ptr`/`指针` 在 registry 里几乎都表示**返回字符串**
/// （qi_db_query / qi_path_* / qi_random_uuid / qi_compress_gzip_string / 部分大模型/MCP），
/// 故返回侧把 ptr/指针 当字符串处理，后续拼接/字节长度/JSON.解码 类型才对。
pub(super) fn registry_type_to_qi(t: &str) -> QiType {
    match t {
        "字符串" | "ptr" | "指针" => QiType::String,
        "浮点数" | "double" => QiType::Float,
        "布尔" => QiType::Bool,
        "空" | "void" => QiType::Void,
        // 浮点数组：FFI 按 Qi 数组布局新分配（qi_obj_alloc，rc=1 交出）的
        // f64 元素数组（向量.加/归一化/数乘）
        "浮点数组" => QiType::Array(super::types::ElemType::Float),
        // 字符串数组：FFI 按 Qi 数组布局新分配（qi_obj_alloc 本体 + 每元素 rc=1 串）的
        // 字符串元素数组（反射.函数列表/结构体列表 等）。元素按指针存 → 访问返回字符串。
        "字符串数组" => QiType::Array(super::types::ElemType::Pointer),
        // 整数数组：同布局，i64 元素（JSON.字段整数数组 等）
        "整数数组" => QiType::Array(super::types::ElemType::Int),
        // 整数/i32/i64/未来<..> 一律按整数处理
        _ => QiType::Int,
    }
}

/// 注册表**参数**类型字符串 → Qi 类型。参数侧的 ptr/指针 多是句柄整数或 fat obj 指针，
/// 在 64 位平台按 i64 收发等价 —— 故参数侧仍把 ptr/指针 当整数，避免把句柄误当字符串。
pub(super) fn registry_param_type_to_qi(t: &str) -> QiType {
    match t {
        "字符串" => QiType::String,
        "浮点数" | "double" => QiType::Float,
        "布尔" => QiType::Bool,
        "空" | "void" => QiType::Void,
        _ => QiType::Int,
    }
}

/// 「你是不是想写 X」：先按子串/被包含挑近似的，一个都没有就把全部模块列出来。
///
/// 模块名都不长且是中文，编辑距离在这儿不如「包含关系」好使 ——
/// 实际的错法基本都是 日期时间/时间、IO/输入输出、集合/列表 这种多字少字。
fn similar_module_hint(
    registry_map: &crate::codegen::module_registry::ModuleRegistry,
    written: &str,
) -> String {
    let mut all_items: Vec<String> = registry_map
        .module_paths()
        .into_iter()
        .filter(|p| !p.starts_with("标准库.")) // 双注册去重，只留短名
        .cloned()
        .collect();
    all_items.sort();

    let similar: Vec<String> = all_items
        .iter()
        .filter(|m| m.contains(written) || written.contains(m.as_str()))
        .cloned()
        .collect();
    if !similar.is_empty() {
        return format!("，是不是想写：{}", similar.join(" / "));
    }
    format!("。可用的标准库模块：{}", all_items.join("、"))
}
