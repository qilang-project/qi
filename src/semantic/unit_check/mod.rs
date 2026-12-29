//! 全编译单元·宽容语义类型检查器
//!
//! # 档位：默认开、默认致命（2026-08-22 起）
//!
//! `QI_TYPECHECK` 未设 = strict（报错即中止编译）；`warn`/`1` = 只打印；
//! `off` = 只留硬错。接线见 lib.rs `collect_programs_带检查`。
//!
//! 在此之前这里默认**完全不跑**，理由是「仓库里还有一批历史写法过不了」。
//! 那批在 2026-07/08 两轮补全里清完了，抬档前重新量过宽语料（qi/示例 211 个
//! 入口 + 各包与项目 221 个入口）：假阳性 0，唯一的 4 条报错是 项目/学外语/
//! 出一课.qi 里的真错。
//!
//! 关着的代价是实测的，不是推测：`变量 歪: 字符串 = "x"` 传给 整数 形参、
//! 或经变量返回错类型 —— 检查器一直抓得住（红码 06/07 常绿），而默认不跑
//! 就一路放到 codegen，跑出来是**退出码 0、打印字符串的堆地址**（`4359364632`
//! 这种），或者直接段错误。写好了却关着，等于没写。
//!
//! # 设计原则：宽容默认（permissive-by-default）
//!
//! 检查器对**不认识的东西必须沉默**：
//! - 未知表达式节点 → 返回未知类型（`None`）且不报错；
//! - 未知函数名，只要「可能来自未播种的来源」（标准库注册表缺口、第三方包、
//!   模块限定调用、导入符号、类型静态方法等）→ 不报未定义；
//! - 只有**有把握确定是错**的才报（红码合同见 qi/tests/类型检查红码/）。
//!
//! 这是渐进接入的生命线：覆盖面逐步长，假阳性始终为零。宁可漏报，不可误报。
//!
//! # 两遍结构
//!
//! 1. **声明收集 pass**：对整个编译单元（entry + 全部被导入模块的 Program）
//!    收集函数/结构体/枚举/特性/联合体/外部 FFI/全局变量签名进全局表——
//!    跨文件符号（qi-web 包内互调、用户 .qi 包函数）由此可见。
//! 2. **检查 pass**：逐 Program 建立其导入环境（标准库别名/用户包别名/
//!    destructure 符号），再走语句/表达式做宽容检查。
//!
//! # 类型真值来源
//!
//! - 内置函数（打印族/类型转换/同步原语/协程原语/AI 语法糖）：镜像
//!   codegen（inkwell_gen/表达式.rs、并发.rs、协程.rs）的特殊分发名单；
//! - 标准库模块函数：直接复用 codegen 的 `ModuleRegistry`（不手抄第二份）；
//!   注册表返回类型按**保守映射**——`整数` 常是句柄语义，映射为未知，
//!   只有 字符串/浮点数/布尔/空 可信；
//! - 用户函数/结构体/枚举：AST 声明原文。
//!
//! # 报错家族（只在两侧类型都有把握时比对）
//!
//! 数值（整数族/浮点数/布尔/字符）｜字符串｜容器（数组/列表/集合/字典）
//! 三族之间的交叉赋值/传参/返回才报 TypeMismatch；涉及「其他」（结构体/
//! 枚举/未来/选项/结果/通道/指针/函数值/空/自定义）一律沉默。
//!
//! # 字面量来源门槛（家族比对的开火条件）
//!
//! 家族错配只对「字面量来源」的值开火：字面量本身、字面量组合表达式、
//! 以及**由字面量初始化且未被非字面量覆写的局部变量**（字面量变量追踪，
//! 见 `设字面量`/`是字面量变量`）。函数返回值/句柄等非字面量来源一律沉默
//! ——绿码句柄惯用法（字符串描述符存 整数 变量）的生命线。
//!
//! # 沉默清单（已知取舍，2026-07 波2 召回提升后修订）
//!
//! 1. 模块限定调用 miss 不报（注册表可能不全），且不查元数；
//! 2. 值接收者方法：**本单元声明的方法查元数**（2026-07 起）；数组/字典/字符串/
//!    普通结构体上**不存在的方法**会报（member_rules.rs，方法表与 codegen 一致）；
//!    特性方法/嵌入/泛型/重名结构体仍沉默；返回未知时下游沉默；
//! 3. 注册表返回 整数/ptr/数组 → 未知（句柄语义）；
//! 4. 非字面量来源（含非字面量变量）的家族错配放行（句柄惯用法）；
//! 5. 闭包/匹配/异步块的值类型未知；间接调用（函数值）不查元数与类型；
//! 6. 模板串洞**部分开火**（波2）：洞原文经 ExprParser 真解析后查
//!    未定义变量/未定义函数；家族比对不开，解析失败沉默，其余报错全弃；
//!    特性默认实现体报错全弃（接收者环境不完整）；
//! 7. 元数重载命中 >1 候选：**全部候选同位同族**时比对字面量实参（波2）；
//!    任何一个候选该位是变参/泛型/未知/异族 → 沉默；泛型实参比对关；
//! 8. 接收者为不可解析裸标识符 → 沉默（可能是未登记包别名）；
//! 9. 用户函数与内置同名 → 沉默；内置/注册表函数不查元数；
//! 10. 条件不要求布尔（qi 惯用整数条件，语言语义未定，不动）；二元操作数
//!     不比对；结构体字面量缺字段不查（codegen 默认零值=特性）；
//!     同作用域重复声明不查（重入声明=特性）；void 带值返回不查
//!     （codegen 求值丢弃后 ret void=合法特性，见 inkwell_gen/语句.rs）。
//!     波2 已收窄：枚举变体载荷元数+**类型**查（字面量来源、跨枚举重名/泛型
//!     载荷沉默）；常量重赋值查（重入声明不误伤）；数组混族查（2026-08-22
//!     门槛从「直接字面量」放宽到「字面量来源」，堵掉变量中转那条缝）。

use crate::codegen::module_registry::ModuleRegistry;
use crate::parser::ast::*;
use crate::semantic::diag_render::format_type_display;
use crate::semantic::type_checker::TypeError;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

// 表达式层（推断/调用/成员访问）拆在子模块（同一检查器的另一半 impl，
// 子模块可直接访问本模块私有状态）——单文件 <1000 行约束。
mod expr;
mod member_rules;
mod return_paths;
mod rules;

/// 推断结果：`None` = 未知。未知参与的任何比对一律沉默。
type Inferred = Option<TypeNode>;

/// 标准库注册表单例（与 codegen 同一份真值，只读复用）。
fn stdlib_registry() -> &'static ModuleRegistry {
    static REG: OnceLock<ModuleRegistry> = OnceLock::new();
    REG.get_or_init(ModuleRegistry::new)
}

/// 注册表返回类型 → 推断（保守映射）：
/// 只有明确的 字符串/浮点数/布尔/空 可信；`整数` 在注册表里常是**句柄**
/// （哈希表/文件/数据库连接…），映射为未知，避免「句柄赋给字典变量」类误报。
fn registry_ret_conservative(t: &str) -> Inferred {
    match t {
        // "ptr" 就是 C 字符串：审计过注册表全部 46 个 ptr 返回
        // （正则/路径/环境变量/DB/Redis/gRPC 元数据…），实现清一色
        // `-> *mut c_char`，codegen 那侧也是 `"字符串" | "ptr" => Qi类型::字符串`
        // （inkwell_gen/导入.rs）。之前映射成未知，于是
        // `变量 动了: 整数 = 数据库.执行参数(…)` 一路沉默 —— 运行时指针
        // 永远非零，「库存不够」的单也全报成交，靠 20 路并发抢购才暴露。
        "字符串" | "ptr" => Some(TypeNode::BasicType(BasicType::String)),
        "浮点数" | "double" => Some(TypeNode::BasicType(BasicType::Float)),
        "布尔" => Some(TypeNode::BasicType(BasicType::Bool)),
        "空" | "void" => Some(TypeNode::BasicType(BasicType::Void)),
        // ── 整数返回不再沉默（2026-08-22）──────────────────────────
        //
        // 这里原先是 `_ => None`：**724 条注册表函数里，凡是返回整数的一律当
        // 未知**。理由写的是「整数返回是句柄语义（数据库.连接() 的连接号），
        // 存进什么变量都是惯用法」。代价是 300 多条真整数跟着一起沉默 ——
        // 时间.年() 的年份、字符串::查找() 的下标、各种长度和计数，
        // `变量 岁: 字符串 = 时间.年(t)` 一路放到 codegen。
        //
        // 中间做过一版「注册表里把句柄显式标成 "句柄"，只放开真整数」，
        // 然后拿全语料做了对照实验：**368 条句柄全部改成受检，567 个文件
        // 依然 0 报错**。原因很直白 —— 句柄惯用法本来就是「句柄存进 整数
        // 变量」，整数对整数根本不冲突，那条顾虑在返回类型这一侧不存在。
        //
        // 于是把 "句柄" 删了：两个行为完全一样的类型名是个陷阱，后来人
        // 一定会以为它有用。真要禁「对句柄做算术」是另一回事，那得先有
        // 二元操作数检查（目前整个是沉默的，见本文件沉默清单第 10 条）。
        "整数" | "i64" | "i32" => Some(TypeNode::BasicType(BasicType::Int)),
        _ => None, // 数组 / 未来<..> / 指针 / 其他 → 未知
    }
}

