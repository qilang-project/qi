//! 表达式降级 —— AST 表达式 → 类型化 LLVM 值。
//!
//! 每个表达式先经类型检查器定型，再据类型选对应 LLVM 指令。
//! 返回 (值, Qi类型)，让调用点无需二次猜测。

use super::后端;
use super::类型::Qi类型;
use super::类型检查::推断表达式类型;
use crate::parser::ast::{AstNode, BinaryOperator, LiteralValue, UnaryOperator};
use inkwell::types::BasicMetadataTypeEnum;
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum};
use inkwell::{FloatPredicate, IntPredicate};

/// qi-runtime RC buffer 识别 magic（qi_str.rs::QI_STR_MAGIC，位于 data-24 的 header 首 8 字节）。
const QI_STR_MAGIC: u64 = 0x5149_5352_4331_0001;

// ───── 询问/工具 脱糖用的 AST 构造小工具（模块级自由函数，供递归 helper 复用）─────
fn 询_id(name: &str) -> AstNode {
    AstNode::标识符表达式(crate::parser::ast::IdentifierExpression {
        name: name.to_string(),
        span: Default::default(),
    })
}
fn 询_str(s: &str) -> AstNode {
    AstNode::字面量表达式(crate::parser::ast::LiteralExpression {
        value: LiteralValue::字符串(s.to_string()),
        span: Default::default(),
    })
}
fn 询_mcall(obj: AstNode, m: &str, args: Vec<AstNode>) -> AstNode {
    AstNode::方法调用表达式(crate::parser::ast::MethodCallExpression {
        object: Box::new(obj),
        method_name: m.to_string(),
        arguments: args,
        span: Default::default(),
    })
}
/// 不朽引用计数（qi_str.rs::IMMORTAL_RC）：runtime 对 refcount >= 此值的串 retain/free 一律 no-op。
const QI_STR_IMMORTAL_RC: u64 = 1 << 61;

