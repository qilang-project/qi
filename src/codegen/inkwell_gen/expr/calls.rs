//! Function calls, HTML template values, type casts, builtins, and print methods.

use super::super::type_check::infer_expr_type;
use super::super::types::QiType;
use super::super::CodegenBackend;
use crate::parser::ast::AstNode;
use inkwell::types::BasicMetadataTypeEnum;
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum};

impl<'ctx> CodegenBackend<'ctx> {
    /// 本编译单元里有没有**用户定义的**同名函数（不论元数、不论哪个包、
    /// 也算文件私有函数与 `外部 "库"` 声明）—— 声明.rs / 外部.rs 把每个声明过的
    /// 函数名都往 符号.函数 里落了一份，所以一张扁平表就够。
    ///
    /// 用途：让**无限定内置原语**给用户让路。并发.rs 的 生成同步内建、协程.rs 的
    /// 生成协程内建 挂着一批很短的裸名字（`完成` / `加锁` / `解锁` / `获取时间` /
    /// `取消协程` …），而它们在调用点的解析顺序排在用户函数**之前**。用户拿这些名字
    /// 定义了自己的函数，调用点就静默绑到运行时 FFI 上，返回一个句柄整数：
    ///
    ///   · 有类型标注 → 报「声明为聚合类型 结构体(N)，初值却是标量 整数」，
    ///     提示把人往「返回句柄的库函数」上引，跟真实原因（撞了内置名）毫无关系；
    ///   · 没有标注   → 直接段错误，退出码 None，没有任何源码线索。
    ///
    /// 所以只要这个名字被用户声明过（**哪怕元数对不上**），内置一律让路，走用户
    /// 函数的正常解析路径 —— 元数不符那边会报「没有接收 N 个实参的版本」，
    /// 是个能照着改的错误，而不是段错误。
    pub(in crate::codegen::inkwell_gen) fn user_defined_same_name_fn(&self, name: &str) -> bool {
        self.symbol.func.contains_key(name)
    }

    /// 解析用户函数调用目标：当前包 → destructure 导入来源包 → 全局唯一定义包 → 裸符号。
    /// 多包同名且无法定位 → None（**绝不随机挑包** —— 符号与签名必须来自同一个包，
    /// 否则实参适配/返回类型全错）。调用处据 函数候选包 报歧义错误。
    pub(in crate::codegen::inkwell_gen) fn try_resolve_user_fn(
        &self,
        name: &str,
        arg_count: usize,
    ) -> Option<(
        inkwell::values::FunctionValue<'ctx>,
        Option<super::super::type_check::FnSignature>,
    )> {
        // 先按实参个数选定重载签名（单一定义 → 直接它；多重载 → 元数精确匹配）。
        // 元数（= 选中签名的形参个数）用于 mangle —— 与声明侧一致，重载各得互异符号。
        let sig = self.symbol.resolve_overload(name, arg_count).cloned();
        let arity = sig.as_ref().map(|s| s.params.len()).unwrap_or(arg_count);

        // **本文件的私有函数最优先。**
        //
        // 一个包铺在十几个文件里时，两个文件各写一个 `函数 一参(x)` 是正常的，
        // 它们是各自的局部助手。声明侧给第二个及以后的加了文件前缀（见
        // 声明.rs 的 用文件符号），这里对应地先查本文件那份 —— 查不到再按
        // 老路走包级符号，所以跨文件调用别人的私有函数照旧能用。
        if let Some(priv_sig) = self.symbol.own_private_sig(name, arg_count).cloned() {
            let sym = self.private_symbol_name(name, arg_count);
            if let Some(f) = self.module.get_function(&sym) {
                return Some((f, Some(priv_sig)));
            }
        }

        // 当前包符号
        let curr = super::super::pkg_symbol_name(self.current_pkg.as_deref(), name, arity);
        if let Some(f) = self.module.get_function(&curr) {
            return Some((f, sig));
        }
        // destructure 导入指明的来源包。候选序列 = 导入模块路径的全路径/各段
        // （见 符号表::导入来源候选）—— 模块路径与文件 `包` 声明没有固定关系
        // （包 账户; / 包 Web; / 包 Web.持久会话; 三种写法并存），只有真的注册了
        // 符号的那个候选会命中，试不中不会误命中。
        for src in self.symbol.import_source_candidates(name) {
            let sym = super::super::pkg_symbol_name(Some(&src), name, arity);
            if let Some(f) = self.module.get_function(&sym) {
                return Some((f, sig));
            }
        }
        // 全局唯一定义包（多包同名 → 不猜，返回 None 交调用点报歧义）。
        // 先按元数筛：跨包同名但形参个数不同时，实参个数已经能唯一定位。
        if let [unique] = self
            .symbol
            .fn_candidate_pkgs_by_arity(name, arg_count)
            .as_slice()
        {
            let sym = super::super::pkg_symbol_name(Some(unique), name, arity);
            if let Some(f) = self.module.get_function(&sym) {
                return Some((
                    f,
                    sig.or_else(|| self.symbol.resolve_overload(name, arg_count).cloned()),
                ));
            }
        }
        if let [unique] = self.symbol.fn_candidate_pkgs(name).as_slice() {
            let sym = super::super::pkg_symbol_name(Some(unique), name, arity);
            if let Some(f) = self.module.get_function(&sym) {
                return Some((f, sig));
            }
        }
        // 再回退：无包符号（无包程序 / 单文件）
        let bare = super::super::pkg_symbol_name(None, name, arity);
        if let Some(f) = self.module.get_function(&bare) {
            return Some((f, sig.or_else(|| self.symbol.func.get(name).cloned())));
        }
        None
    }