/// 无模块限定时在**所有**注册表模块里找同名函数（镜像 codegen 的 查任意模块函数）。
fn registry_any_module(name: &str) -> Option<Inferred> {
    let reg = stdlib_registry();
    for path in reg.module_paths() {
        if let Some(m) = reg.get_module(path) {
            if let Some(f) = m.get_function(name) {
                return Some(registry_ret_conservative(&f.return_type));
            }
        }
    }
    None
}

/// 注册表**形参**类型 → 推断（保守）。
/// 与 注册表返回保守 不同：这里 `整数` 是可信的——句柄本身就是整数，
/// 传整数进去永远合法；能抓到的是「把 数组/字符串/浮点 传给整数形参」这类。
/// ptr/数组/未知类型串一律返回 None（不校验），避免误报。
fn registry_param_conservative(t: &str) -> Inferred {
    match t {
        "字符串" => Some(TypeNode::BasicType(BasicType::String)),
        "整数" | "i64" | "i32" => Some(TypeNode::BasicType(BasicType::Int)),
        "浮点数" | "double" => Some(TypeNode::BasicType(BasicType::Float)),
        "布尔" => Some(TypeNode::BasicType(BasicType::Bool)),
        _ => None,
    }
}

/// 查注册表函数签名：限定模块则只查该模块（含 `标准库.` 前缀形式），
/// 否则镜像 codegen 在所有模块里按名找第一个。返回 (形参类型串, 返回类型串)。
pub(super) fn registry_sig(module: Option<&str>, nm: &str) -> Option<(Vec<String>, String)> {
    let reg = stdlib_registry();
    if let Some(m) = module {
        let f = reg
            .get_function(m, nm)
            .or_else(|| reg.get_function(&format!("标准库.{}", m), nm))?;
        return Some((f.param_types.clone(), f.return_type.clone()));
    }
    for path in reg.module_paths() {
        if let Some(md) = reg.get_module(path) {
            if let Some(f) = md.get_function(nm) {
                return Some((f.param_types.clone(), f.return_type.clone()));
            }
        }
    }
    None
}

/// 内置函数表（镜像 codegen 特殊分发）。返回 Some(返回类型推断) 表示是内置。
/// 覆盖：打印族、类型转换、同步/定时器原语、协程原语、AI 语法糖、内建长度。
fn is_builtin_fn(name: &str) -> Option<Inferred> {
    match name {
        // 打印族（变参，任意类型）
        "打印行" | "打印" | "println" | "print" | "printf" => {
            Some(Some(TypeNode::BasicType(BasicType::Void)))
        }
        // 内建类型转换（inkwell_gen/表达式.rs 生成内建调用）
        "整数转字符串" | "int_to_string" | "浮点数转字符串" | "float_to_string" => {
            Some(Some(TypeNode::BasicType(BasicType::String)))
        }
        "字符串转整数" | "string_to_int" => Some(Some(TypeNode::BasicType(BasicType::Int))),
        "字符串转浮点数" | "string_to_float" | "整数转浮点数" | "int_to_float" => {
            Some(Some(TypeNode::BasicType(BasicType::Float)))
        }
        "浮点数转整数" | "float_to_int" => Some(Some(TypeNode::BasicType(BasicType::Int))),
        "__qi_html正文值" | "__qi_html属性值" | "__qi_html条件值" | "__qi_html键值" => {
            Some(Some(TypeNode::BasicType(BasicType::String)))
        }
        // 内建 长度(x)：数组读头/串字节长（注册表里也有多个同名——统一按整数）
        "长度" => Some(Some(TypeNode::BasicType(BasicType::Int))),
        // 同步/定时器原语（inkwell_gen/并发.rs 生成同步内建）——句柄语义，返回未知
        "创建等待组" | "新建等待组" | "等待组增加" | "等待组添加" | "添加等待" | "等待组完成"
        | "完成" | "等待组等待" | "创建互斥锁" | "新建互斥锁" | "互斥锁加锁" | "互斥锁锁定"
        | "加锁" | "互斥锁解锁" | "解锁" | "尝试加锁" | "获取时间" | "设置超时" | "创建定时器"
        | "定时器过期" | "停止定时器" => Some(None),
        // 协程原语（inkwell_gen/协程.rs）
        "执行器运行全部"
        | "运行执行器"
        | "协程运行全部"
        | "执行器单步"
        | "协程单步"
        | "取消未来"
        | "取消协程"
        | "让出"
        | "yield"
        | "异步睡眠"
        | "睡眠"
        | "sleep" => Some(None),
        // AI 与 JSON 编译期语法糖（inkwell_gen 编译期改写）
        "询问" | "尝试询问" | "异步询问" | "工具模式" | "工具适配" | "工具描述" | "工具风险"
        | "填充模板" | "流式" | "嵌入" | "相似度" | "JSON编码" | "JSON解码" | "尝试JSON解码"
        | "解码为" => Some(None),
        // 语言级 选项/结果 构造子（inkwell_gen/enum_gen.rs 构造子定型四规则）
        "有" | "成功" | "失败" => Some(None),
        _ => None,
    }
}

// 「字面量来源」判定挪到 单元检查器::是字面量来源（需要作用域内的
// 字面量变量追踪）——见 表达式 子模块调用点与下方实现。

/// 类型家族：只有 数值/字符串/容器 三族之间的交叉才报错；其他一律沉默。
#[derive(PartialEq, Clone, Copy)]
enum TypeFamily {
    Numeric,
    StringFamily,
    Container,
    Silent, // 结构体/枚举/未来/选项/结果/通道/指针/函数/空/自定义 …
}

fn type_family(t: &TypeNode) -> TypeFamily {
    match t {
        TypeNode::BasicType(b) => match b {
            BasicType::Int
            | BasicType::Long
            | BasicType::Short
            | BasicType::Byte
            | BasicType::Float
            | BasicType::Bool
            | BasicType::Char => TypeFamily::Numeric,
            BasicType::String => TypeFamily::StringFamily,
            BasicType::Array | BasicType::List | BasicType::Set | BasicType::Dict => {
                TypeFamily::Container
            }
            _ => TypeFamily::Silent,
        },
        TypeNode::ArrayType(_)
        | TypeNode::ListType(_)
        | TypeNode::SetType(_)
        | TypeNode::DictType(_) => TypeFamily::Container,
        _ => TypeFamily::Silent,
    }
}

/// 「已知结构体喂给标量形参」—— 这一类**绝不可能是对的**，单独判。
///
/// 家族矩阵把结构体/自定义类型一律归入「沉默」，宽容是对的（句柄惯用法、
/// 类型别名、泛型参数都在里面），但它顺带放过了一整类真错：
///
/// ```text
/// 取查询(上下文值, "saved")     // 形参是 字符串，实参是 上下文
/// ```
///
/// 编译得过，运行时恒返回空串 —— 表现是「保存后『已保存』永远不出现，
/// 而 cookie 其实存对了」，没有任何报错。
///
/// 一个结构体值不可能是字符串/数字/数组，所以只要**确认它是本单元声明过的
/// 结构体**（不是泛型参数 T、不是没见过的名字）就可以放心报。
fn is_known_struct_name(
    nm: &str,
    struct_table: &HashMap<String, StructInfo>,
    type_params: &HashSet<String>,
) -> bool {
    let bare = nm.rsplit('.').next().unwrap_or(nm);
    !type_params.contains(nm) && (struct_table.contains_key(nm) || struct_table.contains_key(bare))
}

/// 两个**已知**类型是否可放行（宽容矩阵）：任一侧家族为沉默 → 放行；
/// 同族 → 放行（整数↔浮点↔布尔互转、数组尺寸差异等都在族内）。
fn families_compatible(a: &TypeNode, b: &TypeNode) -> bool {
    let fa = type_family(a);
    let fb = type_family(b);
    fa == TypeFamily::Silent || fb == TypeFamily::Silent || fa == fb
}

/// 用户函数签名（含元数重载所需信息）。
#[derive(Clone)]
struct FnSig {
    params: Vec<Parameter>,
    ret: Option<TypeNode>,
    type_params: Vec<String>,
    variadic: bool,
}

impl FnSig {
    fn from_fn_decl(f: &FunctionDeclaration) -> Self {
        Self {
            params: f.parameters.clone(),
            ret: f.return_type.clone(),
            type_params: f.type_params.clone(),
            variadic: f.parameters.iter().any(|p| p.is_variadic),
        }
    }

    /// 实参个数是否可被本签名接受（默认值可省、变参吃尾部任意多）。
    fn accepts_arity(&self, n: usize) -> bool {
        let required = self
            .params
            .iter()
            .filter(|p| p.default_value.is_none() && !p.is_variadic)
            .count();
        if self.variadic {
            n >= required
        } else {
            n >= required && n <= self.params.len()
        }
    }
}

