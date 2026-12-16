//! 真类型检查器 —— 作用域符号表 + 变量/函数/结构体/方法类型推断。
//!
//! 这是本次重写的核心：每个表达式都能问出「你是什么类型」，从而降级时
//! 选对 LLVM 指令 / 找到对应方法。检查器收集函数签名、结构体布局、方法签名，
//! 并按块作用域推断变量类型；表达式类型由 `推断表达式类型` 递归求出。
//!
//! 阶段8 关键：接收者可以是**任意表达式**（含上一次方法调用的结果），
//! 因此链式 `创建().放(1).放(2)` 天生可解析 —— 每步返回类型已知。

use super::types::QiType;
use crate::codegen::module_registry::ModuleRegistry;
use crate::parser::ast::{AstNode, BinaryOperator, LiteralValue};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// 函数签名：参数类型 + 返回类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnSignature {
    pub 参数: Vec<QiType>,
    pub 返回: QiType,
}

/// 结构体布局：字段名 → (索引, 类型)，按声明顺序。
/// `包`：声明它的包名 —— 跨包同名结构体（如 Web::应用 vs CLI::应用）各占独立索引，
/// 绝不共享/覆写彼此的字段布局（否则字段读错内存）。
#[derive(Debug, Clone)]
pub struct StructInfo {
    pub 名字: String,
    pub 包: Option<String>,
    pub 字段名: Vec<String>,
    pub 字段类型: Vec<QiType>,
    /// 字段默认值（与 字段名/字段类型 逐位对齐）：常量字面量 AstNode，无默认为 None。
    /// 生成结构体字面量 时用于填充「未显式提供且无 spread 覆盖」的字段。
    pub 字段默认: Vec<Option<crate::parser::ast::AstNode>>,
    /// 字段 `@描述("...")` 注解（与 字段名 对齐），供 `询问schema` / `询问字段说明` 使用。
    pub 字段描述: Vec<Option<String>>,
    /// 字段 `@可选` 注解（与 字段名 对齐），为 true 时在 schema `required` 中省略。
    pub 字段可选: Vec<bool>,
    /// 弱引用字段标志（与 字段名 对齐）：true 时不增减强引用计数且不计入循环引用图。
    pub 字段弱: Vec<bool>,
}

/// 编译期函数/工具元数据（由 `@工具("...")` / `@描述("...")` / `@只读` / `@需审批` / `@禁止` 与参数注解填充）。
#[derive(Debug, Clone, Default)]
pub struct FnMetadata {
    pub 描述: Option<String>,
    /// 风险等级：0=只读（默认/@只读），1=需审批（@需审批），2=禁止（@禁止）
    pub 风险: i64,
    pub 参数描述: Vec<Option<String>>,
    pub 参数可选: Vec<bool>,
}

impl StructInfo {
    /// 字段索引 + 类型。防御：字段名/字段类型 长度不一致时返回 None（交上层报编译错误），
    /// 绝不越界 panic。
    pub fn lookup_field(&self, name: &str) -> Option<(u32, QiType)> {
        let i = self.字段名.iter().position(|f| f == name)?;
        let t = self.字段类型.get(i).copied()?;
        Some((i as u32, t))
    }
}

/// 枚举变体信息：变体名 + tag（声明序号）+ 载荷类型列表（空=无载荷）。
#[derive(Debug, Clone)]
pub struct EnumVariantInfo {
    pub 名字: String,
    pub tag: i64,
    pub 载荷: Vec<QiType>,
}

/// 枚举布局：变体表 + 装箱标志。任一变体带载荷 ⇒ 装箱（堆指针，槽0=tag，槽1..=载荷）。
/// `包`：声明包（跨包同名枚举各占独立索引，与结构体同款）。
#[derive(Debug, Clone)]
pub struct EnumInfo {
    pub 名字: String,
    pub 包: Option<String>,
    pub 变体: Vec<EnumVariantInfo>,
    pub 装箱: bool,
    /// 装箱时最大载荷槽数（分配 (1+最大载荷槽)*8 字节）。
    pub 最大载荷槽: usize,
}

impl EnumInfo {
    /// 按变体名查 (tag, 载荷)。
    pub fn lookup_variant(&self, name: &str) -> Option<&EnumVariantInfo> {
        self.变体.iter().find(|v| v.名字 == name)
    }
}

/// 用户泛型枚举模板：`枚举 盒装<T> { 满(T), 空盒 }`。
/// 变体载荷存 AST TypeNode（含 T 占位），实例化时按 T→实参 绑定解析。
#[derive(Debug, Clone)]
pub struct GenericEnumTemplate {
    pub 类型参数: Vec<String>,
    /// (变体名, 载荷 TypeNode 列表)
    pub 变体: Vec<(String, Vec<crate::parser::ast::TypeNode>)>,
}

/// 用户泛型结构体模板：`类型 对<T> { T 左; T 右; }`。
#[derive(Debug, Clone)]
pub struct GenericStructTemplate {
    pub 类型参数: Vec<String>,
    /// (字段名, 字段 TypeNode, 是否弱引用)
    pub 字段: Vec<(String, crate::parser::ast::TypeNode, bool)>,
}

/// 用户泛型函数模板：AST 原样存档 + 声明包（实例体在末尾统一合成时还原包上下文）。
/// `约束`：与 声明.type_params 逐位对齐的特性约束（`<T: 可比较>` → Some("可比较")）。
#[derive(Clone)]
pub struct GenericFnTemplate {
    pub 声明: crate::parser::ast::FunctionDeclaration,
    pub 包: Option<String>,
    pub 约束: Vec<Option<String>>,
}

/// 特性信息：方法签名表（含默认体 AST，供实现块合成缺省方法）。
/// v1 特性名全局共享（跨包不消歧，与泛型模板同款）。
#[derive(Clone)]
pub struct TraitInfo {
    pub 方法: Vec<crate::parser::ast::TraitMethod>,
}

/// 泛型实例名嵌套深度上限（`盒装$盒装$…` 中 `$` 的个数）。
/// 递归泛型（盒<盒<T>>）的无限展开防护。
const MAX_GENERIC_DEPTH: usize = 8;

/// 外部块里 32 位整数位置的符号性：C 的 `int` 与 `unsigned int`。
///
/// 只在 `外部` 块的类型注解里用得到，写法是类型名 `C整数` / `C无符号整数`。
/// 它们不是关键字 —— 以 ASCII 字母开头，词法上就是普通标识符，走
/// `TypeNode::自定义类型` 那条路，一个保留字都不占。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CIntWidth {
    /// C `int` / `int32_t`：读回来要**符号扩展**，否则 -1 变 4294967295。
    有符号32,
    /// C `unsigned int` / `uint32_t`：零扩展。今天靠"被调方写 32 位寄存器顺带清高位"
    /// 恰好是对的，但那是未指定行为 —— 显式声明成 i32 才是有保证的。
    无符号32,
}

impl CIntWidth {
    /// 类型名 → 宽度。不是这两个名字就返回 None（照常当自定义类型解析）。
    pub fn from_type_name(名: &str) -> Option<Self> {
        match 名 {
            "C整数" => Some(Self::有符号32),
            "C无符号整数" => Some(Self::无符号32),
            _ => None,
        }
    }
}