    /// 用户函数调用 / 内建函数调用 / 打印调用。
    pub(in crate::codegen::inkwell_gen) fn emit_fn_call(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        // 限定包一进来就取走：它只作用于**本次**调用的被调函数解析，绝不能
        // 顺着漏进实参的代码生成（实参里的裸调用要按调用点自己的包解析）。
        let qual_pkg = self.qual_pkg.take();

        // 写了模块限定名且那个包确实有这个函数 → 就在**那个包**里解析。
        //
        // 以前 module_qualifier 只是被记下来、解析时完全不看，于是
        // `界面.转义HTML(x)` 和裸的 `转义HTML(x)` 走同一条按名查找；一旦有第二个
        // 包也叫 转义HTML，就报「函数名 转义HTML 歧义：定义于多个包」——
        // 可调用点明明已经写全了限定名，让人无从下手（只能改名绕开）。
        // 重载集是「当前包优先」的，把解析包临时切过去即可。
        if let Some(qualified) = call.module_qualifier.clone() {
            if self
                .symbol
                .fns_by_pkg
                .contains_key(&(qualified.clone(), call.callee.clone()))
                && self.symbol.current_pkg.as_deref() != Some(qualified.as_str())
            {
                let unqualified = crate::parser::ast::FunctionCallExpression {
                    module_qualifier: None,
                    ..call.clone()
                };
                self.qual_pkg = Some(qualified);
                return self.emit_fn_call(&unqualified);
            }
        }

        // QI_CORO 协程内建（如 执行器运行全部()）—— 无模块限定、无类型实参时拦截。
        // QI_CORO 关时 生成协程内建 恒返回 None，逐字节不变。
        // 用户自己定义了同名函数（如 `函数 取消协程(任务)`）就让路 —— 见 用户定义了同名函数。
        if call.module_qualifier.is_none()
            && call.type_arguments.is_empty()
            && !self.user_defined_same_name_fn(&call.callee)
        {
            if let Some(result) = self.emit_coro_builtin(&call.callee, &call.arguments)? {
                return Ok(result);
            }
        }

        // 内建 `长度(数组)` / `长度(字符串)`：必须在裸函数 stdlib 回退**之前**拦截——
        // 否则会命中 向量.长度（模长，返回浮点）：整数数组读成垃圾、浮点数组变 √Σx²、
        // 字符串直接 LLVM 校验崩（bug ③：长度(自己.字段) / 长度(串变量)）。
        // 数组读长度头；字符串走 字符串.字符数量（UTF-8 字符数 —— 中文语言的
        // 自然语义；字节数请显式 字符串::字节长度）。向量模长请显式写 向量.长度(x)。
        // 同上一条的孪生坑：`数组长度(x)`。
        //
        // 这个名字注册在 **JSON 模块**（qi_json_array_length，收的是句柄整数）。
        // 拿它去量一个原生 `数组<T>`，指针被当成句柄去查 JSON 表，查不到就
        // **返回 0** —— 不报错、不崩溃，给一个看着完全合理的数字。
        //
        // 线上真出过事：`如果 (第几 >= 数组长度(块)) 返回 ""` 恒真，于是课号后缀
        // 一律解析不出来，「成人德语 B1」出来的是英语幼儿内容，页面渲染正常、
        // 日志还打 ✓ 完成。只有真去读那一课的句子才发现。
        //
        // 原生数组走长度头，跟 `x.长度` 同一条路；整数句柄照旧交给 JSON。
        if call.callee == "数组长度"
            && call.module_qualifier.is_none()
            && call.arguments.len() == 1
            && call.type_arguments.is_empty()
        {
            let t = infer_expr_type(&call.arguments[0], &self.symbol);
            if t.array_elem().is_some() {
                if let Some((av, _)) = self.emit_expr(&call.arguments[0])? {
                    return self.emit_array_len(av.into_pointer_value()).map(Some);
                }
            }
        }

        // 写了限定名的不拦：`向量.长度(x)` 要的是模长，不是元素个数。
        //
        // 上面那条 数组长度 的拦截一直带着 module_qualifier.is_none() 守卫，这条漏了。
        // 以前不出事是因为 向量.长度 走的是标准库 FFI 分发，在 生成函数调用 之前就
        // 返回了，根本到不了这里。向量 的标量函数改成 qi 实现之后，它变成普通的包
        // 限定调用，于是掉进这个拦截：`向量.长度([3.0,4.0])` 返回 2 而不是 5 ——
        // 两个都是数字，不报错。
        //
        // 包限定解析（分支 3）会把 module_qualifier 挪进 限定包 再重入，所以两个都要看。
        let explicit_qual = call.module_qualifier.is_some() || qual_pkg.is_some();
        if call.callee == "长度"
            && !explicit_qual
            && call.arguments.len() == 1
            && call.type_arguments.is_empty()
        {
            let t = infer_expr_type(&call.arguments[0], &self.symbol);
            if t.array_elem().is_some() {
                if let Some((av, _)) = self.emit_expr(&call.arguments[0])? {
                    return self.emit_array_len(av.into_pointer_value()).map(Some);
                }
            }
            if t == QiType::String {
                let r = self.emit_module_fn_call("字符串", "字符数量", &call.arguments)?;
                return Ok(Some(r.ok_or_else(|| "字符数量 未返回值".to_string())?));
            }
        }

        // 类型定向结构化输出：`询问<结构体>(会话, 提示)` —— 编译期从结构体派生
        // JSON schema、发 response_format、把回复反序列化回强类型结构体。
        if call.callee == "询问" && !call.type_arguments.is_empty() {
            let rewritten = self.register_ask(call)?;
            return self.emit_fn_call(&rewritten);
        }

        // 类型定向 JSON 反序列化：`解码为::<T>(JSON对象句柄)` —— 把一个 JSON 对象
        // 句柄按 T 的字段逐个取出来建 T。与 询问::<T> 共用同一套建结构体逻辑，
        // 只是不经过 LLM。
        //
        // 为什么需要它：qilang 没有动态水合（反射只能读结构不能写字段），SQL 查询
        // 结果只能是 JSON，业务代码里到处是「J.获取整数(行,"id") / J.获取字符串(行,"名")」
        // 一个字段一个字段抠。有了这个原语，查出来的行可以直接变成结构体。
        if call.callee == "解码为" && !call.type_arguments.is_empty() {
            let rewritten = self.register_decode_as(call)?;
            return self.emit_fn_call(&rewritten);
        }

        // 编译期类型定向 JSON 序列化：`JSON编码(值) -> 字符串`
        if call.callee == "JSON编码" && call.arguments.len() == 1 {
            let rewritten = self.register_json_encode(call)?;
            return self.emit_fn_call(&rewritten);
        }

        // 编译期类型定向 JSON 反序列化：`JSON解码::<T>(文本) -> T`（支持结构体与数组，自动释放句柄）
        if call.callee == "JSON解码" && !call.type_arguments.is_empty() {
            let rewritten = self.register_json_decode(call)?;
            return self.emit_fn_call(&rewritten);
        }

        // 严格版：`尝试JSON解码::<T>(文本) -> 结果<T, 字符串>`，缺字段或类型不符走 败(原因)
        if call.callee == "尝试JSON解码" && !call.type_arguments.is_empty() {
            let rewritten = self.register_try_json_decode(call)?;
            return self.emit_fn_call(&rewritten);
        }

        // 可失败版：`尝试询问::<T>(会话, 提示)` 返回 结果<T, 字符串> —— 解析失败走 败(原始回复)，
        // 成功走 成(T)。合成一个带返回类型标注的包装函数（成/败 靠标注统一类型），
        // 体在所有函数后统一生成（同 待合成闭包 机制），调用点改写成普通调用。
        if call.callee == "尝试询问" && !call.type_arguments.is_empty() {
            let rewritten = self.register_try_ask(call)?;
            return self.emit_fn_call(&rewritten);
        }

        // 并行版：`异步询问::<T>(会话, 提示)` 返回 未来<T> —— 立即发出请求（HTTP 在
        // 独立线程在飞），`等待` 时才解码建 T。多个 异步询问 天然并行。
        if call.callee == "异步询问" && !call.type_arguments.is_empty() {
            return self.emit_async_ask(call).map(Some);
        }

        // 工具 schema 自动生成：`工具模式(某函数)` —— 编译期从函数签名（参数名+类型）
        // 生成 OpenAI tool 的 parameters JSON schema 字符串，免手写、免与函数漂移。
        if call.callee == "工具模式" && call.arguments.len() == 1 {
            if let Some(v) = self.emit_tool_schema(call)? {
                return Ok(Some(v));
            }
        }

        // 工具描述读取：`工具描述(某函数)` → 编译期返回 `@工具("...")` / `@描述("...")` 文案
        if call.callee == "工具描述" && call.arguments.len() == 1 {
            if let Some(v) = self.emit_tool_desc(call)? {
                return Ok(Some(v));
            }
        }

        // 工具风险等级：`工具风险(某函数)` → 编译期返回 0(只读) / 1(需审批) / 2(禁止)
        if call.callee == "工具风险" && call.arguments.len() == 1 {
            if let Some(v) = self.emit_tool_risk(call)? {
                return Ok(Some(v));
            }
        }

        // 工具参数自动反序列化：`工具适配(某函数)` —— 生成一个 函数(字符串):字符串 适配器，
        // 把模型给的 JSON args 拆成类型化实参再调该函数。省去每个工具手写解析 + 消除参数错配。
        if call.callee == "工具适配" && call.arguments.len() == 1 {
            if let Some(v) = self.emit_tool_adapter(call)? {
                return Ok(Some(v));
            }
        }

        // 编译期模板：`填充模板("查{城市}天气", 城市值, ...)` —— 模板须为字符串字面量，
        // 编译期拆 {洞}，**洞数与实参数不符直接编译错误**（编译期查洞），与格式字符串同走 qi_string_format_parts。
        if call.callee == "填充模板" && !call.arguments.is_empty() {
            return self.emit_fill_template(call).map(Some);
        }

        // HTML 模板洞由前端自动包装。这里按静态类型生成不可伪造的内部标签值，
        // 运行时只负责据标签选择文本转义、子块组合或布尔属性。
        if matches!(
            call.callee.as_str(),
            "__qi_html正文值" | "__qi_html属性值" | "__qi_html条件值" | "__qi_html键值"
        ) {
            return self
                .emit_html_template_val(&call.callee, &call.arguments)
                .map(Some);
        }

        // 流在表达式位置：`变量 s = 流式(会话, 提示)` → 流句柄（整数），配合
        // 大模型.读取流/关闭流 手动迭代。`对于 … 在 流式(…)` 的 for-in 快路径在
        // 语句层已拦截（自动关流）；这里覆盖手动模式。脱糖为 大模型.流式对话。
        if call.callee == "流式" && call.arguments.len() == 2 {
            use crate::parser::ast::{IdentifierExpression, MethodCallExpression};
            let rewritten = AstNode::MethodCallExpr(MethodCallExpression {
                object: Box::new(AstNode::IdentExpr(IdentifierExpression {
                    name: "大模型".to_string(),
                    span: Default::default(),
                })),
                method_name: "流式对话".to_string(),
                arguments: call.arguments.clone(),
                span: call.span,
            });
            return self.emit_expr(&rewritten);
        }

        // 语言级嵌入糖：`嵌入(会话, 文本)` → 大模型.嵌入(会话, 文本) : 数组<浮点数>。
        // 脱糖走 qi_llm_embed（会话端点 base + /embeddings）。若用户自定义了 2 参 嵌入
        // 函数则让路（harness 的 嵌入 是 4 参，不冲突）。
        if call.callee == "嵌入"
            && call.arguments.len() == 2
            && call.type_arguments.is_empty()
            && self.try_resolve_user_fn(&call.callee, 2).is_none()
        {
            use crate::parser::ast::{IdentifierExpression, MethodCallExpression};
            let rewritten = AstNode::MethodCallExpr(MethodCallExpression {
                object: Box::new(AstNode::IdentExpr(IdentifierExpression {
                    name: "大模型".to_string(),
                    span: Default::default(),
                })),
                method_name: "嵌入".to_string(),
                arguments: call.arguments.clone(),
                span: call.span,
            });
            return self.emit_expr(&rewritten);
        }

        // 语言级相似度糖：`相似度(v1, v2)` → 向量.余弦相似度(v1, v2) : 浮点数。
        // 两个 数组<浮点数> → 余弦相似度。用户自定义 2 参 相似度 则让路。
        if call.callee == "相似度"
            && call.arguments.len() == 2
            && call.type_arguments.is_empty()
            && self.try_resolve_user_fn(&call.callee, 2).is_none()
        {
            use crate::parser::ast::{IdentifierExpression, MethodCallExpression};
            let rewritten = AstNode::MethodCallExpr(MethodCallExpression {
                object: Box::new(AstNode::IdentExpr(IdentifierExpression {
                    name: "向量".to_string(),
                    span: Default::default(),
                })),
                method_name: "余弦相似度".to_string(),
                arguments: call.arguments.clone(),
                span: call.span,
            });
            return self.emit_expr(&rewritten);
        }

        // 间接调用：callee 是一个函数值变量（如参数 f: 函数(整数):整数）
        if let Some(v) = self.try_indirect_call(&call.callee, &call.arguments)? {
            return Ok(v);
        }

        // 打印
        if let Some(v) = self.emit_print_method(&call.callee, &call.arguments)? {
            return Ok(v);
        }

        // 内建类型转换
        if let Some(v) = self.emit_builtin_call(&call.callee, &call.arguments)? {
            return Ok(Some(v));
        }

        // 同步 / 定时器内建（创建等待组 / 互斥锁 / 定时器 等无限定并发原语）。
        // 表里全是 `完成` / `加锁` / `解锁` / `获取时间` 这种极易被用户占用的短名字，
        // 用户定义了同名函数就让路 —— 见 用户定义了同名函数。
        if !self.user_defined_same_name_fn(&call.callee) {
            if let Some(v) = self.emit_sync_builtin(&call.callee, &call.arguments)? {
                return Ok(v);
            }
        }

        // 外部 C 函数（`外部 "库" { ... }`）：走 C ABI 专用降级（不 mangle、不碰 ARC）。
        if self.symbol.extern_fn.contains(&call.callee) {
            return self.emit_extern_call(call);
        }

        // 用户泛型函数：定型（显式类型实参 / 实参推断）→ 单态实例化 → 以实例名调用
        if let Some(v) = self.emit_generic_fn_call(call)? {
            return Ok(v);
        }

        // 用户函数（跨包同名消歧：当前包符号优先，否则回退裸/任意包符号）；
        // 找不到用户函数时，回退无模块限定的标准库函数（如 MD5哈希(x)、创建等待组()）。
        // 只在**解析被调函数**这一步临时切包；实参在下面才生成，那时已经还原，
        // 所以包上下文不会漏进实参里的裸调用。
        let resolve_res = if let Some(pkg) = qual_pkg.clone() {
            let old_pkg = self.current_pkg.clone();
            self.set_current_pkg(Some(pkg));
            let r = self.try_resolve_user_fn(&call.callee, call.arguments.len());
            self.set_current_pkg(old_pkg);
            r
        } else {
            self.try_resolve_user_fn(&call.callee, call.arguments.len())
        };
        let (f, sig) = match resolve_res {
            Some(x) => x,
            None => {
                // 重载存在但没有匹配实参个数的那个 → 清晰报「无匹配重载」
                if let Some(set_items) = self.symbol.overload_set(&call.callee) {
                    if set_items.len() > 1 {
                        let mut arity_set: Vec<String> = set_items
                            .iter()
                            .map(|s| s.params.len().to_string())
                            .collect();
                        arity_set.sort();
                        return Err(format!(
                            "函数「{}」有重载，但没有接收 {} 个实参的版本（可选形参个数：{}）。",
                            call.callee,
                            call.arguments.len(),
                            arity_set.join(" / ")
                        ));
                    }
                }
                // 多包同名的用户函数：先报歧义 —— 绝不静默落到同名 stdlib 函数
                let mut candidate = self
                    .symbol
                    .fn_candidate_pkgs_by_arity(&call.callee, call.arguments.len());
                if candidate.is_empty() {
                    candidate = self.symbol.fn_candidate_pkgs(&call.callee);
                }
                if candidate.len() > 1 {
                    // 建议里写「模块路径」而不是包名：包声明名（如 账户）不一定能当
                    // 导入路径解析（会报「无法找到导入模块」），照包名抄必然踩坑
                    return Err(format!(
                        "函数名 {} 歧义：定义于多个包（{}）。\
                         请把 `导入 <模块路径>;` 改成 `导入 <模块路径>::{{{}}}` 指明来源\
                         （模块路径 = 导入该依赖时写的路径，如 `导入 Web.账户::{{{}}}`；\
                         直接拿包名当路径可能解析不到）",
                        call.callee,
                        candidate.join("、"),
                        call.callee,
                        call.callee
                    ));
                }
                if let Some(v) = self.try_unqualified_stdlib(&call.callee, &call.arguments)? {
                    return Ok(v);
                }
                // 撞上无限定并发原语但实参个数不符（`等待组增加(组)` 少了第二个）。
                // 生成同步内建 已让路（否则就是 arguments[1] 越界 panic），到这儿
                // 谁都不认 —— 别报「未定义的函数」，那是在撒谎。
                if let Some((_, param_kinds, _)) =
                    super::super::concurrency::sync_builtin_table(&call.callee)
                {
                    return Err(format!(
                        "内置并发原语「{}」需要 {} 个实参，实际传了 {} 个。",
                        call.callee,
                        param_kinds.len(),
                        call.arguments.len()
                    ));
                }
                // 中文属格单层方法调用兜底：`客人的简介()` / `自身的介绍()` / `文本的去空白()`
                // 仅在同名普通函数、局部/全局变量及无限定标准库函数均未命中时生效。
                if call.module_qualifier.is_none() && call.type_arguments.is_empty() {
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
                        return self.emit_expr(&mc);
                    }
                }
                return Err(format!("未定义的函数: {}", call.callee));
            }
        };