/// 结构体信息（字段名/类型检查所需的最小集）。
#[derive(Clone)]
struct StructInfo {
    field: Vec<StructField>,
    type_params: Vec<String>,
    /// 有嵌入字段（Go 式匿名字段）时字段集不封闭 → 字段名检查沉默。
    has_embedded: bool,
}

/// 全编译单元检查器。见模块级文档。
pub struct UnitChecker {
    // ===== 全局（跨文件）符号，声明收集 pass 填充 =====
    fn_table: HashMap<String, Vec<FnSig>>,
    struct_table: HashMap<String, StructInfo>,
    /// 按 (声明包名, 结构体名) 索引，用于 `包名.结构体` / `别名.结构体` 精确消歧。
    struct_by_pkg: HashMap<(Option<String>, String), StructInfo>,
    /// 同名结构体出现在多个不同包中时的裸名集合。
    struct_ambiguous: HashSet<String>,
    /// 记录裸结构体名首次归属的包（用于检测跨包同名）。
    struct_first_pkg: HashMap<String, Option<String>>,
    /// 类型别名按 (声明包名, 别名) 索引。
    type_aliases_by_pkg: HashMap<(Option<String>, String), TypeNode>,
    /// 类型别名扁平表（无跨包同名歧义时的回退）。
    type_aliases_flat: HashMap<String, TypeNode>,
    /// 跨包同名类型别名歧义集。
    type_alias_ambiguous: HashSet<String>,
    /// 记录裸类型别名首次归属的包。
    type_alias_first_pkg: HashMap<String, Option<String>>,
    /// 枚举名 → 变体名集合
    enum_table: HashMap<String, HashSet<String>>,
    /// Enum name → variants in declaration order.
    enum_variants: HashMap<String, Vec<String>>,
    /// Enum names declared more than once with different variants (e.g. in two packages).
    ambiguous_enums: HashSet<String>,
    /// Every method name declared by any trait; default methods are not in `type_methods`.
    trait_methods: HashSet<String>,
    /// 变体名 → 所属枚举名（裸变体构造/引用；首见优先，重名不覆盖）
    variant_owner: HashMap<String, String>,
    /// (枚举名, 变体名) → 载荷元数（`圆(浮点数)` → 1；无载荷 → 0）
    variant_arity: HashMap<(String, String), usize>,
    /// (枚举名, 变体名) → 载荷类型列表（元数匹配后按位做字面量家族比对）
    variant_payload: HashMap<(String, String), Vec<TypeNode>>,
    /// 枚举名 → 泛型类型参数名（载荷类型涉及类型参数 → 该位比对沉默）
    enum_type_params: HashMap<String, Vec<String>>,
    /// 跨枚举重名的变体名——裸构造归属歧义，元数检查沉默
    ambiguous_variants: HashSet<String>,
    trait_set: HashSet<String>,
    union_set: HashSet<String>,
    /// (类型名, 方法名) → 方法签名重载集（结构体方法/实现块/独立方法声明）
    type_methods: HashMap<(String, String), Vec<FnSig>>,
    /// 顶层 变量/常量：名 → 类型（注解或字面量直推；推不出为未知）
    global_var: HashMap<String, Inferred>,
    /// 编译单元里出现过的包名（`包 X;`）——`导入 X;` 后 `X.函数(...)` 用
    pkg_names: HashSet<String>,

    // ===== 当前 Program 的导入环境（每个文件重建） =====
    /// 当前正在检查的文件声明的包名
    current_pkg: Option<String>,
    /// 标准库别名：别名/模块名 → 注册表中文模块名
    mod_alias: HashMap<String, String>,
    /// 非标准库导入的包别名映射：别名/末段名 → 模块全路径
    pkg_aliases: HashMap<String, String>,
    /// 非标准库导入（用户包/qi_packages 子模块）的别名与全路径——不透明，成员访问沉默
    opaque_aliases: HashSet<String>,
    /// destructure 导入的裸符号（`导入 Web::{行集, 查询器}`）——类型未知，调用沉默
    imported_syms: HashSet<String>,

    // ===== 检查 pass 状态 =====
    scope: Vec<HashMap<String, Inferred>>,
    /// 与 作用域 平行：本层被标记为「字面量来源」的变量名。
    /// 变量由字面量初始化/赋值 → 标记；被非字面量赋值 → 清除。
    /// 家族比对对「解析到字面量变量的标识符」也开火（红码 b01/b12 类）。
    lit_vars: Vec<HashSet<String>>,
    /// 与 作用域 平行：本层以 `常量` 声明的名字。赋值目标解析到常量 → 报错。
    /// 同作用域「重入声明」是新声明（绑定 时清旧标记），不误伤。
    const_set: Vec<HashSet<String>>,
    /// 当前函数的泛型类型参数名（体内视为类型变量，涉及即未知）
    current_type_params: HashSet<String>,
    /// 当前函数声明的返回类型（未声明/含类型参数 → None → 返回检查沉默）
    curr_ret: Option<TypeNode>,
    err: Vec<TypeError>,
}

/// 顶层全局变量的字面量直推（声明收集 pass 用，不依赖作用域/函数表）。
fn literal_direct_type(node: &AstNode) -> Inferred {
    match node {
        AstNode::LiteralExpr(l) => Some(match &l.value {
            LiteralValue::Int(_) => TypeNode::BasicType(BasicType::Int),
            LiteralValue::Float(_) => TypeNode::BasicType(BasicType::Float),
            LiteralValue::String(_) => TypeNode::BasicType(BasicType::String),
            LiteralValue::Bool(_) => TypeNode::BasicType(BasicType::Bool),
            LiteralValue::Char(_) => TypeNode::BasicType(BasicType::Char),
        }),
        AstNode::FormatStringExpr(_) | AstNode::StringConcatExpr(_) => {
            Some(TypeNode::BasicType(BasicType::String))
        }
        _ => None,
    }
}

/// Suffix of every "scalar where a struct is required" diagnostic; `is_hard_error` keys on it.
const NEEDS_STRUCT_NOTE: &str = "（这里要的是结构体）";

/// 对外入口：一次分析整个编译单元（entry + 所有被导入模块），返回结构化错误列表。
/// 「硬错」：**证明是错**的那一类，跟 QI_TYPECHECK 档位无关，一律拦下。
///
/// 两条，互为反面：
/// - 已知结构体喂给标量形参（取查询(上下文值, "k") 这种）；
/// - 标量喂给要结构体的位置（把 字符串 传给 HTML块 形参；整数除外，见句柄惯用法）。
///
/// 都只认本单元声明过的结构体名，泛型参数和没见过的名字都放过 ——
/// 所以没有理由只给个警告让人一路带到线上。
///
/// 别的检查仍然是度量性质（默认不跑，QI_TYPECHECK=1 打印、strict 才致命）：
/// 仓库里还有一批历史写法过不了，现在就全上会让所有项目当场编不过。
pub fn is_hard_error(e: &TypeError) -> bool {
    matches!(e, TypeError::TypeMismatch { actual, .. }
        if actual.starts_with("实参却是结构体") || actual.ends_with(NEEDS_STRUCT_NOTE))
}

/// 只跑硬错那一档。编译路径每次都调它 —— 比全量检查便宜，且零误报。
pub fn check_hard_errors(programs: &[Program]) -> Vec<TypeError> {
    analyze_unit(programs)
        .into_iter()
        .filter(is_hard_error)
        .collect()
}

pub fn analyze_unit(programs: &[Program]) -> Vec<TypeError> {
    analyze_unit_grouped(programs)
        .into_iter()
        .flatten()
        .collect()
}

/// 同 分析编译单元，但错误按 Program 分组返回（返回值[i] 是 programs[i] 的错误）。
/// `qi check` 渲染「文件:行:列」时需要知道错误属于哪份源码——span 是相对
/// 各自文件的字节偏移，拿 entry 源码换算被导入模块的错误会得到错行列。
pub fn analyze_unit_grouped(programs: &[Program]) -> Vec<Vec<TypeError>> {
    let mut c = UnitChecker::new();
    for p in programs {
        c.collect_decls(p);
    }
    let mut group = Vec::with_capacity(programs.len());
    for p in programs {
        c.check_program(p);
        group.push(std::mem::take(&mut c.err));
    }
    group
}

impl UnitChecker {
    fn new() -> Self {
        Self {
            fn_table: HashMap::new(),
            struct_table: HashMap::new(),
            struct_by_pkg: HashMap::new(),
            struct_ambiguous: HashSet::new(),
            struct_first_pkg: HashMap::new(),
            type_aliases_by_pkg: HashMap::new(),
            type_aliases_flat: HashMap::new(),
            type_alias_ambiguous: HashSet::new(),
            type_alias_first_pkg: HashMap::new(),
            enum_table: HashMap::new(),
            enum_variants: HashMap::new(),
            ambiguous_enums: HashSet::new(),
            trait_methods: HashSet::new(),
            variant_owner: HashMap::new(),
            variant_arity: HashMap::new(),
            variant_payload: HashMap::new(),
            enum_type_params: HashMap::new(),
            ambiguous_variants: HashSet::new(),
            trait_set: HashSet::new(),
            union_set: HashSet::new(),
            type_methods: HashMap::new(),
            global_var: HashMap::new(),
            pkg_names: HashSet::new(),
            current_pkg: None,
            mod_alias: HashMap::new(),
            pkg_aliases: HashMap::new(),
            opaque_aliases: HashSet::new(),
            imported_syms: HashSet::new(),
            scope: Vec::new(),
            lit_vars: Vec::new(),
            const_set: Vec::new(),
            current_type_params: HashSet::new(),
            curr_ret: None,
            err: Vec::new(),
        }
    }