/// 作用域符号表。函数/结构体/方法签名全局共享；变量类型按块作用域压栈。
#[derive(Default)]
pub struct SymbolTable {
    pub 函数: HashMap<String, FnSignature>,
    /// 包内函数签名：(包名, 函数名) → 该名字的**重载集**（按元数区分的多签名）。
    /// 绝大多数名字只有一个元素；同名不同元数的多定义构成重载。
    /// **只经 `add_package_function` 写入**（它顺带维护下面的反向索引）。
    pub 函数按包: HashMap<(String, String), Vec<FnSignature>>,
    /// 反向索引：函数名 → 定义了它的包（升序、去重）。「某名字在哪些包里有」
    /// 原来每问一次就把 函数按包 整张表扫一遍，而每个调用点都要问 ——
    /// 调用点数 × 函数总数，大包（qi-web + qi-harness）编译时是 IR 生成的热点。
    pub packages_by_function: HashMap<String, Vec<String>>,
    /// 文件私有函数的签名：(包, 文件, 名, 元数) → 签名。
    /// 只有「同包同名同元数已被别的文件占了」的那些才进这儿，见 声明.rs。
    pub 私有签名: HashMap<(String, String, String, usize), FnSignature>,
    /// 结构体注册表：索引即 Qi类型::结构体(idx) 的 idx。
    pub 结构体: Vec<StructInfo>,
    /// (声明包, 结构体名) → 索引。跨包同名结构体各占一条，互不干扰。
    结构体键索引: HashMap<(Option<String>, String), u32>,
    /// 结构体名 → 所有同名索引（无限定名解析的全局唯一性判定 / 歧义诊断用）。
    结构体同名: HashMap<String, Vec<u32>>,
    /// 枚举注册表：索引即 Qi类型::枚举/装箱枚举(idx) 的 idx。
    pub 枚举: Vec<EnumInfo>,
    /// (声明包, 枚举名) → 索引。跨包同名枚举各占一条。
    枚举键索引: HashMap<(Option<String>, String), u32>,
    /// 枚举名 → 所有同名索引（无限定名解析 / 歧义诊断用）。
    枚举同名: HashMap<String, Vec<u32>>,
    /// destructure 导入映射：(使用方包, 符号名) → 来源包名。
    /// `导入 Web::{应用}` 让 使用方 里裸名 `应用` 优先解析到 Web 包
    /// （结构体与函数共用 —— 跨包同名符号靠它消歧）。
    符号导入: HashMap<(Option<String>, String), String>,
    /// 同一使用方对同名符号 destructure 导入了多个来源 → 歧义，禁用导入映射。
    符号导入歧义: HashSet<(Option<String>, String)>,
    /// 方法签名：(结构体索引, 方法名, 元数) → 签名（参数不含接收者）。
    /// 按索引（而非名字）挂 —— 跨包同名结构体的方法互不串位。
    /// 键带元数 —— 同一接收器上同名方法按参数个数重载（与自由函数一致）；
    /// 不带的话第二个同名方法会把第一个的签名覆盖，调用报「缺少第 N 个形参」。
    pub 方法: HashMap<(u32, String, usize), FnSignature>,
    /// 函数默认参数值 AST：函数名 → 每个形参的可选默认值表达式（供调用少传时补齐）。
    pub 函数默认值: HashMap<String, Vec<Option<crate::parser::ast::AstNode>>>,
    /// 函数形参名：函数名 → 形参名列表（签名只存类型，`工具模式` 生成 schema 需要名字）。
    pub 函数参数名: HashMap<String, Vec<String>>,
    /// 函数编译期注解元数据（`工具模式`/`工具描述`/`工具风险` 消费）。
    pub 函数注解: HashMap<String, FnMetadata>,
    /// 变参函数集合：末位形参是 `名字...: T`（签名里已按 数组(T) 登记），
    /// 调用点须把多余尾实参打包成数组后再传。
    pub 函数变参: HashSet<String>,
    /// 外部 C 函数名集合（`外部 "库" { ... }` 声明的）。签名同样存进 函数 表
    /// （供返回类型推断），但调用走 C ABI 专用降级、返回不纳入 ARC。
    pub 外部函数: HashSet<String>,
    /// 外部函数里被标成 32 位的位置：函数名 → (每个形参的可选宽度, 返回值的可选宽度)。
    ///
    /// qi 的 `整数` 是 i64，而 C 的 `int` 只有 32 位 —— 用 i64 原型去接 `int` 返回值，
    /// 读到的是没被写过的高 32 位（`-1` 变 4294967295）。签名在 `函数` 表里仍登记成
    /// `整数`（类型推断毫不知情），只有建原型和调用点查这张表，按 i32 收发再补符号扩展。
    pub 外部c宽度: HashMap<String, (Vec<Option<CIntWidth>>, Option<CIntWidth>)>,
    /// 函数值签名注册表：索引即 Qi类型::函数值(idx) 的 idx。
    pub fn_value_sigs: Vec<FnSignature>,
    /// 顶层函数名 → 其函数值签名索引（登记函数时预填，供「函数名当值」）。
    /// **扁平表，裸名为键** —— 无包程序 / 单文件走它。多包程序靠下面那张按包的表。
    函数值索引表: HashMap<String, u32>,
    /// (包, 函数名) → 函数值签名索引。
    ///
    /// 为什么不能只有扁平那张：它按裸名幂等、先登记的赢，而导入包先于本地模块登记。
    /// 于是「本模块的 删一条(上下文) 当函数值传出去」会拿到 qi-web 里那个
    /// 四参数 删一条 的签名，按元数 4 去 mangle，报「trampoline 目标缺失」。
    /// 名字撞车在跨包场景下是常态（删一条 / 加一条 / 查一下 这种名字谁都会起），
    /// 所以跟 函数按包、结构体键索引 一样按包建键，解析走同一套优先级阶梯。
    函数值索引按包: HashMap<(String, String), u32>,
    /// 当前正在生成的函数所属包名（用于跨包同名函数消歧）。
    pub 当前包: Option<String>,
    作用域: Vec<HashMap<String, QiType>>,
    // ───────── 用户泛型（单态化）─────────
    /// 泛型枚举模板：模板名 → 模板（跨包共享名字，v1 不做同名消歧）。
    pub generic_enum_templates: HashMap<String, GenericEnumTemplate>,
    /// 泛型结构体模板：模板名 → 模板。
    pub generic_struct_templates: HashMap<String, GenericStructTemplate>,
    /// 泛型函数模板：模板名 → 模板 AST。
    pub generic_fn_templates: HashMap<String, GenericFnTemplate>,
    /// 类型参数绑定栈：解析类型 时 `自定义类型("T")` 先查栈顶。
    /// 泛型函数实例体生成期间压该实例的绑定；实例化枚举/结构体模板时临时再压一层。
    类型参数栈: Vec<HashMap<String, QiType>>,
    // ───────── 特性（trait）─────────
    /// 特性注册表：特性名 → 方法签名表（含默认体）。
    pub 特性: HashMap<String, TraitInfo>,
    /// 特性实现注册表：(特性名, 结构体索引) —— `实现 特性X 对于 类型Y` 收集。
    /// 泛型约束 `<T: 特性X>` 单态化时据此校验实参类型。
    pub 特性实现: HashSet<(String, u32)>,
    /// 标准库导入别名 → 真实模块名（`导入 标准库.JSON 作为 J` → J→JSON）。
    ///
    /// 类型推断要用：`{J.获取字符串(状态,"标题")}` 这种别名限定调用，光看注册表
    /// 查不到「J」这个模块，返回类型就成了 未知 —— 表现是 HTML 洞报
    /// 「只接受 字符串、HTML块…」，而你写的明明就是字符串。别名表得跟着进符号表。
    pub 标准库别名: HashMap<String, String>,

    /// 用户包别名 → 导入路径全名。`导入 Web.查询 作为 查` → 查 => "Web.查询"。
    ///
    /// 跟 标准库别名 同一个理由，只是踩的坑更贵：`变量 行 = 查.取一条(q)` 这种
    /// **不带类型注解**的模块限定调用，推断不出返回类型就落到 未知，而 语句.rs
    /// 的兜底会把未知的变量槽定成 **整数** —— 于是一个返回字符串的函数，
    /// 结果被 ptrtoint 成整数存进槽里。再把它喂给 字符串::等于 就是拿整数当
    /// 指针 CStr::from_ptr，段错误。qi-web 自己的 仓储.查找 就是这么坏的。
    pub 包别名: HashMap<String, String>,
}

impl SymbolTable {
    pub fn new() -> Self {
        SymbolTable {
            私有签名: HashMap::new(),
            函数: HashMap::new(),
            函数按包: HashMap::new(),
            packages_by_function: HashMap::new(),
            结构体: Vec::new(),
            结构体键索引: HashMap::new(),
            结构体同名: HashMap::new(),
            枚举: Vec::new(),
            枚举键索引: HashMap::new(),
            枚举同名: HashMap::new(),
            符号导入: HashMap::new(),
            符号导入歧义: HashSet::new(),
            方法: HashMap::new(),
            函数默认值: HashMap::new(),
            函数参数名: HashMap::new(),
            函数注解: HashMap::new(),
            函数变参: HashSet::new(),
            外部函数: HashSet::new(),
            外部c宽度: HashMap::new(),
            fn_value_sigs: Vec::new(),
            函数值索引表: HashMap::new(),
            函数值索引按包: HashMap::new(),
            当前包: None,
            作用域: vec![HashMap::new()],
            generic_enum_templates: HashMap::new(),
            generic_struct_templates: HashMap::new(),
            generic_fn_templates: HashMap::new(),
            类型参数栈: Vec::new(),
            特性: HashMap::new(),
            特性实现: HashSet::new(),
            标准库别名: HashMap::new(),
            包别名: HashMap::new(),
        }
    }

    /// 名字是否为已声明的特性（且不与具体类型撞名 —— 结构体/枚举优先）。
    pub fn is_trait_name(&self, name: &str) -> bool {
        self.特性.contains_key(name)
            && self.struct_index(name).is_none()
            && self.enum_index(name).is_none()
    }

    /// 类型 t 是否实现了特性（仅结构体可实现；其他类型一律否）。
    pub fn type_implements_trait(&self, t: QiType, 特性名: &str) -> bool {
        match t.struct_index() {
            Some(idx) => self.特性实现.contains(&(特性名.to_string(), idx)),
            None => false,
        }
    }

    /// 面向用户报错的类型显示名（结构体给裸名，不带索引前缀）。
    pub fn type_display_name(&self, t: QiType) -> String {
        match t {
            QiType::结构体(i) => self
                .结构体
                .get(i as usize)
                .map(|s| s.名字.clone())
                .unwrap_or_else(|| format!("结构体{}", i)),
            _ => self.type_name(t),
        }
    }

    /// 压入一层类型参数绑定（泛型实例体生成 / 模板实例化期间）。
    pub fn push_type_params(&mut self, 绑定: HashMap<String, QiType>) {
        self.类型参数栈.push(绑定);
    }