        // 少传实参时用默认参数值补齐（形参个数由签名决定）；
        // 变参函数：固定形参之外的尾实参打包成数组字面量，与签名末位 数组(T) 对齐，
        // 保证 call 实参个数 == 函数类型形参个数（否则 LLVM 模块校验失败）。
        let formal_count = sig
            .as_ref()
            .map(|s| s.params.len())
            .unwrap_or(call.arguments.len());
        let variadic = self.symbol.fn_variadic.contains(&call.callee);
        let fixed_val = if variadic {
            formal_count.saturating_sub(1)
        } else {
            formal_count
        };
        let mut args: Vec<AstNode> = call.arguments.clone();
        let tail_args: Vec<AstNode> = if variadic && args.len() > fixed_val {
            args.split_off(fixed_val)
        } else {
            Vec::new()
        };
        if args.len() < fixed_val {
            if let Some(defs) = self.symbol.fn_defaults.get(&call.callee).cloned() {
                for i in args.len()..fixed_val {
                    if let Some(Some(d)) = defs.get(i) {
                        args.push(d.clone());
                    }
                }
            }
        }
        if variadic {
            args.push(AstNode::ArrayLiteralExpr(
                crate::parser::ast::ArrayLiteralExpression {
                    elements: tail_args,
                    span: call.span,
                },
            ));
        }