    fn report(&mut self, e: TypeError) {
        self.err.push(e);
    }

    // =====================================================================
    // 声明收集 pass
    // =====================================================================

    /// 结构体方法/实现块方法/独立方法声明 → 类型方法重载集。
    fn collect_methods(&mut self, type_name: &str, m: &MethodDeclaration) {
        self.type_methods
            .entry((type_name.to_string(), m.method_name.clone()))
            .or_default()
            .push(FnSig {
                params: m.parameters.clone(),
                ret: m.return_type.clone(),
                type_params: vec![],
                variadic: m.parameters.iter().any(|p| p.is_variadic),
            });
    }

    fn collect_decls(&mut self, p: &Program) {
        if let Some(pkg) = &p.package_name {
            self.pkg_names.insert(pkg.clone());
        }
        let pkg_opt = p.package_name.clone();
        for stmt in &p.statements {
            self.collect_decl_node(stmt, pkg_opt.as_deref());
        }
    }

    fn collect_decl_node(&mut self, node: &AstNode, pkg_name: Option<&str>) {
        match node {
            AstNode::FnDecl(f) => {
                self.fn_table
                    .entry(f.name.clone())
                    .or_default()
                    .push(FnSig::from_fn_decl(f));
            }
            AstNode::ExportFn(ef) => self.collect_decl_node(&ef.decl, pkg_name),
            // 外部 C FFI：签名可信（变参用 is_variadic 标注）
            AstNode::ExternDecl(block) => {
                for f in &block.functions {
                    self.fn_table
                        .entry(f.name.clone())
                        .or_default()
                        .push(FnSig {
                            params: f.parameters.clone(),
                            ret: f.return_type.clone(),
                            type_params: vec![],
                            variadic: f.parameters.iter().any(|p| p.is_variadic),
                        });
                }
            }
            AstNode::StructDecl(s) => {
                let info = StructInfo {
                    field: s.fields.clone(),
                    type_params: s.type_params.clone(),
                    has_embedded: s.fields.iter().any(|f| f.is_embedded),
                };
                let pkg_owned = pkg_name.map(|p| p.to_string());
                match self.struct_first_pkg.get(&s.name) {
                    Some(prev) if prev != &pkg_owned => {
                        self.struct_ambiguous.insert(s.name.clone());
                    }
                    None => {
                        self.struct_first_pkg
                            .insert(s.name.clone(), pkg_owned.clone());
                    }
                    _ => {}
                }
                self.struct_by_pkg
                    .insert((pkg_owned, s.name.clone()), info.clone());
                self.struct_table.insert(s.name.clone(), info);
                for m in &s.methods {
                    self.collect_methods(&s.name, m);
                }
            }
            AstNode::TypeAliasDecl(ta) => {
                let pkg_owned = pkg_name.map(|p| p.to_string());
                match self.type_alias_first_pkg.get(&ta.name) {
                    Some(prev) if prev != &pkg_owned => {
                        self.type_alias_ambiguous.insert(ta.name.clone());
                    }
                    None => {
                        self.type_alias_first_pkg
                            .insert(ta.name.clone(), pkg_owned.clone());
                    }
                    _ => {}
                }
                self.type_aliases_by_pkg
                    .insert((pkg_owned, ta.name.clone()), ta.target.clone());
                self.type_aliases_flat
                    .insert(ta.name.clone(), ta.target.clone());
            }
            AstNode::EnumDecl(e) => {
                let variant_set: HashSet<String> =
                    e.variants.iter().map(|v| v.name.clone()).collect();
                for v in &e.variants {
                    // 首见优先：跨枚举重名变体不覆盖；重名记入歧义集（元数检查沉默）
                    match self.variant_owner.entry(v.name.clone()) {
                        std::collections::hash_map::Entry::Occupied(o) if o.get() != &e.name => {
                            self.ambiguous_variants.insert(v.name.clone());
                        }
                        std::collections::hash_map::Entry::Occupied(_) => {}
                        std::collections::hash_map::Entry::Vacant(slot) => {
                            slot.insert(e.name.clone());
                        }
                    }
                    self.variant_arity
                        .insert((e.name.clone(), v.name.clone()), v.payload.len());
                    self.variant_payload
                        .insert((e.name.clone(), v.name.clone()), v.payload.clone());
                }
                self.enum_type_params
                    .insert(e.name.clone(), e.type_params.clone());
                self.enum_table.insert(e.name.clone(), variant_set);
                let variants: Vec<String> = e.variants.iter().map(|v| v.name.clone()).collect();
                if let Some(previous) = self.enum_variants.insert(e.name.clone(), variants.clone())
                {
                    if previous != variants {
                        self.ambiguous_enums.insert(e.name.clone());
                    }
                }
            }
            AstNode::TraitDecl(t) => {
                self.trait_set.insert(t.name.clone());
                self.trait_methods
                    .extend(t.methods.iter().map(|m| m.name.clone()));
            }
            AstNode::UnionDecl(u) => {
                self.union_set.insert(u.name.clone());
            }
            AstNode::ImplBlock(imp) => {
                for m in &imp.methods {
                    self.collect_methods(&imp.target_type, m);
                }
            }
            AstNode::MethodDecl(m) => {
                self.collect_methods(&m.receiver_type, m);
            }
            // 顶层全局变量/常量：类型 = 注解，否则字面量直推，否则未知
            AstNode::VarDecl(d) if d.name != "_" => {
                let t: Inferred = d
                    .type_annotation
                    .clone()
                    .or_else(|| d.initializer.as_deref().and_then(literal_direct_type));
                self.global_var.insert(d.name.clone(), t);
            }
            _ => {}
        }
    }

    // =====================================================================
    // 检查 pass
    // =====================================================================

    fn check_program(&mut self, p: &Program) {
        // 每个文件重建导入环境（导入是文件作用域）
        self.current_pkg = p.package_name.clone();
        self.mod_alias.clear();
        self.pkg_aliases.clear();
        self.opaque_aliases.clear();
        self.imported_syms.clear();
        for imp in &p.imports {
            let first_seg = match imp.module_path.first() {
                Some(s) => s.as_str(),
                None => continue,
            };
            let last_seg = imp.module_path.last().cloned().unwrap_or_default();
            if first_seg == "标准库" {
                // `导入 标准库.JSON 作为 J` → J 与 JSON 都解析到注册表模块
                let alias = imp.alias.clone().unwrap_or_else(|| last_seg.clone());
                self.mod_alias.insert(alias, last_seg.clone());
                self.mod_alias.entry(last_seg.clone()).or_insert(last_seg);
            } else {
                // 用户包 / qi_packages / 相对导入：别名与全路径都记为不透明模块
                if let Some(items) = &imp.items {
                    for it in items {
                        self.imported_syms.insert(it.clone());
                    }
                }
                let full_path = imp.module_path.join(".");
                let alias = imp.alias.clone().unwrap_or_else(|| last_seg.clone());
                self.pkg_aliases.insert(alias.clone(), full_path.clone());
                self.opaque_aliases.insert(alias);
                self.opaque_aliases.insert(full_path);
            }
        }

        self.scope.clear();
        self.lit_vars.clear();
        self.push_scope();
        for stmt in &p.statements {
            self.walk_stmt(stmt);
        }
        self.pop_scope();
    }

    // ---------------------------------------------------------------------
    // 作用域与符号解析
    // ---------------------------------------------------------------------

    fn push_scope(&mut self) {
        self.scope.push(HashMap::new());
        self.lit_vars.push(HashSet::new());
        self.const_set.push(HashSet::new());
    }
    fn pop_scope(&mut self) {
        self.scope.pop();
        self.lit_vars.pop();
        self.const_set.pop();
    }
    fn bind_var(&mut self, name: &str, t: Inferred) {
        if let Some(top) = self.scope.last_mut() {
            top.insert(name.to_string(), t);
        }
        // 新绑定默认非字面量/非常量（同层重入声明清旧标记；标记由调用方随后补）
        if let Some(top) = self.lit_vars.last_mut() {
            top.remove(name);
        }
        if let Some(top) = self.const_set.last_mut() {
            top.remove(name);
        }
    }

    /// 名字是否解析到「常量绑定」（按最近绑定层判定；遮蔽正确性同 是字面量变量）。
    fn is_const_var(&self, name: &str) -> bool {
        for (i, s) in self.scope.iter().enumerate().rev() {
            if s.contains_key(name) {
                return self
                    .const_set
                    .get(i)
                    .map(|m| m.contains(name))
                    .unwrap_or(false);
            }
        }
        false
    }