    /// 弹出最近一层类型参数绑定。
    pub fn pop_type_params(&mut self) {
        self.类型参数栈.pop();
    }

    /// 栈顶绑定里查类型参数名（只查最近一层 —— 模板实例化时外层函数的 T 不可见）。
    fn lookup_type_param(&self, name: &str) -> Option<QiType> {
        self.类型参数栈.last().and_then(|m| m.get(name)).copied()
    }

    /// destructure 导入的来源包（歧义时 None）。
    pub fn import_source(&self, name: &str) -> Option<&str> {
        let key = (self.当前包.clone(), name.to_string());
        if self.符号导入歧义.contains(&key) {
            return None;
        }
        self.符号导入.get(&key).map(|s| s.as_str())
    }

    /// destructure 导入来源的**候选包名**（按优先级：全路径 → 首段 → … → 末段）。
    ///
    /// 登记的是导入语句的模块路径（如 "Web.账户"），但文件里 `包` 声明与路径
    /// 没有固定关系：qi-web 下同时存在 `包 账户;`（账户.qi）、`包 Web;`
    /// （账户界面.qi）、`包 Web.持久会话;`（持久会话.qi）三种写法，符号真正
    /// 注册在**声明的包**下。曾经只试全路径（重载集 另试首段），漏了末段 ——
    /// `导入 Web.账户::{注册}` 写了也白写，还照样报歧义、且报错建议的正是这个
    /// 写法。这里把路径本身和它的每一段都列为候选，由各解析处逐个试
    /// 「哪个候选真的注册了这个符号」：试不中不误命中，命中即消歧。
    pub fn import_source_candidates(&self, name: &str) -> Vec<String> {
        let Some(src) = self.import_source(name) else {
            return Vec::new();
        };
        let mut v = vec![src.to_string()];
        for 段 in src.split('.') {
            if !v.iter().any(|s| s == 段) {
                v.push(段.to_string());
            }
        }
        v
    }

    /// 这个名字在整个编译单元里是否作为函数/结构体/枚举/枚举变体存在。
    /// 供导入校验用：宁可放行也不误报，只拦「根本不存在」。
    pub fn name_exists_in_any_pkg(&self, name: &str) -> bool {
        if self.函数.contains_key(name) {
            return true;
        }
        if self.packages_by_function.contains_key(name) {
            return true;
        }
        if self.结构体.iter().any(|s| s.名字 == name) {
            return true;
        }
        if self
            .枚举
            .iter()
            .any(|e| e.名字 == name || e.变体.iter().any(|v| v.名字 == name))
        {
            return true;
        }
        // 泛型模板另存一张表（`类型 仓储<实体>` / `枚举 盒装<T>` / 泛型函数）
        if self.generic_struct_templates.contains_key(name)
            || self.generic_enum_templates.contains_key(name)
            || self.generic_fn_templates.contains_key(name)
        {
            return true;
        }
        // 特性名也可被导入
        if self.特性.contains_key(name) {
            return true;
        }
        false
    }

    /// 定义了同名函数的所有包（排序保证确定性；歧义诊断用）。
    /// 候选包中「有接收 实参数 个实参的重载」的那些。
    ///
    /// 跨包同名但元数不同是常态（Web.查询参数(上下文,名) vs 查询.查询参数(库,SQL,参数)），
    /// 只按名字算候选会得出「多包同名 → 歧义」，可实参个数已经能唯一定位了。
    /// 按元数筛完还剩一个就不该报歧义 —— 也让「当前包」串到别处时仍能解析对。
    pub fn fn_candidate_pkgs_by_arity(&self, name: &str, 实参数: usize) -> Vec<String> {
        // 反向索引已按包名升序去重
        self.fn_candidate_pkgs(name)
            .into_iter()
            .filter(|p| {
                self.函数按包
                    .get(&(p.clone(), name.to_string()))
                    .is_some_and(|签名集| 签名集.iter().any(|s| s.参数.len() == 实参数))
            })
            .collect()
    }

    pub fn fn_candidate_pkgs(&self, name: &str) -> Vec<String> {
        self.packages_by_function
            .get(name)
            .cloned()
            .unwrap_or_default()
    }

    /// 往 函数按包 的重载集里加一个签名，并维护 packages_by_function 反向索引。
    pub fn add_package_function(&mut self, pkg: String, name: String, sig: FnSignature) {
        let pkgs = self.packages_by_function.entry(name.clone()).or_default();
        if let Err(pos) = pkgs.binary_search(&pkg) {
            pkgs.insert(pos, pkg.clone());
        }
        self.函数按包.entry((pkg, name)).or_default().push(sig);
    }

    /// 在**指定包**里解析重载集（调用点写了限定名时用，不看当前包）。
    pub fn overload_set_in_pkg(&self, pkg: &str, name: &str) -> Option<&Vec<FnSignature>> {
        self.函数按包.get(&(pkg.to_string(), name.to_string()))
    }

    /// 解析一个函数名对应的**重载集**（同一 (包,名) 下按元数区分的多个签名）：
    /// 1) 当前包内；2) destructure 导入来源包；3) 全局唯一定义包。
    /// 多包同名且无法定位 → None（不随机挑 —— 调用处按未定义/歧义报错）。
    pub fn overload_set(&self, name: &str) -> Option<&Vec<FnSignature>> {
        if let Some(pkg) = &self.当前包 {
            if let Some(v) = self.函数按包.get(&(pkg.clone(), name.to_string())) {
                return Some(v);
            }
        }
        // 模块路径 ≠ 真实包名（见 导入来源候选），全路径/各段逐个试
        for src in self.import_source_candidates(name) {
            if let Some(v) = self.函数按包.get(&(src, name.to_string())) {
                return Some(v);
            }
        }
        match self.fn_candidate_pkgs(name).as_slice() {
            [唯一] => self.函数按包.get(&(唯一.clone(), name.to_string())),
            _ => None,
        }
    }

    /// 解析函数签名（不区分重载 —— 取重载集第一个；重载均要求返回类型一致，
    /// 故返回类型推断用它安全）。无包定义时回退扁平表（无包程序 / 单文件）。
    pub fn resolve_fn(&self, name: &str) -> Option<&FnSignature> {
        if let Some(v) = self.overload_set(name) {
            return v.first();
        }
        self.函数.get(name)
    }

    /// 按实参个数解析具体的那个重载。单一定义 → 直接返回它（保留默认参数/变参的
    /// 下游补齐语义）；多重载 → 按形参个数精确匹配（重载集内禁默认/变参，登记时已保证）。
    pub fn resolve_overload(&self, name: &str, 实参数: usize) -> Option<&FnSignature> {
        if let Some(v) = self.overload_set(name) {
            if v.len() == 1 {
                return v.first();
            }
            return v.iter().find(|s| s.参数.len() == 实参数);
        }
        self.函数.get(name)
    }

    /// 函数是否存在（当前包优先）。
    pub fn has_fn(&self, name: &str) -> bool {
        self.resolve_fn(name).is_some()
    }

    /// 登记一个函数值签名（相同签名去重复用索引），返回索引。
    pub fn register_fn_value_sig(&mut self, sig: FnSignature) -> u32 {
        if let Some(pos) = self.fn_value_sigs.iter().position(|s| s == &sig) {
            return pos as u32;
        }
        let idx = self.fn_value_sigs.len() as u32;
        self.fn_value_sigs.push(sig);
        idx
    }

    /// 不可变查找已登记的同构函数值签名索引。
    pub fn find_fn_value_sig_index(&self, sig: &FnSignature) -> Option<u32> {
        self.fn_value_sigs
            .iter()
            .position(|s| s == sig)
            .map(|i| i as u32)
    }

    /// 按索引拿函数值签名。
    /// 查方法签名：先按元数精确匹配；没有精确匹配但该名字只有一个元数时退回那一个
    /// （让「少传/多传参数」仍报形参缺失，而不是报「无此方法」）。
    pub fn lookup_method(&self, idx: u32, 名: &str, 实参数: usize) -> Option<&FnSignature> {
        if let Some(s) = self.方法.get(&(idx, 名.to_string(), 实参数)) {
            return Some(s);
        }
        let mut 候选 = self
            .方法
            .iter()
            .filter(|((i, n, _), _)| *i == idx && n == 名)
            .map(|(_, s)| s);
        let 首 = 候选.next()?;
        if 候选.next().is_some() {
            return None;
        }
        Some(首)
    }

    pub fn fn_value_sig(&self, idx: u32) -> Option<&FnSignature> {
        self.fn_value_sigs.get(idx as usize)
    }

    /// 为一个顶层函数预登记「作为值」的签名索引（登记函数时调用）。
    ///
    /// 两张表都登：按包那张认当前包（同名不同包各占一条，互不覆盖），
    /// 扁平那张保持「先登记的赢」的老行为，只服务无包程序。
    pub fn preregister_fn_value(&mut self, name: &str) {
        if let Some(pkg) = self.当前包.clone() {
            let key = (pkg.clone(), name.to_string());
            if !self.函数值索引按包.contains_key(&key) {
                // 取本包内该名字的签名。重载（同名多元数）在函数值场景本来就是
                // 歧义，闭包.rs 会明确报错，这里取第一个不影响诊断。
                let sig = self
                    .函数按包
                    .get(&key)
                    .and_then(|v| v.first())
                    .cloned()
                    .or_else(|| self.函数.get(name).cloned());
                if let Some(sig) = sig {
                    let idx = self.register_fn_value_sig(sig);
                    self.函数值索引按包.insert(key, idx);
                }
            }
        }
        if self.函数值索引表.contains_key(name) {
            return;
        }
        if let Some(sig) = self.函数.get(name).cloned() {
            let idx = self.register_fn_value_sig(sig);
            self.函数值索引表.insert(name.to_string(), idx);
        }
    }