        let mut call_args: Vec<BasicMetadataValueEnum> = Vec::new();
        let mut arc_pending_free: Vec<(BasicValueEnum, QiType)> = Vec::new();
        for (i, a) in args.iter().enumerate() {
            // 规则③：实参位以形参声明类型为构造子期望（选项/结果 定型）
            let formal_expected = sig.as_ref().and_then(|s| s.params.get(i)).copied();
            let (v, vt) = self
                .emit_with_expected(a, formal_expected)?
                .ok_or_else(|| "函数实参无值".to_string())?;
            // ARC：实参是借用传递 —— OWNED RC 临时（拼接串/结构体字面量/
            // 变参打包数组）在调用结束后释放（被调方需要保留会自行 retain）。
            // 结构体/数组额外要求形参声明类型也是 RC（否则被调方按整数句柄收，
            // 不套 retain 纪律，可能私藏指针 —— 保守不释放，宁泄漏）。
            let param_rc = sig
                .as_ref()
                .and_then(|s| s.params.get(i))
                .map(|pt| super::super::ownership::is_rc_type(*pt))
                .unwrap_or(false);
            let releasable = match vt {
                QiType::String => self.expr_owns_str(a),
                QiType::Struct(_)
                | QiType::Array(_)
                | QiType::Dict(_)
                | QiType::FnValue(_)
                | QiType::BoxedEnum(_) => param_rc && self.expr_owns_rc(a, vt),
                _ => false,
            };
            if self.arc_enabled() && v.is_pointer_value() && releasable {
                arc_pending_free.push((v, vt));
            }
            // 按形参声明类型协调（int↔float、ptr↔i64 句柄等），保证与函数原型一致
            let v = match sig.as_ref().and_then(|s| s.params.get(i)) {
                Some(pt) => self.coerce_to_type(v, vt, *pt)?,
                None => v,
            };
            call_args.push(v.into());
        }