impl<'ctx> 后端<'ctx> {
    /// 把字符串字面量 emit 成带 immortal header 的全局常量，返回指向 data 字段的 i8* 指针。
    ///
    /// 布局与 qi-runtime 的 BufHeader 严格一致（repr(C)，8 对齐，data 在 base-24 处有 header）：
    ///   { i64 magic, i64 refcount=IMMORTAL, i64 capacity=字节长度, [len+1 x i8] data(带 NUL 尾) }
    /// 这样任何字面量指针都可被 runtime 安全 retain/release（immortal ⇒ no-op），
    /// 为 Round C 的逃逸点 ARC 插入铺路。同一模块内相同字面量按内容去重。
    pub(super) fn emit_immortal_string(
        &mut self,
        s: &str,
        name_hint: &str,
    ) -> Result<inkwell::values::PointerValue<'ctx>, String> {
        if let Some(p) = self.字符串字面量缓存.get(s) {
            return Ok(*p);
        }
        let i64t = self.ctx.i64_type();
        let bytes = s.as_bytes();
        // data：字节 + NUL 尾（[len+1 x i8]）
        let data = self.ctx.const_string(bytes, true);
        let struct_ty = self.ctx.struct_type(
            &[
                i64t.into(),
                i64t.into(),
                i64t.into(),
                data.get_type().into(),
            ],
            false,
        );
        let init = self.ctx.const_struct(
            &[
                i64t.const_int(QI_STR_MAGIC, false).into(),
                i64t.const_int(QI_STR_IMMORTAL_RC, false).into(),
                i64t.const_int(bytes.len() as u64, false).into(),
                data.into(),
            ],
            false,
        );
        let g = self.module.add_global(struct_ty, None, name_hint);
        g.set_initializer(&init);
        g.set_constant(true);
        g.set_linkage(inkwell::module::Linkage::Private);
        g.set_unnamed_address(inkwell::values::UnnamedAddress::Global);
        // header 24 字节 + 8 对齐 ⇒ data 起点自然 8 对齐
        g.set_alignment(8);
        // GEP 到第 3 个字段（data）的首字节 → i8*，与现有字符串值表示一致
        let i32t = self.ctx.i32_type();
        let ptr = unsafe {
            g.as_pointer_value().const_gep(
                struct_ty,
                &[
                    i32t.const_zero(),
                    i32t.const_int(3, false),
                    i32t.const_zero(),
                ],
            )
        };
        self.字符串字面量缓存.insert(s.to_string(), ptr);
        Ok(ptr)
    }

    /// 生成表达式，返回其 LLVM 值与 Qi 类型。`空`（如无返回值调用）返回 None。
    pub(super) fn 生成表达式(
        &mut self,
        node: &AstNode,
    ) -> Result<Option<(BasicValueEnum<'ctx>, Qi类型)>, String> {
        // 内建构造子（有/无/成/败）—— 无期望上下文时按参数反推（规则④）。
        // 有期望的位置（返回/变量注解/形参/枚举载荷）走 生成带期望 提前定型。
        if let Some((名, 参数)) = self.识别构造子调用(node) {
            return self.生成构造子(&名, &参数, None).map(Some);
        }
        // 用户泛型枚举构造（盒装.满(x) / 盒装.空盒）—— 无期望时按载荷反推
        if let Some((模板, 变体, 参数)) = self.识别泛型枚举构造(node) {
            return self.生成泛型枚举构造(&模板, &变体, &参数, None).map(Some);
        }
        match node {
            AstNode::字面量表达式(lit) => Ok(Some(self.生成字面量(&lit.value)?)),

            AstNode::标识符表达式(id) => {
                // 局部变量优先
                if let Some((ptr, t)) = self.变量表.get(&id.name).cloned() {
                    let llvmt = self
                        .llvm基础类型(t)
                        .ok_or_else(|| format!("变量 {} 类型无效", id.name))?;
                    let v = self
                        .builder
                        .build_load(llvmt, ptr, &id.name)
                        .map_err(|e| e.to_string())?;
                    return Ok(Some((v, t)));
                }
                // 全局变量
                if let Some((g, t)) = self.全局变量表.get(&id.name).map(|(g, t)| (*g, *t)) {
                    let llvmt = self
                        .llvm基础类型(t)
                        .ok_or_else(|| format!("全局 {} 类型无效", id.name))?;
                    let v = self
                        .builder
                        .build_load(llvmt, g.as_pointer_value(), &id.name)
                        .map_err(|e| e.to_string())?;
                    return Ok(Some((v, t)));
                }
                // 否则可能是「函数名当值」→ 取函数指针
                if let Some(v) = self.标识符作为函数值(&id.name)? {
                    return Ok(Some(v));
                }
                Err(format!("未声明的变量: {}", id.name))
            }

            AstNode::二元操作表达式(b) => self.生成二元(b).map(Some),

            // `x 作为 T` 显式类型转换（此前无此臂 → 落到兜底 None，
            // 报「变量 y 初值无值」——bug ④）
            AstNode::类型转换表达式(tc) => self.生成类型转换(tc).map(Some),

            AstNode::一元操作表达式(u) => {
                let (v, t) = self
                    .生成表达式(&u.operand)?
                    .ok_or_else(|| "一元操作数无值".to_string())?;
                match u.operator {
                    UnaryOperator::负 => {
                        if t.是浮点() {
                            let r = self
                                .builder
                                .build_float_neg(v.into_float_value(), "fneg")
                                .map_err(|e| e.to_string())?;
                            Ok(Some((r.into(), Qi类型::浮点数)))
                        } else {
                            let r = self
                                .builder
                                .build_int_neg(v.into_int_value(), "ineg")
                                .map_err(|e| e.to_string())?;
                            Ok(Some((r.into(), Qi类型::整数)))
                        }
                    }
                    UnaryOperator::非 => {
                        let r = self
                            .builder
                            .build_not(v.into_int_value(), "not")
                            .map_err(|e| e.to_string())?;
                        Ok(Some((r.into(), Qi类型::布尔)))
                    }
                    UnaryOperator::正 => Ok(Some((v, t))),
                }
            }

            AstNode::字符串连接表达式(sc) => {
                let (l, l新) = self.生成拼接操作数(&sc.left)?;
                let (r, r新) = self.生成拼接操作数(&sc.right)?;
                Ok(Some((
                    self.拼接字符串带释放(l, l新, r, r新)?,
                    Qi类型::字符串,
                )))
            }

            AstNode::函数调用表达式(call) => self.生成函数调用(call),

            AstNode::结构体实例化表达式(lit) => self.生成结构体字面量(lit).map(Some),

            AstNode::闭包表达式(c) => self.生成闭包表达式(c).map(Some),

            AstNode::通道创建表达式(c) => self.生成通道创建(c).map(Some),
            AstNode::通道发送表达式(s) => self.生成通道发送(s).map(Some),
            AstNode::通道接收表达式(r) => self.生成通道接收(r).map(Some),
            AstNode::协程启动表达式(g) => self.生成协程启动(g),

            AstNode::字段访问表达式(fa) => {
                // 枚举构造 `颜色.红` / `形状.点`：接收者是枚举名（非变量）且字段是其变体
                if let AstNode::标识符表达式(id) = fa.object.as_ref() {
                    if !self.变量表.contains_key(&id.name)
                        && !self.全局变量表.contains_key(&id.name)
                        && self.符号.是枚举名(&id.name)
                    {
                        if let Some(eidx) = self.符号.枚举索引(&id.name) {
                            if self
                                .符号
                                .枚举信息(eidx)
                                .and_then(|e| e.查变体(&fa.field))
                                .is_some()
                            {
                                return self.生成枚举构造(&id.name, &fa.field, &[]).map(Some);
                            }
                        }
                    }
                }
                // 数组 / 字典 .长度 属性
                if fa.field == "长度" {
                    let obj_ty = 推断表达式类型(&fa.object, &self.符号);
                    if obj_ty.数组元素().is_some() {
                        let (av, _) = self
                            .生成表达式(&fa.object)?
                            .ok_or_else(|| "数组表达式无值".to_string())?;
                        return self.生成数组长度(av.into_pointer_value()).map(Some);
                    }
                    if obj_ty.字典键值().is_some() {
                        let (dv, dt) = self
                            .生成表达式(&fa.object)?
                            .ok_or_else(|| "字典表达式无值".to_string())?;
                        let res = self.生成字典长度(dv.into_pointer_value())?;
                        self.弧消费后释放2(dv, dt, &fa.object);
                        return Ok(Some(res));
                    }
                }
                self.生成字段访问(&fa.object, &fa.field).map(Some)
            }

            AstNode::数组字面量表达式(arr) => self.生成数组字面量(arr).map(Some),
            AstNode::数组创建表达式(cre) => self.生成数组创建(cre).map(Some),
            AstNode::字典创建表达式(cre) => self.生成字典创建(cre).map(Some),
            AstNode::数组访问表达式(acc) => self.生成数组访问(acc).map(Some),

            // 取地址：局部/全局变量 → 其 alloca 指针（按 字符串/ptr 语义暴露）
            AstNode::取地址表达式(a) => {
                if let AstNode::标识符表达式(id) = a.expression.as_ref() {
                    let ptr = if let Some((p, _)) = self.变量表.get(&id.name) {
                        *p
                    } else if let Some((g, _)) = self.全局变量表.get(&id.name) {
                        g.as_pointer_value()
                    } else {
                        return Err(format!("取地址：未声明变量 {}", id.name));
                    };
                    return Ok(Some((ptr.into(), Qi类型::字符串)));
                }
                Err("取地址仅支持变量".to_string())
            }
            // 解引用：ptr → load i64（当整数用；指针演示够用）
            AstNode::解引用表达式(d) => {
                let (v, _t) = self
                    .生成表达式(&d.expression)?
                    .ok_or_else(|| "解引用操作数无值".to_string())?;
                let p = if v.is_pointer_value() {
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
                let val = self
                    .builder
                    .build_load(self.ctx.i64_type(), p, "deref")
                    .map_err(|e| e.to_string())?;
                Ok(Some((val, Qi类型::整数)))
            }

            AstNode::等待表达式(a) => self.生成等待(&a.expression).map(Some),

            AstNode::方法调用表达式(mc) => {
                // 0a) 枚举构造 `形状.圆(3.14)`：接收者是枚举名（非变量）且方法是带载荷变体
                if let AstNode::标识符表达式(id) = mc.object.as_ref() {
                    if !self.变量表.contains_key(&id.name)
                        && !self.全局变量表.contains_key(&id.name)
                        && self.符号.是枚举名(&id.name)
                    {
                        if let Some(eidx) = self.符号.枚举索引(&id.name) {
                            if self
                                .符号
                                .枚举信息(eidx)
                                .and_then(|e| e.查变体(&mc.method_name))
                                .is_some()
                            {
                                return self
                                    .生成枚举构造(&id.name, &mc.method_name, &mc.arguments)
                                    .map(Some);
                            }
                        }
                    }
                }
                // 0) 未来::就绪 / 未来::失败 静态方法
                if matches!(mc.object.as_ref(), AstNode::标识符表达式(id) if id.name == "未来")
                {
                    if let Some(v) =
                        self.生成未来静态方法(&mc.method_name, &mc.arguments)?
                    {
                        return Ok(Some(v));
                    }
                }
                // 0.5) 可增长数组：`甲.添加(x)` / `甲.弹出()`
                if let Some(v) =
                    self.尝试数组方法(&mc.object, &mc.method_name, &mc.arguments)?
                {
                    return Ok(v);
                }
                // 0.6) 泛型字典：`d.包含(k)` / `d.删除(k)` / `d.清空()` / `d.键()` / `d.值()` / `d.获取(k, 默认)`
                if let Some(v) =
                    self.尝试字典方法(&mc.object, &mc.method_name, &mc.arguments)?
                {
                    return Ok(v);
                }
                // 1) 结构体方法（接收者是结构体，含链式）
                if let Some(v) =
                    self.生成方法调用(&mc.object, &mc.method_name, &mc.arguments)?
                {
                    return Ok(v);
                }
                // 1.5) IO.打印行/打印：接收者是模块名（非变量）时走通用打印（支持多参 + 各类型重载），
                //      避免 stdlib 单参 qi_runtime_println 收到多参报错。
                if matches!(mc.method_name.as_str(), "打印行" | "打印")
                    && matches!(mc.object.as_ref(), AstNode::标识符表达式(id)
                        if !self.变量表.contains_key(&id.name)
                            && !self.全局变量表.contains_key(&id.name))
                {
                    if let Some(v) = self.生成打印方法(&mc.method_name, &mc.arguments)? {
                        return Ok(v);
                    }
                }
                // 2) 标准库分发（接收者是模块名/别名，如 IO.打印行 / 字符串::字节长度）
                if let Some(v) =
                    self.尝试标准库调用(&mc.object, &mc.method_name, &mc.arguments)?
                {
                    return Ok(v);
                }
                // 3) 用户模块限定调用：别名.函数(...) —— 如 `导入 X.追踪 作为 追踪; 追踪.启用即时打印()`。
                //    接收者是裸标识符且不是局部变量/结构体 → 把 method 当用户函数解析。
                //    条件用 解析函数/内建返回类型（真实用户函数或编译器内建），
                //    **不含**「无限定标准库注册表」——否则 JSON.解析 这类
                //    「限定到错模块」的调用会被剥掉限定名落进按名跨模块查找，
                //    分发目标随 HashMap 序漂移（bug ②）。
                // 3.0) 用户包别名限定：`导入 Web.持久会话 作为 别名; 别名.函数()`。
                //      按**那个包**解析，而不是退回裸名 —— 裸名一旦跨包重名
                //      （Harness 也有 会话存储.创建持久会话）就会歧义失败。
                //      重载集 是「当前包优先」的，所以临时把解析包切过去即可。
                if let AstNode::标识符表达式(id) = mc.object.as_ref() {
                    // 只排除**局部**变量：同名全局往往是另一个包的模块级变量，
                    // 显式写出来的包别名应当胜过它（结构体方法调用已在分支 1 处理）。
                    if !self.变量表.contains_key(&id.name) {
                        // 限定名解析成「定义了这个函数的那个包」，依次试三种写法。
                        //
                        // 别名表存的是**导入路径全名**（`导入 Web.查询 作为 查`
                        // → 查 => "Web.查询"），而 函数按包 的键是包声明名（"查询"）
                        // —— 只按全名查会落空，退回裸名后又跟当前包的同名函数撞上：
                        // 在 包 Web 里 `查.查询参数(库,SQL,参数)` 会解析到 Web 自己
                        // 那个两参的 查询参数(上下文,名)，实参个数对不上，直接 LLVM
                        // 模块校验失败。所以全名之外还要试末段。
                        // `模块::函数()` 的方法名带着 `::` 前缀进来（词法层的写法差异，
                        // 不是名字的一部分）。以前只有标准库分发那条路 trim 了它，
                        // 用户包解析拿的是原样带前缀的名字 —— 于是 `包::函数()` 永远
                        // 查不到，只有 `包.函数()` 能用。两种写法在语言里是等价的。
                        let 方法名 = mc.method_name.trim_start_matches(':').to_string();
                        let 有此函数 = |包: &str| {
                            self.符号
                                .函数按包
                                .contains_key(&(包.to_string(), 方法名.clone()))
                        };
                        let 别名指向 = self.包别名.get(&id.name).cloned();
                        let 包名 = 别名指向
                            .clone()
                            .filter(|包| 有此函数(包))
                            .or_else(|| {
                                // 全名不匹配 → 试末段（Web.查询 → 查询）
                                别名指向
                                    .as_deref()
                                    .and_then(|全名| 全名.rsplit('.').next())
                                    .filter(|末段| 有此函数(末段))
                                    .map(|末段| 末段.to_string())
                            })
                            .or_else(|| {
                                // `导入 界面;` 这种同项目模块不进别名表，限定名就是包名
                                有此函数(&id.name).then(|| id.name.clone())
                            });
                        if let Some(包) = 包名 {
                            let call = crate::parser::ast::FunctionCallExpression {
                                module_qualifier: None,
                                callee: 方法名.clone(),
                                type_arguments: vec![],
                                arguments: mc.arguments.clone(),
                                span: mc.span.clone(),
                            };
                            self.限定包 = Some(包);
                            return self.生成函数调用(&call);
                        }
                    }
                }
                if let AstNode::标识符表达式(id) = mc.object.as_ref() {
                    let 方法名 = mc.method_name.trim_start_matches(':');
                    if !self.变量表.contains_key(&id.name)
                        && !self.全局变量表.contains_key(&id.name)
                        && (self.符号.解析函数(方法名).is_some()
                            || super::类型检查::内建返回类型(方法名).is_some())
                    {
                        let call = crate::parser::ast::FunctionCallExpression {
                            module_qualifier: None,
                            callee: 方法名.to_string(),
                            type_arguments: vec![],
                            arguments: mc.arguments.clone(),
                            span: mc.span.clone(),
                        };
                        return self.生成函数调用(&call);
                    }
                }
                // 4) 内建打印归一（IO 未导入时的 打印行 兜底）
                if let Some(v) = self.生成打印方法(&mc.method_name, &mc.arguments)? {
                    return Ok(v);
                }
                Err(format!("无法解析方法调用: {}", mc.method_name))
            }

            AstNode::赋值表达式(a) => {
                match a.target.as_ref() {
                    AstNode::标识符表达式(id) => {
                        let (mut v, vt) = self
                            .生成表达式(&a.value)?
                            .ok_or_else(|| "赋值右值无值".to_string())?;
                        // 局部变量优先，否则全局
                        let (ptr, target_t) =
                            if let Some((p, t)) = self.变量表.get(&id.name).cloned() {
                                (p, t)
                            } else if let Some((g, t)) =
                                self.全局变量表.get(&id.name).map(|(g, t)| (*g, *t))
                            {
                                (g.as_pointer_value(), t)
                            } else {
                                return Err(format!("赋值给未声明变量: {}", id.name));
                            };
                        // 隐式协调：整数→浮点提升、布尔(i1)→整数(i64) 加宽等
                        v = self.协调到类型(v, vt, target_t)?;
                        // ARC：RC 槽（字符串/结构体/数组）覆写 —— 先 retain 新值
                        // （BORROWED 时；自赋值安全的关键顺序），再释放旧值，最后 store。
                        if self.弧开() && super::所有权::是RC类型(target_t) && v.is_pointer_value()
                        {
                            self.弧存入槽2(v, &a.value, target_t);
                            self.弧释放槽旧值2(ptr, target_t)?;
                        }
                        self.builder
                            .build_store(ptr, v)
                            .map_err(|e| e.to_string())?;
                        Ok(Some((v, target_t)))
                    }
                    // 字段赋值 x.字段 = 值
                    AstNode::字段访问表达式(fa) => {
                        self.生成字段赋值(&fa.object, &fa.field, &a.value).map(Some)
                    }
                    // 下标赋值 甲[i] = 值
                    AstNode::数组访问表达式(acc) => {
                        self.生成数组元素赋值(acc, &a.value).map(Some)
                    }
                    _ => Err("暂只支持标识符 / 字段 / 数组下标赋值".to_string()),
                }
            }

            // 匹配（match）：语句语义的 if-else 链降级（见 匹配.rs），不产生值
            AstNode::匹配表达式(m) => self.生成匹配(m),

            AstNode::格式字符串表达式(fs) => self.gen_format_string(fs).map(Some),

            _ => Ok(None),
        }
    }

    /// 字面量降级。
    fn 生成字面量(
        &mut self,
        v: &LiteralValue,
    ) -> Result<(BasicValueEnum<'ctx>, Qi类型), String> {
        Ok(match v {
            LiteralValue::整数(n) => (
                self.ctx.i64_type().const_int(*n as u64, true).into(),
                Qi类型::整数,
            ),
            LiteralValue::浮点数(f) => {
                (self.ctx.f64_type().const_float(*f).into(), Qi类型::浮点数)
            }
            LiteralValue::布尔(b) => (
                self.ctx.bool_type().const_int(*b as u64, false).into(),
                Qi类型::布尔,
            ),
            LiteralValue::字符(c) => (
                self.ctx.i64_type().const_int(*c as u64, false).into(),
                Qi类型::整数,
            ),
            LiteralValue::字符串(s) => {
                // 带 immortal header 的全局常量（可安全 retain/release），而非裸 rodata
                let p = self.emit_immortal_string(s, "qi.str")?;
                (p.into(), Qi类型::字符串)
            }
        })
    }

    /// 二元运算：据操作数类型选 int/float 指令；比较返回 i1。
    fn 生成二元(
        &mut self,
        b: &crate::parser::ast::BinaryExpression,
    ) -> Result<(BasicValueEnum<'ctx>, Qi类型), String> {
        use BinaryOperator::*;

        // 字符串 + 字符串 → 拼接
        if b.operator == 加 {
            let lt = 推断表达式类型(&b.left, &self.符号);
            let rt = 推断表达式类型(&b.right, &self.符号);
            if lt == Qi类型::字符串 || rt == Qi类型::字符串 {
                let (l, l新) = self.生成拼接操作数(&b.left)?;
                let (r, r新) = self.生成拼接操作数(&b.right)?;
                return Ok((self.拼接字符串带释放(l, l新, r, r新)?, Qi类型::字符串));
            }
        }

        // 逻辑与/或：**短路**。
        //
        // 曾经这里是一句 build_and / build_or —— 两侧都先求值再按位算。
        // 对纯值表达式没区别，可只要右边有副作用就露馅，而最常见的副作用
        // 恰恰是「守卫」这个惯用法：
        //
        //     变量 d: 整数 = 0;
        //     如果 (d != 0 与 (100 / d) > 5) { … }   // 除零，退出码 None
        //
        // 左边已经判定是假，右边照样求值，于是这条教科书写法直接崩。
        // `或` 同理：`如果 (缓存命中 或 去查数据库() > 0)` 每次都会查库。
        //
        // 这是差分模糊测试（tests/差分模糊.rs，种子 777024）跑出来的第一个
        // 真发现：生成的程序比参考求值器多打印了一次函数副作用。
        //
        // 改法是标准的控制流降级：左边为真/假就直接跳过右边，用 phi 收口。
        //   与：left ? eval(right) : false
        //   或：left ? true : eval(right)
        if b.operator == 与 || b.operator == 或 {
            let 是与 = b.operator == 与;
            let 左值 = self.生成为i1(&b.left)?;
            let 当前函数 = self
                .builder
                .get_insert_block()
                .and_then(|bb| bb.get_parent())
                .ok_or_else(|| "逻辑短路：不在函数体内".to_string())?;

            let 右块 = self.ctx.append_basic_block(当前函数, "短路.右");
            let 汇合块 = self.ctx.append_basic_block(当前函数, "短路.汇合");

            // 左操作数可能自己就是一串控制流（嵌套的 与/或），phi 要认的是
            // **求完左边之后所在的那个块**，不是进函数时那个。
            let 左结束块 = self
                .builder
                .get_insert_block()
                .ok_or_else(|| "逻辑短路：左操作数后无插入点".to_string())?;
            if 是与 {
                self.builder
                    .build_conditional_branch(左值, 右块, 汇合块)
                    .map_err(|e| e.to_string())?;
            } else {
                self.builder
                    .build_conditional_branch(左值, 汇合块, 右块)
                    .map_err(|e| e.to_string())?;
            }

            self.builder.position_at_end(右块);
            let 右值 = self.生成为i1(&b.right)?;
            // 同理：右操作数也可能建了块，phi 认的是它结束时所在的块
            let 右结束块 = self
                .builder
                .get_insert_block()
                .ok_or_else(|| "逻辑短路：右操作数后无插入点".to_string())?;
            self.builder
                .build_unconditional_branch(汇合块)
                .map_err(|e| e.to_string())?;

            self.builder.position_at_end(汇合块);
            let i1 = self.ctx.bool_type();
            let phi = self
                .builder
                .build_phi(i1, if 是与 { "与" } else { "或" })
                .map_err(|e| e.to_string())?;
            // 短路那条边带的是定值：与 短路出 假，或 短路出 真
            let 短路值 = if 是与 {
                i1.const_zero()
            } else {
                i1.const_all_ones()
            };
            phi.add_incoming(&[(&短路值, 左结束块), (&右值, 右结束块)]);
            return Ok((phi.as_basic_value(), Qi类型::布尔));
        }

        // 位运算：& | ^ << >>（仅整数合法）
        if matches!(b.operator, 位与 | 位或 | 位异或 | 左移 | 右移) {
            return self.生成位运算(b);
        }

        let (lv, lt) = self
            .生成表达式(&b.left)?
            .ok_or_else(|| "二元左操作数无值".to_string())?;
        let (rv, rt) = self
            .生成表达式(&b.right)?
            .ok_or_else(|| "二元右操作数无值".to_string())?;

        // 字符串比较：== / != / < / <= / > / >= → qi_runtime_string_compare(返回 <0/0/>0)
        if (lt == Qi类型::字符串 || rt == Qi类型::字符串)
            && matches!(
                b.operator,
                等于 | 不等于 | 大于 | 小于 | 大于等于 | 小于等于
            )
        {
            let cmp = self.调用返回i32("qi_runtime_string_compare", &[lv.into(), rv.into()])?;
            // ARC：比较已读完字节，OWNED 操作数（拼接/FFI 返回串）释放
            self.弧消费后释放(lv, lt, &b.left);
            self.弧消费后释放(rv, rt, &b.right);
            let zero = self.ctx.i32_type().const_zero();
            let pred = match b.operator {
                等于 => IntPredicate::EQ,
                不等于 => IntPredicate::NE,
                大于 => IntPredicate::SGT,
                小于 => IntPredicate::SLT,
                大于等于 => IntPredicate::SGE,
                小于等于 => IntPredicate::SLE,
                _ => unreachable!(),
            };
            let c = self
                .builder
                .build_int_compare(pred, cmp, zero, "strcmp")
                .map_err(|e| e.to_string())?;
            return Ok((c.into(), Qi类型::布尔));
        }

        // 指针比较：任一操作数是 指针 → 两侧统一 ptrtoint 成 i64 再整数比较。
        // 覆盖 `malloc(n) != 0`（右侧是整数字面量）、指针==指针、指针!=指针。
        // 指针不参与算术（malloc 结果只能比较/传回 C），算术运算人话报错，
        // 也避免指针值落进下面的 into_int_value panic。
        if lt == Qi类型::指针 || rt == Qi类型::指针 {
            if !matches!(
                b.operator,
                等于 | 不等于 | 大于 | 小于 | 大于等于 | 小于等于
            ) {
                return Err(
                    "指针不支持算术运算 —— 只能做比较（== != 大于 小于 …）或传回 C 函数"
                        .to_string(),
                );
            }
            let i64t = self.ctx.i64_type();
            let li = if lv.is_pointer_value() {
                self.builder
                    .build_ptr_to_int(lv.into_pointer_value(), i64t, "p2i")
                    .map_err(|e| e.to_string())?
            } else {
                let iv = lv.into_int_value();
                if iv.get_type().get_bit_width() < 64 {
                    self.整数加宽到i64(iv)?
                } else {
                    iv
                }
            };
            let ri = if rv.is_pointer_value() {
                self.builder
                    .build_ptr_to_int(rv.into_pointer_value(), i64t, "p2i")
                    .map_err(|e| e.to_string())?
            } else {
                let iv = rv.into_int_value();
                if iv.get_type().get_bit_width() < 64 {
                    self.整数加宽到i64(iv)?
                } else {
                    iv
                }
            };
            let pred = match b.operator {
                等于 => IntPredicate::EQ,
                不等于 => IntPredicate::NE,
                // 地址序比较按无符号（指针无正负）
                大于 => IntPredicate::UGT,
                小于 => IntPredicate::ULT,
                大于等于 => IntPredicate::UGE,
                小于等于 => IntPredicate::ULE,
                _ => unreachable!(),
            };
            let c = self
                .builder
                .build_int_compare(pred, li, ri, "ptrcmp")
                .map_err(|e| e.to_string())?;
            return Ok((c.into(), Qi类型::布尔));
        }

        // 复合类型（结构体/装箱枚举/数组/…）不支持算术与比较 —— 人话报错，
        // 不落进 int 路径（指针值 into_int_value 会 panic）。泛型 T 实例化成
        // 这类类型时用 `>` 等比较也在此拦截。无载荷枚举是 i64 tag，放行。
        for (t, 侧) in [(lt, "左"), (rt, "右")] {
            let 种类 = match t {
                Qi类型::结构体(_) => Some("结构体"),
                Qi类型::装箱枚举(_) => Some("带载荷枚举"),
                Qi类型::数组(_) => Some("数组"),
                Qi类型::函数值(_) => Some("函数值"),
                Qi类型::未来(_) => Some("未来"),
                Qi类型::通道(_) => Some("通道"),
                _ => None,
            };
            if let Some(n) = 种类 {
                return Err(format!(
                    "比较/算术运算不支持{}操作数（{}）。比较只对 整数/浮点数/字符串 合法；枚举请用 匹配 解构后再比较",
                    侧, n
                ));
            }
        }

        let 用浮点 = lt.是浮点() || rt.是浮点();

        if 用浮点 {
            let lf = self.转浮点(lv, lt)?;
            let rf = self.转浮点(rv, rt)?;
            let v: BasicValueEnum = match b.operator {
                加 => self
                    .builder
                    .build_float_add(lf, rf, "fadd")
                    .map_err(|e| e.to_string())?
                    .into(),
                减 => self
                    .builder
                    .build_float_sub(lf, rf, "fsub")
                    .map_err(|e| e.to_string())?
                    .into(),
                乘 => self
                    .builder
                    .build_float_mul(lf, rf, "fmul")
                    .map_err(|e| e.to_string())?
                    .into(),
                除 => self
                    .builder
                    .build_float_div(lf, rf, "fdiv")
                    .map_err(|e| e.to_string())?
                    .into(),
                取余 => self
                    .builder
                    .build_float_rem(lf, rf, "frem")
                    .map_err(|e| e.to_string())?
                    .into(),
                _ => {
                    let pred = match b.operator {
                        等于 => FloatPredicate::OEQ,
                        不等于 => FloatPredicate::ONE,
                        大于 => FloatPredicate::OGT,
                        小于 => FloatPredicate::OLT,
                        大于等于 => FloatPredicate::OGE,
                        小于等于 => FloatPredicate::OLE,
                        _ => return Err("非法浮点比较".to_string()),
                    };
                    let c = self
                        .builder
                        .build_float_compare(pred, lf, rf, "fcmp")
                        .map_err(|e| e.to_string())?;
                    return Ok((c.into(), Qi类型::布尔));
                }
            };
            Ok((v, Qi类型::浮点数))
        } else {
            let mut li = lv.into_int_value();
            let mut ri = rv.into_int_value();
            // 位宽对齐：布尔是 i1，整数是 i64，混在一起 LLVM 不收。
            //
            // 「布尔(i1) 按隐式加宽规则 zext 成 i64 参与」这条规则位运算和逻辑
            // 运算都照做了（见 生成位运算 / 891 行附近），唯独算术与比较这条
            // 路径漏了，于是 `变量 n: 整数 = 1; 变量 b: 布尔 = 真; n == b` 发出
            //     icmp eq i64 %n1, i1 %b2
            // ——非法 IR。verifier 兜得住，但报的是一句没有源码定位的英文
            // 「Both operands to ICmp instruction are not of the same type!」。
            //
            // 让它可比而不是报错，是因为 qi 惯用整数当布尔（`字符串::等于(甲,乙) == 1`
            // 满仓库都是），真=1/假=0 的 zext 正是这套惯用法的语义。
            //
            // **只对 i1 开火**，别的位宽不符一律留给 verifier。整数加宽到i64 走的是
            // zext（无符号扩展）—— 对 i1 正确，对一个装着负数的 i32 就是把 -1 变成
            // 4294967295，正是这套改动想消灭的那类静默错答案。
            // 目前 i32 到不了这里（`C整数` 的返回在 extern 调用点就按声明的符号性
            // sext/zext 成 i64 了，见 外部.rs 的 c_i32ret_s / c_i32ret_u），但这条
            // 不该靠「目前到不了」维持：真漏进来时要的是 verifier 当场拦下，
            // 而不是这里替它猜一个符号性。
            let (左宽, 右宽) = (li.get_type().get_bit_width(), ri.get_type().get_bit_width());
            if 左宽 != 右宽 && 左宽.min(右宽) == 1 {
                li = self.整数加宽到i64(li)?;
                ri = self.整数加宽到i64(ri)?;
            }
            let v: BasicValueEnum = match b.operator {
                加 => self
                    .builder
                    .build_int_add(li, ri, "iadd")
                    .map_err(|e| e.to_string())?
                    .into(),
                减 => self
                    .builder
                    .build_int_sub(li, ri, "isub")
                    .map_err(|e| e.to_string())?
                    .into(),
                乘 => self
                    .builder
                    .build_int_mul(li, ri, "imul")
                    .map_err(|e| e.to_string())?
                    .into(),
                // 除零抛异常、INT64_MIN / -1 回绕（见 runtime_checks.rs）
                除 => self.emit_int_division(li, ri, false)?.into(),
                取余 => self.emit_int_division(li, ri, true)?.into(),
                _ => {
                    let pred = match b.operator {
                        等于 => IntPredicate::EQ,
                        不等于 => IntPredicate::NE,
                        大于 => IntPredicate::SGT,
                        小于 => IntPredicate::SLT,
                        大于等于 => IntPredicate::SGE,
                        小于等于 => IntPredicate::SLE,
                        _ => return Err("非法整数比较".to_string()),
                    };
                    let c = self
                        .builder
                        .build_int_compare(pred, li, ri, "icmp")
                        .map_err(|e| e.to_string())?;
                    return Ok((c.into(), Qi类型::布尔));
                }
            };
            Ok((v, Qi类型::整数))
        }
    }

    /// 位运算 & | ^ << >>：只对整数合法（i64 按位 / 移位，>> 为算术右移）。
    /// 浮点 / 字符串操作数直接编译报错；布尔(i1) 按隐式加宽规则 zext 成 i64 参与。
    fn 生成位运算(
        &mut self,
        b: &crate::parser::ast::BinaryExpression,
    ) -> Result<(BasicValueEnum<'ctx>, Qi类型), String> {
        use BinaryOperator::*;
        let 符号 = match b.operator {
            位与 => "&",
            位或 => "|",
            位异或 => "^",
            左移 => "<<",
            右移 => ">>",
            _ => unreachable!(),
        };
        // 先按推断类型把浮点/字符串挡在编译期（人话报错）
        for (side, 侧名) in [(&b.left, "左"), (&b.right, "右")] {
            let t = 推断表达式类型(side, &self.符号);
            match t {
                Qi类型::浮点数 => {
                    return Err(format!(
                        "位运算 {} 只能用于整数，{}操作数是浮点数。请先用 浮点数转整数(...) 转换",
                        符号, 侧名
                    ));
                }
                Qi类型::字符串 => {
                    return Err(format!(
                        "位运算 {} 只能用于整数，{}操作数是字符串",
                        符号, 侧名
                    ));
                }
                _ => {}
            }
        }
        let (lv, lt) = self
            .生成表达式(&b.left)?
            .ok_or_else(|| "位运算左操作数无值".to_string())?;
        let (rv, rt) = self
            .生成表达式(&b.right)?
            .ok_or_else(|| "位运算右操作数无值".to_string())?;
        // 生成后再兜一层（推断为 未知 但实际生成出浮点/指针值的情况）
        if !lv.is_int_value() || !rv.is_int_value() {
            return Err(format!("位运算 {} 只能用于整数", 符号));
        }
        let li = self.整数加宽到i64(lv.into_int_value())?;
        let ri = self.整数加宽到i64(rv.into_int_value())?;
        let _ = (lt, rt);
        let v: BasicValueEnum = match b.operator {
            位与 => self
                .builder
                .build_and(li, ri, "band")
                .map_err(|e| e.to_string())?
                .into(),
            位或 => self
                .builder
                .build_or(li, ri, "bor")
                .map_err(|e| e.to_string())?
                .into(),
            位异或 => self
                .builder
                .build_xor(li, ri, "bxor")
                .map_err(|e| e.to_string())?
                .into(),
            左移 => self
                .builder
                .build_left_shift(li, ri, "shl")
                .map_err(|e| e.to_string())?
                .into(),
            // 算术右移（带符号，i64）
            右移 => self
                .builder
                .build_right_shift(li, ri, true, "ashr")
                .map_err(|e| e.to_string())?
                .into(),
            _ => unreachable!(),
        };
        Ok((v, Qi类型::整数))
    }

    /// 窄位宽整数（典型 i1 布尔）zext 到 i64；已是 i64 原样返回。
    pub(super) fn 整数加宽到i64(
        &mut self,
        iv: inkwell::values::IntValue<'ctx>,
    ) -> Result<inkwell::values::IntValue<'ctx>, String> {
        if iv.get_type().get_bit_width() < 64 {
            self.builder
                .build_int_z_extend(iv, self.ctx.i64_type(), "zext")
                .map_err(|e| e.to_string())
        } else {
            Ok(iv)
        }
    }

    /// 把任意数值值转 double（int→sitofp，float 原样）。
    fn 转浮点(
        &mut self,
        v: BasicValueEnum<'ctx>,
        t: Qi类型,
    ) -> Result<inkwell::values::FloatValue<'ctx>, String> {
        if t.是浮点() {
            Ok(v.into_float_value())
        } else {
            self.builder
                .build_signed_int_to_float(v.into_int_value(), self.ctx.f64_type(), "sitofp")
                .map_err(|e| e.to_string())
        }
    }

    /// 把一个值协调到目标 Qi 类型的 LLVM 表示（实参传递 / 赋值等处）。
    /// int↔float 提升；ptr(字符串/结构体/数组/函数值) ↔ i64 句柄 双向；位宽对齐。
    pub(super) fn 协调到类型(
        &mut self,
        v: BasicValueEnum<'ctx>,
        实际: Qi类型,
        期望: Qi类型,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        let 目标ptr = matches!(
            期望,
            Qi类型::字符串
                | Qi类型::指针
                | Qi类型::结构体(_)
                | Qi类型::装箱枚举(_)
                | Qi类型::函数值(_)
                | Qi类型::数组(_)
                | Qi类型::字典(_)
                | Qi类型::通道(_)
                | Qi类型::未来(_)
        );
        if 期望.是浮点() && !实际.是浮点() && v.is_int_value() {
            return Ok(self.转浮点(v, 实际)?.into());
        }
        if v.is_pointer_value() && !目标ptr && 期望 != Qi类型::未知 {
            // ptr → i64 句柄（如通道句柄 / 传给 整数 形参）
            return Ok(self
                .builder
                .build_ptr_to_int(v.into_pointer_value(), self.ctx.i64_type(), "p2i")
                .map_err(|e| e.to_string())?
                .into());
        }
        if v.is_int_value() && 目标ptr {
            // i64 句柄 → ptr（如整数句柄传给 字符串/结构体 形参）
            return Ok(self
                .builder
                .build_int_to_ptr(
                    v.into_int_value(),
                    self.ctx.ptr_type(inkwell::AddressSpace::default()),
                    "i2p",
                )
                .map_err(|e| e.to_string())?
                .into());
        }
        // 布尔(i1) → 整数(i64) 隐式加宽：比较/逻辑结果当整数用（真=1 假=0）。
        // 覆盖 实参 / 变量初值与赋值 / 数组元素 等一切「期待整数拿到 i1」处。
        if v.is_int_value() && 期望 == Qi类型::整数 {
            let iv = v.into_int_value();
            if iv.get_type().get_bit_width() < 64 {
                return Ok(self.整数加宽到i64(iv)?.into());
            }
        }
        Ok(v)
    }

    /// 生成表达式并保证结果是 i8*（字符串）；数值先转字符串。
    pub(super) fn 生成为字符串(
        &mut self,
        node: &AstNode,
    ) -> Result<inkwell::values::PointerValue<'ctx>, String> {
        Ok(self.生成拼接操作数(node)?.0)
    }

    /// 拼接场景专用：生成字符串操作数，并返回它是否是「本次新建、绝不逃逸的临时值」。
    ///
    /// 新建 = true 仅当结构上 100% 确定该指针是本表达式刚 alloc 出来、
    /// 且只会作为上层拼接的输入被消费一次（拼接读完字节即可安全释放）：
    ///   - 数值 → int_to_string / float_to_string 的产物
    ///   - 字符串拼接表达式 / 字符串 `+` 表达式的产物（拼接链中间结果）
    /// 其余（字面量、变量/字段/函数调用返回的字符串）一律 false —— 可能是活变量、
    /// 可能逃逸（存进结构体 / session / 全局）、可能被后续再引用，绝不能释放。
    /// 保守铁律：拿不准就 false（宁泄漏不 over-release）。
    pub(super) fn 生成拼接操作数(
        &mut self,
        node: &AstNode,
    ) -> Result<(inkwell::values::PointerValue<'ctx>, bool), String> {
        // 先据 AST 结构判断「若结果是字符串，是否为新建临时」。
        // QI_ARC=1：改用统一所有权判定（OWNED = 拼接后可释放），覆盖 FFI 返回串 /
        // 用户函数返回串等更多回收点；关闭时保留旧启发式，行为不变。
        let 结构上新建 = if self.弧开() {
            self.表达式拥有字符串(node)
        } else {
            是新建字符串表达式(node)
        };
        let is_char = self.is_char_expr(node);
        let (v, t) = self
            .生成表达式(node)?
            .ok_or_else(|| "字符串拼接操作数无值".to_string())?;
        match t {
            Qi类型::字符串 => Ok((v.into_pointer_value(), 结构上新建)),
            // 字符拼进字符串是那个字符，不是码点数字（见 char_display.rs）
            Qi类型::整数 | Qi类型::未知 if is_char && v.is_int_value() => {
                Ok((self.char_to_string(v.into_int_value())?, true))
            }
            Qi类型::整数 | Qi类型::布尔 | Qi类型::未知 => {
                let iv = v.into_int_value();
                // 布尔/未知先扩展到 i64
                let iv = if iv.get_type().get_bit_width() != 64 {
                    self.builder
                        .build_int_z_extend(iv, self.ctx.i64_type(), "zext")
                        .map_err(|e| e.to_string())?
                } else {
                    iv
                };
                // int_to_string 产物永远是新建临时
                Ok((
                    self.调用返回指针("qi_runtime_int_to_string", &[iv.into()])?,
                    true,
                ))
            }
            Qi类型::浮点数 => Ok((
                self.调用返回指针(
                    "qi_runtime_float_to_string",
                    &[v.into_float_value().into()],
                )?,
                true,
            )),
            _ => Ok((self.生成为字符串_旧(node, v, t)?, 结构上新建)),
        }
    }

    /// 旧路径的错误分支（结构体/函数值/数组/未来/空 → 报错），供 生成拼接操作数 复用。
    pub(super) fn 生成为字符串_旧(
        &mut self,
        _node: &AstNode,
        v: BasicValueEnum<'ctx>,
        t: Qi类型,
    ) -> Result<inkwell::values::PointerValue<'ctx>, String> {
        match t {
            Qi类型::字符串 => Ok(v.into_pointer_value()),
            Qi类型::结构体(_) => Err("结构体不能直接拼接为字符串".to_string()),
            Qi类型::函数值(_) => Err("函数值不能拼接为字符串".to_string()),
            Qi类型::数组(_) => Err("数组不能直接拼接为字符串".to_string()),
            Qi类型::字典(_) => Err("字典不能直接拼接为字符串".to_string()),
            Qi类型::通道(_) => Err("通道不能拼接为字符串".to_string()),
            Qi类型::未来(_) => Err("未来不能直接拼接为字符串（先 等待）".to_string()),
            Qi类型::枚举(_) | Qi类型::装箱枚举(_) => {
                Err("枚举不能直接拼接为字符串（用 匹配 解构）".to_string())
            }
            Qi类型::空 => Err("空值不能拼接".to_string()),
            Qi类型::指针 => Err("C 指针不能直接拼接为字符串（先 作为 整数）".to_string()),
            // 数值类型在 生成拼接操作数 里已转字符串处理，不会走到这里
            Qi类型::整数 | Qi类型::布尔 | Qi类型::浮点数 | Qi类型::未知 => {
                Err("数值应先经 生成拼接操作数 转字符串".to_string())
            }
        }
    }

    /// 生成表达式并保证结果是 i1。
    fn 生成为i1(&mut self, node: &AstNode) -> Result<inkwell::values::IntValue<'ctx>, String> {
        let (v, _t) = self
            .生成表达式(node)?
            .ok_or_else(|| "布尔操作数无值".to_string())?;
        let iv = v.into_int_value();
        if iv.get_type().get_bit_width() == 1 {
            Ok(iv)
        } else {
            // 非零即真
            self.builder
                .build_int_compare(IntPredicate::NE, iv, iv.get_type().const_zero(), "tobool")
                .map_err(|e| e.to_string())
        }
    }

    /// 调 qi_runtime_string_concat 拼两串。
    fn 拼接字符串(
        &mut self,
        l: inkwell::values::PointerValue<'ctx>,
        r: inkwell::values::PointerValue<'ctx>,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        self.拼接字符串带释放(l, false, r, false)
    }

    /// 拼两串，并在 concat 读完字节后释放新建的临时操作数。
    ///
    /// 安全前提（调用点必须保证）：`l新建`/`r新建` 仅当该指针是本次刚 alloc、
    /// 只作为这次拼接输入、绝不逃逸也绝不被再引用的临时值时才为 true。
    /// concat 内部先把两侧字节完整拷进新 buffer 再返回，所以返回后释放操作数安全。
    fn 拼接字符串带释放(
        &mut self,
        l: inkwell::values::PointerValue<'ctx>,
        l新建: bool,
        r: inkwell::values::PointerValue<'ctx>,
        r新建: bool,
    ) -> Result<BasicValueEnum<'ctx>, String> {
        let p = self.调用返回指针("qi_runtime_string_concat", &[l.into(), r.into()])?;
        // concat 已完成，操作数字节不再需要 —— 释放本次新建的临时值。
        if l新建 {
            self.释放临时串(l);
        }
        if r新建 {
            self.释放临时串(r);
        }
        Ok(p.into())
    }

    /// 对一个「确定新建且已消费完毕」的临时字符串发 qi_string_free。
    fn 释放临时串(&mut self, ptr: inkwell::values::PointerValue<'ctx>) {
        if let Some(f) = self.module.get_function("qi_string_free") {
            let _ = self.builder.build_call(f, &[ptr.into()], "");
        }
    }

    /// 调用一个返回 ptr 的运行时函数。
    pub(super) fn 调用返回指针(
        &mut self,
        rtname: &str,
        args: &[BasicMetadataValueEnum<'ctx>],
    ) -> Result<inkwell::values::PointerValue<'ctx>, String> {
        let f = self
            .module
            .get_function(rtname)
            .ok_or_else(|| format!("运行时函数未声明: {}", rtname))?;
        let cs = self
            .builder
            .build_call(f, args, "call")
            .map_err(|e| e.to_string())?;
        cs.try_as_basic_value()
            .basic()
            .map(|v| v.into_pointer_value())
            .ok_or_else(|| format!("{} 未返回值", rtname))
    }

    /// 调用一个返回 i32 的运行时函数（如 qi_runtime_string_compare），返回 IntValue。
    fn 调用返回i32(
        &mut self,
        rtname: &str,
        args: &[BasicMetadataValueEnum<'ctx>],
    ) -> Result<inkwell::values::IntValue<'ctx>, String> {
        let f = self
            .module
            .get_function(rtname)
            .ok_or_else(|| format!("运行时函数未声明: {}", rtname))?;
        let cs = self
            .builder
            .build_call(f, args, "call")
            .map_err(|e| e.to_string())?;
        cs.try_as_basic_value()
            .basic()
            .map(|v| v.into_int_value())
            .ok_or_else(|| format!("{} 未返回值", rtname))
    }

    /// `工具模式(函数名)` —— 编译期从函数签名生成 OpenAI tool 的 parameters JSON schema。
    /// 参数（标量）→ JSON 类型：整数/浮点数→number、字符串→string、布尔→boolean。
    /// 返回该 schema 字符串常量（复用字符串字面量 codegen）。非「工具模式(标识符)」→ Ok(None)。
    pub(super) fn 生成工具模式(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<Option<(BasicValueEnum<'ctx>, Qi类型)>, String> {
        use crate::parser::ast::LiteralExpression;
        let 函数名 = match &call.arguments[0] {
            AstNode::标识符表达式(id) => id.name.clone(),
            _ => return Ok(None),
        };
        let 参数名 = self
            .符号
            .函数参数名
            .get(&函数名)
            .cloned()
            .ok_or_else(|| format!("工具模式：找不到函数「{}」的形参信息", 函数名))?;
        let sig = self
            .符号
            .解析函数(&函数名)
            .cloned()
            .ok_or_else(|| format!("工具模式：找不到函数「{}」的签名", 函数名))?;

        let 元 = self.符号.函数注解.get(&函数名).cloned().unwrap_or_default();

        let mut 属性项: Vec<String> = Vec::new();
        let mut 必需项: Vec<String> = Vec::new();
        for (i, 名) in 参数名.iter().enumerate() {
            let t = sig.参数.get(i).copied().unwrap_or(Qi类型::字符串);
            let mut 基础 = match t {
                Qi类型::整数 => "{\"type\":\"integer\"}".to_string(),
                Qi类型::浮点数 => "{\"type\":\"number\"}".to_string(),
                Qi类型::字符串 => "{\"type\":\"string\"}".to_string(),
                Qi类型::布尔 => "{\"type\":\"boolean\"}".to_string(),
                Qi类型::结构体(sidx) => self.询问schema(sidx, 0)?,
                Qi类型::数组(元素) => {
                    use super::类型::元素类型;
                    let item = match 元素 {
                        元素类型::整数 => "{\"type\":\"integer\"}".to_string(),
                        元素类型::浮点数 => "{\"type\":\"number\"}".to_string(),
                        元素类型::布尔 => "{\"type\":\"boolean\"}".to_string(),
                        元素类型::指针 => "{\"type\":\"string\"}".to_string(),
                        元素类型::结构体(sidx) => self.询问schema(sidx, 0)?,
                        _ => {
                            return Err(format!(
                                "工具模式：函数「{}」数组参数「{}」元素暂不支持 schema 生成",
                                函数名, 名
                            ))
                        }
                    };
                    format!("{{\"type\":\"array\",\"items\":{}}}", item)
                }
                _ => {
                    return Err(format!(
                        "工具模式：函数「{}」参数「{}」类型 {:?} 暂不支持 schema 生成",
                        函数名, 名, t
                    ))
                }
            };
            if let Some(Some(desc)) = 元.参数描述.get(i) {
                let esc = serde_json::to_string(desc).unwrap_or_else(|_| format!("\"{}\"", desc));
                if 基础.ends_with('}') {
                    基础.pop();
                    基础.push_str(&format!(",\"description\":{}}}", esc));
                }
            }
            属性项.push(format!("\"{}\":{}", 名, 基础));
            let 是可选 = 元.参数可选.get(i).copied().unwrap_or(false);
            if !是可选 {
                必需项.push(format!("\"{}\"", 名));
            }
        }
        let schema = format!(
            "{{\"type\":\"object\",\"properties\":{{{}}},\"required\":[{}]}}",
            属性项.join(","),
            必需项.join(",")
        );

        // 复用字符串字面量 codegen（得到 RC 字符串值）
        let lit = AstNode::字面量表达式(LiteralExpression {
            value: LiteralValue::字符串(schema),
            span: Default::default(),
        });
        self.生成表达式(&lit)
    }

    /// `工具描述(函数名)` —— 编译期读取函数上的 `@工具("...")` 或 `@描述("...")` 注解文案。
    pub(super) fn 生成工具描述(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<Option<(BasicValueEnum<'ctx>, Qi类型)>, String> {
        use crate::parser::ast::LiteralExpression;
        let 函数名 = match &call.arguments[0] {
            AstNode::标识符表达式(id) => id.name.clone(),
            _ => return Ok(None),
        };
        if self.符号.解析函数(&函数名).is_none() {
            return Err(format!("工具描述：找不到函数「{}」", 函数名));
        }
        let desc = self
            .符号
            .函数注解
            .get(&函数名)
            .and_then(|m| m.描述.clone())
            .unwrap_or_default();
        let lit = AstNode::字面量表达式(LiteralExpression {
            value: LiteralValue::字符串(desc),
            span: Default::default(),
        });
        self.生成表达式(&lit)
    }

    /// `工具风险(函数名)` —— 编译期读取工具风险等级：0=只读(@只读/默认), 1=需审批(@需审批), 2=禁止(@禁止)。
    pub(super) fn 生成工具风险(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<Option<(BasicValueEnum<'ctx>, Qi类型)>, String> {
        let 函数名 = match &call.arguments[0] {
            AstNode::标识符表达式(id) => id.name.clone(),
            _ => return Ok(None),
        };
        if self.符号.解析函数(&函数名).is_none() {
            return Err(format!("工具风险：找不到函数「{}」", 函数名));
        }
        let risk = self.符号.函数注解.get(&函数名).map(|m| m.风险).unwrap_or(0);
        let v = self.ctx.i64_type().const_int(risk as u64, true);
        Ok(Some((v.into(), Qi类型::整数)))
    }

    /// `工具适配(函数名)` —— 合成一个 `函数(字符串): 字符串` 适配器闭包：
    /// 收到模型的 JSON args → JSON.解码 → 逐参数 JSON.获取X 拆成类型化实参 → 调原函数。
    /// 复用闭包 codegen 生成函数值。要求原函数返回 字符串（工具处理约定）、参数为标量。
    pub(super) fn 生成工具适配(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<Option<(BasicValueEnum<'ctx>, Qi类型)>, String> {
        use crate::parser::ast::{
            BasicType, ClosureExpression, FunctionCallExpression, IdentifierExpression,
            LiteralExpression, MethodCallExpression, Parameter, ReturnStatement, TypeNode,
            VariableDeclaration,
        };
        let 函数名 = match &call.arguments[0] {
            AstNode::标识符表达式(id) => id.name.clone(),
            _ => return Ok(None),
        };
        let 参数名 = self
            .符号
            .函数参数名
            .get(&函数名)
            .cloned()
            .ok_or_else(|| format!("工具适配：找不到函数「{}」的形参信息", 函数名))?;
        let sig = self
            .符号
            .解析函数(&函数名)
            .cloned()
            .ok_or_else(|| format!("工具适配：找不到函数「{}」的签名", 函数名))?;
        if sig.返回 != Qi类型::字符串 {
            return Err(format!(
                "工具适配：工具函数「{}」必须返回 字符串（工具结果约定）",
                函数名
            ));
        }

        let id = |name: &str| {
            AstNode::标识符表达式(IdentifierExpression {
                name: name.to_string(),
                span: Default::default(),
            })
        };
        let strlit = |s: &str| {
            AstNode::字面量表达式(LiteralExpression {
                value: LiteralValue::字符串(s.to_string()),
                span: Default::default(),
            })
        };
        let mcall = |obj: AstNode, m: &str, args: Vec<AstNode>| {
            AstNode::方法调用表达式(MethodCallExpression {
                object: Box::new(obj),
                method_name: m.to_string(),
                arguments: args,
                span: Default::default(),
            })
        };

        // 每个参数：J.获取X(__args_j, "参数名")
        let mut 实参: Vec<AstNode> = Vec::new();
        for (i, 名) in 参数名.iter().enumerate() {
            let getter = match sig.参数.get(i).copied().unwrap_or(Qi类型::字符串) {
                Qi类型::整数 => "获取整数",
                Qi类型::浮点数 => "获取浮点数",
                Qi类型::字符串 => "获取字符串",
                Qi类型::布尔 => "获取布尔",
                _ => {
                    return Err(format!(
                        "工具适配：函数「{}」含非标量参数，v1 仅支持标量",
                        函数名
                    ))
                }
            };
            实参.push(mcall(id("JSON"), getter, vec![id("__args_j"), strlit(名)]));
        }

        // 闭包体：变量 __args_j = JSON.解码(参数JSON); 返回 原函数(实参...);
        let 解码语句 = AstNode::变量声明(VariableDeclaration {
            name: "__args_j".to_string(),
            type_annotation: Some(TypeNode::基础类型(BasicType::整数)),
            initializer: Some(Box::new(mcall(id("JSON"), "解码", vec![id("参数JSON")]))),
            is_mutable: false,
            span: Default::default(),
        });
        let 返回语句 = AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(AstNode::函数调用表达式(
                FunctionCallExpression {
                    module_qualifier: None,
                    callee: 函数名.clone(),
                    type_arguments: vec![],
                    arguments: 实参,
                    span: Default::default(),
                },
            ))),
            span: Default::default(),
        });

        let 闭包 = ClosureExpression {
            parameters: vec![Parameter {
                name: "参数JSON".to_string(),
                type_annotation: Some(TypeNode::基础类型(BasicType::字符串)),
                default_value: None,
                is_variadic: false,
                annotations: vec![],
                span: Default::default(),
            }],
            return_type: Some(TypeNode::基础类型(BasicType::字符串)),
            body: vec![解码语句, 返回语句],
            captures: vec![],
            weak_captures: vec![],
            span: Default::default(),
        };
        self.生成闭包表达式(&闭包).map(Some)
    }

    /// 递归构造「从 JSON 句柄反序列化出结构体」的 AST（结构体实例化表达式）。
    /// 标量→JSON.获取X；无载荷枚举→枚举序号；**嵌套结构体→递归**（句柄换成 JSON.获取对象）。
    /// 句柄 是产出该 JSON 对象的表达式（顶层 = id(临时j)，嵌套 = 获取对象(父句柄,字段)）。
    pub(super) fn 询问建结构体(
        &mut self,
        idx: u32,
        句柄: crate::parser::ast::AstNode,
    ) -> Result<crate::parser::ast::StructLiteralExpression, String> {
        use crate::parser::ast::{StructFieldValue, StructLiteralExpression};
        let 信息 = self
            .符号
            .结构体
            .get(idx as usize)
            .ok_or_else(|| "询问：结构体未登记".to_string())?
            .clone();
        let mut 字段值: Vec<StructFieldValue> = Vec::new();
        for (名, ty) in 信息.字段名.iter().zip(信息.字段类型.iter()) {
            let 值 = match ty {
                Qi类型::整数 => {
                    询_mcall(询_id("JSON"), "获取整数", vec![句柄.clone(), 询_str(名)])
                }
                Qi类型::浮点数 => {
                    询_mcall(询_id("JSON"), "获取浮点数", vec![句柄.clone(), 询_str(名)])
                }
                Qi类型::字符串 => {
                    询_mcall(询_id("JSON"), "获取字符串", vec![句柄.clone(), 询_str(名)])
                }
                Qi类型::布尔 => crate::parser::ast::AstNode::二元操作表达式(
                    crate::parser::ast::BinaryExpression {
                        left: Box::new(询_mcall(
                            询_id("JSON"),
                            "获取布尔",
                            vec![句柄.clone(), 询_str(名)],
                        )),
                        operator: BinaryOperator::不等于,
                        right: Box::new(crate::parser::ast::AstNode::字面量表达式(
                            crate::parser::ast::LiteralExpression {
                                value: LiteralValue::整数(0),
                                span: Default::default(),
                            },
                        )),
                        span: Default::default(),
                    },
                ),
                Qi类型::枚举(eidx) | Qi类型::装箱枚举(eidx) => {
                    let 装箱 = self
                        .符号
                        .枚举
                        .get(*eidx as usize)
                        .ok_or_else(|| format!("询问：字段「{}」枚举未登记", 名))?
                        .装箱;
                    if let Some(内) = self.选项内类型(*eidx) {
                        // 选项<T> 可选字段：缺键/null → 无，存在 → 有(值)。
                        // 辅助函数按内类型复用（键名作参数）：__询问选项$字符串(句柄, 键)
                        let 函数名 = self
                            .登记询问选项(内)
                            .map_err(|e| format!("询问：字段「{}」：{}", 名, e))?;
                        crate::parser::ast::AstNode::函数调用表达式(
                            crate::parser::ast::FunctionCallExpression {
                                module_qualifier: None,
                                callee: 函数名,
                                type_arguments: vec![],
                                arguments: vec![句柄.clone(), 询_str(名)],
                                span: Default::default(),
                            },
                        )
                    } else if 装箱 {
                        // 带载荷枚举：合成一个 if 链辅助函数按判别键构造对应变体，
                        // 字段值 = 辅助函数(获取该字段对应的 JSON 子对象)
                        let 函数名 = self.登记询问枚举(*eidx)?;
                        let 子对象 =
                            询_mcall(询_id("JSON"), "获取对象", vec![句柄.clone(), 询_str(名)]);
                        crate::parser::ast::AstNode::函数调用表达式(
                            crate::parser::ast::FunctionCallExpression {
                                module_qualifier: None,
                                callee: 函数名,
                                type_arguments: vec![],
                                arguments: vec![子对象],
                                span: Default::default(),
                            },
                        )
                    } else {
                        // 无载荷枚举：变体名 CSV → tag（i64）
                        let ei = &self.符号.枚举[*eidx as usize];
                        let csv: String = ei
                            .变体
                            .iter()
                            .map(|v| v.名字.clone())
                            .collect::<Vec<_>>()
                            .join(",");
                        询_mcall(
                            询_id("JSON"),
                            "枚举序号",
                            vec![
                                询_str(&csv),
                                询_mcall(
                                    询_id("JSON"),
                                    "获取字符串",
                                    vec![句柄.clone(), 询_str(名)],
                                ),
                            ],
                        )
                    }
                }
                Qi类型::结构体(子idx) => {
                    // 嵌套：递归从子对象句柄建子结构体
                    let 子句柄 =
                        询_mcall(询_id("JSON"), "获取对象", vec![句柄.clone(), 询_str(名)]);
                    crate::parser::ast::AstNode::结构体实例化表达式(
                        self.询问建结构体(*子idx, 子句柄)?,
                    )
                }
                Qi类型::数组(元素) => {
                    use super::类型::元素类型;
                    if let 元素类型::结构体(子idx) = 元素 {
                        // 数组of结构体：合成 __询问数组$ 辅助函数，逐元素递归建结构体。
                        // 字段值 = 辅助函数(该字段对应的 JSON 子数组句柄)
                        let 函数名 = self.登记询问数组(*子idx)?;
                        let 子数组 =
                            询_mcall(询_id("JSON"), "获取数组", vec![句柄.clone(), 询_str(名)]);
                        crate::parser::ast::AstNode::函数调用表达式(
                            crate::parser::ast::FunctionCallExpression {
                                module_qualifier: None,
                                callee: 函数名,
                                type_arguments: vec![],
                                arguments: vec![子数组],
                                span: Default::default(),
                            },
                        )
                    } else {
                        // 标量数组字段：runtime 一步转成 Qi 原生数组（rc=1 交出）
                        let getter = match 元素 {
                            元素类型::整数 => "字段整数数组",
                            元素类型::浮点数 => "字段浮点数组",
                            元素类型::指针 => "字段字符串数组",
                            _ => {
                                return Err(format!(
                                    "询问：数组字段「{}」元素仅支持 整数/浮点数/字符串/结构体",
                                    名
                                ))
                            }
                        };
                        询_mcall(询_id("JSON"), getter, vec![句柄.clone(), 询_str(名)])
                    }
                }
                _ => {
                    return Err(format!(
                        "询问：字段「{}」类型不支持（v1：标量/无载荷枚举/嵌套结构体/标量数组）",
                        名
                    ))
                }
            };
            字段值.push(StructFieldValue {
                name: 名.clone(),
                value: Box::new(值),
                span: Default::default(),
            });
        }
        Ok(StructLiteralExpression {
            struct_name: 信息.名字.clone(),
            type_arguments: vec![],
            fields: 字段值,
            spread_base: None,
            span: Default::default(),
        })
    }

    /// 结构体是否（递归）含数组字段。含则不宜用 json_schema strict：实测部分 provider
    /// （qwen3.7-plus）在 strict 下对**中文字符串数组**输出乱码空串，而 json_object 模式
    /// 靠文字 hint 反而正常。→ 含数组时退回 json_object。
    pub(super) fn 询问含数组(&self, idx: u32, 深: u32) -> bool {
        if 深 > 5 {
            return false;
        }
        let 信息 = match self.符号.结构体.get(idx as usize) {
            Some(s) => s.clone(),
            None => return false,
        };
        for ty in 信息.字段类型.iter() {
            match ty {
                Qi类型::数组(_) => return true,
                // 带载荷枚举：oneOf/判别在 strict 下 provider 支持不一，退 json_object+hint。
                // 选项<T> 可选字段也走这条：OpenAI 系 strict 要求 required 列全字段、
                // 可选性只能用 type:[X,"null"] 表达，而缺键语义靠 json_object+hint
                // （「不知道就省略这个键」）实测最稳，故统一退 json_object。
                Qi类型::枚举(eidx) | Qi类型::装箱枚举(eidx) => {
                    if self
                        .符号
                        .枚举
                        .get(*eidx as usize)
                        .map(|e| e.装箱)
                        .unwrap_or(false)
                    {
                        return true;
                    }
                }
                Qi类型::结构体(子) => {
                    if self.询问含数组(*子, 深 + 1) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// 结构化输出的 response_format 配置值：含数组 → "json_object"（hint 兜底，兼容性好）；
    /// 否则 → 完整 json_schema strict 对象（服务端语法级保证）。
    pub(super) fn 询问响应格式(&self, idx: u32) -> Result<String, String> {
        if self.询问含数组(idx, 0) {
            Ok("json_object".to_string())
        } else {
            Ok(format!(
                "{{\"type\":\"json_schema\",\"json_schema\":{{\"name\":\"resp\",\"strict\":true,\"schema\":{}}}}}",
                self.询问schema(idx, 0)?
            ))
        }
    }

    /// 递归生成结构体的 **JSON Schema**（strict 模式用）：标量映射 string/integer/number/boolean，
    /// 无载荷枚举 → {"type":"string","enum":[...变体名]}，嵌套结构体递归；
    /// 每层都 required 全字段 + additionalProperties:false（OpenAI strict 要求）。
    pub(super) fn 询问schema(&self, idx: u32, 深: u32) -> Result<String, String> {
        if 深 > 5 {
            return Err("询问：结构体嵌套超过 5 层（疑似自引用）".to_string());
        }
        let 信息 = self
            .符号
            .结构体
            .get(idx as usize)
            .ok_or_else(|| "询问：结构体未登记".to_string())?
            .clone();
        let mut props: Vec<String> = Vec::new();
        let mut req: Vec<String> = Vec::new();
        for (i, (名, ty)) in 信息.字段名.iter().zip(信息.字段类型.iter()).enumerate() {
            let mut 子 = match ty {
                Qi类型::整数 => "{\"type\":\"integer\"}".to_string(),
                Qi类型::浮点数 => "{\"type\":\"number\"}".to_string(),
                Qi类型::字符串 => "{\"type\":\"string\"}".to_string(),
                Qi类型::布尔 => "{\"type\":\"boolean\"}".to_string(),
                Qi类型::枚举(eidx) => {
                    let ei = self
                        .符号
                        .枚举
                        .get(*eidx as usize)
                        .ok_or_else(|| format!("询问：字段「{}」枚举未登记", 名))?;
                    let 候选: Vec<String> =
                        ei.变体.iter().map(|v| format!("\"{}\"", v.名字)).collect();
                    format!("{{\"type\":\"string\",\"enum\":[{}]}}", 候选.join(","))
                }
                Qi类型::结构体(子idx) => self.询问schema(*子idx, 深 + 1)?,
                Qi类型::数组(元素) => {
                    use super::类型::元素类型;
                    let item = match 元素 {
                        元素类型::整数 => "{\"type\":\"integer\"}".to_string(),
                        元素类型::浮点数 => "{\"type\":\"number\"}".to_string(),
                        元素类型::布尔 => "{\"type\":\"boolean\"}".to_string(),
                        元素类型::指针 => "{\"type\":\"string\"}".to_string(),
                        元素类型::结构体(子idx) => self.询问schema(*子idx, 深 + 1)?,
                        _ => {
                            return Err(format!(
                                "询问：数组字段「{}」元素仅支持 整数/浮点数/布尔/字符串/结构体",
                                名
                            ))
                        }
                    };
                    format!("{{\"type\":\"array\",\"items\":{}}}", item)
                }
                _ => return Err(format!("询问：字段「{}」类型不支持 schema 生成", 名)),
            };
            if let Some(Some(desc)) = 信息.字段描述.get(i) {
                let esc = serde_json::to_string(desc).unwrap_or_else(|_| format!("\"{}\"", desc));
                if 子.ends_with('}') {
                    子.pop();
                    子.push_str(&format!(",\"description\":{}}}", esc));
                }
            }
            props.push(format!("\"{}\":{}", 名, 子));
            let 是可选 = 信息.字段可选.get(i).copied().unwrap_or(false);
            if !是可选 {
                req.push(format!("\"{}\"", 名));
            }
        }
        Ok(format!(
            "{{\"type\":\"object\",\"properties\":{{{}}},\"required\":[{}],\"additionalProperties\":false}}",
            props.join(","),
            req.join(",")
        ))
    }

    /// 递归生成给模型看的字段结构说明（嵌套结构体展开成「(含：…)」，枚举列出候选）。
    pub(super) fn 询问字段说明(&self, idx: u32, 深: u32) -> Result<String, String> {
        if 深 > 5 {
            return Ok(String::new()); // 防病态递归/自引用类型
        }
        let 信息 = self
            .符号
            .结构体
            .get(idx as usize)
            .ok_or_else(|| "询问：结构体未登记".to_string())?
            .clone();
        let mut 部件: Vec<String> = Vec::new();
        for (i, (名, ty)) in 信息.字段名.iter().zip(信息.字段类型.iter()).enumerate() {
            let mut 描述 = match ty {
                // 选项<T> 可选字段：明示「可省略」——不知道就整个键不输出（也别写 null）
                Qi类型::枚举(eidx) | Qi类型::装箱枚举(eidx) if self.选项内类型(*eidx).is_some() =>
                {
                    let 内名 = match self.选项内类型(*eidx).unwrap() {
                        Qi类型::字符串 => "字符串",
                        Qi类型::整数 => "整数",
                        Qi类型::浮点数 => "数字",
                        Qi类型::布尔 => "布尔(true/false)",
                        _ => "值",
                    };
                    format!(
                        "\"{}\"(可选，值为{}；不知道或不适用就**完全省略这个键**，不要输出 null，不要编造)",
                        名, 内名
                    )
                }
                Qi类型::枚举(eidx) | Qi类型::装箱枚举(eidx) => {
                    let ei = self.符号.枚举.get(*eidx as usize);
                    match ei {
                        // 带载荷枚举：字段是对象 {变体, 参数1, ...}。候选名保持**裸名**
                        // （实测把「(需 参数1)」等装饰混进候选列表，模型会原样抄进
                        // "变体" 值），带参变体的参数键单独说明。
                        Some(e) if e.装箱 => {
                            let 名字表: Vec<String> =
                                e.变体.iter().map(|v| v.名字.clone()).collect();
                            let 带参说明: Vec<String> = e
                                .变体
                                .iter()
                                .filter(|v| !v.载荷.is_empty())
                                .map(|v| {
                                    let 参: Vec<String> = (1..=v.载荷.len())
                                        .map(|i| format!("\"参数{}\"", i))
                                        .collect();
                                    format!("选 {} 时另加 {}", v.名字, 参.join("、"))
                                })
                                .collect();
                            format!(
                                "\"{}\"(对象，其 \"变体\" 字段只能原样填以下之一（只写名字本身，不加括号或其它字）: {}；{})",
                                名,
                                名字表.join("/"),
                                带参说明.join("；")
                            )
                        }
                        Some(e) => {
                            let 候选 = e
                                .变体
                                .iter()
                                .map(|v| v.名字.clone())
                                .collect::<Vec<_>>()
                                .join("/");
                            format!("\"{}\"(必须是: {})", 名, 候选)
                        }
                        None => format!("\"{}\"", 名),
                    }
                }
                Qi类型::结构体(子idx) => {
                    format!(
                        "\"{}\"(对象，含 {})",
                        名,
                        self.询问字段说明(*子idx, 深 + 1)?
                    )
                }
                // 数组of结构体：说明每项的对象结构（递归展开）
                Qi类型::数组(super::类型::元素类型::结构体(子idx)) => {
                    format!(
                        "\"{}\"(数组，每项是对象，含 {})",
                        名,
                        self.询问字段说明(*子idx, 深 + 1)?
                    )
                }
                _ => format!("\"{}\"", 名),
            };
            if let Some(Some(desc)) = 信息.字段描述.get(i) {
                描述.push_str(&format!("（{}）", desc));
            }
            if 信息.字段可选.get(i).copied().unwrap_or(false) && !描述.contains("可选") {
                描述.push_str("（可选）");
            }
            部件.push(描述);
        }
        Ok(部件.join("、"))
    }

    /// `询问<结构体>(会话, 提示)` 脱糖 —— 类型定向结构化输出。
    /// 编译期从结构体字段生成结构说明提示 + 开 provider JSON 模式(response_format)，
    /// 调 `大模型.对话`，`JSON.解码` 后**递归**反序列化回强类型结构体（支持嵌套结构体、
    /// 无载荷枚举字段）。全部复用现成 codegen（stdlib 方法调用 + 结构体字面量）。
    /// v1：T 必须是结构体；字段支持 标量/无载荷枚举/嵌套结构体；数组字段暂不支持。
    /// 询问 / 尝试询问 共用：构造「首问 → 解码失败则带反馈追问（≤2 次）」的前缀语句
    /// （Instructor / instructor-py 式的校验反馈重试）。产出：
    ///   设 response_format → 首问 → 解码 → `当(解码失败 且 已重试<2)` 追问 → 复原 format。
    /// 追问提示把上次原始回复截断（文本.子串 0..200，字节安全）拼进反馈，诱导模型只出 JSON。
    /// 局部：`__提示`(mut) / `__r`(mut 最近回复) / `__j`(mut 解码句柄，≤0 视为失败) / `__次`(mut 已重试)。
    /// 尾部（成功建结构体 / 失败返回）由各调用方追加。裸赋值一律包 表达式语句（否则被静默跳过）。
    fn 询问重试前缀(strict: &str, hint: &str) -> Vec<AstNode> {
        use crate::parser::ast::{
            AssignmentExpression, BasicType, BinaryExpression, ExpressionStatement,
            LiteralExpression, TypeNode, VariableDeclaration, WhileStatement,
        };
        let 语句 = |e: AstNode| {
            AstNode::表达式语句(ExpressionStatement {
                expression: Box::new(e),
                span: Default::default(),
            })
        };
        let 加 = |a: AstNode, b: AstNode| {
            AstNode::二元操作表达式(BinaryExpression {
                left: Box::new(a),
                operator: BinaryOperator::加,
                right: Box::new(b),
                span: Default::default(),
            })
        };
        let 整数字面 = |n: i64| {
            AstNode::字面量表达式(LiteralExpression {
                value: LiteralValue::整数(n),
                span: Default::default(),
            })
        };
        let 比较 = |a: AstNode, op: BinaryOperator, b: AstNode| {
            AstNode::二元操作表达式(BinaryExpression {
                left: Box::new(a),
                operator: op,
                right: Box::new(b),
                span: Default::default(),
            })
        };
        let 变声明 = |名: &str, t: BasicType, 初: AstNode| {
            AstNode::变量声明(VariableDeclaration {
                name: 名.to_string(),
                type_annotation: Some(TypeNode::基础类型(t)),
                initializer: Some(Box::new(初)),
                is_mutable: true,
                span: Default::default(),
            })
        };
        let 赋 = |名: &str, v: AstNode| {
            语句(AstNode::赋值表达式(AssignmentExpression {
                target: Box::new(询_id(名)),
                value: Box::new(v),
                span: Default::default(),
            }))
        };
        let 对话 = || {
            询_mcall(
                询_id("大模型"),
                "对话",
                vec![询_id("会话"), 询_id("__提示")],
            )
        };
        let 解码 = || 询_mcall(询_id("JSON"), "解码", vec![询_id("__r")]);
        let 设格式 = |v: &str| {
            语句(询_mcall(
                询_id("大模型"),
                "设置配置",
                vec![询_id("会话"), 询_str("response_format"), 询_str(v)],
            ))
        };

        // 首问提示 = 提示 + hint
        let 首问提示 = 加(询_id("提示"), 询_str(hint));
        // 追问提示 = 提示 + hint + 反馈前缀 + 文本.子串(__r,0,200) + 反馈后缀
        let 追问提示 = 加(
            加(
                加(
                    加(询_id("提示"), 询_str(hint)),
                    询_str("\n\n注意：你上次的输出无法解析为 JSON（片段："),
                ),
                询_mcall(
                    询_id("文本"),
                    "子串",
                    vec![询_id("__r"), 整数字面(0), 整数字面(200)],
                ),
            ),
            询_str("）。请严格只输出一个合法 JSON 对象。"),
        );

        let 循环 = AstNode::当语句(WhileStatement {
            condition: Box::new(比较(
                比较(询_id("__j"), BinaryOperator::小于, 整数字面(1)),
                BinaryOperator::与,
                比较(询_id("__次"), BinaryOperator::小于, 整数字面(2)),
            )),
            body: vec![
                赋("__提示", 追问提示),
                赋("__r", 对话()),
                赋("__j", 解码()),
                赋("__次", 加(询_id("__次"), 整数字面(1))),
            ],
            span: Default::default(),
        });

        vec![
            设格式(strict),
            变声明("__提示", BasicType::字符串, 首问提示),
            变声明("__r", BasicType::字符串, 对话()),
            变声明("__j", BasicType::整数, 解码()),
            变声明("__次", BasicType::整数, 整数字面(0)),
            循环,
            设格式(""),
        ]
    }

    /// `询问::<T>(会话, 提示)` —— 合成包装函数 `__询问$T(会话:整数,提示:字符串): T`，
    /// 体走 询问重试前缀（校验反馈重试 ≤2 次），末尾 `返回 T{…递归反序列化…}`。
    /// 与 尝试询问 对称（都走 待合成询问 队列延迟生成体），调用点改写成普通函数调用。
    /// 最终仍失败 → 用 ≤0 句柄建空结构体（getter 取默认值），保持既有兜底行为。
    pub(super) fn 登记询问(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<crate::parser::ast::FunctionCallExpression, String> {
        use crate::parser::ast::{
            BasicType, FunctionCallExpression, FunctionDeclaration, Parameter, ReturnStatement,
            TypeNode, Visibility,
        };
        if call.arguments.len() != 2 {
            return Err("询问<T>(会话, 提示) 需要正好 2 个实参（会话句柄, 提示）".to_string());
        }
        let idx = match self.符号.解析类型(&call.type_arguments[0]) {
            Qi类型::结构体(i) => i,
            _ => return Err("询问<T> 的 T 必须是结构体类型".to_string()),
        };
        let t名 = self
            .符号
            .结构体
            .get(idx as usize)
            .map(|s| s.名字.clone())
            .ok_or_else(|| "询问：结构体未登记".to_string())?;
        let 函数名 = format!("__询问${}", t名);
        let 改写 = FunctionCallExpression {
            module_qualifier: None,
            callee: 函数名.clone(),
            type_arguments: vec![],
            arguments: call.arguments.clone(),
            span: call.span.clone(),
        };
        if self.已合成询问.contains(&函数名) {
            return Ok(改写);
        }

        // 结构化输出格式 + 递归结构说明 hint（含嵌套结构体展开 + 枚举候选）
        let strict = self.询问响应格式(idx)?;
        let hint = format!(
            "\n\n严格要求：只输出一个 JSON 对象，含字段：{}。不要任何解释、不要代码块标记。",
            self.询问字段说明(idx, 0)?
        );
        let mut body = Self::询问重试前缀(&strict, &hint);
        // 返回 T{…递归反序列化（嵌套结构体自动递归）…}
        body.push(AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(AstNode::结构体实例化表达式(
                self.询问建结构体(idx, 询_id("__j"))?,
            ))),
            span: Default::default(),
        }));
        let 参 = |n: &str, t: BasicType| Parameter {
            name: n.to_string(),
            type_annotation: Some(TypeNode::基础类型(t)),
            default_value: None,
            is_variadic: false,
            annotations: vec![],
            span: Default::default(),
        };
        let f = FunctionDeclaration {
            name: 函数名.clone(),
            type_params: vec![],
            parameters: vec![参("会话", BasicType::整数), 参("提示", BasicType::字符串)],
            return_type: Some(TypeNode::自定义类型(t名)),
            body,
            visibility: Visibility::私有,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        self.声明函数原型(&f)?;
        self.待合成询问.push((f, self.当前包.clone()));
        self.已合成询问.insert(函数名);
        Ok(改写)
    }

    /// `解码为::<T>(JSON对象句柄)` → T —— 通用的「JSON 对象 → 结构体」。
    ///
    /// 复用 询问建结构体：整数/浮点/字符串/布尔/嵌套结构体/枚举/选项<T> 都按字段名
    /// 递归取。合成 `__解码为$T(句柄: 整数) : T`，调用点改写成普通调用。
    pub(super) fn 登记解码为(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<crate::parser::ast::FunctionCallExpression, String> {
        use crate::parser::ast::{
            BasicType, FunctionCallExpression, FunctionDeclaration, Parameter, ReturnStatement,
            TypeNode, Visibility,
        };
        if call.arguments.len() != 1 {
            return Err("解码为<T>(JSON对象句柄) 需要正好 1 个实参".to_string());
        }
        let idx = match self.符号.解析类型(&call.type_arguments[0]) {
            Qi类型::结构体(i) => i,
            _ => return Err("解码为<T> 的 T 必须是结构体类型".to_string()),
        };
        let t名 = self
            .符号
            .结构体
            .get(idx as usize)
            .map(|s| s.名字.clone())
            .ok_or_else(|| "解码为：结构体未登记".to_string())?;
        let 函数名 = format!("__解码为${}", t名);
        let 改写 = FunctionCallExpression {
            module_qualifier: None,
            callee: 函数名.clone(),
            type_arguments: vec![],
            arguments: call.arguments.clone(),
            span: call.span.clone(),
        };
        if self.已合成询问.contains(&函数名) {
            return Ok(改写);
        }
        let body = vec![AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(AstNode::结构体实例化表达式(
                self.询问建结构体(idx, 询_id("__j"))?,
            ))),
            span: Default::default(),
        })];
        let f = FunctionDeclaration {
            name: 函数名.clone(),
            type_params: vec![],
            parameters: vec![Parameter {
                name: "__j".to_string(),
                type_annotation: Some(TypeNode::基础类型(BasicType::整数)),
                default_value: None,
                is_variadic: false,
                annotations: vec![],
                span: Default::default(),
            }],
            return_type: Some(TypeNode::自定义类型(t名)),
            body,
            visibility: Visibility::私有,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        self.声明函数原型(&f)?;
        self.待合成询问.push((f, self.当前包.clone()));
        self.已合成询问.insert(函数名);
        Ok(改写)
    }

    /// `异步询问::<T>(会话, 提示)` → `未来<T>` —— 语言级并行结构化输出（延迟解码 future）。
    ///
    /// 实现路径（真并行，不是 eager）：调用点内联
    ///   设 response_format → `大模型.异步对话`（qi_llm_chat_async **同步克隆会话**后
    ///   spawn HTTP 线程，立即返回在飞 future）→ 复原 response_format，
    /// 把该 未来<字符串> **重新定型为 未来<结构体 T>** 交出。JSON→T 的解码推迟到
    /// `等待`：await 拿到 payload 后按 RC header magic 区分（qi_rc_is_string）——
    /// 字符串（本糖产物）→ 调 `__异步询问收$T` 解码建 T；结构体指针（普通 eager
    /// future）→ 原样返回。见 异步.rs 生成等待。
    ///
    /// 取舍（如实记录）：
    /// - N 个 异步询问 = N 条并发 HTTP 线程，await 时才收割 —— 真并行；
    /// - v1 无「校验反馈重试」（同步 询问 有）：重试需在 await 后串行追问，
    ///   会把并行收割点变成阻塞重问；解码失败按 询问 兜底语义给空结构体；
    /// - API 失败的 future 被 等待 时沿既有语义抛 Qi 异常（尝试 可捕获），
    ///   与 大模型.异步对话 行为一致。
    pub(super) fn 生成异步询问(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<(BasicValueEnum<'ctx>, Qi类型), String> {
        use crate::parser::ast::BinaryExpression;
        if call.arguments.len() != 2 {
            return Err("异步询问<T>(会话, 提示) 需要正好 2 个实参（会话句柄, 提示）".to_string());
        }
        let idx = match self.符号.解析类型(&call.type_arguments[0]) {
            Qi类型::结构体(i) => i,
            _ => return Err("异步询问<T> 的 T 必须是结构体类型".to_string()),
        };
        let strict = self.询问响应格式(idx)?;
        let hint = format!(
            "\n\n严格要求：只输出一个 JSON 对象，含字段：{}。不要任何解释、不要代码块标记。",
            self.询问字段说明(idx, 0)?
        );

        // 会话落 i64 临时（多处引用不重复求值）
        let n = self.询问计数;
        self.询问计数 += 1;
        let 会话名 = format!("__aw_s{}", n);
        let (sess_v, _) = self
            .生成表达式(&call.arguments[0])?
            .ok_or_else(|| "异步询问：会话参数无值".to_string())?;
        let s_ptr = self
            .builder
            .build_alloca(self.ctx.i64_type(), &会话名)
            .map_err(|e| e.to_string())?;
        self.builder
            .build_store(s_ptr, sess_v)
            .map_err(|e| e.to_string())?;
        self.变量表.insert(会话名.clone(), (s_ptr, Qi类型::整数));

        // 开结构化输出 → 异步对话（同步克隆会话配置后 spawn，立即返回）→ 复原
        let 开 = 询_mcall(
            询_id("大模型"),
            "设置配置",
            vec![询_id(&会话名), 询_str("response_format"), 询_str(&strict)],
        );
        self.生成表达式(&开)?;
        let 提示加提示 = AstNode::二元操作表达式(BinaryExpression {
            left: Box::new(call.arguments[1].clone()),
            operator: BinaryOperator::加,
            right: Box::new(询_str(&hint)),
            span: Default::default(),
        });
        let 发 = 询_mcall(
            询_id("大模型"),
            "异步对话",
            vec![询_id(&会话名), 提示加提示],
        );
        let (fut_v, _) = self
            .生成表达式(&发)?
            .ok_or_else(|| "异步询问：异步对话无值".to_string())?;
        let 关 = 询_mcall(
            询_id("大模型"),
            "设置配置",
            vec![询_id(&会话名), 询_str("response_format"), 询_str("")],
        );
        self.生成表达式(&关)?;

        // 预登记解码接收器（幂等）—— 等待 处也会登记；这里先登记保证 T 的
        // 嵌套辅助（枚举/数组/选项）在 ask 编译单元内就绪。
        self.登记异步询问收(idx)?;

        Ok((fut_v, Qi类型::未来(super::类型::元素类型::结构体(idx))))
    }

    /// 异步询问 的延迟解码接收器：合成 `__异步询问收$T(__r: 字符串) : T`
    ///   变量 __j = JSON.解码(__r); 返回 T{…递归反序列化…};
    /// `等待 未来<T>` 的 IR 在 payload 是字符串时调它。幂等，入 待合成询问 队列。
    pub(super) fn 登记异步询问收(&mut self, idx: u32) -> Result<String, String> {
        use crate::parser::ast::{
            BasicType, FunctionDeclaration, Parameter, ReturnStatement, TypeNode,
            VariableDeclaration, Visibility,
        };
        let t名 = self
            .符号
            .结构体
            .get(idx as usize)
            .map(|s| s.名字.clone())
            .ok_or_else(|| "异步询问：结构体未登记".to_string())?;
        let 函数名 = format!("__异步询问收${}", t名);
        if self.已合成询问.contains(&函数名) {
            return Ok(函数名);
        }
        let 解码 = AstNode::变量声明(VariableDeclaration {
            name: "__j".to_string(),
            type_annotation: Some(TypeNode::基础类型(BasicType::整数)),
            initializer: Some(Box::new(询_mcall(
                询_id("JSON"),
                "解码",
                vec![询_id("__r")],
            ))),
            is_mutable: false,
            span: Default::default(),
        });
        let 返回 = AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(AstNode::结构体实例化表达式(
                self.询问建结构体(idx, 询_id("__j"))?,
            ))),
            span: Default::default(),
        });
        let f = FunctionDeclaration {
            name: 函数名.clone(),
            type_params: vec![],
            parameters: vec![Parameter {
                name: "__r".to_string(),
                type_annotation: Some(TypeNode::基础类型(BasicType::字符串)),
                default_value: None,
                is_variadic: false,
                annotations: vec![],
                span: Default::default(),
            }],
            return_type: Some(TypeNode::自定义类型(t名)),
            body: vec![解码, 返回],
            visibility: Visibility::私有,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        self.声明函数原型(&f)?;
        self.待合成询问.push((f, self.当前包.clone()));
        self.已合成询问.insert(函数名.clone());
        Ok(函数名)
    }

    /// 判定枚举实例是否为内建 选项<T>（实例名 `选项$…`、无包、有/无 双变体），
    /// 是则返回内类型 T。用户枚举不可能撞名（标识符里不含 `$`）。
    pub(super) fn 选项内类型(&self, eidx: u32) -> Option<Qi类型> {
        let ei = self.符号.枚举.get(eidx as usize)?;
        if ei.包.is_none()
            && ei.名字.starts_with("选项$")
            && ei.变体.len() == 2
            && ei.变体[0].名字 == "有"
            && ei.变体[1].名字 == "无"
        {
            ei.变体[0].载荷.first().copied()
        } else {
            None
        }
    }

    /// 选项<T> 可选字段反序列化：合成
    /// `__询问选项$<内类型>(__句柄:整数, __键:字符串): 选项<内T>`
    ///   如果 JSON.是否包含键(__句柄, __键) == 0 { 返回 无; }   // 缺键或值为 null
    ///   返回 有(<按内类型 getter>);
    /// 键名作参数 ⇒ 同内类型全局复用同一个辅助函数。v1 内类型仅标量
    /// （字符串/整数/浮点数/布尔）；选项<结构体>/选项<数组>/选项<枚举> 留 v2。
    /// 函数体入 待合成询问 队列延迟生成（与 登记询问枚举 同款）。
    pub(super) fn 登记询问选项(&mut self, 内: Qi类型) -> Result<String, String> {
        use crate::parser::ast::{
            AstNode, BasicType, BinaryExpression, FunctionDeclaration, IfStatement,
            LiteralExpression, OptionType, Parameter, ReturnStatement, TypeNode, Visibility,
        };
        let (标, 内节点, getter) = match 内 {
            Qi类型::字符串 => ("字符串", BasicType::字符串, "获取字符串"),
            Qi类型::整数 => ("整数", BasicType::整数, "获取整数"),
            Qi类型::浮点数 => ("浮点数", BasicType::浮点数, "获取浮点数"),
            Qi类型::布尔 => ("布尔", BasicType::布尔, "获取布尔"),
            _ => return Err(
                "选项字段 v1 仅支持 选项<字符串/整数/浮点数/布尔>（选项<结构体>/选项<数组> 留 v2）"
                    .to_string(),
            ),
        };
        let 函数名 = format!("__询问选项${}", 标);
        if self.已合成询问.contains(&函数名) {
            return Ok(函数名);
        }
        let 整数字面 = |n: i64| {
            AstNode::字面量表达式(LiteralExpression {
                value: LiteralValue::整数(n),
                span: Default::default(),
            })
        };
        // 如果 (JSON.是否包含键(__句柄, __键) == 0) { 返回 无; }
        let 缺键分支 = AstNode::如果语句(IfStatement {
            condition: Box::new(AstNode::二元操作表达式(BinaryExpression {
                left: Box::new(询_mcall(
                    询_id("JSON"),
                    "是否包含键",
                    vec![询_id("__句柄"), 询_id("__键")],
                )),
                operator: BinaryOperator::等于,
                right: Box::new(整数字面(0)),
                span: Default::default(),
            })),
            then_branch: vec![AstNode::返回语句(ReturnStatement {
                value: Some(Box::new(询_id("无"))),
                span: Default::default(),
            })],
            else_branch: None,
            span: Default::default(),
        });
        // 取值：布尔 getter 返回 整数(0/1)，比较成真布尔再进 有()
        let 取值 = {
            let g = 询_mcall(询_id("JSON"), getter, vec![询_id("__句柄"), 询_id("__键")]);
            if matches!(内, Qi类型::布尔) {
                AstNode::二元操作表达式(BinaryExpression {
                    left: Box::new(g),
                    operator: BinaryOperator::等于,
                    right: Box::new(整数字面(1)),
                    span: Default::default(),
                })
            } else {
                g
            }
        };
        // 返回 有(取值); —— 有/无 是内置裸名构造子，由返回类型 选项<内T> 定型（规则①）
        let 有返回 = AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(AstNode::函数调用表达式(
                crate::parser::ast::FunctionCallExpression {
                    module_qualifier: None,
                    callee: "有".to_string(),
                    type_arguments: vec![],
                    arguments: vec![取值],
                    span: Default::default(),
                },
            ))),
            span: Default::default(),
        });
        let 参 = |名: &str, t: BasicType| Parameter {
            name: 名.to_string(),
            type_annotation: Some(TypeNode::基础类型(t)),
            default_value: None,
            is_variadic: false,
            annotations: vec![],
            span: Default::default(),
        };
        let f = FunctionDeclaration {
            name: 函数名.clone(),
            type_params: vec![],
            parameters: vec![参("__句柄", BasicType::整数), 参("__键", BasicType::字符串)],
            return_type: Some(TypeNode::选项类型(OptionType {
                inner_type: Box::new(TypeNode::基础类型(内节点)),
            })),
            body: vec![缺键分支, 有返回],
            visibility: Visibility::私有,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        self.声明函数原型(&f)?;
        self.待合成询问.push((f, self.当前包.clone()));
        self.已合成询问.insert(函数名.clone());
        Ok(函数名)
    }

    /// `尝试询问::<T>(会话, 提示)` 登记：合成 `__尝试询问$T名(会话,提示): 结果<T,字符串>`
    /// 包装函数（声明原型 + 入待合成队列，体稍后统一生成——成/败 靠函数返回类型标注
    /// 统一为 结果<T,字符串>），返回改写后的普通调用 AST。幂等（同 T 只合成一次）。
    /// 带载荷枚举字段反序列化：合成 `__询问枚举$枚举名(子对象): 枚举` 辅助函数——
    /// 按判别键 "变体"→tag 走 if 链，构造对应变体（带载荷调 变体名(载荷getter)，
    /// 无载荷用 枚举名.变体）。位置载荷在 JSON 里用键「参数1/参数2/…」。
    /// 兜底走第一个无载荷变体（要求枚举至少有一个无载荷变体）。函数体入
    /// 待合成询问 队列，与 尝试询问 同款延迟合成。返回辅助函数名。
    pub(super) fn 登记询问枚举(&mut self, eidx: u32) -> Result<String, String> {
        use super::类型::元素类型;
        use crate::parser::ast::{
            AstNode, BasicType, BinaryExpression, FunctionDeclaration, IfStatement,
            LiteralExpression, Parameter, ReturnStatement, TypeNode, VariableDeclaration,
            Visibility,
        };
        let ei = self
            .符号
            .枚举
            .get(eidx as usize)
            .ok_or_else(|| "询问：枚举未登记".to_string())?
            .clone();
        let 函数名 = format!("__询问枚举${}", ei.名字);
        if self.已合成询问.contains(&函数名) {
            return Ok(函数名);
        }
        // 兜底：第一个无载荷变体
        let 兜底 = ei
            .变体
            .iter()
            .find(|v| v.载荷.is_empty())
            .ok_or_else(|| {
                format!(
                    "询问：带载荷枚举「{}」需至少一个无载荷变体作兜底（如 未知）",
                    ei.名字
                )
            })?
            .名字
            .clone();
        let csv: String = ei
            .变体
            .iter()
            .map(|v| v.名字.clone())
            .collect::<Vec<_>>()
            .join(",");
        // 变体构造 AST：无载荷 → 枚举名.变体（字段访问）；带载荷 → 变体名(载荷getter…)
        let 枚举名 = ei.名字.clone();
        let 建变体 = |v: &super::类型检查::枚举变体信息| -> Result<AstNode, String> {
            if v.载荷.is_empty() {
                Ok(AstNode::字段访问表达式(
                    crate::parser::ast::FieldAccessExpression {
                        object: Box::new(询_id(&枚举名)),
                        field: v.名字.clone(),
                        span: Default::default(),
                    },
                ))
            } else {
                let mut 实参: Vec<AstNode> = Vec::new();
                for (i, ty) in v.载荷.iter().enumerate() {
                    let 键 = format!("参数{}", i + 1);
                    let 值 = match ty {
                        Qi类型::整数 => {
                            询_mcall(询_id("JSON"), "获取整数", vec![询_id("__对象"), 询_str(&键)])
                        }
                        Qi类型::浮点数 => 询_mcall(
                            询_id("JSON"),
                            "获取浮点数",
                            vec![询_id("__对象"), 询_str(&键)],
                        ),
                        Qi类型::字符串 => 询_mcall(
                            询_id("JSON"),
                            "获取字符串",
                            vec![询_id("__对象"), 询_str(&键)],
                        ),
                        Qi类型::布尔 => {
                            询_mcall(询_id("JSON"), "获取布尔", vec![询_id("__对象"), 询_str(&键)])
                        }
                        Qi类型::数组(元素类型::指针) => 询_mcall(
                            询_id("JSON"),
                            "字段字符串数组",
                            vec![询_id("__对象"), 询_str(&键)],
                        ),
                        Qi类型::数组(元素类型::整数) => 询_mcall(
                            询_id("JSON"),
                            "字段整数数组",
                            vec![询_id("__对象"), 询_str(&键)],
                        ),
                        _ => {
                            return Err(format!(
                                "询问：带载荷枚举「{}」变体「{}」的载荷类型暂不支持（v1：标量/字符串数组/整数数组）",
                                枚举名, v.名字
                            ))
                        }
                    };
                    实参.push(值);
                }
                // 自定义带载荷变体构造是 枚举名.变体名(载荷)（裸名仅内置 成/败/有 特例）。
                // 用「方法调用表达式」表达 枚举名.变体名(...)。
                Ok(AstNode::方法调用表达式(
                    crate::parser::ast::MethodCallExpression {
                        object: Box::new(询_id(&枚举名)),
                        method_name: v.名字.clone(),
                        arguments: 实参,
                        span: Default::default(),
                    },
                ))
            }
        };
        // body：变量 __t = 枚举序号(csv, 获取字符串(__对象,"变体")); if 链; 兜底 return
        let mut body: Vec<AstNode> = Vec::new();
        body.push(AstNode::变量声明(VariableDeclaration {
            name: "__t".to_string(),
            type_annotation: Some(TypeNode::基础类型(BasicType::整数)),
            initializer: Some(Box::new(询_mcall(
                询_id("JSON"),
                "枚举序号",
                vec![
                    询_str(&csv),
                    询_mcall(
                        询_id("JSON"),
                        "获取字符串",
                        vec![询_id("__对象"), 询_str("变体")],
                    ),
                ],
            ))),
            is_mutable: false,
            span: Default::default(),
        }));
        for v in ei.变体.iter() {
            body.push(AstNode::如果语句(IfStatement {
                condition: Box::new(AstNode::二元操作表达式(BinaryExpression {
                    left: Box::new(询_id("__t")),
                    operator: BinaryOperator::等于,
                    right: Box::new(AstNode::字面量表达式(LiteralExpression {
                        value: LiteralValue::整数(v.tag),
                        span: Default::default(),
                    })),
                    span: Default::default(),
                })),
                then_branch: vec![AstNode::返回语句(ReturnStatement {
                    value: Some(Box::new(建变体(v)?)),
                    span: Default::default(),
                })],
                else_branch: None,
                span: Default::default(),
            }));
        }
        // 兜底
        let 兜底变体 = ei.变体.iter().find(|v| v.名字 == 兜底).unwrap();
        body.push(AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(建变体(兜底变体)?)),
            span: Default::default(),
        }));

        let f = FunctionDeclaration {
            name: 函数名.clone(),
            type_params: vec![],
            parameters: vec![Parameter {
                name: "__对象".to_string(),
                type_annotation: Some(TypeNode::基础类型(BasicType::整数)),
                default_value: None,
                is_variadic: false,
                annotations: vec![],
                span: Default::default(),
            }],
            return_type: Some(TypeNode::自定义类型(枚举名.clone())),
            body,
            visibility: Visibility::私有,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        self.声明函数原型(&f)?;
        self.待合成询问.push((f, self.当前包.clone()));
        self.已合成询问.insert(函数名.clone());
        Ok(函数名)
    }

    /// 数组of结构体字段反序列化：合成 `__询问数组$<idx>_<结构体名>(JSON数组句柄:整数):
    /// 数组<结构体>` 辅助函数 —— n=JSON.数组长度 → out=JSON.分配对象数组(n)
    /// （槽零初始化 rc=1）→ 当 循环逐元素 JSON.数组获取对象 + 递归 询问建结构体
    /// 构造结构体字面量存槽（rc=1 转移进槽）→ 返回 out（返回约定 +1，转移给
    /// 字段槽；数组释放走类型化 qi.release.arr.s<idx> 级联）。函数体入
    /// 待合成询问 队列延迟合成。幂等；先占坑再建体防自引用无限递归。
    pub(super) fn 登记询问数组(&mut self, idx: u32) -> Result<String, String> {
        let 结构体名 = self
            .符号
            .结构体
            .get(idx as usize)
            .ok_or_else(|| "询问：数组元素结构体未登记".to_string())?
            .名字
            .clone();
        let 函数名 = format!("__询问数组${}_{}", idx, 结构体名);
        if self.已合成询问.contains(&函数名) {
            return Ok(函数名);
        }
        // 先占坑：元素结构体里再嵌 数组<同结构体>（自引用）时直接复用名字，不无限递归
        self.已合成询问.insert(函数名.clone());
        match self.登记询问数组体(idx, &结构体名, &函数名) {
            Ok(()) => Ok(函数名),
            Err(e) => {
                self.已合成询问.remove(&函数名);
                Err(e)
            }
        }
    }

    /// 登记询问数组 的函数体构造（拆出来便于失败时回滚占坑）。
    fn 登记询问数组体(
        &mut self,
        idx: u32,
        结构体名: &str,
        函数名: &str,
    ) -> Result<(), String> {
        use crate::parser::ast::{
            ArrayAccessExpression, ArrayType, AssignmentExpression, AstNode, BasicType,
            BinaryExpression, ExpressionStatement, FunctionDeclaration, LiteralExpression,
            Parameter, ReturnStatement, TypeNode, VariableDeclaration, Visibility, WhileStatement,
        };
        // 赋值当语句用必须包 表达式语句 —— 生成语句 对裸 赋值表达式 走 `_ => Ok(())`
        // 静默跳过（血泪：漏包时 __i 永不自增 → 死循环）
        let 语句 = |e: AstNode| {
            AstNode::表达式语句(ExpressionStatement {
                expression: Box::new(e),
                span: Default::default(),
            })
        };
        let 整数节点 = || TypeNode::基础类型(BasicType::整数);
        let 数组类型节点 = || {
            TypeNode::数组类型(ArrayType {
                element_type: Box::new(TypeNode::自定义类型(结构体名.to_string())),
                size: None,
            })
        };
        let 零 = AstNode::字面量表达式(LiteralExpression {
            value: LiteralValue::整数(0),
            span: Default::default(),
        });
        let 一 = AstNode::字面量表达式(LiteralExpression {
            value: LiteralValue::整数(1),
            span: Default::default(),
        });

        // 元素结构体字面量（句柄 = __元素）——递归支持嵌套结构体/枚举/数组字段
        let 元素字面量 =
            AstNode::结构体实例化表达式(self.询问建结构体(idx, 询_id("__元素"))?);

        let mut body: Vec<AstNode> = Vec::new();
        // 变量 __n: 整数 = JSON.数组长度(__数组)
        body.push(AstNode::变量声明(VariableDeclaration {
            name: "__n".to_string(),
            type_annotation: Some(整数节点()),
            initializer: Some(Box::new(询_mcall(
                询_id("JSON"),
                "数组长度",
                vec![询_id("__数组")],
            ))),
            is_mutable: false,
            span: Default::default(),
        }));
        // 变量 __出: 数组<结构体> = JSON.分配对象数组(__n)
        body.push(AstNode::变量声明(VariableDeclaration {
            name: "__出".to_string(),
            type_annotation: Some(数组类型节点()),
            initializer: Some(Box::new(询_mcall(
                询_id("JSON"),
                "分配对象数组",
                vec![询_id("__n")],
            ))),
            is_mutable: true,
            span: Default::default(),
        }));
        // 变量 __i: 整数 = 0
        body.push(AstNode::变量声明(VariableDeclaration {
            name: "__i".to_string(),
            type_annotation: Some(整数节点()),
            initializer: Some(Box::new(零)),
            is_mutable: true,
            span: Default::default(),
        }));
        // 当 (__i < __n) { 变量 __元素 = JSON.数组获取对象(__数组, __i);
        //                  __出[__i] = 元素字面量; __i = __i + 1; }
        let 循环体: Vec<AstNode> = vec![
            AstNode::变量声明(VariableDeclaration {
                name: "__元素".to_string(),
                type_annotation: Some(整数节点()),
                initializer: Some(Box::new(询_mcall(
                    询_id("JSON"),
                    "数组获取对象",
                    vec![询_id("__数组"), 询_id("__i")],
                ))),
                is_mutable: false,
                span: Default::default(),
            }),
            语句(AstNode::赋值表达式(AssignmentExpression {
                target: Box::new(AstNode::数组访问表达式(ArrayAccessExpression {
                    array: Box::new(询_id("__出")),
                    index: Box::new(询_id("__i")),
                    span: Default::default(),
                })),
                value: Box::new(元素字面量),
                span: Default::default(),
            })),
            语句(AstNode::赋值表达式(AssignmentExpression {
                target: Box::new(询_id("__i")),
                value: Box::new(AstNode::二元操作表达式(BinaryExpression {
                    left: Box::new(询_id("__i")),
                    operator: BinaryOperator::加,
                    right: Box::new(一),
                    span: Default::default(),
                })),
                span: Default::default(),
            })),
        ];
        body.push(AstNode::当语句(WhileStatement {
            condition: Box::new(AstNode::二元操作表达式(BinaryExpression {
                left: Box::new(询_id("__i")),
                operator: BinaryOperator::小于,
                right: Box::new(询_id("__n")),
                span: Default::default(),
            })),
            body: 循环体,
            span: Default::default(),
        }));
        // 返回 __出
        body.push(AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(询_id("__出"))),
            span: Default::default(),
        }));

        let f = FunctionDeclaration {
            name: 函数名.to_string(),
            type_params: vec![],
            parameters: vec![Parameter {
                name: "__数组".to_string(),
                type_annotation: Some(整数节点()),
                default_value: None,
                is_variadic: false,
                annotations: vec![],
                span: Default::default(),
            }],
            return_type: Some(数组类型节点()),
            body,
            visibility: Visibility::私有,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        self.声明函数原型(&f)?;
        self.待合成询问.push((f, self.当前包.clone()));
        Ok(())
    }

    pub(super) fn 登记尝试询问(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<crate::parser::ast::FunctionCallExpression, String> {
        use crate::parser::ast::{
            AstNode, BasicType, BinaryExpression, FunctionCallExpression, FunctionDeclaration,
            IfStatement, Parameter, ResultType, ReturnStatement, TypeNode, Visibility,
        };
        if call.arguments.len() != 2 {
            return Err("尝试询问<T>(会话, 提示) 需要正好 2 个实参".to_string());
        }
        let idx = match self.符号.解析类型(&call.type_arguments[0]) {
            Qi类型::结构体(i) => i,
            _ => return Err("尝试询问<T> 的 T 必须是结构体类型".to_string()),
        };
        let t名 = self
            .符号
            .结构体
            .get(idx as usize)
            .map(|s| s.名字.clone())
            .ok_or_else(|| "尝试询问：结构体未登记".to_string())?;
        let 函数名 = format!("__尝试询问${}", t名);

        // 改写后的调用（无论是否已合成都一样）
        let 改写 = FunctionCallExpression {
            module_qualifier: None,
            callee: 函数名.clone(),
            type_arguments: vec![],
            arguments: call.arguments.clone(),
            span: call.span.clone(),
        };
        if self.已合成询问.contains(&函数名) {
            return Ok(改写);
        }

        // ── 构造包装函数 AST ──
        // 前缀（首问 + 校验反馈重试 ≤2 次）与 询问 完全共用；本函数只追加成/败尾部。
        let strict = self.询问响应格式(idx)?;
        let hint = format!(
            "\n\n严格要求：只输出一个 JSON 对象，含字段：{}。不要任何解释、不要代码块标记。",
            self.询问字段说明(idx, 0)?
        );
        let 参 = |n: &str, t: BasicType| Parameter {
            name: n.to_string(),
            type_annotation: Some(TypeNode::基础类型(t)),
            default_value: None,
            is_variadic: false,
            annotations: vec![],
            span: Default::default(),
        };
        let 前缀 = Self::询问重试前缀(&strict, &hint);
        let 构造子 = |名: &str, 实参: AstNode| {
            AstNode::函数调用表达式(FunctionCallExpression {
                module_qualifier: None,
                callee: 名.to_string(),
                type_arguments: vec![],
                arguments: vec![实参],
                span: Default::default(),
            })
        };
        // 如果 (__j < 1) { 返回 败(__r); }
        let 失败分支 = AstNode::如果语句(IfStatement {
            condition: Box::new(AstNode::二元操作表达式(BinaryExpression {
                left: Box::new(询_id("__j")),
                operator: BinaryOperator::小于,
                right: Box::new(AstNode::字面量表达式(
                    crate::parser::ast::LiteralExpression {
                        value: LiteralValue::整数(1),
                        span: Default::default(),
                    },
                )),
                span: Default::default(),
            })),
            then_branch: vec![AstNode::返回语句(ReturnStatement {
                value: Some(Box::new(构造子("败", 询_id("__r")))),
                span: Default::default(),
            })],
            else_branch: None,
            span: Default::default(),
        });
        // 返回 成(T{…递归反序列化…});
        let 成功返回 = AstNode::返回语句(ReturnStatement {
            value: Some(Box::new(构造子(
                "成",
                AstNode::结构体实例化表达式(self.询问建结构体(idx, 询_id("__j"))?),
            ))),
            span: Default::default(),
        });

        // body = 重试前缀（设格式/首问/解码/重试循环/复原格式）+ 失败分支 + 成功返回
        let mut body = 前缀;
        body.push(失败分支);
        body.push(成功返回);

        let f = FunctionDeclaration {
            name: 函数名.clone(),
            type_params: vec![],
            parameters: vec![参("会话", BasicType::整数), 参("提示", BasicType::字符串)],
            return_type: Some(TypeNode::结果类型(ResultType {
                ok_type: Box::new(TypeNode::自定义类型(t名)),
                err_type: Box::new(TypeNode::基础类型(BasicType::字符串)),
            })),
            body,
            visibility: Visibility::私有,
            is_inline: false,
            is_async: false,
            annotations: vec![],
            span: Default::default(),
        };
        // 声明原型（签名进符号表 + LLVM 原型，供本次调用点解析）；体入队稍后统一生成
        self.声明函数原型(&f)?;
        self.待合成询问.push((f, self.当前包.clone()));
        self.已合成询问.insert(函数名);
        Ok(改写)
    }

    /// `填充模板(模板字面量, 实参...)` —— 编译期类型安全插值。
    /// 模板必须是字符串**字面量**（编译期能看见才能查洞）；`{洞名}` 按出现序对应
    /// 后续实参；洞数≠实参数 → **编译错误**（报出洞清单）。脱糖成 段+实参+段… 拼接。
    pub(super) fn 生成填充模板(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<(BasicValueEnum<'ctx>, Qi类型), String> {
        let 模板 = match &call.arguments[0] {
            AstNode::字面量表达式(l) => match &l.value {
                LiteralValue::字符串(s) => s.clone(),
                _ => return Err("填充模板：第 1 个实参必须是字符串字面量".to_string()),
            },
            _ => {
                return Err(
                    "填充模板：模板必须是字符串**字面量**（编译期查洞需要在编译期看见它）；\
                     运行时模板请用 Harness.提示模板.填充"
                        .to_string(),
                )
            }
        };
        // 拆模板：段/洞交替
        let mut 段: Vec<String> = Vec::new();
        let mut 洞: Vec<String> = Vec::new();
        let mut 当前 = String::new();
        let mut 洞中 = false;
        for c in 模板.chars() {
            match c {
                '{' => {
                    段.push(std::mem::take(&mut 当前));
                    洞中 = true;
                }
                '}' if 洞中 => {
                    洞.push(std::mem::take(&mut 当前));
                    洞中 = false;
                }
                _ => 当前.push(c),
            }
        }
        if 洞中 {
            return Err("填充模板：模板有未闭合的 `{`".to_string());
        }
        段.push(当前);

        let 实参数 = call.arguments.len() - 1;
        if 洞.len() != 实参数 {
            return Err(format!(
                "填充模板：模板有 {} 个洞（{}），但给了 {} 个实参。洞与实参必须一一对应。",
                洞.len(),
                洞.iter()
                    .map(|h| format!("{{{}}}", h))
                    .collect::<Vec<_>>()
                    .join("、"),
                实参数
            ));
        }

        // 段0 实参1 段1 实参2 … 段n —— 与格式字符串同一条路：一次 qi_string_format_parts
        let mut pieces: Vec<super::format_string::InterpPart> = Vec::with_capacity(段.len() * 2);
        for (i, t) in 段.iter().enumerate() {
            pieces.push(super::format_string::InterpPart::Text(t));
            if let Some(a) = call.arguments.get(i + 1) {
                pieces.push(super::format_string::InterpPart::Expr(a.clone()));
            }
        }
        self.gen_interpolation(&pieces)
    }

    /// 生成所有待合成 `尝试询问` 包装函数的函数体（循环到清空；体内的结构体字面量
    /// 不会再产生新的 询问，但保持与闭包/泛型同款的循环调用习惯）。
    pub(super) fn 合成待处理询问(&mut self) -> Result<(), String> {
        while let Some((f, 包)) = self.待合成询问.pop() {
            let 原包 = self.当前包.clone();
            self.设当前包(包);
            let r = self.生成函数体(&f);
            self.设当前包(原包);
            r?;
        }
        Ok(())
    }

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
    pub(super) fn 用户定义了同名函数(&self, name: &str) -> bool {
        self.符号.函数.contains_key(name)
    }

    /// 解析用户函数调用目标：当前包 → destructure 导入来源包 → 全局唯一定义包 → 裸符号。
    /// 多包同名且无法定位 → None（**绝不随机挑包** —— 符号与签名必须来自同一个包，
    /// 否则实参适配/返回类型全错）。调用处据 函数候选包 报歧义错误。
    pub(super) fn 尝试解析用户函数(
        &self,
        name: &str,
        实参数: usize,
    ) -> Option<(
        inkwell::values::FunctionValue<'ctx>,
        Option<super::类型检查::函数签名>,
    )> {
        // 先按实参个数选定重载签名（单一定义 → 直接它；多重载 → 元数精确匹配）。
        // 元数（= 选中签名的形参个数）用于 mangle —— 与声明侧一致，重载各得互异符号。
        let sig = self.符号.解析重载(name, 实参数).cloned();
        let 元数 = sig.as_ref().map(|s| s.参数.len()).unwrap_or(实参数);

        // **本文件的私有函数最优先。**
        //
        // 一个包铺在十几个文件里时，两个文件各写一个 `函数 一参(x)` 是正常的，
        // 它们是各自的局部助手。声明侧给第二个及以后的加了文件前缀（见
        // 声明.rs 的 用文件符号），这里对应地先查本文件那份 —— 查不到再按
        // 老路走包级符号，所以跨文件调用别人的私有函数照旧能用。
        if let (Some(pkg), Some(文件)) = (self.当前包.clone(), self.当前文件.clone()) {
            let 键 = (pkg, 文件, name.to_string(), 实参数);
            if let Some(私签) = self.符号.私有签名.get(&键).cloned() {
                let sym = self.私有符号名(name, 实参数);
                if let Some(f) = self.module.get_function(&sym) {
                    return Some((f, Some(私签)));
                }
            }
        }

        // 当前包符号
        let 当前 = super::包内符号名(self.当前包.as_deref(), name, 元数);
        if let Some(f) = self.module.get_function(&当前) {
            return Some((f, sig));
        }
        // destructure 导入指明的来源包。候选序列 = 导入模块路径的全路径/各段
        // （见 符号表::导入来源候选）—— 模块路径与文件 `包` 声明没有固定关系
        // （包 账户; / 包 Web; / 包 Web.持久会话; 三种写法并存），只有真的注册了
        // 符号的那个候选会命中，试不中不会误命中。
        for src in self.符号.导入来源候选(name) {
            let sym = super::包内符号名(Some(&src), name, 元数);
            if let Some(f) = self.module.get_function(&sym) {
                return Some((f, sig));
            }
        }
        // 全局唯一定义包（多包同名 → 不猜，返回 None 交调用点报歧义）。
        // 先按元数筛：跨包同名但形参个数不同时，实参个数已经能唯一定位。
        if let [唯一] = self.符号.函数候选包按元数(name, 实参数).as_slice() {
            let sym = super::包内符号名(Some(唯一), name, 元数);
            if let Some(f) = self.module.get_function(&sym) {
                return Some((f, sig.or_else(|| self.符号.解析重载(name, 实参数).cloned())));
            }
        }
        if let [唯一] = self.符号.函数候选包(name).as_slice() {
            let sym = super::包内符号名(Some(唯一), name, 元数);
            if let Some(f) = self.module.get_function(&sym) {
                return Some((f, sig));
            }
        }
        // 再回退：无包符号（无包程序 / 单文件）
        let 裸 = super::包内符号名(None, name, 元数);
        if let Some(f) = self.module.get_function(&裸) {
            return Some((f, sig.or_else(|| self.符号.函数.get(name).cloned())));
        }
        None
    }

    /// 用户函数调用 / 内建函数调用 / 打印调用。
    fn 生成函数调用(
        &mut self,
        call: &crate::parser::ast::FunctionCallExpression,
    ) -> Result<Option<(BasicValueEnum<'ctx>, Qi类型)>, String> {
        // 限定包一进来就取走：它只作用于**本次**调用的被调函数解析，绝不能
        // 顺着漏进实参的代码生成（实参里的裸调用要按调用点自己的包解析）。
        let 限定包 = self.限定包.take();

        // 写了模块限定名且那个包确实有这个函数 → 就在**那个包**里解析。
        //
        // 以前 module_qualifier 只是被记下来、解析时完全不看，于是
        // `界面.转义HTML(x)` 和裸的 `转义HTML(x)` 走同一条按名查找；一旦有第二个
        // 包也叫 转义HTML，就报「函数名 转义HTML 歧义：定义于多个包」——
        // 可调用点明明已经写全了限定名，让人无从下手（只能改名绕开）。
        // 重载集是「当前包优先」的，把解析包临时切过去即可。
        if let Some(限定) = call.module_qualifier.clone() {
            if self
                .符号
                .函数按包
                .contains_key(&(限定.clone(), call.callee.clone()))
                && self.符号.当前包.as_deref() != Some(限定.as_str())
            {
                let 无限定 = crate::parser::ast::FunctionCallExpression {
                    module_qualifier: None,
                    ..call.clone()
                };
                self.限定包 = Some(限定);
                return self.生成函数调用(&无限定);
            }
        }

        // QI_CORO 协程内建（如 执行器运行全部()）—— 无模块限定、无类型实参时拦截。
        // QI_CORO 关时 生成协程内建 恒返回 None，逐字节不变。
        // 用户自己定义了同名函数（如 `函数 取消协程(任务)`）就让路 —— 见 用户定义了同名函数。
        if call.module_qualifier.is_none()
            && call.type_arguments.is_empty()
            && !self.用户定义了同名函数(&call.callee)
        {
            if let Some(结果) = self.生成协程内建(&call.callee, &call.arguments)? {
                return Ok(结果);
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
            let t = 推断表达式类型(&call.arguments[0], &self.符号);
            if t.数组元素().is_some() {
                if let Some((av, _)) = self.生成表达式(&call.arguments[0])? {
                    return self.生成数组长度(av.into_pointer_value()).map(Some);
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
        let 显式限定 = call.module_qualifier.is_some() || 限定包.is_some();
        if call.callee == "长度"
            && !显式限定
            && call.arguments.len() == 1
            && call.type_arguments.is_empty()
        {
            let t = 推断表达式类型(&call.arguments[0], &self.符号);
            if t.数组元素().is_some() {
                if let Some((av, _)) = self.生成表达式(&call.arguments[0])? {
                    return self.生成数组长度(av.into_pointer_value()).map(Some);
                }
            }
            if t == Qi类型::字符串 {
                let r = self.发射指定模块函数("字符串", "字符数量", &call.arguments)?;
                return Ok(Some(r.ok_or_else(|| "字符数量 未返回值".to_string())?));
            }
        }

        // 类型定向结构化输出：`询问<结构体>(会话, 提示)` —— 编译期从结构体派生
        // JSON schema、发 response_format、把回复反序列化回强类型结构体。
        if call.callee == "询问" && !call.type_arguments.is_empty() {
            let 改写 = self.登记询问(call)?;
            return self.生成函数调用(&改写);
        }

        // 类型定向 JSON 反序列化：`解码为::<T>(JSON对象句柄)` —— 把一个 JSON 对象
        // 句柄按 T 的字段逐个取出来建 T。与 询问::<T> 共用同一套建结构体逻辑，
        // 只是不经过 LLM。
        //
        // 为什么需要它：qilang 没有动态水合（反射只能读结构不能写字段），SQL 查询
        // 结果只能是 JSON，业务代码里到处是「J.获取整数(行,"id") / J.获取字符串(行,"名")」
        // 一个字段一个字段抠。有了这个原语，查出来的行可以直接变成结构体。
        if call.callee == "解码为" && !call.type_arguments.is_empty() {
            let 改写 = self.登记解码为(call)?;
            return self.生成函数调用(&改写);
        }

        // 编译期类型定向 JSON 序列化：`JSON编码(值) -> 字符串`
        if call.callee == "JSON编码" && call.arguments.len() == 1 {
            let 改写 = self.登记json编码(call)?;
            return self.生成函数调用(&改写);
        }

        // 编译期类型定向 JSON 反序列化：`JSON解码::<T>(文本) -> T`（支持结构体与数组，自动释放句柄）
        if call.callee == "JSON解码" && !call.type_arguments.is_empty() {
            let 改写 = self.登记json解码(call)?;
            return self.生成函数调用(&改写);
        }

        // 可失败版：`尝试询问::<T>(会话, 提示)` 返回 结果<T, 字符串> —— 解析失败走 败(原始回复)，
        // 成功走 成(T)。合成一个带返回类型标注的包装函数（成/败 靠标注统一类型），
        // 体在所有函数后统一生成（同 待合成闭包 机制），调用点改写成普通调用。
        if call.callee == "尝试询问" && !call.type_arguments.is_empty() {
            let 改写 = self.登记尝试询问(call)?;
            return self.生成函数调用(&改写);
        }

        // 并行版：`异步询问::<T>(会话, 提示)` 返回 未来<T> —— 立即发出请求（HTTP 在
        // 独立线程在飞），`等待` 时才解码建 T。多个 异步询问 天然并行。
        if call.callee == "异步询问" && !call.type_arguments.is_empty() {
            return self.生成异步询问(call).map(Some);
        }

        // 工具 schema 自动生成：`工具模式(某函数)` —— 编译期从函数签名（参数名+类型）
        // 生成 OpenAI tool 的 parameters JSON schema 字符串，免手写、免与函数漂移。
        if call.callee == "工具模式" && call.arguments.len() == 1 {
            if let Some(v) = self.生成工具模式(call)? {
                return Ok(Some(v));
            }
        }

        // 工具描述读取：`工具描述(某函数)` → 编译期返回 `@工具("...")` / `@描述("...")` 文案
        if call.callee == "工具描述" && call.arguments.len() == 1 {
            if let Some(v) = self.生成工具描述(call)? {
                return Ok(Some(v));
            }
        }

        // 工具风险等级：`工具风险(某函数)` → 编译期返回 0(只读) / 1(需审批) / 2(禁止)
        if call.callee == "工具风险" && call.arguments.len() == 1 {
            if let Some(v) = self.生成工具风险(call)? {
                return Ok(Some(v));
            }
        }

        // 工具参数自动反序列化：`工具适配(某函数)` —— 生成一个 函数(字符串):字符串 适配器，
        // 把模型给的 JSON args 拆成类型化实参再调该函数。省去每个工具手写解析 + 消除参数错配。
        if call.callee == "工具适配" && call.arguments.len() == 1 {
            if let Some(v) = self.生成工具适配(call)? {
                return Ok(Some(v));
            }
        }

        // 编译期模板：`填充模板("查{城市}天气", 城市值, ...)` —— 模板须为字符串字面量，
        // 编译期拆 {洞}，**洞数与实参数不符直接编译错误**（编译期查洞），与格式字符串同走 qi_string_format_parts。
        if call.callee == "填充模板" && !call.arguments.is_empty() {
            return self.生成填充模板(call).map(Some);
        }

        // HTML 模板洞由前端自动包装。这里按静态类型生成不可伪造的内部标签值，
        // 运行时只负责据标签选择文本转义、子块组合或布尔属性。
        if matches!(
            call.callee.as_str(),
            "__qi_html正文值" | "__qi_html属性值" | "__qi_html条件值" | "__qi_html键值"
        ) {
            return self.生成html模板值(&call.callee, &call.arguments).map(Some);
        }

        // 流在表达式位置：`变量 s = 流式(会话, 提示)` → 流句柄（整数），配合
        // 大模型.读取流/关闭流 手动迭代。`对于 … 在 流式(…)` 的 for-in 快路径在
        // 语句层已拦截（自动关流）；这里覆盖手动模式。脱糖为 大模型.流式对话。
        if call.callee == "流式" && call.arguments.len() == 2 {
            use crate::parser::ast::{IdentifierExpression, MethodCallExpression};
            let 改写 = AstNode::方法调用表达式(MethodCallExpression {
                object: Box::new(AstNode::标识符表达式(IdentifierExpression {
                    name: "大模型".to_string(),
                    span: Default::default(),
                })),
                method_name: "流式对话".to_string(),
                arguments: call.arguments.clone(),
                span: call.span.clone(),
            });
            return self.生成表达式(&改写);
        }

        // 语言级嵌入糖：`嵌入(会话, 文本)` → 大模型.嵌入(会话, 文本) : 数组<浮点数>。
        // 脱糖走 qi_llm_embed（会话端点 base + /embeddings）。若用户自定义了 2 参 嵌入
        // 函数则让路（harness 的 嵌入 是 4 参，不冲突）。
        if call.callee == "嵌入"
            && call.arguments.len() == 2
            && call.type_arguments.is_empty()
            && self.尝试解析用户函数(&call.callee, 2).is_none()
        {
            use crate::parser::ast::{IdentifierExpression, MethodCallExpression};
            let 改写 = AstNode::方法调用表达式(MethodCallExpression {
                object: Box::new(AstNode::标识符表达式(IdentifierExpression {
                    name: "大模型".to_string(),
                    span: Default::default(),
                })),
                method_name: "嵌入".to_string(),
                arguments: call.arguments.clone(),
                span: call.span.clone(),
            });
            return self.生成表达式(&改写);
        }

        // 语言级相似度糖：`相似度(v1, v2)` → 向量.余弦相似度(v1, v2) : 浮点数。
        // 两个 数组<浮点数> → 余弦相似度。用户自定义 2 参 相似度 则让路。
        if call.callee == "相似度"
            && call.arguments.len() == 2
            && call.type_arguments.is_empty()
            && self.尝试解析用户函数(&call.callee, 2).is_none()
        {
            use crate::parser::ast::{IdentifierExpression, MethodCallExpression};
            let 改写 = AstNode::方法调用表达式(MethodCallExpression {
                object: Box::new(AstNode::标识符表达式(IdentifierExpression {
                    name: "向量".to_string(),
                    span: Default::default(),
                })),
                method_name: "余弦相似度".to_string(),
                arguments: call.arguments.clone(),
                span: call.span.clone(),
            });
            return self.生成表达式(&改写);
        }

        // 间接调用：callee 是一个函数值变量（如参数 f: 函数(整数):整数）
        if let Some(v) = self.尝试间接调用(&call.callee, &call.arguments)? {
            return Ok(v);
        }

        // 打印
        if let Some(v) = self.生成打印方法(&call.callee, &call.arguments)? {
            return Ok(v);
        }

        // 内建类型转换
        if let Some(v) = self.生成内建调用(&call.callee, &call.arguments)? {
            return Ok(Some(v));
        }

        // 同步 / 定时器内建（创建等待组 / 互斥锁 / 定时器 等无限定并发原语）。
        // 表里全是 `完成` / `加锁` / `解锁` / `获取时间` 这种极易被用户占用的短名字，
        // 用户定义了同名函数就让路 —— 见 用户定义了同名函数。
        if !self.用户定义了同名函数(&call.callee) {
            if let Some(v) = self.生成同步内建(&call.callee, &call.arguments)? {
                return Ok(v);
            }
        }

        // 外部 C 函数（`外部 "库" { ... }`）：走 C ABI 专用降级（不 mangle、不碰 ARC）。
        if self.符号.外部函数.contains(&call.callee) {
            return self.生成外部调用(call);
        }

        // 用户泛型函数：定型（显式类型实参 / 实参推断）→ 单态实例化 → 以实例名调用
        if let Some(v) = self.生成泛型函数调用(call)? {
            return Ok(v);
        }

        // 用户函数（跨包同名消歧：当前包符号优先，否则回退裸/任意包符号）；
        // 找不到用户函数时，回退无模块限定的标准库函数（如 MD5哈希(x)、创建等待组()）。
        // 只在**解析被调函数**这一步临时切包；实参在下面才生成，那时已经还原，
        // 所以包上下文不会漏进实参里的裸调用。
        let 解析结果 = if let Some(pkg) = 限定包.clone() {
            let 旧包 = self.当前包.clone();
            self.设当前包(Some(pkg));
            let r = self.尝试解析用户函数(&call.callee, call.arguments.len());
            self.设当前包(旧包);
            r
        } else {
            self.尝试解析用户函数(&call.callee, call.arguments.len())
        };
        let (f, sig) = match 解析结果 {
            Some(x) => x,
            None => {
                // 重载存在但没有匹配实参个数的那个 → 清晰报「无匹配重载」
                if let Some(集) = self.符号.重载集(&call.callee) {
                    if 集.len() > 1 {
                        let mut 元数集: Vec<String> =
                            集.iter().map(|s| s.参数.len().to_string()).collect();
                        元数集.sort();
                        return Err(format!(
                            "函数「{}」有重载，但没有接收 {} 个实参的版本（可选形参个数：{}）。",
                            call.callee,
                            call.arguments.len(),
                            元数集.join(" / ")
                        ));
                    }
                }
                // 多包同名的用户函数：先报歧义 —— 绝不静默落到同名 stdlib 函数
                let mut 候选 = self
                    .符号
                    .函数候选包按元数(&call.callee, call.arguments.len());
                if 候选.is_empty() {
                    候选 = self.符号.函数候选包(&call.callee);
                }
                if 候选.len() > 1 {
                    // 建议里写「模块路径」而不是包名：包声明名（如 账户）不一定能当
                    // 导入路径解析（会报「无法找到导入模块」），照包名抄必然踩坑
                    return Err(format!(
                        "函数名 {} 歧义：定义于多个包（{}）。\
                         请把 `导入 <模块路径>;` 改成 `导入 <模块路径>::{{{}}}` 指明来源\
                         （模块路径 = 导入该依赖时写的路径，如 `导入 Web.账户::{{{}}}`；\
                         直接拿包名当路径可能解析不到）",
                        call.callee,
                        候选.join("、"),
                        call.callee,
                        call.callee
                    ));
                }
                if let Some(v) = self.尝试无限定标准库(&call.callee, &call.arguments)? {
                    return Ok(v);
                }
                // 撞上无限定并发原语但实参个数不符（`等待组增加(组)` 少了第二个）。
                // 生成同步内建 已让路（否则就是 arguments[1] 越界 panic），到这儿
                // 谁都不认 —— 别报「未定义的函数」，那是在撒谎。
                if let Some((_, 参数种类, _)) = super::并发::同步内建表(&call.callee) {
                    return Err(format!(
                        "内置并发原语「{}」需要 {} 个实参，实际传了 {} 个。",
                        call.callee,
                        参数种类.len(),
                        call.arguments.len()
                    ));
                }
                return Err(format!("未定义的函数: {}", call.callee));
            }
        };

        // 少传实参时用默认参数值补齐（形参个数由签名决定）；
        // 变参函数：固定形参之外的尾实参打包成数组字面量，与签名末位 数组(T) 对齐，
        // 保证 call 实参个数 == 函数类型形参个数（否则 LLVM 模块校验失败）。
        let 形参数 = sig
            .as_ref()
            .map(|s| s.参数.len())
            .unwrap_or(call.arguments.len());
        let 变参 = self.符号.函数变参.contains(&call.callee);
        let 固定 = if 变参 {
            形参数.saturating_sub(1)
        } else {
            形参数
        };
        let mut 实参: Vec<AstNode> = call.arguments.clone();
        let 尾实参: Vec<AstNode> = if 变参 && 实参.len() > 固定 {
            实参.split_off(固定)
        } else {
            Vec::new()
        };
        if 实参.len() < 固定 {
            if let Some(defs) = self.符号.函数默认值.get(&call.callee).cloned() {
                for i in 实参.len()..固定 {
                    if let Some(Some(d)) = defs.get(i) {
                        实参.push(d.clone());
                    }
                }
            }
        }
        if 变参 {
            实参.push(AstNode::数组字面量表达式(
                crate::parser::ast::ArrayLiteralExpression {
                    elements: 尾实参,
                    span: call.span,
                },
            ));
        }

        let mut args: Vec<BasicMetadataValueEnum> = Vec::new();
        let mut 弧待释放: Vec<(BasicValueEnum, Qi类型)> = Vec::new();
        for (i, a) in 实参.iter().enumerate() {
            // 规则③：实参位以形参声明类型为构造子期望（选项/结果 定型）
            let 形参期望 = sig.as_ref().and_then(|s| s.参数.get(i)).copied();
            let (v, vt) = self
                .生成带期望(a, 形参期望)?
                .ok_or_else(|| "函数实参无值".to_string())?;
            // ARC：实参是借用传递 —— OWNED RC 临时（拼接串/结构体字面量/
            // 变参打包数组）在调用结束后释放（被调方需要保留会自行 retain）。
            // 结构体/数组额外要求形参声明类型也是 RC（否则被调方按整数句柄收，
            // 不套 retain 纪律，可能私藏指针 —— 保守不释放，宁泄漏）。
            let 形参rc = sig
                .as_ref()
                .and_then(|s| s.参数.get(i))
                .map(|pt| super::所有权::是RC类型(*pt))
                .unwrap_or(false);
            let 可释放 = match vt {
                Qi类型::字符串 => self.表达式拥有字符串(a),
                Qi类型::结构体(_)
                | Qi类型::数组(_)
                | Qi类型::字典(_)
                | Qi类型::函数值(_)
                | Qi类型::装箱枚举(_) => 形参rc && self.表达式拥有RC(a, vt),
                _ => false,
            };
            if self.弧开() && v.is_pointer_value() && 可释放 {
                弧待释放.push((v, vt));
            }
            // 按形参声明类型协调（int↔float、ptr↔i64 句柄等），保证与函数原型一致
            let v = match sig.as_ref().and_then(|s| s.参数.get(i)) {
                Some(pt) => self.协调到类型(v, vt, *pt)?,
                None => v,
            };
            args.push(v.into());
        }

        let ret = sig.as_ref().map(|s| s.返回).unwrap_or(Qi类型::整数);
        let cs = self
            .builder
            .build_call(f, &args, "call")
            .map_err(|e| e.to_string())?;
        for (v, vt) in 弧待释放 {
            self.弧release任意(v, vt);
        }
        match cs.try_as_basic_value().basic() {
            Some(v) => {
                // QI_CORO：coroutine ramp 返回裸 handle → 包成 coro future（QiCoro*）。
                if self.是协程函数(f) {
                    let w = self.协程包装spawn(v)?;
                    Ok(Some((w, ret)))
                } else {
                    Ok(Some((v, ret)))
                }
            }
            None => Ok(None),
        }
    }

    fn 生成html模板值(
        &mut self,
        callee: &str,
        arguments: &[AstNode],
    ) -> Result<(BasicValueEnum<'ctx>, Qi类型), String> {
        if arguments.len() != 1 {
            return Err(format!("{} 需要 1 个参数", callee));
        }
        let arg = &arguments[0];
        let t = 推断表达式类型(arg, &self.符号);

        if callee == "__qi_html条件值" && t != Qi类型::布尔 {
            return Err(format!(
                "HTML 条件属性 `如果` 只接受 布尔表达式，实际类型为 {}",
                self.符号.类型显示名(t)
            ));
        }

        if callee == "__qi_html键值" {
            let (value, value_owned) = match t {
                Qi类型::字符串 => self.生成拼接操作数(arg)?,
                Qi类型::整数 => {
                    let converted = AstNode::函数调用表达式(
                        crate::parser::ast::FunctionCallExpression {
                            module_qualifier: None,
                            callee: "整数转字符串".to_string(),
                            type_arguments: vec![],
                            arguments: vec![arg.clone()],
                            span: Default::default(),
                        },
                    );
                    let (value, value_type) = self
                        .生成表达式(&converted)?
                        .ok_or_else(|| "HTML 键转换没有返回值".to_string())?;
                    if value_type != Qi类型::字符串 {
                        return Err("HTML 键转换结果不是字符串".to_string());
                    }
                    (
                        value.into_pointer_value(),
                        self.表达式拥有字符串(&converted),
                    )
                }
                _ => return Err("HTML 键只接受 字符串 或 整数".to_string()),
            };
            let marker = self.emit_immortal_string("__QI_HTML_S__", "html.key")?;
            let joined = self.拼接字符串带释放(marker, false, value, value_owned)?;
            return Ok((joined, Qi类型::字符串));
        }

        if matches!(callee, "__qi_html属性值" | "__qi_html条件值") && t == Qi类型::布尔 {
            let (v, _) = self
                .生成表达式(arg)?
                .ok_or_else(|| "HTML 布尔属性无值".to_string())?;
            let 真 = self.emit_immortal_string("__QI_HTML_B1__", "html.bool.true")?;
            let 假 = self.emit_immortal_string("__QI_HTML_B0__", "html.bool.false")?;
            let selected = self
                .builder
                .build_select(v.into_int_value(), 真, 假, "html.bool")
                .map_err(|e| e.to_string())?
                .into_pointer_value();
            return Ok((selected.into(), Qi类型::字符串));
        }

        let (prefix, value, value_owned) = if callee == "__qi_html正文值" {
            if t == Qi类型::字符串 {
                let (p, owned) = self.生成拼接操作数(arg)?;
                ("__QI_HTML_T__", p, owned)
            } else if let Some(idx) = t.结构体索引() {
                let is_html = self
                    .符号
                    .结构体信息(idx)
                    .map(|s| s.名字 == "HTML块" && s.包.as_deref() == Some("Web.HTML块"))
                    .unwrap_or(false);
                if !is_html {
                    return Err("HTML 正文洞只接受 字符串 或 HTML块".to_string());
                }
                // 走 __qi_html子块值 而不是 渲染块：子块自己带模板出身（计划+槽位）时，
                // 它返回一个「信封」把出身一并带进父模板的槽位，父帧才能只发子块里
                // 变了的那几个槽位。没有出身的块由它退回 __QI_HTML_H__ + 整段 HTML，
                // 所以这里的类型标记由被调方决定，前缀留空。
                let render =
                    AstNode::函数调用表达式(crate::parser::ast::FunctionCallExpression {
                        module_qualifier: None,
                        callee: "__qi_html子块值".to_string(),
                        type_arguments: vec![],
                        arguments: vec![arg.clone()],
                        span: Default::default(),
                    });
                let (v, vt) = self
                    .生成表达式(&render)?
                    .ok_or_else(|| "渲染 HTML块 未返回值".to_string())?;
                if vt != Qi类型::字符串 {
                    return Err("__qi_html子块值 返回类型不是字符串".to_string());
                }
                ("", v.into_pointer_value(), self.表达式拥有字符串(&render))
            } else if let Qi类型::数组(super::类型::元素类型::结构体(idx)) = t {
                let is_html = self
                    .符号
                    .结构体信息(idx)
                    .map(|s| s.名字 == "HTML块" && s.包.as_deref() == Some("Web.HTML块"))
                    .unwrap_or(false);
                if !is_html {
                    return Err("HTML 正文洞只接受 字符串、HTML块 或 数组<HTML块>".to_string());
                }
                let render =
                    AstNode::函数调用表达式(crate::parser::ast::FunctionCallExpression {
                        module_qualifier: None,
                        callee: "__qi_html渲染块组".to_string(),
                        type_arguments: vec![],
                        arguments: vec![arg.clone()],
                        span: Default::default(),
                    });
                let (v, vt) = self
                    .生成表达式(&render)?
                    .ok_or_else(|| "渲染 HTML块数组未返回值".to_string())?;
                if vt != Qi类型::字符串 {
                    return Err("HTML块数组渲染结果不是字符串".to_string());
                }
                (
                    "__QI_HTML_H__",
                    v.into_pointer_value(),
                    self.表达式拥有字符串(&render),
                )
            } else {
                return Err("HTML 正文洞只接受 字符串、HTML块 或 数组<HTML块>".to_string());
            }
        } else if t == Qi类型::字符串 {
            let (p, owned) = self.生成拼接操作数(arg)?;
            ("__QI_HTML_S__", p, owned)
        } else {
            return Err("HTML 动态属性只接受 字符串 或 布尔".to_string());
        };

        // 前缀为空 = 被调方（__qi_html子块值）自己已经带好类型标记，直接用它的返回值。
        // 它是用户函数、按 +1 约定返回自有串，正好满足本包装器的 OWNED 契约；
        // 再拼一个空串只会白白多一次分配+拷贝。value_owned 为假时仍走拼接，
        // 那条路会产出一份自有拷贝。
        if prefix.is_empty() && value_owned {
            return Ok((value.into(), Qi类型::字符串));
        }
        let marker = self.emit_immortal_string(prefix, "html.kind")?;
        let joined = self.拼接字符串带释放(marker, false, value, value_owned)?;
        Ok((joined, Qi类型::字符串))
    }

    /// `x 作为 T` 显式类型转换。语法上目标只允许基础类型关键字（见 grammar 的
    /// BasicTypeKeyword），此处支持的组合：
    ///   整数↔浮点数、布尔→整数/浮点数/字符串、整数→布尔、
    ///   整数/浮点数→字符串、字符串→整数/浮点数、同类恒等。
    /// 字符串转换复用内建 转换函数（整数转字符串 等，含 ARC 纪律）。
    /// 其余组合（如 结构体 作为 整数）报编译错误。
    fn 生成类型转换(
        &mut self,
        tc: &crate::parser::ast::TypeCastExpression,
    ) -> Result<(BasicValueEnum<'ctx>, Qi类型), String> {
        let 目标 = self.符号.解析类型(&tc.target_type);
        // 字符串目标/来源走内建转换函数（复用其运行时调用 + OWNED 实参释放）
        let 源 = 推断表达式类型(&tc.expression, &self.符号);
        let 内建名 = match (源, 目标) {
            (Qi类型::整数, Qi类型::字符串) => Some("整数转字符串"),
            (Qi类型::浮点数, Qi类型::字符串) => Some("浮点数转字符串"),
            (Qi类型::字符串, Qi类型::整数) => Some("字符串转整数"),
            (Qi类型::字符串, Qi类型::浮点数) => Some("字符串转浮点数"),
            _ => None,
        };
        if let Some(名) = 内建名 {
            let args = [(*tc.expression).clone()];
            return self
                .生成内建调用(名, &args)?
                .ok_or_else(|| format!("内建转换 {} 未返回值", 名));
        }

        let (v, 实际) = self
            .生成表达式(&tc.expression)?
            .ok_or_else(|| "作为 转换的源表达式无值".to_string())?;
        // 同类恒等（含 长整数/短整数/字节/字符 → 整数 的同表示直通）
        if 实际 == 目标 {
            return Ok((v, 目标));
        }
        match (实际, 目标) {
            // 整数/布尔 → 浮点数
            (Qi类型::整数 | Qi类型::布尔, Qi类型::浮点数) => {
                let f = self.转浮点(v, 实际)?;
                Ok((f.into(), Qi类型::浮点数))
            }
            // 浮点数 → 整数（截断）
            (Qi类型::浮点数, Qi类型::整数) => {
                let iv = self
                    .builder
                    .build_float_to_signed_int(v.into_float_value(), self.ctx.i64_type(), "fptosi")
                    .map_err(|e| e.to_string())?;
                Ok((iv.into(), Qi类型::整数))
            }
            // 布尔 → 整数（真=1 假=0）
            (Qi类型::布尔, Qi类型::整数) => {
                let iv = self.整数加宽到i64(v.into_int_value())?;
                Ok((iv.into(), Qi类型::整数))
            }
            // 整数 → 布尔（非零为真）
            (Qi类型::整数, Qi类型::布尔) => {
                let b = self
                    .builder
                    .build_int_compare(
                        inkwell::IntPredicate::NE,
                        v.into_int_value(),
                        self.ctx.i64_type().const_zero(),
                        "i2b",
                    )
                    .map_err(|e| e.to_string())?;
                Ok((b.into(), Qi类型::布尔))
            }
            // 布尔 → 字符串（"真"/"假" immortal 字面量，select 选择）
            (Qi类型::布尔, Qi类型::字符串) => {
                let 真 = self.emit_immortal_string("真", "qi.true")?;
                let 假 = self.emit_immortal_string("假", "qi.false")?;
                let s = self
                    .builder
                    .build_select(v.into_int_value(), 真, 假, "b2s")
                    .map_err(|e| e.to_string())?;
                Ok((s, Qi类型::字符串))
            }
            _ => Err(format!(
                "不支持的类型转换：{:?} 作为 {:?}（支持 整数/浮点数/布尔/字符串 间的标量转换）",
                实际, 目标
            )),
        }
    }

    /// 内建类型转换函数（整数转字符串 等）。返回 None 表示不是内建。
    fn 生成内建调用(
        &mut self,
        callee: &str,
        arguments: &[AstNode],
    ) -> Result<Option<(BasicValueEnum<'ctx>, Qi类型)>, String> {
        // 标量数值转换直接降成 LLVM 指令，避免热循环里的 FFI 调用并解锁向量化：
        // - 整数转浮点数 → sitofp i64 to double（布尔先 zext 到 i64，与旧运行期一致）
        // - 浮点数转整数 → llvm.fptosi.sat.i64.f64（与 Rust `f64 as i64` 饱和截断同语义）
        if matches!(callee, "整数转浮点数" | "int_to_float") && arguments.len() == 1 {
            let (v, _t) = self
                .生成表达式(&arguments[0])?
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
            return Ok(Some((res, Qi类型::浮点数)));
        }
        if matches!(callee, "浮点数转整数" | "float_to_int") && arguments.len() == 1 {
            let (v, _t) = self
                .生成表达式(&arguments[0])?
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
            return Ok(Some((res, Qi类型::整数)));
        }

        let (rtname, ret) = match callee {
            "整数转字符串" | "int_to_string" => ("qi_runtime_int_to_string", Qi类型::字符串),
            "浮点数转字符串" | "float_to_string" => {
                ("qi_runtime_float_to_string", Qi类型::字符串)
            }
            "字符串转整数" | "string_to_int" => ("qi_runtime_string_to_int", Qi类型::整数),
            "字符串转浮点数" | "string_to_float" => {
                ("qi_runtime_string_to_float", Qi类型::浮点数)
            }
            "整数转浮点数" | "int_to_float" => ("qi_runtime_int_to_float", Qi类型::浮点数),
            "浮点数转整数" | "float_to_int" => ("qi_runtime_float_to_int", Qi类型::整数),
            _ => return Ok(None),
        };
        let f = self
            .module
            .get_function(rtname)
            .ok_or_else(|| format!("运行时函数未声明: {}", rtname))?;
        let 形参 = f.get_type().get_param_types();
        let mut args: Vec<BasicMetadataValueEnum> = Vec::new();
        let mut 弧待释放: Vec<(BasicValueEnum, Qi类型, &AstNode)> = Vec::new();
        for (下标, a) in arguments.iter().enumerate() {
            let (v, t) = self
                .生成表达式(a)?
                .ok_or_else(|| "内建实参无值".to_string())?;
            if t == Qi类型::字符串 {
                弧待释放.push((v, t, a)); // 弧消费后释放 内部再判 OWNED
            }
            // 比较表达式产出的是 **i1**，而 qi_runtime_int_to_string 这类要 i64。
            // 原来直接 push 进去，发出来的 IR 是
            //     call ptr @qi_runtime_int_to_string(i1 %icmp)
            // LLVM 模块校验器当场拒绝，用户看到的是一坨 IR，完全看不出是自己
            // 写了 `整数转字符串(x >= 0)`。类型检查器认为 布尔 可以当整数用
            // （语言里到处拿 1/0 当真假），那 codegen 就有义务把它零扩展上去。
            let v = match (形参.get(下标), v) {
                (Some(BasicMetadataTypeEnum::IntType(形)), BasicValueEnum::IntValue(实))
                    if 实.get_type().get_bit_width() < 形.get_bit_width() =>
                {
                    self.builder
                        .build_int_z_extend(实, *形, "内建实参扩宽")
                        .map_err(|e| e.to_string())?
                        .into()
                }
                _ => v,
            };
            args.push(v.into());
        }
        let cs = self
            .builder
            .build_call(f, &args, "call")
            .map_err(|e| e.to_string())?;
        // ARC：如 字符串转整数(拼接结果) —— 转换读完即释 OWNED 实参
        for (v, t, a) in 弧待释放 {
            self.弧消费后释放(v, t, a);
        }
        let v = cs
            .try_as_basic_value()
            .basic()
            .ok_or_else(|| format!("{} 未返回值", rtname))?;
        Ok(Some((v, ret)))
    }

    /// 打印族（打印/打印行）—— 据实参类型选 int/float/bool/字符串 运行时。
    /// 返回 Ok(None) 表示 method 不是打印；Ok(Some(None)) 表示打印成功（void）。
    fn 生成打印方法(
        &mut self,
        method: &str,
        arguments: &[AstNode],
    ) -> Result<Option<Option<(BasicValueEnum<'ctx>, Qi类型)>>, String> {
        let 换行 = match method {
            "打印行" | "println" => true,
            "打印" | "print" | "printf" => false,
            _ => return Ok(None),
        };

        for a in arguments {
            let is_char = self.is_char_expr(a);
            let (v, t) = self
                .生成表达式(a)?
                .ok_or_else(|| "打印实参无值".to_string())?;
            // 字符按字符打印（类型格里它就是 整数，见 char_display.rs）
            if is_char && v.is_int_value() && matches!(t, Qi类型::整数 | Qi类型::未知) {
                let s = self.char_to_string(v.into_int_value())?;
                let rtname = if 换行 {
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
                self.释放临时串(s);
                continue;
            }
            let (rtname, arg): (&str, BasicMetadataValueEnum) = match t {
                Qi类型::整数 | Qi类型::未知 => (
                    if 换行 {
                        "qi_runtime_println_int"
                    } else {
                        "qi_runtime_print_int"
                    },
                    v.into(),
                ),
                Qi类型::浮点数 => (
                    if 换行 {
                        "qi_runtime_println_float"
                    } else {
                        "qi_runtime_print_float"
                    },
                    v.into(),
                ),
                Qi类型::布尔 => {
                    // 运行时 bool 版收 i32，i1 先扩展
                    let i32v = self
                        .builder
                        .build_int_z_extend(v.into_int_value(), self.ctx.i32_type(), "b2i")
                        .map_err(|e| e.to_string())?;
                    (
                        if 换行 {
                            "qi_runtime_println_bool"
                        } else {
                            "qi_runtime_print_bool"
                        },
                        i32v.into(),
                    )
                }
                Qi类型::字符串 => (
                    if 换行 {
                        "qi_runtime_println"
                    } else {
                        "qi_runtime_print"
                    },
                    v.into(),
                ),
                // 无载荷枚举 = i64 tag，直接按整数打印（变体序号）
                Qi类型::枚举(_) => (
                    if 换行 {
                        "qi_runtime_println_int"
                    } else {
                        "qi_runtime_print_int"
                    },
                    v.into(),
                ),
                // C 指针：按整数地址打印（ptr→i64），便于观察句柄是否为空/有效
                Qi类型::指针 => {
                    let iv = self
                        .builder
                        .build_ptr_to_int(v.into_pointer_value(), self.ctx.i64_type(), "p2i")
                        .map_err(|e| e.to_string())?;
                    (
                        if 换行 {
                            "qi_runtime_println_int"
                        } else {
                            "qi_runtime_print_int"
                        },
                        iv.into(),
                    )
                }
                Qi类型::装箱枚举(_) => {
                    return Err("不能直接打印带载荷枚举（用 匹配 解构后打印字段）".to_string())
                }
                Qi类型::结构体(_) => return Err("不能直接打印结构体".to_string()),
                Qi类型::函数值(_) => return Err("不能直接打印函数值".to_string()),
                Qi类型::数组(_) => return Err("不能直接打印数组".to_string()),
                Qi类型::字典(_) => return Err("不能直接打印字典".to_string()),
                Qi类型::通道(_) => return Err("不能直接打印通道".to_string()),
                Qi类型::未来(_) => return Err("不能直接打印未来（先 等待）".to_string()),
                Qi类型::空 => return Err("不能打印空值".to_string()),
            };
            let f = self
                .module
                .get_function(rtname)
                .ok_or_else(|| format!("运行时函数未声明: {}", rtname))?;
            self.builder
                .build_call(f, &[arg], "call")
                .map_err(|e| e.to_string())?;
            // ARC：打印读完即释 —— 典型 打印行(整数转字符串(x)) / 打印行(a + b)
            self.弧消费后释放(v, t, a);
        }
        Ok(Some(None))
    }
}

/// 该表达式若结果为字符串，是否是「本次新建、绝不逃逸、只被消费一次」的临时值？
///
/// 保守：只认拼接产物（字符串拼接表达式 / 字符串 `+`）。这类中间结果必然是
/// qi_runtime_string_concat 刚 alloc 的堆串，且在 AST 里只作为上层拼接的输入出现，
/// 消费完即死，释放绝对安全。
///
/// 其它一律 false（宁泄漏不 over-release）：
///   - 字面量：immortal header 全局常量，free 是 no-op，但也没必要发
///   - 标识符/字段访问：活变量或可能逃逸的值
///   - 函数调用返回：所有权语义不明（可能被缓存 / 存进结构体 / 是借引用）
///
/// 数值 → int/float_to_string 的新建性不在这里判（在 生成拼接操作数 里直接标 true，
/// 因为那两个函数的产物一定是新建临时）。
pub(super) fn 是新建字符串表达式(node: &AstNode) -> bool {
    match node {
        AstNode::字符串连接表达式(_) => true,
        AstNode::二元操作表达式(b) => b.operator == crate::parser::ast::BinaryOperator::加,
        // 格式字符串：含插值 → qi_string_format_parts 的新串；纯文本 → 字面量（immortal）
        AstNode::格式字符串表达式(fs) => fs
            .parts
            .iter()
            .any(|p| matches!(p, crate::parser::ast::FormatStringPart::表达式 { .. })),
        _ => false,
    }
}