    /// 顶层函数名 → 其函数值类型（供「函数名当值」用）。immutable。
    ///
    /// 优先级跟 重载集 一模一样：当前包 → destructure 导入来源包 → 全局唯一定义包，
    /// 都落空才回退扁平表。**本模块自己的定义永远排在导入包前面** —— 这正是
    /// 只有扁平表时会错的地方。
    pub fn fn_as_value(&self, name: &str) -> Option<QiType> {
        self.fn_value_index_pos(name)
            .or_else(|| self.函数值索引表.get(name).copied())
            .map(QiType::函数值)
    }

    /// 按包解析函数值签名索引；解析不到返回 None（由调用方回退扁平表）。
    fn fn_value_index_pos(&self, name: &str) -> Option<u32> {
        if let Some(pkg) = &self.当前包 {
            if let Some(i) = self.函数值索引按包.get(&(pkg.clone(), name.to_string())) {
                return Some(*i);
            }
        }
        for src in self.import_source_candidates(name) {
            if let Some(i) = self.函数值索引按包.get(&(src, name.to_string())) {
                return Some(*i);
            }
        }
        match self.fn_candidate_pkgs(name).as_slice() {
            [唯一] => self
                .函数值索引按包
                .get(&(唯一.clone(), name.to_string()))
                .copied(),
            _ => None,
        }
    }

    pub fn enter_scope(&mut self) {
        self.作用域.push(HashMap::new());
    }

    pub fn exit_scope(&mut self) {
        self.作用域.pop();
    }

    /// 在当前作用域声明变量类型。
    pub fn declare_var(&mut self, name: &str, t: QiType) {
        if let Some(scope) = self.作用域.last_mut() {
            scope.insert(name.to_string(), t);
        }
    }

    /// 在全局作用域（栈底 作用域[0]）声明变量类型。全局无论何时可见。
    pub fn declare_global(&mut self, name: &str, t: QiType) {
        if let Some(scope) = self.作用域.first_mut() {
            scope.insert(name.to_string(), t);
        }
    }

    /// 由内向外查找变量类型。
    pub fn lookup_var(&self, name: &str) -> Option<QiType> {
        for scope in self.作用域.iter().rev() {
            if let Some(t) = scope.get(name) {
                return Some(*t);
            }
        }
        None
    }

    /// 登记一个结构体，返回其索引。按 (包, 名字) 幂等 —— 同包同名只登记一次，
    /// **跨包同名各占独立索引**（布局/方法互不干扰）。
    pub fn register_struct(&mut self, 信息: StructInfo) -> u32 {
        let key = (信息.包.clone(), 信息.名字.clone());
        if let Some(idx) = self.结构体键索引.get(&key) {
            return *idx;
        }
        let idx = self.结构体.len() as u32;
        self.结构体键索引.insert(key, idx);
        self.结构体同名
            .entry(信息.名字.clone())
            .or_default()
            .push(idx);
        self.结构体.push(信息);
        idx
    }

    /// 登记一条 destructure 导入映射：使用方包 里裸名 `名字` 来自 `来源包`。
    /// 同名多来源 → 记歧义（解析时禁用映射，落到全局唯一性判定）。
    pub fn register_symbol_import(
        &mut self, 使用方: Option<String>, 名字: &str, 来源包: &str
    ) {
        let key = (使用方, 名字.to_string());
        match self.符号导入.get(&key) {
            Some(旧) if 旧 != 来源包 => {
                self.符号导入歧义.insert(key);
            }
            Some(_) => {}
            None => {
                self.符号导入.insert(key, 来源包.to_string());
            }
        }
    }

    /// 按名字解析结构体索引（带包上下文）：
    /// 1) 当前包自己声明的；
    /// 2) 当前包 destructure 导入的来源包声明的；
    /// 3) 全局唯一同名的。
    ///
    /// 多包同名且无法定位 → None（调用处报编译错误，见 结构体解析错误）——
    /// 宁报错不静默选错。
    pub fn struct_index(&self, name: &str) -> Option<u32> {
        let key = (self.当前包.clone(), name.to_string());
        if let Some(idx) = self.结构体键索引.get(&key) {
            return Some(*idx);
        }
        // 模块路径 ≠ 真实包名（见 导入来源候选），全路径/各段逐个试
        for src in self.import_source_candidates(name) {
            if let Some(idx) = self.结构体键索引.get(&(Some(src), name.to_string())) {
                return Some(*idx);
            }
        }
        match self.结构体同名.get(name).map(|v| v.as_slice()) {
            Some([唯一]) => Some(*唯一),
            _ => None,
        }
    }

    /// 只查**当前包自己声明**的结构体（字段解析第二趟用：声明必然属于本包）。
    pub fn cur_pkg_struct_index(&self, name: &str) -> Option<u32> {
        self.结构体键索引
            .get(&(self.当前包.clone(), name.to_string()))
            .copied()
    }

    /// 结构体名解析失败时的诊断消息：区分「未定义」与「跨包同名歧义」。
    pub fn struct_resolve_error(&self, name: &str) -> String {
        match self.结构体同名.get(name) {
            Some(v) if v.len() > 1 => {
                let 包们: Vec<String> = v
                    .iter()
                    .filter_map(|i| self.结构体.get(*i as usize))
                    .map(|s| s.包.clone().unwrap_or_else(|| "(无包)".to_string()))
                    .collect();
                // 建议里写「模块路径」而不是包名：包声明名（如 账户）不一定能当
                // 导入路径解析（会报「无法找到导入模块」），照包名抄必然踩坑
                format!(
                    "结构体名 {} 歧义：同名结构体定义于多个包（{}）。\
                     请把 `导入 <模块路径>;` 改成 `导入 <模块路径>::{{{}}}` 指明来源\
                     （模块路径 = 导入该依赖时写的路径，如 `导入 Web.账户::{{{}}}`；\
                     直接拿包名当路径可能解析不到）",
                    name,
                    包们.join("、"),
                    name,
                    name
                )
            }
            _ => format!("未定义的结构体: {}", name),
        }
    }

    /// 按索引拿结构体信息。
    pub fn struct_info(&self, idx: u32) -> Option<&StructInfo> {
        self.结构体.get(idx as usize)
    }

    // ───────────────────────── 枚举注册（与结构体同款） ─────────────────────────

    /// 登记一个枚举（按 (包, 名字) 幂等；跨包同名各占独立索引）。返回索引。
    pub fn register_enum(&mut self, 信息: EnumInfo) -> u32 {
        let key = (信息.包.clone(), 信息.名字.clone());
        if let Some(idx) = self.枚举键索引.get(&key) {
            return *idx;
        }
        let idx = self.枚举.len() as u32;
        self.枚举键索引.insert(key, idx);
        self.枚举同名
            .entry(信息.名字.clone())
            .or_default()
            .push(idx);
        self.枚举.push(信息);
        idx
    }

    /// 按名字解析枚举索引（当前包 → 导入来源 → 全局唯一），与 结构体索引 同款。
    pub fn enum_index(&self, name: &str) -> Option<u32> {
        let key = (self.当前包.clone(), name.to_string());
        if let Some(idx) = self.枚举键索引.get(&key) {
            return Some(*idx);
        }
        // 模块路径 ≠ 真实包名（见 导入来源候选），全路径/各段逐个试
        for src in self.import_source_candidates(name) {
            if let Some(idx) = self.枚举键索引.get(&(Some(src), name.to_string())) {
                return Some(*idx);
            }
        }
        match self.枚举同名.get(name).map(|v| v.as_slice()) {
            Some([唯一]) => Some(*唯一),
            _ => None,
        }
    }

    /// 只查本包自己声明的枚举（变体解析第二趟用）。
    pub fn cur_pkg_enum_index(&self, name: &str) -> Option<u32> {
        self.枚举键索引
            .get(&(self.当前包.clone(), name.to_string()))
            .copied()
    }

    /// 按索引拿枚举信息。
    pub fn enum_info(&self, idx: u32) -> Option<&EnumInfo> {
        self.枚举.get(idx as usize)
    }