        let ret = sig.as_ref().map(|s| s.ret).unwrap_or(QiType::Int);
        if self.is_coro_fn(f) {
            self.coro_ramp_begin()?;
        }
        let cs = self
            .builder
            .build_call(f, &call_args, "call")
            .map_err(|e| e.to_string())?;
        for (v, vt) in arc_pending_free {
            self.arc_release_any(v, vt);
        }
        match cs.try_as_basic_value().basic() {
            Some(v) => {
                // QI_CORO：coroutine ramp 返回裸 handle → 包成 coro future（QiCoro*）。
                if self.is_coro_fn(f) {
                    let w = self.coro_wrap_spawn(v)?;
                    Ok(Some((w, ret)))
                } else {
                    Ok(Some((v, ret)))
                }
            }
            None => Ok(None),
        }
    }

    fn emit_html_template_val(
        &mut self,
        callee: &str,
        arguments: &[AstNode],
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        if arguments.len() != 1 {
            return Err(format!("{} 需要 1 个参数", callee));
        }
        let arg = &arguments[0];
        let t = infer_expr_type(arg, &self.symbol);

        if callee == "__qi_html条件值" && t != QiType::Bool {
            return Err(format!(
                "HTML 条件属性 `如果` 只接受 布尔表达式，实际类型为 {}",
                self.symbol.type_display_name(t)
            ));
        }

        if callee == "__qi_html键值" {
            let (value, value_owned) = match t {
                QiType::String => self.emit_concat_operand(arg)?,
                QiType::Int => {
                    let converted = AstNode::CallExpr(crate::parser::ast::FunctionCallExpression {
                        module_qualifier: None,
                        callee: "整数转字符串".to_string(),
                        type_arguments: vec![],
                        arguments: vec![arg.clone()],
                        span: Default::default(),
                    });
                    let (value, value_type) = self
                        .emit_expr(&converted)?
                        .ok_or_else(|| "HTML 键转换没有返回值".to_string())?;
                    if value_type != QiType::String {
                        return Err("HTML 键转换结果不是字符串".to_string());
                    }
                    (value.into_pointer_value(), self.expr_owns_str(&converted))
                }
                _ => return Err("HTML 键只接受 字符串 或 整数".to_string()),
            };
            let marker = self.emit_immortal_string("__QI_HTML_S__", "html.key")?;
            let joined = self.concat_strings_with_release(marker, false, value, value_owned)?;
            return Ok((joined, QiType::String));
        }

        if matches!(callee, "__qi_html属性值" | "__qi_html条件值") && t == QiType::Bool {
            let (v, _) = self
                .emit_expr(arg)?
                .ok_or_else(|| "HTML 布尔属性无值".to_string())?;
            let true_val = self.emit_immortal_string("__QI_HTML_B1__", "html.bool.true")?;
            let false_val = self.emit_immortal_string("__QI_HTML_B0__", "html.bool.false")?;
            let selected = self
                .builder
                .build_select(v.into_int_value(), true_val, false_val, "html.bool")
                .map_err(|e| e.to_string())?
                .into_pointer_value();
            return Ok((selected.into(), QiType::String));
        }

        let (prefix, value, value_owned) = if callee == "__qi_html正文值" {
            if t == QiType::String {
                let (p, owned) = self.emit_concat_operand(arg)?;
                ("__QI_HTML_T__", p, owned)
            } else if let Some(idx) = t.struct_index() {
                let is_html = self
                    .symbol
                    .struct_info(idx)
                    .map(|s| s.name == "HTML块" && s.pkg.as_deref() == Some("Web.HTML块"))
                    .unwrap_or(false);
                if !is_html {
                    return Err("HTML 正文洞只接受 字符串 或 HTML块".to_string());
                }
                // 走 __qi_html子块值 而不是 渲染块：子块自己带模板出身（计划+槽位）时，
                // 它返回一个「信封」把出身一并带进父模板的槽位，父帧才能只发子块里
                // 变了的那几个槽位。没有出身的块由它退回 __QI_HTML_H__ + 整段 HTML，
                // 所以这里的类型标记由被调方决定，前缀留空。
                let render = AstNode::CallExpr(crate::parser::ast::FunctionCallExpression {
                    module_qualifier: None,
                    callee: "__qi_html子块值".to_string(),
                    type_arguments: vec![],
                    arguments: vec![arg.clone()],
                    span: Default::default(),
                });
                let (v, vt) = self
                    .emit_expr(&render)?
                    .ok_or_else(|| "渲染 HTML块 未返回值".to_string())?;
                if vt != QiType::String {
                    return Err("__qi_html子块值 返回类型不是字符串".to_string());
                }
                ("", v.into_pointer_value(), self.expr_owns_str(&render))
            } else if let QiType::Array(super::super::types::ElemType::Struct(idx)) = t {
                let is_html = self
                    .symbol
                    .struct_info(idx)
                    .map(|s| s.name == "HTML块" && s.pkg.as_deref() == Some("Web.HTML块"))
                    .unwrap_or(false);
                if !is_html {
                    return Err("HTML 正文洞只接受 字符串、HTML块 或 数组<HTML块>".to_string());
                }
                let render = AstNode::CallExpr(crate::parser::ast::FunctionCallExpression {
                    module_qualifier: None,
                    callee: "__qi_html渲染块组".to_string(),
                    type_arguments: vec![],
                    arguments: vec![arg.clone()],
                    span: Default::default(),
                });
                let (v, vt) = self
                    .emit_expr(&render)?
                    .ok_or_else(|| "渲染 HTML块数组未返回值".to_string())?;
                if vt != QiType::String {
                    return Err("HTML块数组渲染结果不是字符串".to_string());
                }
                (
                    "__QI_HTML_H__",
                    v.into_pointer_value(),
                    self.expr_owns_str(&render),
                )
            } else {
                return Err("HTML 正文洞只接受 字符串、HTML块 或 数组<HTML块>".to_string());
            }
        } else if t == QiType::String {
            let (p, owned) = self.emit_concat_operand(arg)?;
            ("__QI_HTML_S__", p, owned)
        } else {
            return Err("HTML 动态属性只接受 字符串 或 布尔".to_string());
        };

        // 前缀为空 = 被调方（__qi_html子块值）自己已经带好类型标记，直接用它的返回值。
        // 它是用户函数、按 +1 约定返回自有串，正好满足本包装器的 OWNED 契约；
        // 再拼一个空串只会白白多一次分配+拷贝。value_owned 为假时仍走拼接，
        // 那条路会产出一份自有拷贝。
        if prefix.is_empty() && value_owned {
            return Ok((value.into(), QiType::String));
        }
        let marker = self.emit_immortal_string(prefix, "html.kind")?;
        let joined = self.concat_strings_with_release(marker, false, value, value_owned)?;
        Ok((joined, QiType::String))
    }

    /// `x 作为 T` 显式类型转换。语法上目标只允许基础类型关键字（见 grammar 的
    /// BasicTypeKeyword），此处支持的组合：
    ///   整数↔浮点数、布尔→整数/浮点数/字符串、整数→布尔、
    ///   整数/浮点数→字符串、字符串→整数/浮点数、同类恒等。
    /// 字符串转换复用内建 转换函数（整数转字符串 等，含 ARC 纪律）。
    /// 其余组合（如 结构体 作为 整数）报编译错误。
    pub(super) fn emit_type_cast(
        &mut self,
        tc: &crate::parser::ast::TypeCastExpression,
    ) -> Result<(BasicValueEnum<'ctx>, QiType), String> {
        let target = self.symbol.resolve_type(&tc.target_type);
        // 字符串目标/来源走内建转换函数（复用其运行时调用 + OWNED 实参释放）
        let src = infer_expr_type(&tc.expression, &self.symbol);
        let builtin_name = match (src, target) {
            (QiType::Int, QiType::String) => Some("整数转字符串"),
            (QiType::Float, QiType::String) => Some("浮点数转字符串"),
            (QiType::String, QiType::Int) => Some("字符串转整数"),
            (QiType::String, QiType::Float) => Some("字符串转浮点数"),
            _ => None,
        };
        if let Some(nm) = builtin_name {
            let args = [(*tc.expression).clone()];
            return self
                .emit_builtin_call(nm, &args)?
                .ok_or_else(|| format!("内建转换 {} 未返回值", nm));
        }

        let (v, actual) = self
            .emit_expr(&tc.expression)?
            .ok_or_else(|| "作为 转换的源表达式无值".to_string())?;
        // 同类恒等（含 长整数/短整数/字节/字符 → 整数 的同表示直通）
        if actual == target {
            return Ok((v, target));
        }
        match (actual, target) {
            // 整数/布尔 → 浮点数
            (QiType::Int | QiType::Bool, QiType::Float) => {
                let f = self.emit_to_float(v, actual)?;
                Ok((f.into(), QiType::Float))
            }
            // 浮点数 → 整数（截断）
            (QiType::Float, QiType::Int) => {
                let iv = self
                    .builder
                    .build_float_to_signed_int(v.into_float_value(), self.ctx.i64_type(), "fptosi")
                    .map_err(|e| e.to_string())?;
                Ok((iv.into(), QiType::Int))
            }
            // 布尔 → 整数（真=1 假=0）
            (QiType::Bool, QiType::Int) => {
                let iv = self.widen_int_to_i64(v.into_int_value())?;
                Ok((iv.into(), QiType::Int))
            }
            // 整数 → 布尔（非零为真）
            (QiType::Int, QiType::Bool) => {
                let b = self
                    .builder
                    .build_int_compare(
                        inkwell::IntPredicate::NE,
                        v.into_int_value(),
                        self.ctx.i64_type().const_zero(),
                        "i2b",
                    )
                    .map_err(|e| e.to_string())?;
                Ok((b.into(), QiType::Bool))
            }
            // 布尔 → 字符串（"真"/"假" immortal 字面量，select 选择）
            (QiType::Bool, QiType::String) => {
                let true_val = self.emit_immortal_string("真", "qi.true")?;
                let false_val = self.emit_immortal_string("假", "qi.false")?;
                let s = self
                    .builder
                    .build_select(v.into_int_value(), true_val, false_val, "b2s")
                    .map_err(|e| e.to_string())?;
                Ok((s, QiType::String))
            }
            _ => Err(format!(
                "不支持的类型转换：{:?} 作为 {:?}（支持 整数/浮点数/布尔/字符串 间的标量转换）",
                actual, target
            )),
        }
    }

    /// 内建类型转换函数（整数转字符串 等）。返回 None 表示不是内建。
    fn emit_builtin_call(
        &mut self,
        callee: &str,
        arguments: &[AstNode],
    ) -> Result<Option<(BasicValueEnum<'ctx>, QiType)>, String> {
        // 标量数值转换直接降成 LLVM 指令，避免热循环里的 FFI 调用并解锁向量化：
        // - 整数转浮点数 → sitofp i64 to double（布尔先 zext 到 i64，与旧运行期一致）
        // - 浮点数转整数 → llvm.fptosi.sat.i64.f64（与 Rust `f64 as i64` 饱和截断同语义）
        if matches!(callee, "整数转浮点数" | "int_to_float") && arguments.len() == 1 {
            let (v, _t) = self
                .emit_expr(&arguments[0])?
                .ok_or_else(|| "内建实参无值".to_string())?;
            let f64t = self.ctx.f64_type();
            let res = match v {
                BasicValueEnum::FloatValue(fv) => fv.into(),
                BasicValueEnum::IntValue(iv) => {
                    let i64t = self.ctx.i64_type();
                    let iv64 = if iv.get_type().get_bit_width() < 64 {
                        self.builder
                            .build_int_z_extend(iv, i64t, "i2f.ext")
                            .map_err(|e| e.to_string())?
                    } else {
                        iv
                    };
                    self.builder
                        .build_signed_int_to_float(iv64, f64t, "i2f")
                        .map_err(|e| e.to_string())?
                        .into()
                }
                other => other,
            };
            return Ok(Some((res, QiType::Float)));
        }
        if matches!(callee, "浮点数转整数" | "float_to_int") && arguments.len() == 1 {
            let (v, _t) = self
                .emit_expr(&arguments[0])?
                .ok_or_else(|| "内建实参无值".to_string())?;
            let i64t = self.ctx.i64_type();
            let f64t = self.ctx.f64_type();
            let res = match v {
                BasicValueEnum::IntValue(iv) => {
                    if iv.get_type().get_bit_width() < 64 {
                        self.builder
                            .build_int_z_extend(iv, i64t, "f2i.ext")
                            .map_err(|e| e.to_string())?
                            .into()
                    } else {
                        iv.into()
                    }
                }
                BasicValueEnum::FloatValue(fv) => {
                    let sat = self
                        .module
                        .get_function("llvm.fptosi.sat.i64.f64")
                        .unwrap_or_else(|| {
                            self.module.add_function(
                                "llvm.fptosi.sat.i64.f64",
                                i64t.fn_type(&[f64t.into()], false),
                                None,
                            )
                        });
                    self.builder
                        .build_call(sat, &[fv.into()], "f2i")
                        .map_err(|e| e.to_string())?
                        .try_as_basic_value()
                        .basic()
                        .ok_or_else(|| "llvm.fptosi.sat.i64.f64 未返回值".to_string())?
                }
                other => other,
            };
            return Ok(Some((res, QiType::Int)));
        }

        let (rtname, ret) = match callee {
            "整数转字符串" | "int_to_string" => ("qi_runtime_int_to_string", QiType::String),
            "浮点数转字符串" | "float_to_string" => {
                ("qi_runtime_float_to_string", QiType::String)
            }
            "字符串转整数" | "string_to_int" => ("qi_runtime_string_to_int", QiType::Int),
            "字符串转浮点数" | "string_to_float" => {
                ("qi_runtime_string_to_float", QiType::Float)
            }
            "整数转浮点数" | "int_to_float" => ("qi_runtime_int_to_float", QiType::Float),
            "浮点数转整数" | "float_to_int" => ("qi_runtime_float_to_int", QiType::Int),
            _ => return Ok(None),
        };
        let f = self
            .module
            .get_function(rtname)
            .ok_or_else(|| format!("运行时函数未声明: {}", rtname))?;
        let formal_params = f.get_type().get_param_types();
        let mut args: Vec<BasicMetadataValueEnum> = Vec::new();
        let mut arc_pending_free: Vec<(BasicValueEnum, QiType, &AstNode)> = Vec::new();
        for (index, a) in arguments.iter().enumerate() {
            let (v, t) = self
                .emit_expr(a)?
                .ok_or_else(|| "内建实参无值".to_string())?;
            if t == QiType::String {
                arc_pending_free.push((v, t, a)); // 弧消费后释放 内部再判 OWNED
            }
            // 比较表达式产出的是 **i1**，而 qi_runtime_int_to_string 这类要 i64。
            // 原来直接 push 进去，发出来的 IR 是
            //     call ptr @qi_runtime_int_to_string(i1 %icmp)
            // LLVM 模块校验器当场拒绝，用户看到的是一坨 IR，完全看不出是自己
            // 写了 `整数转字符串(x >= 0)`。类型检查器认为 布尔 可以当整数用
            // （语言里到处拿 1/0 当真假），那 codegen 就有义务把它零扩展上去。
            let v = match (formal_params.get(index), v) {
                (
                    Some(BasicMetadataTypeEnum::IntType(formal)),
                    BasicValueEnum::IntValue(actual_val),
                ) if actual_val.get_type().get_bit_width() < formal.get_bit_width() => self
                    .builder
                    .build_int_z_extend(actual_val, *formal, "内建实参扩宽")
                    .map_err(|e| e.to_string())?
                    .into(),
                _ => v,
            };
            args.push(v.into());
        }
        let cs = self
            .builder
            .build_call(f, &args, "call")
            .map_err(|e| e.to_string())?;
        // ARC：如 字符串转整数(拼接结果) —— 转换读完即释 OWNED 实参
        for (v, t, a) in arc_pending_free {
            self.arc_release_str_if_owned(v, t, a);
        }
        let v = cs
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| format!("{} 未返回值", rtname))?;
        Ok(Some((v, ret)))
    }

    /// 打印族（打印/打印行）—— 据实参类型选 int/float/bool/字符串 运行时。
    /// 返回 Ok(None) 表示 method 不是打印；Ok(Some(None)) 表示打印成功（void）。
    pub(super) fn emit_print_method(
        &mut self,
        method: &str,
        arguments: &[AstNode],
    ) -> Result<Option<Option<(BasicValueEnum<'ctx>, QiType)>>, String> {
        let newlines = match method {
            "打印行" | "println" => true,
            "打印" | "print" | "printf" => false,
            _ => return Ok(None),
        };

        for a in arguments {
            let is_char = self.is_char_expr(a);
            let (v, t) = self
                .emit_expr(a)?
                .ok_or_else(|| "打印实参无值".to_string())?;
            // 字符按字符打印（类型格里它就是 整数，见 char_display.rs）
            if is_char && v.is_int_value() && matches!(t, QiType::Int | QiType::Unknown) {
                let s = self.char_to_string(v.into_int_value())?;
                let rtname = if newlines {
                    "qi_runtime_println"
                } else {
                    "qi_runtime_print"
                };
                let f = self
                    .module
                    .get_function(rtname)
                    .ok_or_else(|| format!("运行时函数未声明: {}", rtname))?;
                self.builder
                    .build_call(f, &[s.into()], "call")
                    .map_err(|e| e.to_string())?;
                self.release_temp_str(s);
                continue;
            }
            let (rtname, arg): (&str, BasicMetadataValueEnum) = match t {
                QiType::Int | QiType::Unknown => (
                    if newlines {
                        "qi_runtime_println_int"
                    } else {
                        "qi_runtime_print_int"
                    },
                    v.into(),
                ),
                QiType::Float => (
                    if newlines {
                        "qi_runtime_println_float"
                    } else {
                        "qi_runtime_print_float"
                    },
                    v.into(),
                ),
                QiType::Bool => {
                    // 运行时 bool 版收 i32，i1 先扩展
                    let i32v = self
                        .builder
                        .build_int_z_extend(v.into_int_value(), self.ctx.i32_type(), "b2i")
                        .map_err(|e| e.to_string())?;
                    (
                        if newlines {
                            "qi_runtime_println_bool"
                        } else {
                            "qi_runtime_print_bool"
                        },
                        i32v.into(),
                    )
                }
                QiType::String => (
                    if newlines {
                        "qi_runtime_println"
                    } else {
                        "qi_runtime_print"
                    },
                    v.into(),
                ),
                // 无载荷枚举 = i64 tag，直接按整数打印（变体序号）
                QiType::Enum(_) => (
                    if newlines {
                        "qi_runtime_println_int"
                    } else {
                        "qi_runtime_print_int"
                    },
                    v.into(),
                ),
                // C 指针：按整数地址打印（ptr→i64），便于观察句柄是否为空/有效
                QiType::Pointer => {
                    let iv = self
                        .builder
                        .build_ptr_to_int(v.into_pointer_value(), self.ctx.i64_type(), "p2i")
                        .map_err(|e| e.to_string())?;
                    (
                        if newlines {
                            "qi_runtime_println_int"
                        } else {
                            "qi_runtime_print_int"
                        },
                        iv.into(),
                    )
                }
                QiType::BoxedEnum(_) => {
                    return Err("不能直接打印带载荷枚举（用 匹配 解构后打印字段）".to_string())
                }
                QiType::Struct(_) => return Err("不能直接打印结构体".to_string()),
                QiType::FnValue(_) => return Err("不能直接打印函数值".to_string()),
                QiType::Array(_) => return Err("不能直接打印数组".to_string()),
                QiType::Dict(_) => return Err("不能直接打印字典".to_string()),
                QiType::Channel(_) => return Err("不能直接打印通道".to_string()),
                QiType::Future(_) => return Err("不能直接打印未来（先 等待）".to_string()),
                QiType::Void => return Err("不能打印空值".to_string()),
            };
            let f = self
                .module
                .get_function(rtname)
                .ok_or_else(|| format!("运行时函数未声明: {}", rtname))?;
            self.builder
                .build_call(f, &[arg], "call")
                .map_err(|e| e.to_string())?;
            // ARC：打印读完即释 —— 典型 打印行(整数转字符串(x)) / 打印行(a + b)
            self.arc_release_str_if_owned(v, t, a);
        }
        Ok(Some(None))
    }
}