    /// 在名字的**绑定层**上打/清「字面量来源」标记（遮蔽正确性）。
    /// 顶层（文件作用域，即全局变量）不追踪——跨函数赋值顺序不可知。
    fn mark_literal_var(&mut self, name: &str, on: bool) {
        for (i, s) in self.scope.iter().enumerate().rev() {
            if s.contains_key(name) {
                if i == 0 {
                    return; // 顶层全局：不标记（clear 也无标记可清）
                }
                if let Some(m) = self.lit_vars.get_mut(i) {
                    if on {
                        m.insert(name.to_string());
                    } else {
                        m.remove(name);
                    }
                }
                return;
            }
        }
    }

    /// 名字是否解析到「字面量来源变量」（按最近绑定层判定）。
    fn is_literal_var(&self, name: &str) -> bool {
        for (i, s) in self.scope.iter().enumerate().rev() {
            if s.contains_key(name) {
                return self
                    .lit_vars
                    .get(i)
                    .map(|m| m.contains(name))
                    .unwrap_or(false);
            }
        }
        false
    }

    /// 值是否是「字面量来源」：字面量本身、由字面量组合出的表达式，或
    /// 解析到「由字面量初始化且未被非字面量覆写」的局部变量。
    /// 家族类型比对**只对字面量来源的值**报错——绿码里大量存在「句柄惯用法」
    /// （字符串描述符存进 整数 变量、再当句柄传参），codegen 以 ptr↔i64 协调
    /// 放行；只有字面量（或其确定载体）直怼错类型才是有把握的真错。
    /// 形参是标量（字符串/数值/容器），实参是**本单元声明过的结构体** —— 必错。
    ///
    /// 只认已声明的结构体名：泛型参数 T、没见过的名字（可能是别的包的类型别名）
    /// 一律放过，宁可漏报也不误报。
    pub(super) fn check_struct_fed_to_scalar(
        &self,
        formal_params: &TypeNode,
        args: &TypeNode,
    ) -> bool {
        let formal_family = type_family(formal_params);
        if formal_family == TypeFamily::Silent {
            return false;
        }
        match args {
            TypeNode::CustomType(nm) => {
                is_known_struct_name(nm, &self.struct_table, &self.current_type_params)
            }
            _ => false,
        }
    }

    /// 上一条的反面：目标位置要**本单元声明过的结构体**，给的却是标量 —— 必错，
    /// 而且比上一条更危险：运行时把字符串内容当字段指针读，进程段错误。真事：
    /// `页面框("标题", 渲染块(HTML { … }))`，形参是 HTML块，实参是 字符串，
    /// 注册中心一有人打开登录页就崩。跟来源有没有把握无关，一律报。
    pub(super) fn report_scalar_fed_to_struct(
        &mut self,
        target: &TypeNode,
        actual: &TypeNode,
        place: impl FnOnce() -> String,
        value_label: &str,
        span: crate::lexer::Span,
    ) -> bool {
        let TypeNode::CustomType(nm) = target else {
            return false;
        };
        // 整数族沉默：结构体指针存进 整数 变量再传，是能跑的历史写法（句柄惯用法）。
        let is_handle_like = matches!(
            actual,
            TypeNode::BasicType(
                BasicType::Int | BasicType::Long | BasicType::Short | BasicType::Byte
            )
        );
        if is_handle_like
            || type_family(actual) == TypeFamily::Silent
            || !is_known_struct_name(nm, &self.struct_table, &self.current_type_params)
        {
            return false;
        }
        self.report(TypeError::TypeMismatch {
            expected: format!("{} {}", place(), format_type_display(target)),
            actual: format!(
                "{}却是 {}{}",
                value_label,
                format_type_display(actual),
                NEEDS_STRUCT_NOTE
            ),
            span,
        });
        true
    }