    /// 装箱枚举类型归一化：把结构体字段/枚举载荷里记成 `枚举(i)` 但 i 实际装箱的
    /// 类型升级为 `装箱枚举(i)`。
    /// 背景：`解析结构体字段` 跑在 `解析枚举变体`（回填 装箱 标志）之前，且枚举
    /// 载荷解析期间前向引用的枚举装箱标志也未回填 —— 两处都可能残留裸 `枚举(i)`。
    /// 裸 `枚举` 非 RC 类型：LLVM 槽是 i64、释放函数跳过该字段/载荷 → 装箱枚举
    /// 本体 + 载荷级联泄漏。所有类型登记完成后调用一次（建 LLVM 类型之前）。
    pub fn normalize_boxed_enum(&mut self) {
        let 装箱表: Vec<bool> = self.枚举.iter().map(|e| e.装箱).collect();
        let 升级 = |t: &mut QiType| {
            if let QiType::枚举(i) = t {
                if 装箱表.get(*i as usize).copied().unwrap_or(false) {
                    *t = QiType::装箱枚举(*i);
                }
            }
        };
        for s in &mut self.结构体 {
            for t in &mut s.字段类型 {
                升级(t);
            }
        }
        for e in &mut self.枚举 {
            for v in &mut e.变体 {
                for t in &mut v.载荷 {
                    升级(t);
                }
            }
        }
    }

    /// 名字是否为已登记枚举类型（构造点消歧用）。
    pub fn is_enum_name(&self, name: &str) -> bool {
        self.enum_index(name).is_some()
    }

    /// 枚举名 name 对应的 Qi 类型（装箱与否据注册表）。
    pub fn enum_qi_type(&self, name: &str) -> Option<QiType> {
        let idx = self.enum_index(name)?;
        let info = self.enum_info(idx)?;
        Some(if info.装箱 {
            QiType::装箱枚举(idx)
        } else {
            QiType::枚举(idx)
        })
    }

    // ───────────────── 参数化枚举的按需单态实例化（选项/结果） ─────────────────
    //
    // 这是「用户泛型」的地基。实例化入口 `实例化参数枚举(模板名, 类型实参) -> 枚举索引`
    // 与具体的 选项/结果 解耦：它只按 (模板名, 已解析的类型实参) 造出一条具体枚举
    // 布局并登记（幂等）。未来用户 `枚举 X<T>{...}` 只需：把模板变体表存进注册表，
    // 这里按模板名查表 + 逐变体载荷做 T→实参 替换即可，无需为每个泛型名写分支。

    /// 一个已解析类型的稳定命名片段（用于实例枚举的唯一符号名，如 选项$整数）。
    /// 结构体/枚举带注册表索引保证跨包唯一；嵌套实例天然复用内层实例名。
    pub fn type_name(&self, t: QiType) -> String {
        match t {
            QiType::整数 => "整数".to_string(),
            QiType::浮点数 => "浮点数".to_string(),
            QiType::布尔 => "布尔".to_string(),
            QiType::字符串 => "字符串".to_string(),
            QiType::空 => "空".to_string(),
            QiType::指针 => "指针".to_string(),
            QiType::结构体(i) => self
                .结构体
                .get(i as usize)
                .map(|s| format!("结构体{}_{}", i, s.名字))
                .unwrap_or_else(|| format!("结构体{}", i)),
            QiType::枚举(i) | QiType::装箱枚举(i) => self
                .枚举
                .get(i as usize)
                .map(|e| e.名字.clone())
                .unwrap_or_else(|| format!("枚举{}", i)),
            QiType::函数值(i) => format!("函数{}", i),
            QiType::数组(_) => "数组".to_string(),
            QiType::字典(_) => "字典".to_string(),
            QiType::通道(_) => "通道".to_string(),
            QiType::未来(_) => "未来".to_string(),
            QiType::未知 => "未知".to_string(),
        }
    }

    /// (模板名, 类型实参) 的稳定实例名：`盒装$字符串`、`对$整数`、`映射$整数$字符串`。
    /// 嵌套实例天然复用内层实例名（`盒装$对$整数`）。
    pub fn generic_instance_name(&self, 模板: &str, 实参: &[QiType]) -> String {
        let 片段: Vec<String> = 实参.iter().map(|t| self.type_name(*t)).collect();
        format!("{}${}", 模板, 片段.join("$"))
    }

    /// 递归泛型的深度防护：实例名里 `$` 超过上限即报错（人话）。
    pub fn check_generic_depth(&self, 实例名: &str) -> Result<(), String> {
        if 实例名.matches('$').count() > MAX_GENERIC_DEPTH {
            return Err(format!(
                "泛型嵌套过深（超过 {} 层）：{}。请检查是否存在无限递归的泛型实例化（如 盒<盒<T>> 反复自我包装）",
                MAX_GENERIC_DEPTH,
                super::enum_gen::enum_display_name(实例名)
            ));
        }
        Ok(())
    }

    /// 按需把一个参数化枚举模板单态化成具体枚举，登记进注册表，返回其索引。
    /// 幂等（同 模板+实参 复用同一实例，靠 登记枚举 按 (包=None, 实例名) 去重）。
    ///
    /// 内建两个模板：
    ///   选项<T> = { 有(T), 无 }
    ///   结果<T> = { 成(T), 败(字符串) }   // 错误类型固定字符串
    /// 两者恒装箱（有/成 带载荷）。`类型实参[0]` 即 T。
    ///
    /// 其余模板名查 泛型枚举模板 注册表（用户 `枚举 X<T>{...}`）：
    /// 先按模板载荷个数登记占位布局（自引用可解析、装箱标志已定），
    /// 再压 T→实参 绑定逐变体解析载荷类型，回填。
    pub fn instantiate_param_enum(
        &mut self,
        模板: &str,
        类型实参: &[QiType],
    ) -> Result<u32, String> {
        let 元素 = 类型实参.first().copied().unwrap_or(QiType::未知);
        let 实例名 = self.generic_instance_name(模板, 类型实参);
        self.check_generic_depth(&实例名)?;
        let 变体: Vec<EnumVariantInfo> = match 模板 {
            "选项" => vec![
                EnumVariantInfo {
                    名字: "有".to_string(),
                    tag: 0,
                    载荷: vec![元素],
                },
                EnumVariantInfo {
                    名字: "无".to_string(),
                    tag: 1,
                    载荷: vec![],
                },
            ],
            "结果" => vec![
                EnumVariantInfo {
                    名字: "成".to_string(),
                    tag: 0,
                    载荷: vec![元素],
                },
                EnumVariantInfo {
                    名字: "败".to_string(),
                    tag: 1,
                    载荷: vec![QiType::字符串],
                },
            ],
            _ => return self.instantiate_user_enum(模板, 类型实参, &实例名),
        };
        Ok(self.register_enum(EnumInfo {
            名字: 实例名,
            包: None,
            变体,
            装箱: true,
            最大载荷槽: 1,
        }))
    }

    /// 用户泛型枚举模板 → 具体实例（实例化参数枚举 的用户模板分支）。
    fn instantiate_user_enum(
        &mut self,
        模板: &str,
        类型实参: &[QiType],
        实例名: &str,
    ) -> Result<u32, String> {
        let t = self
            .generic_enum_templates
            .get(模板)
            .cloned()
            .ok_or_else(|| format!("未知的参数化枚举模板: {}", 模板))?;
        if 类型实参.len() != t.类型参数.len() {
            return Err(format!(
                "泛型枚举 {} 需要 {} 个类型实参，实际给了 {} 个",
                模板,
                t.类型参数.len(),
                类型实参.len()
            ));
        }
        // 幂等：已实例化过直接复用
        if let Some(idx) = self.枚举键索引.get(&(None, 实例名.to_string())) {
            return Ok(*idx);
        }
        // 1) 先按占位登记（装箱/最大载荷槽 由模板载荷个数决定，与 T 无关）——
        //    自引用模板（满(盒装<T>)）解析载荷时能查到自己。
        let 装箱 = t.变体.iter().any(|(_, p)| !p.is_empty());
        let 最大载荷槽 = t.变体.iter().map(|(_, p)| p.len()).max().unwrap_or(0);
        let 占位变体: Vec<EnumVariantInfo> = t
            .变体
            .iter()
            .enumerate()
            .map(|(i, (名, _))| EnumVariantInfo {
                名字: 名.clone(),
                tag: i as i64,
                载荷: vec![],
            })
            .collect();
        let idx = self.register_enum(EnumInfo {
            名字: 实例名.to_string(),
            包: None,
            变体: 占位变体,
            装箱,
            最大载荷槽,
        });
        // 2) 压 T→实参 绑定，逐变体解析载荷类型，回填
        let 绑定: HashMap<String, QiType> = t
            .类型参数
            .iter()
            .cloned()
            .zip(类型实参.iter().copied())
            .collect();
        self.push_type_params(绑定);
        let mut 变体: Vec<EnumVariantInfo> = Vec::new();
        for (i, (名, 载荷节点)) in t.变体.iter().enumerate() {
            let 载荷: Vec<QiType> = 载荷节点.iter().map(|tn| self.resolve_type(tn)).collect();
            变体.push(EnumVariantInfo {
                名字: 名.clone(),
                tag: i as i64,
                载荷,
            });
        }
        self.pop_type_params();
        self.枚举[idx as usize].变体 = 变体;
        Ok(idx)
    }

    /// 用户泛型结构体模板 → 具体实例，登记进结构体注册表，返回索引。幂等。
    /// LLVM 具名 struct 类型由 后端::取结构体llvm 惰性补建（见 结构体.rs）。
    pub fn instantiate_param_struct(
        &mut self,
        模板: &str,
        类型实参: &[QiType],
    ) -> Result<u32, String> {
        let t = self
            .generic_struct_templates
            .get(模板)
            .cloned()
            .ok_or_else(|| format!("未知的泛型结构体模板: {}", 模板))?;
        if 类型实参.len() != t.类型参数.len() {
            return Err(format!(
                "泛型结构体 {} 需要 {} 个类型实参，实际给了 {} 个",
                模板,
                t.类型参数.len(),
                类型实参.len()
            ));
        }
        let 实例名 = self.generic_instance_name(模板, 类型实参);
        self.check_generic_depth(&实例名)?;
        if let Some(idx) = self.结构体键索引.get(&(None, 实例名.clone())) {
            return Ok(*idx);
        }
        // 先占位登记（自引用可解析），再绑定解析字段类型回填
        let 字段名: Vec<String> = t.字段.iter().map(|(n, _, _)| n.clone()).collect();
        let 占位: Vec<QiType> = t.字段.iter().map(|_| QiType::整数).collect();
        // 泛型结构体模板不支持默认值（登记时已拒绝），实例字段默认一律 None。
        let 默认占位: Vec<Option<crate::parser::ast::AstNode>> =
            t.字段.iter().map(|_| None).collect();
        let 描述占位: Vec<Option<String>> = t.字段.iter().map(|_| None).collect();
        let 可选占位: Vec<bool> = t.字段.iter().map(|_| false).collect();
        let 弱占位: Vec<bool> = t.字段.iter().map(|(_, _, w)| *w).collect();
        let idx = self.register_struct(StructInfo {
            名字: 实例名,
            包: None,
            字段名,
            字段类型: 占位,
            字段默认: 默认占位,
            字段描述: 描述占位,
            字段可选: 可选占位,
            字段弱: 弱占位,
        });
        let 绑定: HashMap<String, QiType> = t
            .类型参数
            .iter()
            .cloned()
            .zip(类型实参.iter().copied())
            .collect();
        self.push_type_params(绑定);
        let 字段类型: Vec<QiType> = t
            .字段
            .iter()
            .map(|(_, tn, _)| self.resolve_type(tn))
            .collect();
        self.pop_type_params();
        self.结构体[idx as usize].字段类型 = 字段类型;
        Ok(idx)
    }

    /// Intern an anonymous lightweight tuple struct `(T0, T1, ...)` with fields `"0"`, `"1"`, ...
    pub fn intern_tuple_struct(&mut self, elem_types: &[QiType]) -> u32 {
        let parts: Vec<String> = elem_types.iter().map(|t| self.type_name(*t)).collect();
        let name = format!("__元组${}", parts.join("$"));
        if let Some(&idx) = self.结构体键索引.get(&(None, name.clone())) {
            return idx;
        }
        let n = elem_types.len();
        self.register_struct(StructInfo {
            名字: name,
            包: None,
            字段名: (0..n).map(|i| i.to_string()).collect(),
            字段类型: elem_types.to_vec(),
            字段默认: vec![None; n],
            字段描述: vec![None; n],
            字段可选: vec![false; n],
            字段弱: vec![false; n],
        })
    }

    /// 通用入口：按模板种类把 (模板名, 类型实参) 单态化成具体 Qi 类型。
    /// 结构体模板 → 结构体(idx)；枚举模板（含内建 选项/结果）→ 枚举/装箱枚举(idx)。
    pub fn instantiate_param_type(
        &mut self,
        模板: &str,
        类型实参: &[QiType],
    ) -> Result<QiType, String> {
        if self.generic_struct_templates.contains_key(模板) {
            return self
                .instantiate_param_struct(模板, 类型实参)
                .map(QiType::结构体);
        }
        if 模板 == "选项" || 模板 == "结果" || self.generic_enum_templates.contains_key(模板)
        {
            let idx = self.instantiate_param_enum(模板, 类型实参)?;
            let 装箱 = self.enum_info(idx).map(|e| e.装箱).unwrap_or(true);
            return Ok(if 装箱 {
                QiType::装箱枚举(idx)
            } else {
                QiType::枚举(idx)
            });
        }
        Err(format!(
            "未定义的泛型类型: {}。可用形式：用户声明的 枚举 {}<T> / 类型 {}<T>，或内建 选项<T> / 结果<T>",
            模板, 模板, 模板
        ))
    }

    /// 解析类型注解为 Qi 类型，自定义类型解析成 结构体(idx)，函数类型解析成 函数值(idx)。
    /// 需 &mut 因为函数类型会登记新签名。
    pub fn resolve_type(&mut self, t: &crate::parser::ast::TypeNode) -> QiType {
        use crate::parser::ast::TypeNode;
        match t {
            // 选项<T> / 结果<T>：按需单态实例化 → 装箱枚举(idx)。注解是规则①②③的定型来源。
            TypeNode::选项类型(ot) => {
                let 元素 = self.resolve_type(&ot.inner_type);
                self.instantiate_param_enum("选项", &[元素])
                    .map(QiType::装箱枚举)
                    .unwrap_or(QiType::未知)
            }
            TypeNode::结果类型(rt) => {
                // 错误类型固定字符串（v1），只取成功类型 T
                let ok = self.resolve_type(&rt.ok_type);
                self.instantiate_param_enum("结果", &[ok])
                    .map(QiType::装箱枚举)
                    .unwrap_or(QiType::未知)
            }
            TypeNode::自定义类型(name)
            | TypeNode::结构体类型(crate::parser::ast::StructType { name, .. }) => self
                // 泛型体内的 T：先查类型参数绑定（实例体生成/模板实例化期间压栈）
                .lookup_type_param(name)
                .or_else(|| self.struct_index(name).map(QiType::结构体))
                .or_else(|| self.enum_qi_type(name))
                .unwrap_or(QiType::未知),
            // 用户泛型类型注解：对<整数> / 盒装<字符串> / 嵌套 盒装<对<整数> >
            // 递归解析实参后按模板种类单态实例化。解析失败 → 未知（调用处报错）。
            TypeNode::泛型类型(g) => {
                let 实参: Vec<QiType> = g
                    .type_arguments
                    .iter()
                    .map(|t| self.resolve_type(t))
                    .collect();
                self.instantiate_param_type(&g.base_type, &实参)
                    .unwrap_or(QiType::未知)
            }
            TypeNode::枚举类型(crate::parser::ast::EnumType { name, .. }) => {
                self.enum_qi_type(name).unwrap_or(QiType::未知)
            }
            TypeNode::函数类型(ft) => {
                let 参数: Vec<QiType> =
                    ft.parameters.iter().map(|p| self.resolve_type(p)).collect();
                let 返回 = self.resolve_type(&ft.return_type);
                let idx = self.register_fn_value_sig(FnSignature { 参数, 返回 });
                QiType::函数值(idx)
            }
            // 数组<T>：元素类型定型 → 数组(元素)
            TypeNode::数组类型(at) => {
                let 元素 = super::types::ElemType::from_scalar(self.resolve_type(&at.element_type));
                QiType::数组(元素)
            }
            TypeNode::基础类型(crate::parser::ast::BasicType::数组) => {
                QiType::数组(super::types::ElemType::整数)
            }
            // 字典<K, V>：键值元素类型定型 → 字典(id)
            TypeNode::字典类型(dt) => {
                let k = super::types::ElemType::from_scalar(self.resolve_type(&dt.key_type));
                let v = super::types::ElemType::from_scalar(self.resolve_type(&dt.value_type));
                QiType::dict_type(k, v)
            }
            // 通道<T>：句柄指针 + 元素类型（收发两端据元素类型做 i64 位模式装/还原）
            TypeNode::通道类型(ct) => {
                let 元素 = super::types::ElemType::from_scalar(self.resolve_type(&ct.element_type));
                QiType::通道(元素)
            }
            // 未来<T>：eager future 句柄，内部类型 T 记进 Qi类型::未来
            TypeNode::未来类型(inner) => QiType::未来(super::types::ElemType::from_scalar(
                self.resolve_type(inner),
            )),
            // 轻量元组 `(T1, T2, ...)`：按元素类型列表驻留为匿名结构体（字段名 "0", "1", ...）
            TypeNode::元组类型(elems) => {
                let resolved: Vec<QiType> = elems.iter().map(|e| self.resolve_type(e)).collect();
                let idx = self.intern_tuple_struct(&resolved);
                QiType::结构体(idx)
            }
            _ => QiType::from_annotation(t),
        }
    }

    /// 从内建/用户函数名推断返回类型（当前包优先）。
    /// 用户函数没有时回退标准库注册表（无限定名，如 `MD5哈希(x)`）——
    /// 否则 `变量 h = MD5哈希(x)` 推断成 未知→整数，字符串返回值被按整数打印（指针地址）。
    pub fn lookup_fn_ret(&self, callee: &str) -> Option<QiType> {
        if let Some(sig) = self.resolve_fn(callee) {
            return Some(sig.返回);
        }
        builtin_ret_type(callee).or_else(|| stdlib_fn_ret(callee.trim_start_matches(':')))
    }
}

/// 供 codegen 侧（数组创建）复用的同一份解析。
pub(super) fn annotation_elem_type_pub(
    t: &crate::parser::ast::TypeNode,
    表: &SymbolTable,
) -> super::types::ElemType {
    annotation_elem_type(t, 表)
}