    pub(super) fn is_literal_origin(&self, node: &AstNode) -> bool {
        match node {
            AstNode::LiteralExpr(_)
            | AstNode::FormatStringExpr(_)
            | AstNode::ArrayLiteralExpr(_) => true,
            AstNode::StringConcatExpr(sc) => {
                self.is_literal_origin(&sc.left) || self.is_literal_origin(&sc.right)
            }
            AstNode::UnaryExpr(u) => self.is_literal_origin(&u.operand),
            AstNode::BinaryExpr(b) => {
                self.is_literal_origin(&b.left) && self.is_literal_origin(&b.right)
            }
            AstNode::IdentExpr(id) => self.is_literal_var(&id.name),
            // 模块限定的注册表调用，返回类型是**具体值类型**（字符串/浮点/布尔）
            // 时也算可信来源：这个类型来自注册表标注，跟字面量一样确定。
            // 整数返回不算 —— 那是句柄语义（列表句柄/连接句柄…），存进什么
            // 变量都是惯用法。没有这一条，`变量 n: 整数 = 数据库.执行参数(…)`
            // 因为「初值不是字面量」直接跳过比对，改对返回类型映射也白改。
            AstNode::CallExpr(call) => call
                .module_qualifier
                .as_deref()
                .map(|q| self.is_concrete_registry_ret(q, &call.callee))
                .unwrap_or(false),
            // 点号形式（数据库.执行参数(…)）解析成方法调用：接收者是裸标识符
            // 且不是变量时，就是模块限定调用（与 限定调用 的判定一致）
            AstNode::MethodCallExpr(mc) => {
                if let AstNode::IdentExpr(id) = mc.object.as_ref() {
                    let is_var = self.lookup_local(&id.name).is_some()
                        || self.global_var.contains_key(&id.name);
                    !is_var && self.is_concrete_registry_ret(&id.name, &mc.method_name)
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// 无副作用版的「这个模块限定调用返回具体值类型吗」。
    /// 不能复用 推断表达式 —— 那个会顺手报实参的错（&mut + 重复报）。
    fn is_concrete_registry_ret(&self, qual_name: &str, fn_name: &str) -> bool {
        let module = self
            .mod_alias
            .get(qual_name)
            .cloned()
            .unwrap_or_else(|| qual_name.to_string());
        let Some((_, ret)) = registry_sig(Some(&module), fn_name.trim_start_matches(':')) else {
            return false;
        };
        // 整数也算可信来源。这一条原来把整数排除在外，理由跟 注册表返回保守
        // 那儿一样（「整数返回是句柄语义」），而全语料实验证明那条顾虑在
        // 返回类型这一侧不成立 —— 句柄存进 整数 变量，整数对整数不冲突。
        // 时间.年() 返回的是年份，`变量 岁: 字符串 = 时间.年(t)` 必错。
        matches!(
            registry_ret_conservative(&ret),
            Some(TypeNode::BasicType(
                BasicType::String | BasicType::Float | BasicType::Bool | BasicType::Int
            ))
        )
    }

    fn lookup_local(&self, name: &str) -> Option<&Inferred> {
        self.scope.iter().rev().find_map(|s| s.get(name))
    }

    /// 名字是否可解析为「某种已知实体」（不含局部变量）——用于沉默判定。
    fn is_known_non_var_entity(&self, name: &str) -> bool {
        self.fn_table.contains_key(name)
            || self.struct_table.contains_key(name)
            || self.type_aliases_flat.contains_key(name)
            || self.enum_table.contains_key(name)
            || self.variant_owner.contains_key(name)
            || self.trait_set.contains(name)
            || self.union_set.contains(name)
            || self.mod_alias.contains_key(name)
            || self.opaque_aliases.contains(name)
            || self.imported_syms.contains(name)
            || self.pkg_names.contains(name)
            || self.current_type_params.contains(name)
            || stdlib_registry().has_module(name)
            || stdlib_registry().has_module(&format!("标准库.{}", name))
    }

    /// 表达式位置的标识符解析。`要报错=false` 用于接收者等可能是模块名的位置。
    fn resolve_ident(&mut self, id: &IdentifierExpression, should_error: bool) -> Inferred {
        if let Some(t) = self.lookup_local(&id.name) {
            return t.clone();
        }
        if let Some(t) = self.global_var.get(&id.name) {
            return t.clone();
        }
        // 裸枚举变体当值用 → 枚举类型
        if let Some(enum_name) = self.variant_owner.get(&id.name) {
            return Some(TypeNode::CustomType(enum_name.clone()));
        }
        if self.is_known_non_var_entity(&id.name) {
            return None; // 函数当值/类型名/模块名/导入符号 → 未知但合法
        }
        // 内建常量/类名兜底（未来::就绪 等静态接收者、裸 没有 构造子、空值字面量等）
        if matches!(
            id.name.as_str(),
            "未来" | "通道" | "选项" | "结果" | "空值" | "没有" | "_"
        ) {
            return None;
        }
        // 中文属格成员访问：`自身的姓名` / `客人的年龄` / `列表的长度` / `姓名的字数` / `颜色的红`
        if let Some(inferred) = self.resolve_possessive_ident(&id.name) {
            return inferred;
        }
        if should_error {
            self.report(TypeError::UndefinedVariable {
                name: id.name.clone(),
                span: id.span,
            });
        }
        None
    }

    /// 语义层的中文属格解析：把未直接命中的 `甲的乙` / `甲的乙的丙` 按作用域变量和字段表展开。
    fn resolve_possessive_ident(&self, name: &str) -> Option<Inferred> {
        if !name.contains('的') {
            return None;
        }
        let de_len = '的'.len_utf8();
        for (pos, ch) in name.char_indices() {
            if ch != '的' || pos == 0 {
                continue;
            }
            let head = &name[..pos];
            let rest = &name[pos + de_len..];
            if rest.is_empty() {
                continue;
            }
            if let Some(root_ty_opt) = self
                .lookup_local(head)
                .or_else(|| self.global_var.get(head))
            {
                if let Some(root_ty) = root_ty_opt {
                    if let Some(res) = self.resolve_possessive_type_tail(root_ty, rest) {
                        return Some(res);
                    }
                } else {
                    // 变量类型未知（如模式绑定/不透明导入）时放行明确属性名或全局已知结构体字段名
                    if matches!(rest, "长度" | "字节数" | "字数" | "为空")
                        || self
                            .struct_by_pkg
                            .values()
                            .any(|s| s.field.iter().any(|f| f.name == rest))
                    {
                        return Some(None);
                    }
                }
            }
            if self.lookup_local(head).is_none()
                && !self.global_var.contains_key(head)
                && self
                    .enum_table
                    .get(head)
                    .is_some_and(|vs| vs.contains(rest))
            {
                return Some(Some(TypeNode::CustomType(head.to_string())));
            }
        }
        None
    }

    /// 按包上下文解析类型别名（支持 `包.别名`、当前包、全局无歧义回退）。
    fn lookup_type_alias(&self, name: &str) -> Option<&TypeNode> {
        if let Some((qual, bare)) = name.rsplit_once('.') {
            let mut cands: Vec<String> = Vec::new();
            let mut push_uniq = |s: &str| {
                if !s.is_empty() && !cands.iter().any(|x| x == s) {
                    cands.push(s.to_string());
                }
            };
            if let Some(target) = self.pkg_aliases.get(qual) {
                push_uniq(target);
                if let Some(last) = target.rsplit('.').next() {
                    push_uniq(last);
                }
                if let Some(first) = target.split('.').next() {
                    push_uniq(first);
                }
            }
            push_uniq(qual);
            for c in &cands {
                if let Some(t) = self
                    .type_aliases_by_pkg
                    .get(&(Some(c.clone()), bare.to_string()))
                {
                    return Some(t);
                }
            }
            for c in &cands {
                let prefix = format!("{}.", c);
                let mut matched: Option<&TypeNode> = None;
                let mut ambiguous = false;
                for ((pkg_opt, aname), target) in &self.type_aliases_by_pkg {
                    if aname == bare {
                        if let Some(pkg) = pkg_opt {
                            if pkg.starts_with(&prefix) {
                                if matched.is_some() {
                                    ambiguous = true;
                                    break;
                                }
                                matched = Some(target);
                            }
                        }
                    }
                }
                if !ambiguous {
                    if let Some(t) = matched {
                        return Some(t);
                    }
                }
            }
            if !self.type_alias_ambiguous.contains(bare) {
                return self.type_aliases_flat.get(bare);
            }
            return None;
        }
        if let Some(t) = self
            .type_aliases_by_pkg
            .get(&(self.current_pkg.clone(), name.to_string()))
        {
            return Some(t);
        }
        if self.type_alias_ambiguous.contains(name) {
            return None;
        }
        self.type_aliases_flat.get(name)
    }

    /// 按包上下文解析结构体信息（支持 `包名.结构体` / `别名.结构体` 与跨包同名消歧，以及结构体类型别名）。
    fn lookup_struct_info(&self, name: &str) -> Option<&StructInfo> {
        self.lookup_struct_info_depth(name, 0)
    }

    fn lookup_struct_info_depth(&self, name: &str, depth: usize) -> Option<&StructInfo> {
        if depth > 16 {
            return None;
        }
        if let Some((qual, bare)) = name.rsplit_once('.') {
            let mut cands: Vec<String> = Vec::new();
            let mut push_uniq = |s: &str| {
                if !s.is_empty() && !cands.iter().any(|x| x == s) {
                    cands.push(s.to_string());
                }
            };
            if let Some(target) = self.pkg_aliases.get(qual) {
                push_uniq(target);
                if let Some(last) = target.rsplit('.').next() {
                    push_uniq(last);
                }
                if let Some(first) = target.split('.').next() {
                    push_uniq(first);
                }
            }
            push_uniq(qual);
            for c in &cands {
                if let Some(info) = self.struct_by_pkg.get(&(Some(c.clone()), bare.to_string())) {
                    return Some(info);
                }
            }
            for c in &cands {
                let prefix = format!("{}.", c);
                let mut matched: Option<&StructInfo> = None;
                let mut ambiguous = false;
                for ((pkg_opt, sname), info) in &self.struct_by_pkg {
                    if sname == bare {
                        if let Some(pkg) = pkg_opt {
                            if pkg.starts_with(&prefix) {
                                if matched.is_some() {
                                    ambiguous = true;
                                    break;
                                }
                                matched = Some(info);
                            }
                        }
                    }
                }
                if !ambiguous {
                    if let Some(info) = matched {
                        return Some(info);
                    }
                }
            }
            if !self.struct_ambiguous.contains(bare) {
                if let Some(info) = self.struct_table.get(bare) {
                    return Some(info);
                }
            }
            if let Some(TypeNode::CustomType(target)) = self.lookup_type_alias(name) {
                return self.lookup_struct_info_depth(target, depth + 1);
            }
            return None;
        }
        if let Some(info) = self
            .struct_by_pkg
            .get(&(self.current_pkg.clone(), name.to_string()))
        {
            return Some(info);
        }
        if !self.struct_ambiguous.contains(name) {
            if let Some(info) = self.struct_table.get(name) {
                return Some(info);
            }
        }
        if let Some(TypeNode::CustomType(target)) = self.lookup_type_alias(name) {
            return self.lookup_struct_info_depth(target, depth + 1);
        }
        None
    }

    fn lookup_possessive_type_member(&self, ty: &TypeNode, member: &str) -> Option<Inferred> {
        match ty {
            TypeNode::CustomType(nm) => {
                let info = self.lookup_struct_info(nm)?;
                let f = info.field.iter().find(|f| f.name == member)?;
                Some(self.resolve_type_node(&f.type_annotation))
            }
            TypeNode::ArrayType(_) | TypeNode::ListType(_) | TypeNode::DictType(_)
                if member == "长度" =>
            {
                Some(Some(TypeNode::BasicType(BasicType::Int)))
            }
            TypeNode::BasicType(BasicType::String) => match member {
                "长度" | "字节数" | "字数" => {
                    Some(Some(TypeNode::BasicType(BasicType::Int)))
                }
                "为空" => Some(Some(TypeNode::BasicType(BasicType::Bool))),
                _ => None,
            },
            _ => None,
        }
    }

    fn resolve_possessive_type_tail(&self, base_ty: &TypeNode, rest: &str) -> Option<Inferred> {
        if let Some(ft) = self.lookup_possessive_type_member(base_ty, rest) {
            return Some(ft);
        }
        let de_len = '的'.len_utf8();
        for (pos, ch) in rest.char_indices() {
            if ch != '的' || pos == 0 {
                continue;
            }
            let seg = &rest[..pos];
            let tail = &rest[pos + de_len..];
            if tail.is_empty() {
                continue;
            }
            if let Some(Some(next_ty)) = self.lookup_possessive_type_member(base_ty, seg) {
                if let Some(res) = self.resolve_possessive_type_tail(&next_ty, tail) {
                    return Some(res);
                }
            }
        }
        None
    }

    /// 类型注解 → 推断：涉及当前泛型类型参数的注解视为未知；递归展开类型别名（深度上限 16 防环）。
    fn resolve_type_node(&self, t: &TypeNode) -> Inferred {
        self.resolve_type_node_depth(t, 0)
    }

    fn resolve_type_node_depth(&self, t: &TypeNode, depth: usize) -> Inferred {
        if depth > 16 || self.contains_type_param(t) {
            return None;
        }
        match t {
            TypeNode::CustomType(name) => {
                if let Some(target) = self.lookup_type_alias(name) {
                    self.resolve_type_node_depth(target, depth + 1)
                } else {
                    Some(t.clone())
                }
            }
            TypeNode::ArrayType(a) => {
                let elem = self.resolve_type_node_depth(&a.element_type, depth)?;
                Some(TypeNode::ArrayType(ArrayType {
                    element_type: Box::new(elem),
                    size: a.size,
                }))
            }
            TypeNode::ListType(l) => {
                let elem = self.resolve_type_node_depth(&l.element_type, depth)?;
                Some(TypeNode::ListType(ListType {
                    element_type: Box::new(elem),
                }))
            }
            TypeNode::SetType(s) => {
                let elem = self.resolve_type_node_depth(&s.element_type, depth)?;
                Some(TypeNode::SetType(SetType {
                    element_type: Box::new(elem),
                }))
            }
            TypeNode::OptionType(o) => {
                let inner = self.resolve_type_node_depth(&o.inner_type, depth)?;
                Some(TypeNode::OptionType(OptionType {
                    inner_type: Box::new(inner),
                }))
            }
            TypeNode::ResultType(r) => {
                let ok = self.resolve_type_node_depth(&r.ok_type, depth)?;
                let err = self.resolve_type_node_depth(&r.err_type, depth)?;
                Some(TypeNode::ResultType(ResultType {
                    ok_type: Box::new(ok),
                    err_type: Box::new(err),
                }))
            }
            TypeNode::DictType(d) => {
                let k = self.resolve_type_node_depth(&d.key_type, depth)?;
                let v = self.resolve_type_node_depth(&d.value_type, depth)?;
                Some(TypeNode::DictType(DictionaryType {
                    key_type: Box::new(k),
                    value_type: Box::new(v),
                }))
            }
            TypeNode::ChannelType(c) => {
                let elem = self.resolve_type_node_depth(&c.element_type, depth)?;
                Some(TypeNode::ChannelType(ChannelType {
                    element_type: Box::new(elem),
                }))
            }
            TypeNode::FutureType(inner) => {
                let resolved = self.resolve_type_node_depth(inner, depth)?;
                Some(TypeNode::FutureType(Box::new(resolved)))
            }
            TypeNode::FnType(f) => {
                let mut params = Vec::with_capacity(f.parameters.len());
                for p in &f.parameters {
                    params.push(self.resolve_type_node_depth(p, depth)?);
                }
                let ret = self.resolve_type_node_depth(&f.return_type, depth)?;
                Some(TypeNode::FnType(FunctionType {
                    parameters: params,
                    return_type: Box::new(ret),
                }))
            }
            TypeNode::TupleType(elems) => {
                let mut resolved = Vec::with_capacity(elems.len());
                for e in elems {
                    resolved.push(self.resolve_type_node_depth(e, depth)?);
                }
                Some(TypeNode::TupleType(resolved))
            }
            TypeNode::GenericType(g) => {
                let mut args = Vec::with_capacity(g.type_arguments.len());
                for a in &g.type_arguments {
                    args.push(self.resolve_type_node_depth(a, depth)?);
                }
                Some(TypeNode::GenericType(GenericType {
                    base_type: g.base_type.clone(),
                    type_arguments: args,
                }))
            }
            _ => Some(t.clone()),
        }
    }

    fn contains_type_param(&self, t: &TypeNode) -> bool {
        if self.current_type_params.is_empty() {
            return false;
        }
        match t {
            TypeNode::CustomType(n) => self.current_type_params.contains(n),
            TypeNode::ArrayType(a) => self.contains_type_param(&a.element_type),
            TypeNode::ListType(l) => self.contains_type_param(&l.element_type),
            TypeNode::SetType(s) => self.contains_type_param(&s.element_type),
            TypeNode::DictType(d) => {
                self.contains_type_param(&d.key_type) || self.contains_type_param(&d.value_type)
            }
            TypeNode::ChannelType(c) => self.contains_type_param(&c.element_type),
            TypeNode::PointerType(p) => self.contains_type_param(&p.target_type),
            TypeNode::RefType(r) => self.contains_type_param(&r.target_type),
            TypeNode::FutureType(inner) => self.contains_type_param(inner),
            TypeNode::OptionType(o) => self.contains_type_param(&o.inner_type),
            TypeNode::ResultType(r) => {
                self.contains_type_param(&r.ok_type) || self.contains_type_param(&r.err_type)
            }
            TypeNode::GenericType(g) => {
                self.current_type_params.contains(&g.base_type)
                    || g.type_arguments.iter().any(|a| self.contains_type_param(a))
            }
            TypeNode::FnType(f) => {
                f.parameters.iter().any(|p| self.contains_type_param(p))
                    || self.contains_type_param(&f.return_type)
            }
            TypeNode::TupleType(elems) => elems.iter().any(|e| self.contains_type_param(e)),
            _ => false,
        }
    }

    // ---------------------------------------------------------------------
    // 语句
    // ---------------------------------------------------------------------

    fn walk_stmt(&mut self, node: &AstNode) {
        match node {
            AstNode::VarDecl(d) => self.check_var_decl(d),
            AstNode::TupleDestructureDecl(td) => {
                self.check_match_value_position(&td.initializer, "元组解构初值", td.span);
                let init_t = self.infer_expr(&td.initializer);
                let elem_types: Vec<Option<TypeNode>> = match init_t {
                    Some(TypeNode::TupleType(elems)) => {
                        elems.iter().map(|t| self.resolve_type_node(t)).collect()
                    }
                    _ => vec![None; td.names.len()],
                };
                for (i, name) in td.names.iter().enumerate() {
                    if name != "_" {
                        let ty = elem_types.get(i).cloned().flatten();
                        self.bind_var(name, ty);
                    }
                }
            }
            AstNode::FnDecl(f) => {
                // 局部（嵌套）函数：名字绑进当前作用域（体内可调）。
                // 顶层函数已进全局函数表 —— 不能再绑成局部变量，否则调用点
                // 会被当成「函数值间接调用」而跳过元数/类型检查。
                if self.scope.len() > 1 && !self.fn_table.contains_key(&f.name) {
                    self.bind_var(&f.name, None);
                }
                self.check_fn_body(&f.type_params, &f.parameters, &f.return_type, &f.body, None);
                self.check_missing_return("函数", &f.name, &f.return_type, &f.body, f.span);
                // 异步函数必须返回 未来<T>（镜像 codegen 语义规则）
                if f.is_async && !matches!(f.return_type, Some(TypeNode::FutureType(_))) {
                    self.report(TypeError::General {
                        message: format!("函数 `{}`：异步函数必须返回 未来<T>", f.name),
                        span: f.span,
                    });
                }
            }
            AstNode::ExportFn(ef) => self.walk_stmt(&ef.decl),
            AstNode::StructDecl(s) => {
                for m in &s.methods {
                    self.check_method_body_with_target(m, Some(&s.name));
                }
            }
            AstNode::ImplBlock(imp) => {
                for m in &imp.methods {
                    self.check_method_body_with_target(m, Some(&imp.target_type));
                }
            }
            AstNode::MethodDecl(m) => self.check_method_body_with_target(m, None),
            AstNode::TraitDecl(t) => {
                // 特性默认实现体：接收者环境不完整，宽容起见只走不报（静默检查）
                for m in &t.methods {
                    if let Some(body) = &m.default_body {
                        let start_pos = self.err.len();
                        self.push_scope();
                        self.bind_var("自身", None);
                        for p in &m.parameters {
                            let t = p
                                .type_annotation
                                .as_ref()
                                .and_then(|a| self.resolve_type_node(a));
                            self.bind_var(&p.name, t);
                        }
                        for stmt in body {
                            self.walk_stmt(stmt);
                        }
                        self.pop_scope();
                        self.err.truncate(start_pos); // 默认体报错全部丢弃（沉默）
                    }
                }
            }
            AstNode::EnumDecl(_)
            | AstNode::TypeAliasDecl(_)
            | AstNode::UnionDecl(_)
            | AstNode::ExternDecl(_)
            | AstNode::BreakStmt(_)
            | AstNode::ContinueStmt(_) => {}
            AstNode::IfStmt(s) => {
                self.infer_expr(&s.condition);
                self.push_scope();
                for st in &s.then_branch {
                    self.walk_stmt(st);
                }
                self.pop_scope();
                if let Some(e) = &s.else_branch {
                    self.push_scope();
                    self.walk_stmt(e);
                    self.pop_scope();
                }
            }
            AstNode::WhileStmt(s) => {
                self.infer_expr(&s.condition);
                self.push_scope();
                for st in &s.body {
                    self.walk_stmt(st);
                }
                self.pop_scope();
            }
            AstNode::LoopStmt(s) => {
                self.push_scope();
                for st in &s.body {
                    self.walk_stmt(st);
                }
                self.pop_scope();
            }
            AstNode::ForStmt(s) => self.check_for_stmt(s),
            AstNode::ReturnStmt(s) => self.check_return_stmt(s),
            AstNode::BlockStmt(s) => {
                self.push_scope();
                for st in &s.statements {
                    self.walk_stmt(st);
                }
                self.pop_scope();
            }
            AstNode::ExprStmt(s) => {
                self.infer_expr(&s.expression);
            }
            AstNode::DeferStmt(d) => {
                self.push_scope();
                for st in &d.body {
                    self.walk_stmt(st);
                }
                self.pop_scope();
            }
            AstNode::TryStmt(s) => {
                self.push_scope();
                for st in &s.try_body {
                    self.walk_stmt(st);
                }
                self.pop_scope();
                for c in &s.catch_clauses {
                    self.push_scope();
                    if let Some(v) = &c.error_var {
                        self.bind_var(v, None); // 错误值类型不定 → 未知
                    }
                    for st in &c.body {
                        self.walk_stmt(st);
                    }
                    self.pop_scope();
                }
                if let Some(fin) = &s.finally_body {
                    self.push_scope();
                    for st in fin {
                        self.walk_stmt(st);
                    }
                    self.pop_scope();
                }
            }
            AstNode::ThrowStmt(s) => {
                self.infer_expr(&s.expression);
            }
            // 其余（表达式直接当语句等）→ 走表达式推断
            other => {
                self.infer_expr(other);
            }
        }
    }

    fn check_var_decl(&mut self, d: &VariableDeclaration) {
        // `C整数` / `C无符号整数` 是给 `外部` 块标 C 侧 32 位用的，别处写了不会变成
        // 32 位类型，只会静默退化成 整数 —— 名字骗人，所以在这里挡住。
        if let Some(TypeNode::CustomType(nm)) = d.type_annotation.as_ref() {
            if nm == "C整数" || nm == "C无符号整数" {
                self.report(TypeError::InvalidOperation {
                    operation: format!("把 `{}` 当普通类型用", nm),
                    type_name: format!(
                        "`{}` 只能写在 `外部` 块的签名里（标明 C 那边是 32 位）。\
                         普通变量请用 整数",
                        nm
                    ),
                    span: d.span,
                });
            }
        }
        if let Some(init) = d.initializer.as_deref() {
            self.check_match_value_position(init, &format!("变量 `{}` 的初值", d.name), d.span);
        }
        let decl_ty: Inferred = d
            .type_annotation
            .as_ref()
            .and_then(|t| self.resolve_type_node(t));
        let init_ty: Inferred = d.initializer.as_deref().and_then(|e| match (e, &decl_ty) {
            (AstNode::ClosureExpr(cl), Some(TypeNode::FnType(ft))) => {
                let expected_params: Vec<Inferred> = ft
                    .parameters
                    .iter()
                    .map(|p| self.resolve_type_node(p))
                    .collect();
                let expected_ret = self.resolve_type_node(&ft.return_type);
                self.check_closure_with_expected(cl, &expected_params, expected_ret)
            }
            _ => self.infer_expr(e),
        });
        let reportable = d
            .initializer
            .as_deref()
            .map(|e| self.is_literal_origin(e))
            .unwrap_or(false);
        if let (Some(dt), Some(it)) = (&decl_ty, &init_ty) {
            self.report_scalar_fed_to_struct(
                dt,
                it,
                || format!("变量 `{}` 声明为", d.name),
                "初值",
                d.span,
            );
        }
        if let (Some(dt), Some(it), true) = (&decl_ty, &init_ty, reportable) {
            if !families_compatible(dt, it) {
                self.report(TypeError::TypeMismatch {
                    expected: format!("变量 `{}` 声明为 {}", d.name, format_type_display(dt)),
                    actual: format!("初值却是 {}", format_type_display(it)),
                    span: d.span,
                });
            }
        }
        if d.name != "_" {
            self.bind_var(&d.name, decl_ty.or(init_ty));
            if reportable {
                self.mark_literal_var(&d.name, true); // 字面量初始化 → 变量成为字面量来源载体
            }
            if !d.is_mutable {
                if let Some(top) = self.const_set.last_mut() {
                    top.insert(d.name.clone());
                }
            }
        }
    }

    fn check_for_stmt(&mut self, s: &ForStatement) {
        if let Some(val_var) = &s.value_variable {
            let (k_ty, v_ty) = match self.infer_expr(&s.range) {
                Some(TypeNode::DictType(d)) => (
                    self.resolve_type_node(&d.key_type),
                    self.resolve_type_node(&d.value_type),
                ),
                Some(TypeNode::ArrayType(a)) => (
                    Some(TypeNode::BasicType(BasicType::Int)),
                    self.resolve_type_node(&a.element_type),
                ),
                Some(TypeNode::ListType(l)) => (
                    Some(TypeNode::BasicType(BasicType::Int)),
                    self.resolve_type_node(&l.element_type),
                ),
                Some(TypeNode::BasicType(BasicType::String)) => (
                    Some(TypeNode::BasicType(BasicType::Int)),
                    Some(TypeNode::BasicType(BasicType::String)),
                ),
                _ => (None, None),
            };
            self.push_scope();
            if s.variable != "_" {
                self.bind_var(&s.variable, k_ty);
            }
            if val_var != "_" {
                self.bind_var(val_var, v_ty);
            }
            for st in &s.body {
                self.walk_stmt(st);
            }
            self.pop_scope();
            return;
        }
        let elem_ty: Inferred = match s.range.as_ref() {
            // 整数区间：起..止 / 起 到 止 / 起 直到 止
            AstNode::RangeExpr(r) => {
                self.infer_expr(&r.start);
                self.infer_expr(&r.end);
                Some(TypeNode::BasicType(BasicType::Int))
            }
            other => match self.infer_expr(other) {
                Some(TypeNode::ArrayType(a)) => self.resolve_type_node(&a.element_type),
                Some(TypeNode::ListType(l)) => self.resolve_type_node(&l.element_type),
                Some(TypeNode::DictType(d)) => self.resolve_type_node(&d.key_type),
                Some(TypeNode::BasicType(BasicType::String)) => {
                    Some(TypeNode::BasicType(BasicType::String))
                }
                // 流式/未知 → 循环变量未知
                _ => None,
            },
        };
        self.push_scope();
        self.bind_var(&s.variable, elem_ty);
        for st in &s.body {
            self.walk_stmt(st);
        }
        self.pop_scope();
    }

    fn check_return_stmt(&mut self, s: &ReturnStatement) {
        if let Some(val) = s.value.as_deref() {
            self.check_match_value_position(val, "返回表达式", s.span);
        }
        let val_ty = s.value.as_deref().and_then(|v| self.infer_expr(v));
        if let (Some(decl), Some(actual)) = (self.curr_ret.clone(), val_ty.clone()) {
            let target = match &decl {
                TypeNode::FutureType(inner) => inner.as_ref(),
                t => t,
            };
            self.report_scalar_fed_to_struct(
                target,
                &actual,
                || "函数返回类型声明为".to_string(),
                "返回值",
                s.span,
            );
        }
        // 只对字面量来源的返回值做家族比对（句柄惯用法沉默）
        if !s
            .value
            .as_deref()
            .map(|v| self.is_literal_origin(v))
            .unwrap_or(false)
        {
            return;
        }
        if let (Some(decl), Some(actual)) = (self.curr_ret.clone(), val_ty) {
            // 异步：返回 未来<T> 的函数体内可 `返回 T 的值`（自动装箱）
            let target = match &decl {
                TypeNode::FutureType(inner) => inner.as_ref(),
                t => t,
            };
            // 实际是 未来<…>（转发另一个异步调用）→ 沉默
            if matches!(actual, TypeNode::FutureType(_)) {
                return;
            }
            if !families_compatible(target, &actual) {
                self.report(TypeError::TypeMismatch {
                    expected: format!("函数返回类型声明为 {}", format_type_display(target)),
                    actual: format!("返回值却是 {}", format_type_display(&actual)),
                    span: s.span,
                });
            }
        }
    }

    /// 函数体检查（含泛型环境与返回类型环境的建立/恢复）。
    fn check_fn_body(
        &mut self,
        type_params: &[String],
        params: &[Parameter],
        return_type: &Option<TypeNode>,
        body: &[AstNode],
        receiver: Option<(&str, Inferred)>,
    ) {
        let old_type_params = std::mem::replace(
            &mut self.current_type_params,
            type_params.iter().cloned().collect(),
        );
        let old_ret = self.curr_ret.take();
        self.curr_ret = return_type.as_ref().and_then(|t| self.resolve_type_node(t));

        self.push_scope();
        if let Some((nm, ty_val)) = receiver {
            self.bind_var(nm, ty_val);
        }
        for p in params {
            let t = p
                .type_annotation
                .as_ref()
                .and_then(|a| self.resolve_type_node(a));
            self.bind_var(&p.name, t);
        }
        for st in body {
            self.walk_stmt(st);
        }
        self.pop_scope();

        self.current_type_params = old_type_params;
        self.curr_ret = old_ret;
    }

    fn check_method_body_with_target(
        &mut self,
        m: &MethodDeclaration,
        target_override: Option<&str>,
    ) {
        let target = if m.receiver_type.is_empty() {
            target_override.unwrap_or("")
        } else {
            m.receiver_type.as_str()
        };
        // 接收者类型已知（本单元结构体/枚举/结构体类型别名）→ 绑定具体类型，否则未知
        let resolved_target = if target.is_empty() {
            None
        } else {
            match self.resolve_type_node(&TypeNode::CustomType(target.to_string())) {
                Some(TypeNode::CustomType(nm))
                    if self.struct_table.contains_key(&nm) || self.enum_table.contains_key(&nm) =>
                {
                    Some(TypeNode::CustomType(nm))
                }
                _ if self.lookup_struct_info(target).is_some()
                    || self.enum_table.contains_key(target) =>
                {
                    Some(TypeNode::CustomType(target.to_string()))
                }
                _ => None,
            }
        };
        self.check_fn_body(
            &[],
            &m.parameters,
            &m.return_type,
            &m.body,
            Some((m.receiver_name.as_str(), resolved_target)),
        );
        self.check_missing_return("方法", &m.method_name, &m.return_type, &m.body, m.span);
    }
}