/// 注解 TypeNode → 元素类型（**不可变**解析，供 推断表达式类型 的通道创建臂用）。
/// 基础类型走 从注解；自定义类型查注册表（已登记的结构体/枚举）；
/// 泛型注解（实例可能尚未存在）保守按 指针。
fn annotation_elem_type(
    t: &crate::parser::ast::TypeNode,
    表: &SymbolTable,
) -> super::types::ElemType {
    use super::types::ElemType;
    use crate::parser::ast::TypeNode;
    match t {
        TypeNode::自定义类型(name) => {
            if let Some(i) = 表.struct_index(name) {
                return ElemType::结构体(i);
            }
            match 表.enum_qi_type(name) {
                Some(QiType::装箱枚举(_)) => ElemType::指针,
                Some(QiType::枚举(_)) => ElemType::整数,
                _ => ElemType::整数,
            }
        }
        TypeNode::泛型类型(_) => ElemType::指针,
        // 嵌套数组 `数组<数组<T>>`：递归解析内层元素
        TypeNode::数组类型(at) => ElemType::nested(annotation_elem_type(&at.element_type, 表)),
        // 嵌套字典 `数组<字典<K, V>>` / `字典<K, 字典<K2, V2>>`
        TypeNode::字典类型(dt) => {
            let k = annotation_elem_type(&dt.key_type, 表);
            let v = annotation_elem_type(&dt.value_type, 表);
            ElemType::from_scalar(QiType::dict_type(k, v))
        }
        // 函数值元素 `数组<函数(A): B>` / `字典<K, 函数(A): B>`
        TypeNode::函数类型(ft) => {
            let 参数: Vec<QiType> = ft
                .parameters
                .iter()
                .map(|p| annotation_elem_type(p, 表).scalar())
                .collect();
            let 返回 = if matches!(
                ft.return_type.as_ref(),
                TypeNode::基础类型(crate::parser::ast::BasicType::空)
            ) {
                QiType::空
            } else {
                annotation_elem_type(&ft.return_type, 表).scalar()
            };
            表.find_fn_value_sig_index(&FnSignature { 参数, 返回 })
                .map(ElemType::函数值)
                .unwrap_or(ElemType::指针)
        }
        _ => ElemType::from_scalar(QiType::from_annotation(t)),
    }
}

/// 类型推断专用的标准库注册表单例（内容与后端持有的实例一致，仅查签名不产生 IR）。
fn infer_registry() -> &'static ModuleRegistry {
    static REG: OnceLock<ModuleRegistry> = OnceLock::new();
    REG.get_or_init(ModuleRegistry::new)
}

/// 无模块限定的标准库函数返回类型（镜像 codegen 的 尝试无限定标准库）。
/// 仅当**所有**同名注册项映射到同一 Qi 类型时才给答案；有歧义（如 长度/获取
/// 在不同模块返回类型不同）→ None，交上层维持原默认，避免与 codegen 的
/// 首命中选择不一致。
pub fn stdlib_fn_ret(name: &str) -> Option<QiType> {
    let reg = infer_registry();
    let mut found: Option<QiType> = None;
    for path in reg.module_paths() {
        if let Some(m) = reg.get_module(path) {
            if let Some(f) = m.get_function(name) {
                let t = super::import::registry_type_to_qi(&f.return_type);
                match found {
                    None => found = Some(t),
                    Some(prev) if prev == t => {}
                    Some(_) => return None, // 歧义：不猜
                }
            }
        }
    }
    found
}

/// 模块限定的标准库调用返回类型：`加密.MD5哈希(x)` / `字符串::长度(s)`。
/// 接收者是模块名（精确匹配注册表 key，含 `标准库.X` 变体）时查其签名。
fn stdlib_module_method_ret(module: &str, method: &str) -> Option<QiType> {
    let reg = infer_registry();
    let method = method.trim_start_matches(':');
    reg.get_function(module, method)
        .or_else(|| reg.get_function(&format!("标准库.{}", module), method))
        .map(|f| super::import::registry_type_to_qi(&f.return_type))
}

/// 内建（运行时）函数的返回类型。
pub fn builtin_ret_type(callee: &str) -> Option<QiType> {
    Some(match callee {
        "整数转字符串" | "int_to_string" | "浮点数转字符串" | "float_to_string" => {
            QiType::字符串
        }
        "字符串转整数" | "string_to_int" => QiType::整数,
        "字符串转浮点数" | "string_to_float" => QiType::浮点数,
        "整数转浮点数" | "int_to_float" => QiType::浮点数,
        "浮点数转整数" | "float_to_int" => QiType::整数,
        "__qi_html正文值" | "__qi_html属性值" | "__qi_html条件值" | "__qi_html键值"
        | "JSON编码" | "工具模式" | "工具描述" => QiType::字符串,
        "工具风险" => QiType::整数,
        _ => return None,
    })
}

/// 推断表达式的 Qi 类型（不产生 IR，仅用于选指令 / 声明变量 / 找方法）。
/// 模块限定名 + 方法名 → 返回类型（用户包，非标准库）。
///
/// 限定名有三种可能，依次试，**顺序跟 表达式.rs 的 生成方法调用 一致**：
///   1. 别名的导入路径全名   `导入 Web.查询 作为 查` → "Web.查询"
///   2. 那条路径的末段       函数按包 的键是**包声明名**（"查询"），不是导入路径
///   3. 限定名本身           `导入 Web.查询;` 全路径导入，限定名就是包名
///   4. 都不是包名 → 按裸名解析（当前包优先）
///
/// 第 4 条是 `导入 助手;`（同一个包、另一个文件）的情况：限定名是**模块名**，
/// 不是包名，函数就注册在当前包下。表达式.rs 的调用解析也正是这么兜底的
/// —— 两边必须一致，否则「推断出的类型」和「真正调到的函数」会对不上。
fn user_module_method_ret(表: &SymbolTable, 限定名: &str, 方法名: &str) -> Option<QiType> {
    let 取 = |包: &str| {
        表.overload_set_in_pkg(包, 方法名)
            .and_then(|v| v.first())
            .map(|s| s.返回)
    };
    let 别名指向 = 表.包别名.get(限定名).cloned();
    if let Some(全名) = &别名指向 {
        if let Some(t) = 取(全名) {
            return Some(t);
        }
        if let Some(末段) = 全名.rsplit('.').next() {
            if let Some(t) = 取(末段) {
                return Some(t);
            }
        }
    }
    取(限定名).or_else(|| 表.lookup_fn_ret(方法名))
}

pub fn infer_expr_type(node: &AstNode, 表: &SymbolTable) -> QiType {
    match node {
        AstNode::字面量表达式(lit) => match &lit.value {
            LiteralValue::整数(_) => QiType::整数,
            LiteralValue::浮点数(_) => QiType::浮点数,
            LiteralValue::字符串(_) => QiType::字符串,
            LiteralValue::布尔(_) => QiType::布尔,
            LiteralValue::字符(_) => QiType::整数,
        },
        AstNode::标识符表达式(id) => 表
            .lookup_var(&id.name)
            .or_else(|| 表.fn_as_value(&id.name)) // 变量没有则看是不是顶层函数名（当值用）
            .unwrap_or(QiType::未知),
        AstNode::二元操作表达式(b) => {
            use BinaryOperator::*;
            match b.operator {
                等于 | 不等于 | 大于 | 小于 | 大于等于 | 小于等于 | 与 | 或 => {
                    QiType::布尔
                }
                // 位运算只对整数合法，结果恒为整数
                位与 | 位或 | 位异或 | 左移 | 右移 => QiType::整数,
                加 | 减 | 乘 | 除 | 取余 => {
                    let l = infer_expr_type(&b.left, 表);
                    let r = infer_expr_type(&b.right, 表);
                    if b.operator == 加 && (l == QiType::字符串 || r == QiType::字符串) {
                        QiType::字符串
                    } else if l == QiType::浮点数 || r == QiType::浮点数 {
                        QiType::浮点数
                    } else {
                        QiType::整数
                    }
                }
            }
        }
        AstNode::字符串连接表达式(_) => QiType::字符串,
        AstNode::格式字符串表达式(_) => QiType::字符串,
        // `x 作为 T`：结果类型就是 T（语法上目标仅限基础类型关键字）
        AstNode::类型转换表达式(tc) => QiType::from_annotation(&tc.target_type),
        AstNode::一元操作表达式(u) => infer_expr_type(&u.operand, 表),
        AstNode::函数调用表达式(call) => {
            // 优先：callee 是局部函数值变量 → 用其签名返回类型（间接调用）
            if let Some(t) = 表.lookup_var(&call.callee) {
                if let Some(idx) = t.fn_value_index() {
                    if let Some(sig) = 表.fn_value_sig(idx) {
                        return sig.返回;
                    }
                }
            }
            表.lookup_fn_ret(&call.callee).unwrap_or(QiType::未知)
        }
        AstNode::间接调用表达式(ic) => {
            let ct = infer_expr_type(&ic.callee, 表);
            ct.fn_value_index()
                .and_then(|idx| 表.fn_value_sig(idx))
                .map(|sig| sig.返回)
                .unwrap_or(QiType::未知)
        }
        AstNode::尝试传播表达式(tp) => {
            let inner = infer_expr_type(&tp.expression, 表);
            if let QiType::装箱枚举(eidx) = inner {
                if let Some(info) = 表.enum_info(eidx) {
                    let ok_name = if info.名字.starts_with("结果$") {
                        Some("成")
                    } else if info.名字.starts_with("选项$") {
                        Some("有")
                    } else {
                        None
                    };
                    if let Some(vn) = ok_name {
                        if let Some(v) = info.lookup_variant(vn) {
                            if let Some(&payload_ty) = v.载荷.first() {
                                return payload_ty;
                            }
                        }
                    }
                }
            }
            QiType::未知
        }
        AstNode::空合并表达式(nc) => {
            let lt = infer_expr_type(&nc.left, 表);
            if let QiType::装箱枚举(eidx) = lt {
                if let Some(info) = 表.enum_info(eidx) {
                    if info.名字.starts_with("选项$") {
                        if let Some(v) = info.lookup_variant("有") {
                            if let Some(&payload_ty) = v.载荷.first() {
                                return payload_ty;
                            }
                        }
                    }
                }
            }
            infer_expr_type(&nc.right, 表)
        }
        AstNode::赋值表达式(a) => infer_expr_type(&a.value, 表),
        AstNode::结构体实例化表达式(lit) => 表
            .struct_index(&lit.struct_name)
            .map(QiType::结构体)
            .unwrap_or(QiType::未知),
        AstNode::字段访问表达式(fa) => {
            // 枚举构造 `颜色.红`：接收者是枚举名（非变量）且字段是其变体 → 枚举类型
            if let AstNode::标识符表达式(id) = fa.object.as_ref() {
                if 表.lookup_var(&id.name).is_none() && 表.is_enum_name(&id.name) {
                    if let Some(idx) = 表.enum_index(&id.name) {
                        if 表
                            .enum_info(idx)
                            .and_then(|e| e.lookup_variant(&fa.field))
                            .is_some()
                        {
                            return 表.enum_qi_type(&id.name).unwrap_or(QiType::未知);
                        }
                    }
                }
            }
            let obj = infer_expr_type(&fa.object, 表);
            if fa.field == "长度" && (obj.array_elem().is_some() || obj.dict_key_val().is_some())
            {
                return QiType::整数;
            }
            if let Some(idx) = obj.struct_index() {
                if let Some(info) = 表.struct_info(idx) {
                    if let Some((_, ft)) = info.lookup_field(&fa.field) {
                        return ft;
                    }
                }
            }
            QiType::未知
        }
        AstNode::方法调用表达式(mc) => {
            // 枚举构造 `形状.圆(3.14)`：接收者是枚举名（非变量）且方法是带载荷变体 → 枚举类型
            if let AstNode::标识符表达式(id) = mc.object.as_ref() {
                if 表.lookup_var(&id.name).is_none() && 表.is_enum_name(&id.name) {
                    if let Some(idx) = 表.enum_index(&id.name) {
                        if 表
                            .enum_info(idx)
                            .and_then(|e| e.lookup_variant(&mc.method_name))
                            .is_some()
                        {
                            return 表.enum_qi_type(&id.name).unwrap_or(QiType::未知);
                        }
                    }
                }
            }
            // 接收者是任意表达式（链式关键）：先定其类型，再查方法返回。
            let recv = infer_expr_type(&mc.object, 表);
            // 可增长数组的内建方法：`甲.弹出()` → 元素类型；`甲.添加(x)` → 空
            if let Some(元素) = recv.array_elem() {
                match mc.method_name.as_str() {
                    "弹出" => return 元素.scalar(),
                    "添加" => return QiType::空,
                    _ => {}
                }
            }
            // 泛型字典的内建方法
            if let Some((ke, ve)) = recv.dict_key_val() {
                match mc.method_name.as_str() {
                    "包含" | "存在" | "删除" => return QiType::布尔,
                    "清空" => return QiType::空,
                    "键" => return QiType::数组(ke),
                    "值" => return QiType::数组(ve),
                    "获取" => return ve.scalar(),
                    _ => {}
                }
            }
            if let Some(idx) = recv.struct_index() {
                if let Some(sig) = 表.lookup_method(idx, &mc.method_name, mc.arguments.len()) {
                    return sig.返回;
                }
                // 函数值字段以方法语法调用：`命令值.执行函数(ctx)` → 字段签名的返回类型
                if let Some(info) = 表.struct_info(idx) {
                    if let Some((_, QiType::函数值(fi))) = info.lookup_field(&mc.method_name) {
                        if let Some(sig) = 表.fn_value_sig(fi) {
                            return sig.返回;
                        }
                    }
                }
            }
            // 接收者是模块名（非变量的裸标识符）：标准库注册表签名 ——
            // `变量 h = 加密.MD5哈希(x)` 不带注解时也要推出 字符串。
            if let AstNode::标识符表达式(id) = mc.object.as_ref() {
                if 表.lookup_var(&id.name).is_none() {
                    // 别名先翻成真模块名：`导入 标准库.JSON 作为 J` 之后
                    // `J.获取字符串(…)` 得能推出 字符串（HTML 洞就靠这个判类型）
                    let 模块 = 表
                        .标准库别名
                        .get(&id.name)
                        .map(|s| s.as_str())
                        .unwrap_or(id.name.as_str());
                    if let Some(t) = stdlib_module_method_ret(模块, &mc.method_name) {
                        return t;
                    }
                    // 接收者是**用户模块**：`导入 助手;` 后的 助手.给个串()，
                    // 或 `导入 Web.查询 作为 查` 后的 查.取一条(q)。
                    //
                    // 这一段以前没有，掉到下面的 未知 —— 而 未知 的变量槽会被
                    // 语句.rs 兜底成整数，于是返回字符串的函数结果被 ptrtoint。
                    // 症状极难认：同一个函数不带模块名写就好的，带上就崩。
                    //
                    // 三种写法都要试，跟 表达式.rs 的调用解析**保持一致**
                    //（两边不一致的话，推断出的类型和真正调到的函数会对不上）。
                    if let Some(t) = user_module_method_ret(表, &id.name, &mc.method_name) {
                        return t;
                    }
                }
            }
            QiType::未知
        }
        AstNode::数组字面量表达式(arr) => {
            let elem = arr
                .elements
                .first()
                .map(|e| super::types::ElemType::from_scalar(infer_expr_type(e, 表)))
                .unwrap_or(super::types::ElemType::整数);
            QiType::数组(elem)
        }
        AstNode::数组创建表达式(cre) => {
            let elem = match &cre.element_type {
                crate::parser::ast::TypeNode::数组类型(at) => {
                    annotation_elem_type(&at.element_type, 表)
                }
                _ => super::types::ElemType::整数,
            };
            QiType::数组(elem)
        }
        AstNode::字典创建表达式(cre) => {
            let k = annotation_elem_type(&cre.key_type, 表);
            let v = annotation_elem_type(&cre.value_type, 表);
            QiType::dict_type(k, v)
        }
        AstNode::数组访问表达式(acc) => {
            let arr = infer_expr_type(&acc.array, 表);
            if let Some((_, ve)) = arr.dict_key_val() {
                return ve.scalar();
            }
            arr.array_elem().map(|e| e.scalar()).unwrap_or(QiType::整数)
        }
        AstNode::数组切片表达式(sl) => infer_expr_type(&sl.array, 表),
        // 通道创建 → 通道(元素类型)；通道接收 → 元素标量类型
        AstNode::通道创建表达式(c) => {
            QiType::通道(annotation_elem_type(&c.element_type, 表))
        }
        AstNode::通道接收表达式(r) => infer_expr_type(&r.channel, 表)
            .channel_elem()
            .map(|e| e.scalar())
            .unwrap_or(QiType::整数),
        // 取地址 → 指针（按 字符串/ptr 语义）；解引用 → 整数（指针演示够用）
        AstNode::取地址表达式(_) => QiType::字符串,
        AstNode::解引用表达式(_) => QiType::整数,
        // 等待 fut → fut 的内部类型
        AstNode::等待表达式(a) => {
            let ft = infer_expr_type(&a.expression, 表);
            ft.future_inner()
                .map(|e| e.scalar())
                .unwrap_or(QiType::整数)
        }
        // 匹配表达式 → 从分支尾表达式推断结果类型（整数+浮点混用提升为浮点）
        AstNode::匹配表达式(m) => {
            let mut 结果 = QiType::未知;
            for arm in &m.arms {
                if let Some(AstNode::表达式语句(es)) = arm.body.last() {
                    let t = infer_expr_type(&es.expression, 表);
                    if t == QiType::未知 || t == QiType::空 {
                        continue;
                    }
                    if 结果 == QiType::未知 {
                        结果 = t;
                    } else if (结果 == QiType::整数 && t == QiType::浮点数)
                        || (结果 == QiType::浮点数 && t == QiType::整数)
                    {
                        结果 = QiType::浮点数;
                    }
                }
            }
            结果
        }
        _ => QiType::未知,
    }
}
