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
    pub params: Vec<QiType>,
    pub ret: QiType,
}

/// 结构体布局：字段名 → (索引, 类型)，按声明顺序。
/// `包`：声明它的包名 —— 跨包同名结构体（如 Web::应用 vs CLI::应用）各占独立索引，
/// 绝不共享/覆写彼此的字段布局（否则字段读错内存）。
#[derive(Debug, Clone)]
pub struct StructInfo {
    pub name: String,
    pub pkg: Option<String>,
    pub field_name: Vec<String>,
    pub field_types: Vec<QiType>,
    /// 字段默认值（与 字段名/字段类型 逐位对齐）：常量字面量 AstNode，无默认为 None。
    /// 生成结构体字面量 时用于填充「未显式提供且无 spread 覆盖」的字段。
    pub field_defaults: Vec<Option<crate::parser::ast::AstNode>>,
    /// 字段 `@描述("...")` 注解（与 字段名 对齐），供 `询问schema` / `询问字段说明` 使用。
    pub field_descs: Vec<Option<String>>,
    /// 字段 `@可选` 注解（与 字段名 对齐），为 true 时在 schema `required` 中省略。
    pub field_optional: Vec<bool>,
    /// 弱引用字段标志（与 字段名 对齐）：true 时不增减强引用计数且不计入循环引用图。
    pub field_weak: Vec<bool>,
}

/// 编译期函数/工具元数据（由 `@工具("...")` / `@描述("...")` / `@只读` / `@需审批` / `@禁止` 与参数注解填充）。
#[derive(Debug, Clone, Default)]
pub struct FnMetadata {
    pub desc: Option<String>,
    /// 风险等级：0=只读（默认/@只读），1=需审批（@需审批），2=禁止（@禁止）
    pub risk: i64,
    pub param_descs: Vec<Option<String>>,
    pub param_optional: Vec<bool>,
}

impl StructInfo {
    /// 字段索引 + 类型。防御：字段名/字段类型 长度不一致时返回 None（交上层报编译错误），
    /// 绝不越界 panic。
    pub fn lookup_field(&self, name: &str) -> Option<(u32, QiType)> {
        let i = self.field_name.iter().position(|f| f == name)?;
        let t = self.field_types.get(i).copied()?;
        Some((i as u32, t))
    }
}

/// 枚举变体信息：变体名 + tag（声明序号）+ 载荷类型列表（空=无载荷）。
#[derive(Debug, Clone)]
pub struct EnumVariantInfo {
    pub name: String,
    pub tag: i64,
    pub payload: Vec<QiType>,
}

/// 枚举布局：变体表 + 装箱标志。任一变体带载荷 ⇒ 装箱（堆指针，槽0=tag，槽1..=载荷）。
/// `包`：声明包（跨包同名枚举各占独立索引，与结构体同款）。
#[derive(Debug, Clone)]
pub struct EnumInfo {
    pub name: String,
    pub pkg: Option<String>,
    pub variant: Vec<EnumVariantInfo>,
    pub boxed: bool,
    /// 装箱时最大载荷槽数（分配 (1+最大载荷槽)*8 字节）。
    pub max_payload_slots: usize,
}

impl EnumInfo {
    /// 按变体名查 (tag, 载荷)。
    pub fn lookup_variant(&self, name: &str) -> Option<&EnumVariantInfo> {
        self.variant.iter().find(|v| v.name == name)
    }
}

/// 用户泛型枚举模板：`枚举 盒装<T> { 满(T), 空盒 }`。
/// 变体载荷存 AST TypeNode（含 T 占位），实例化时按 T→实参 绑定解析。
#[derive(Debug, Clone)]
pub struct GenericEnumTemplate {
    pub type_params: Vec<String>,
    /// (变体名, 载荷 TypeNode 列表)
    pub variant: Vec<(String, Vec<crate::parser::ast::TypeNode>)>,
}

/// 用户泛型结构体模板：`类型 对<T> { T 左; T 右; }`。
#[derive(Debug, Clone)]
pub struct GenericStructTemplate {
    pub type_params: Vec<String>,
    /// (字段名, 字段 TypeNode, 是否弱引用)
    pub field: Vec<(String, crate::parser::ast::TypeNode, bool)>,
}

/// 用户泛型函数模板：AST 原样存档 + 声明包（实例体在末尾统一合成时还原包上下文）。
/// `约束`：与 声明.type_params 逐位对齐的特性约束（`<T: 可比较>` → Some("可比较")）。
#[derive(Clone)]
pub struct GenericFnTemplate {
    pub decl: crate::parser::ast::FunctionDeclaration,
    pub pkg: Option<String>,
    pub file: Option<String>,
    pub constraints: Vec<Option<String>>,
}

/// 特性信息：方法签名表（含默认体 AST，供实现块合成缺省方法）。
/// v1 特性名全局共享（跨包不消歧，与泛型模板同款）。
#[derive(Clone)]
pub struct TraitInfo {
    pub method: Vec<crate::parser::ast::TraitMethod>,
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
    I32,
    /// C `unsigned int` / `uint32_t`：零扩展。今天靠"被调方写 32 位寄存器顺带清高位"
    /// 恰好是对的，但那是未指定行为 —— 显式声明成 i32 才是有保证的。
    U32,
}

impl CIntWidth {
    /// 类型名 → 宽度。不是这两个名字就返回 None（照常当自定义类型解析）。
    pub fn from_type_name(nm: &str) -> Option<Self> {
        match nm {
            "C整数" => Some(Self::I32),
            "C无符号整数" => Some(Self::U32),
            _ => None,
        }
    }
}

/// 作用域符号表。函数/结构体/方法签名全局共享；变量类型按块作用域压栈。
#[derive(Default)]
pub struct SymbolTable {
    pub func: HashMap<String, FnSignature>,
    /// 包内函数签名：(包名, 函数名) → 该名字的**重载集**（按元数区分的多签名）。
    /// 绝大多数名字只有一个元素；同名不同元数的多定义构成重载。
    /// **只经 `add_package_function` 写入**（它顺带维护下面的反向索引）。
    pub fns_by_pkg: HashMap<(String, String), Vec<FnSignature>>,
    /// 反向索引：函数名 → 定义了它的包（升序、去重）。「某名字在哪些包里有」
    /// 原来每问一次就把 函数按包 整张表扫一遍，而每个调用点都要问 ——
    /// 调用点数 × 函数总数，大包（qi-web + qi-harness）编译时是 IR 生成的热点。
    pub packages_by_function: HashMap<String, Vec<String>>,
    /// 文件私有函数的签名：(包, 文件, 名) → 各元数的签名。
    /// 只有「包里这个名字已被别的文件占了、放不进同一个重载集」的那些才进这儿，见 声明.rs。
    pub private_sigs: HashMap<(String, String, String), Vec<FnSignature>>,
    /// 当前正在处理的文件（查 private_sigs 用）
    pub current_file: Option<String>,
    /// 结构体注册表：索引即 Qi类型::结构体(idx) 的 idx。
    pub struct_def: Vec<StructInfo>,
    /// (声明包, 结构体名) → 索引。跨包同名结构体各占一条，互不干扰。
    struct_key_idx: HashMap<(Option<String>, String), u32>,
    /// 结构体名 → 所有同名索引（无限定名解析的全局唯一性判定 / 歧义诊断用）。
    struct_same_name: HashMap<String, Vec<u32>>,
    /// 枚举注册表：索引即 Qi类型::枚举/装箱枚举(idx) 的 idx。
    pub enum_def: Vec<EnumInfo>,
    /// (声明包, 枚举名) → 索引。跨包同名枚举各占一条。
    enum_key_idx: HashMap<(Option<String>, String), u32>,
    /// 枚举名 → 所有同名索引（无限定名解析 / 歧义诊断用）。
    enum_same_name: HashMap<String, Vec<u32>>,
    /// 类型别名注册表：(声明包, 别名) → 目标类型 AST。跨包同名各占一条。
    type_aliases_by_pkg: HashMap<(Option<String>, String), crate::parser::ast::TypeNode>,
    /// 类型别名同名表：别名 → 所有 (声明包, 目标类型) 定义。
    type_aliases_same_name: HashMap<String, Vec<(Option<String>, crate::parser::ast::TypeNode)>>,
    /// destructure 导入映射：(使用方包, 符号名) → 来源包名。
    /// `导入 Web::{应用}` 让 使用方 里裸名 `应用` 优先解析到 Web 包
    /// （结构体与函数共用 —— 跨包同名符号靠它消歧）。
    sym_imports: HashMap<(Option<String>, String), String>,
    /// 同一使用方对同名符号 destructure 导入了多个来源 → 歧义，禁用导入映射。
    sym_import_ambiguous: HashSet<(Option<String>, String)>,
    /// 方法签名：(结构体索引, 方法名, 元数) → 签名（参数不含接收者）。
    /// 按索引（而非名字）挂 —— 跨包同名结构体的方法互不串位。
    /// 键带元数 —— 同一接收器上同名方法按参数个数重载（与自由函数一致）；
    /// 不带的话第二个同名方法会把第一个的签名覆盖，调用报「缺少第 N 个形参」。
    pub method: HashMap<(u32, String, usize), FnSignature>,
    /// 函数默认参数值 AST：函数名 → 每个形参的可选默认值表达式（供调用少传时补齐）。
    pub fn_defaults: HashMap<String, Vec<Option<crate::parser::ast::AstNode>>>,
    /// 函数形参名：函数名 → 形参名列表（签名只存类型，`工具模式` 生成 schema 需要名字）。
    pub fn_param_names: HashMap<String, Vec<String>>,
    /// 函数编译期注解元数据（`工具模式`/`工具描述`/`工具风险` 消费）。
    pub fn_annotations: HashMap<String, FnMetadata>,
    /// 变参函数集合：末位形参是 `名字...: T`（签名里已按 数组(T) 登记），
    /// 调用点须把多余尾实参打包成数组后再传。
    pub fn_variadic: HashSet<String>,
    /// 外部 C 函数名集合（`外部 "库" { ... }` 声明的）。签名同样存进 函数 表
    /// （供返回类型推断），但调用走 C ABI 专用降级、返回不纳入 ARC。
    pub extern_fn: HashSet<String>,
    /// 外部函数里被标成 32 位的位置：函数名 → (每个形参的可选宽度, 返回值的可选宽度)。
    ///
    /// qi 的 `整数` 是 i64，而 C 的 `int` 只有 32 位 —— 用 i64 原型去接 `int` 返回值，
    /// 读到的是没被写过的高 32 位（`-1` 变 4294967295）。签名在 `函数` 表里仍登记成
    /// `整数`（类型推断毫不知情），只有建原型和调用点查这张表，按 i32 收发再补符号扩展。
    pub extern_c_widths: HashMap<String, (Vec<Option<CIntWidth>>, Option<CIntWidth>)>,
    /// 函数值签名注册表：索引即 Qi类型::函数值(idx) 的 idx。
    pub fn_value_sigs: Vec<FnSignature>,
    /// 顶层函数名 → 其函数值签名索引（登记函数时预填，供「函数名当值」）。
    /// **扁平表，裸名为键** —— 无包程序 / 单文件走它。多包程序靠下面那张按包的表。
    fn_val_idx_table: HashMap<String, u32>,
    /// (包, 函数名) → 函数值签名索引。
    ///
    /// 为什么不能只有扁平那张：它按裸名幂等、先登记的赢，而导入包先于本地模块登记。
    /// 于是「本模块的 删一条(上下文) 当函数值传出去」会拿到 qi-web 里那个
    /// 四参数 删一条 的签名，按元数 4 去 mangle，报「trampoline 目标缺失」。
    /// 名字撞车在跨包场景下是常态（删一条 / 加一条 / 查一下 这种名字谁都会起），
    /// 所以跟 函数按包、结构体键索引 一样按包建键，解析走同一套优先级阶梯。
    fn_val_idx_by_pkg: HashMap<(String, String), u32>,
    /// 当前正在生成的函数所属包名（用于跨包同名函数消歧）。
    pub current_pkg: Option<String>,
    scope: Vec<HashMap<String, QiType>>,
    // ───────── 用户泛型（单态化）─────────
    /// 泛型枚举模板：模板名 → 模板（跨包共享名字，v1 不做同名消歧）。
    pub generic_enum_templates: HashMap<String, GenericEnumTemplate>,
    /// 泛型结构体模板：模板名 → 模板。
    pub generic_struct_templates: HashMap<String, GenericStructTemplate>,
    /// 泛型函数模板：模板名 → 模板 AST。
    pub generic_fn_templates: HashMap<String, GenericFnTemplate>,
    /// 类型参数绑定栈：解析类型 时 `自定义类型("T")` 先查栈顶。
    /// 泛型函数实例体生成期间压该实例的绑定；实例化枚举/结构体模板时临时再压一层。
    type_param_stack: Vec<HashMap<String, QiType>>,
    // ───────── 特性（trait）─────────
    /// 特性注册表：特性名 → 方法签名表（含默认体）。
    pub trait_def: HashMap<String, TraitInfo>,
    /// 特性实现注册表：(特性名, 结构体索引) —— `实现 特性X 对于 类型Y` 收集。
    /// 泛型约束 `<T: 特性X>` 单态化时据此校验实参类型。
    pub trait_impls: HashSet<(String, u32)>,
    /// 标准库导入别名 → 真实模块名（`导入 标准库.JSON 作为 J` → J→JSON）。
    ///
    /// 类型推断要用：`{J.获取字符串(状态,"标题")}` 这种别名限定调用，光看注册表
    /// 查不到「J」这个模块，返回类型就成了 未知 —— 表现是 HTML 洞报
    /// 「只接受 字符串、HTML块…」，而你写的明明就是字符串。别名表得跟着进符号表。
    pub stdlib_aliases: HashMap<String, String>,

    /// 用户包别名 → 导入路径全名。`导入 Web.查询 作为 查` → 查 => "Web.查询"。
    ///
    /// 跟 标准库别名 同一个理由，只是踩的坑更贵：`变量 行 = 查.取一条(q)` 这种
    /// **不带类型注解**的模块限定调用，推断不出返回类型就落到 未知，而 语句.rs
    /// 的兜底会把未知的变量槽定成 **整数** —— 于是一个返回字符串的函数，
    /// 结果被 ptrtoint 成整数存进槽里。再把它喂给 字符串::等于 就是拿整数当
    /// 指针 CStr::from_ptr，段错误。qi-web 自己的 仓储.查找 就是这么坏的。
    pub pkg_alias: HashMap<String, String>,
}

impl SymbolTable {
    pub fn new() -> Self {
        SymbolTable {
            private_sigs: HashMap::new(),
            current_file: None,
            func: HashMap::new(),
            fns_by_pkg: HashMap::new(),
            packages_by_function: HashMap::new(),
            struct_def: Vec::new(),
            struct_key_idx: HashMap::new(),
            struct_same_name: HashMap::new(),
            enum_def: Vec::new(),
            enum_key_idx: HashMap::new(),
            enum_same_name: HashMap::new(),
            type_aliases_by_pkg: HashMap::new(),
            type_aliases_same_name: HashMap::new(),
            sym_imports: HashMap::new(),
            sym_import_ambiguous: HashSet::new(),
            method: HashMap::new(),
            fn_defaults: HashMap::new(),
            fn_param_names: HashMap::new(),
            fn_annotations: HashMap::new(),
            fn_variadic: HashSet::new(),
            extern_fn: HashSet::new(),
            extern_c_widths: HashMap::new(),
            fn_value_sigs: Vec::new(),
            fn_val_idx_table: HashMap::new(),
            fn_val_idx_by_pkg: HashMap::new(),
            current_pkg: None,
            scope: vec![HashMap::new()],
            generic_enum_templates: HashMap::new(),
            generic_struct_templates: HashMap::new(),
            generic_fn_templates: HashMap::new(),
            type_param_stack: Vec::new(),
            trait_def: HashMap::new(),
            trait_impls: HashSet::new(),
            stdlib_aliases: HashMap::new(),
            pkg_alias: HashMap::new(),
        }
    }

    /// 名字是否为已声明的特性（且不与具体类型撞名 —— 结构体/枚举优先）。
    pub fn is_trait_name(&self, name: &str) -> bool {
        self.trait_def.contains_key(name)
            && self.struct_index(name).is_none()
            && self.enum_index(name).is_none()
    }

    /// 类型 t 是否实现了特性（仅结构体可实现；其他类型一律否）。
    pub fn type_implements_trait(&self, t: QiType, trait_name: &str) -> bool {
        match t.struct_index() {
            Some(idx) => self.trait_impls.contains(&(trait_name.to_string(), idx)),
            None => false,
        }
    }

    /// 面向用户报错的类型显示名（结构体给裸名，不带索引前缀）。
    pub fn type_display_name(&self, t: QiType) -> String {
        match t {
            QiType::Struct(i) => self
                .struct_def
                .get(i as usize)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| format!("结构体{}", i)),
            _ => self.type_name(t),
        }
    }

    /// 压入一层类型参数绑定（泛型实例体生成 / 模板实例化期间）。
    pub fn push_type_params(&mut self, binding: HashMap<String, QiType>) {
        self.type_param_stack.push(binding);
    }

    /// 弹出最近一层类型参数绑定。
    pub fn pop_type_params(&mut self) {
        self.type_param_stack.pop();
    }

    /// 栈顶绑定里查类型参数名（只查最近一层 —— 模板实例化时外层函数的 T 不可见）。
    fn lookup_type_param(&self, name: &str) -> Option<QiType> {
        self.type_param_stack
            .last()
            .and_then(|m| m.get(name))
            .copied()
    }

    /// destructure 导入的来源包（歧义时 None）。
    pub fn import_source(&self, name: &str) -> Option<&str> {
        let key = (self.current_pkg.clone(), name.to_string());
        if self.sym_import_ambiguous.contains(&key) {
            return None;
        }
        self.sym_imports.get(&key).map(|s| s.as_str())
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
        for segment in src.split('.') {
            if !v.iter().any(|s| s == segment) {
                v.push(segment.to_string());
            }
        }
        v
    }

    /// 这个名字在整个编译单元里是否作为函数/结构体/枚举/枚举变体存在。
    /// 供导入校验用：宁可放行也不误报，只拦「根本不存在」。
    pub fn name_exists_in_any_pkg(&self, name: &str) -> bool {
        if self.func.contains_key(name) {
            return true;
        }
        if self.packages_by_function.contains_key(name) {
            return true;
        }
        if self.struct_def.iter().any(|s| s.name == name) {
            return true;
        }
        if self
            .enum_def
            .iter()
            .any(|e| e.name == name || e.variant.iter().any(|v| v.name == name))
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
        // 特性名与类型别名也可被导入
        if self.trait_def.contains_key(name) || self.type_aliases_same_name.contains_key(name) {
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
    pub fn fn_candidate_pkgs_by_arity(&self, name: &str, arg_count: usize) -> Vec<String> {
        // 反向索引已按包名升序去重
        self.fn_candidate_pkgs(name)
            .into_iter()
            .filter(|p| {
                self.fns_by_pkg
                    .get(&(p.clone(), name.to_string()))
                    .is_some_and(|sig_set| sig_set.iter().any(|s| s.params.len() == arg_count))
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
        self.fns_by_pkg.entry((pkg, name)).or_default().push(sig);
    }

    /// 在**指定包**里解析重载集（调用点写了限定名时用，不看当前包）。
    pub fn overload_set_in_pkg(&self, pkg: &str, name: &str) -> Option<&Vec<FnSignature>> {
        self.fns_by_pkg.get(&(pkg.to_string(), name.to_string()))
    }

    /// 解析一个函数名对应的**重载集**（同一 (包,名) 下按元数区分的多个签名）：
    /// 1) 当前包内；2) destructure 导入来源包；3) 全局唯一定义包。
    ///
    /// 多包同名且无法定位 → None（不随机挑 —— 调用处按未定义/歧义报错）。
    pub fn overload_set(&self, name: &str) -> Option<&Vec<FnSignature>> {
        if let Some(pkg) = &self.current_pkg {
            if let Some(v) = self.fns_by_pkg.get(&(pkg.clone(), name.to_string())) {
                return Some(v);
            }
        }
        // 模块路径 ≠ 真实包名（见 导入来源候选），全路径/各段逐个试
        for src in self.import_source_candidates(name) {
            if let Some(v) = self.fns_by_pkg.get(&(src, name.to_string())) {
                return Some(v);
            }
        }
        match self.fn_candidate_pkgs(name).as_slice() {
            [unique] => self.fns_by_pkg.get(&(unique.clone(), name.to_string())),
            _ => None,
        }
    }

    /// 本文件自己的、走文件符号的私有函数（按名）。
    fn own_private_sigs(&self, name: &str) -> &[FnSignature] {
        let (Some(pkg), Some(file)) = (&self.current_pkg, &self.current_file) else {
            return &[];
        };
        if self.private_sigs.is_empty() {
            return &[];
        }
        self.private_sigs
            .get(&(pkg.clone(), file.clone(), name.to_string()))
            .map_or(&[], |v| v.as_slice())
    }

    /// 本文件自己的私有函数，按元数精确匹配。
    pub fn own_private_sig(&self, name: &str, arity: usize) -> Option<&FnSignature> {
        self.own_private_sigs(name)
            .iter()
            .find(|s| s.params.len() == arity)
    }

    /// 解析函数签名（不区分重载 —— 取重载集第一个；重载均要求返回类型一致，
    /// 故返回类型推断用它安全）。无包定义时回退扁平表（无包程序 / 单文件）。
    ///
    /// 本文件的私有函数最优先，与调用点的符号解析同一口径。
    pub fn resolve_fn(&self, name: &str) -> Option<&FnSignature> {
        if let Some(s) = self.own_private_sigs(name).first() {
            return Some(s);
        }
        if let Some(v) = self.overload_set(name) {
            return v.first();
        }
        self.func.get(name)
    }

    /// 按实参个数解析具体的那个重载。单一定义 → 直接返回它（保留默认参数/变参的
    /// 下游补齐语义）；多重载 → 按形参个数精确匹配（重载集内禁默认/变参，登记时已保证）。
    pub fn resolve_overload(&self, name: &str, arg_count: usize) -> Option<&FnSignature> {
        if let Some(s) = self.own_private_sig(name, arg_count) {
            return Some(s);
        }
        if let Some(v) = self.overload_set(name) {
            if v.len() == 1 {
                return v.first();
            }
            return v.iter().find(|s| s.params.len() == arg_count);
        }
        self.func.get(name)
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
    pub fn lookup_method(&self, idx: u32, nm: &str, arg_count: usize) -> Option<&FnSignature> {
        if let Some(s) = self.method.get(&(idx, nm.to_string(), arg_count)) {
            return Some(s);
        }
        let mut candidate = self
            .method
            .iter()
            .filter(|((i, n, _), _)| *i == idx && n == nm)
            .map(|(_, s)| s);
        let head_val = candidate.next()?;
        if candidate.next().is_some() {
            return None;
        }
        Some(head_val)
    }

    pub fn fn_value_sig(&self, idx: u32) -> Option<&FnSignature> {
        self.fn_value_sigs.get(idx as usize)
    }

    /// 为一个顶层函数预登记「作为值」的签名索引（登记函数时调用）。
    ///
    /// 两张表都登：按包那张认当前包（同名不同包各占一条，互不覆盖），
    /// 扁平那张保持「先登记的赢」的老行为，只服务无包程序。
    pub fn preregister_fn_value(&mut self, name: &str) {
        if let Some(pkg) = self.current_pkg.clone() {
            let key = (pkg.clone(), name.to_string());
            if !self.fn_val_idx_by_pkg.contains_key(&key) {
                // 取本包内该名字的签名。重载（同名多元数）在函数值场景本来就是
                // 歧义，闭包.rs 会明确报错，这里取第一个不影响诊断。
                let sig = self
                    .fns_by_pkg
                    .get(&key)
                    .and_then(|v| v.first())
                    .cloned()
                    .or_else(|| self.func.get(name).cloned());
                if let Some(sig) = sig {
                    let idx = self.register_fn_value_sig(sig);
                    self.fn_val_idx_by_pkg.insert(key, idx);
                }
            }
        }
        if self.fn_val_idx_table.contains_key(name) {
            return;
        }
        if let Some(sig) = self.func.get(name).cloned() {
            let idx = self.register_fn_value_sig(sig);
            self.fn_val_idx_table.insert(name.to_string(), idx);
        }
    }

    /// 顶层函数名 → 其函数值类型（供「函数名当值」用）。immutable。
    ///
    /// 优先级跟 重载集 一模一样：当前包 → destructure 导入来源包 → 全局唯一定义包，
    /// 都落空才回退扁平表。**本模块自己的定义永远排在导入包前面** —— 这正是
    /// 只有扁平表时会错的地方。
    pub fn fn_as_value(&self, name: &str) -> Option<QiType> {
        if let Some(s) = self.own_private_sigs(name).first() {
            return self.find_fn_value_sig_index(s).map(QiType::FnValue);
        }
        self.fn_value_index_pos(name)
            .or_else(|| self.fn_val_idx_table.get(name).copied())
            .map(QiType::FnValue)
    }

    /// 按包解析函数值签名索引；解析不到返回 None（由调用方回退扁平表）。
    fn fn_value_index_pos(&self, name: &str) -> Option<u32> {
        if let Some(pkg) = &self.current_pkg {
            if let Some(i) = self.fn_val_idx_by_pkg.get(&(pkg.clone(), name.to_string())) {
                return Some(*i);
            }
        }
        for src in self.import_source_candidates(name) {
            if let Some(i) = self.fn_val_idx_by_pkg.get(&(src, name.to_string())) {
                return Some(*i);
            }
        }
        match self.fn_candidate_pkgs(name).as_slice() {
            [unique] => self
                .fn_val_idx_by_pkg
                .get(&(unique.clone(), name.to_string()))
                .copied(),
            _ => None,
        }
    }

    pub fn enter_scope(&mut self) {
        self.scope.push(HashMap::new());
    }

    pub fn exit_scope(&mut self) {
        self.scope.pop();
    }

    /// 在当前作用域声明变量类型。
    pub fn declare_var(&mut self, name: &str, t: QiType) {
        if let Some(scope) = self.scope.last_mut() {
            scope.insert(name.to_string(), t);
        }
    }

    /// 在全局作用域（栈底 作用域[0]）声明变量类型。全局无论何时可见。
    pub fn declare_global(&mut self, name: &str, t: QiType) {
        if let Some(scope) = self.scope.first_mut() {
            scope.insert(name.to_string(), t);
        }
    }

    /// 由内向外查找变量类型。
    pub fn lookup_var(&self, name: &str) -> Option<QiType> {
        for scope in self.scope.iter().rev() {
            if let Some(t) = scope.get(name) {
                return Some(*t);
            }
        }
        None
    }

    /// 登记一个结构体，返回其索引。按 (包, 名字) 幂等 —— 同包同名只登记一次，
    /// **跨包同名各占独立索引**（布局/方法互不干扰）。
    pub fn register_struct(&mut self, info: StructInfo) -> u32 {
        let key = (info.pkg.clone(), info.name.clone());
        if let Some(idx) = self.struct_key_idx.get(&key) {
            return *idx;
        }
        let idx = self.struct_def.len() as u32;
        self.struct_key_idx.insert(key, idx);
        self.struct_same_name
            .entry(info.name.clone())
            .or_default()
            .push(idx);
        self.struct_def.push(info);
        idx
    }

    /// 登记一条 destructure 导入映射：使用方包 里裸名 `名字` 来自 `来源包`。
    /// 同名多来源 → 记歧义（解析时禁用映射，落到全局唯一性判定）。
    pub fn register_symbol_import(&mut self, caller: Option<String>, name: &str, source_pkg: &str) {
        let key = (caller, name.to_string());
        match self.sym_imports.get(&key) {
            Some(old) if old != source_pkg => {
                self.sym_import_ambiguous.insert(key);
            }
            Some(_) => {}
            None => {
                self.sym_imports.insert(key, source_pkg.to_string());
            }
        }
    }

    /// 按模块限定名（包名或 `作为` 别名）生成有序候选包名列表：
    /// 1) 别名目标全路径（`Web.查询`）
    /// 2) 目标末段（`查询`）与首段（`Web`）
    /// 3) 限定名本身（`Web`）
    pub fn pkg_qualifier_candidates(&self, qual: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut push_uniq = |s: &str| {
            if !s.is_empty() && !out.iter().any(|x| x == s) {
                out.push(s.to_string());
            }
        };
        if let Some(target) = self.pkg_alias.get(qual) {
            push_uniq(target);
            if let Some(last) = target.rsplit('.').next() {
                push_uniq(last);
            }
            if let Some(first) = target.split('.').next() {
                push_uniq(first);
            }
        }
        push_uniq(qual);
        out
    }

    /// 按模块限定名解析用户包内的函数所在真实包名（支持精确匹配与唯一子包匹配）。
    pub fn resolve_pkg_for_fn(&self, qual: &str, fn_name: &str) -> Option<String> {
        let cands = self.pkg_qualifier_candidates(qual);
        for c in &cands {
            if self
                .fns_by_pkg
                .contains_key(&(c.clone(), fn_name.to_string()))
            {
                return Some(c.clone());
            }
        }
        // 子包再导出兜底：例如 `导入 Web;` 后调 `Web.某函数`，该函数声明在 `包 Web.子模块;`
        for c in &cands {
            let prefix = format!("{}.", c);
            let mut matched: Option<&String> = None;
            let mut ambiguous = false;
            for (pkg, name) in self.fns_by_pkg.keys() {
                if name == fn_name && pkg.starts_with(&prefix) {
                    if matched.is_some() {
                        ambiguous = true;
                        break;
                    }
                    matched = Some(pkg);
                }
            }
            if !ambiguous {
                if let Some(pkg) = matched {
                    return Some(pkg.clone());
                }
            }
        }
        None
    }

    // ───────────────────────── 类型别名注册与解析 ─────────────────────────

    /// 登记一个类型别名（按 (包, 名字) 幂等；同包重复定义且目标不同 → 编译报错）。
    pub fn register_type_alias(
        &mut self,
        pkg: Option<String>,
        name: String,
        target: crate::parser::ast::TypeNode,
    ) -> Result<(), String> {
        let key = (pkg.clone(), name.clone());
        if let Some(prev) = self.type_aliases_by_pkg.get(&key) {
            if prev != &target {
                return Err(format!(
                    "类型别名 {} 在包 {} 中重复定义且目标类型不一致",
                    name,
                    pkg.as_deref().unwrap_or("(无包)")
                ));
            }
            return Ok(());
        }
        self.type_aliases_by_pkg.insert(key, target.clone());
        self.type_aliases_same_name
            .entry(name)
            .or_default()
            .push((pkg, target));
        Ok(())
    }

    /// 按名字（支持 `包.别名` / `别名`）查找类型别名，返回 `(声明包, 目标 TypeNode)`。
    pub fn lookup_type_alias(
        &self,
        name: &str,
    ) -> Option<(Option<String>, crate::parser::ast::TypeNode)> {
        self.lookup_type_alias_in_pkg(name, self.current_pkg.as_deref())
    }

    fn lookup_type_alias_in_pkg(
        &self,
        name: &str,
        pkg_ctx: Option<&str>,
    ) -> Option<(Option<String>, crate::parser::ast::TypeNode)> {
        if let Some((qual, bare)) = name.rsplit_once('.') {
            let cands = self.pkg_qualifier_candidates(qual);
            for c in &cands {
                if let Some(t) = self
                    .type_aliases_by_pkg
                    .get(&(Some(c.clone()), bare.to_string()))
                {
                    return Some((Some(c.clone()), t.clone()));
                }
            }
            for c in &cands {
                let prefix = format!("{}.", c);
                let mut matched: Option<(Option<String>, crate::parser::ast::TypeNode)> = None;
                let mut ambiguous = false;
                for ((pkg_opt, aname), target) in &self.type_aliases_by_pkg {
                    if aname == bare {
                        if let Some(pkg) = pkg_opt {
                            if pkg.starts_with(&prefix) {
                                if matched.is_some() {
                                    ambiguous = true;
                                    break;
                                }
                                matched = Some((pkg_opt.clone(), target.clone()));
                            }
                        }
                    }
                }
                if !ambiguous {
                    if let Some(found) = matched {
                        return Some(found);
                    }
                }
            }
            return match self.type_aliases_same_name.get(bare).map(|v| v.as_slice()) {
                Some([unique]) => Some(unique.clone()),
                _ => None,
            };
        }
        let key = (pkg_ctx.map(|s| s.to_string()), name.to_string());
        if let Some(t) = self.type_aliases_by_pkg.get(&key) {
            return Some((key.0, t.clone()));
        }
        if pkg_ctx == self.current_pkg.as_deref() {
            for src in self.import_source_candidates(name) {
                if let Some(t) = self
                    .type_aliases_by_pkg
                    .get(&(Some(src.clone()), name.to_string()))
                {
                    return Some((Some(src), t.clone()));
                }
            }
        }
        match self.type_aliases_same_name.get(name).map(|v| v.as_slice()) {
            Some([unique]) => Some(unique.clone()),
            _ => None,
        }
    }

    /// 校验全部已登记的类型别名无循环定义（例如 `类型 A = B; 类型 B = A;` 或 `类型 A = 数组<A>;`）。
    pub fn validate_type_aliases(&self) -> Result<(), String> {
        let mut keys: Vec<(Option<String>, String)> =
            self.type_aliases_by_pkg.keys().cloned().collect();
        keys.sort();
        for (pkg, name) in keys {
            let mut path: Vec<(Option<String>, String)> = vec![(pkg.clone(), name.clone())];
            if let Some(target) = self.type_aliases_by_pkg.get(&(pkg.clone(), name.clone())) {
                self.check_alias_cycle(target, pkg.as_deref(), &mut path)?;
            }
        }
        Ok(())
    }

    fn check_alias_cycle(
        &self,
        t: &crate::parser::ast::TypeNode,
        pkg_ctx: Option<&str>,
        path: &mut Vec<(Option<String>, String)>,
    ) -> Result<(), String> {
        use crate::parser::ast::TypeNode;
        match t {
            TypeNode::CustomType(name) => {
                if let Some((alias_pkg, target)) = self.lookup_type_alias_in_pkg(name, pkg_ctx) {
                    let bare = name.rsplit('.').next().unwrap_or(name).to_string();
                    let key = (alias_pkg.clone(), bare);
                    if let Some(pos) = path.iter().position(|k| k == &key) {
                        let mut chain: Vec<String> =
                            path[pos..].iter().map(|(_, n)| n.clone()).collect();
                        chain.push(key.1);
                        return Err(format!("类型别名存在循环定义：{}", chain.join(" -> ")));
                    }
                    path.push(key);
                    self.check_alias_cycle(&target, alias_pkg.as_deref(), path)?;
                    path.pop();
                }
            }
            TypeNode::ArrayType(a) => self.check_alias_cycle(&a.element_type, pkg_ctx, path)?,
            TypeNode::ListType(l) => self.check_alias_cycle(&l.element_type, pkg_ctx, path)?,
            TypeNode::SetType(s) => self.check_alias_cycle(&s.element_type, pkg_ctx, path)?,
            TypeNode::DictType(d) => {
                self.check_alias_cycle(&d.key_type, pkg_ctx, path)?;
                self.check_alias_cycle(&d.value_type, pkg_ctx, path)?;
            }
            TypeNode::ChannelType(c) => self.check_alias_cycle(&c.element_type, pkg_ctx, path)?,
            TypeNode::PointerType(p) => self.check_alias_cycle(&p.target_type, pkg_ctx, path)?,
            TypeNode::RefType(r) => self.check_alias_cycle(&r.target_type, pkg_ctx, path)?,
            TypeNode::FutureType(inner) => self.check_alias_cycle(inner, pkg_ctx, path)?,
            TypeNode::OptionType(o) => self.check_alias_cycle(&o.inner_type, pkg_ctx, path)?,
            TypeNode::ResultType(r) => {
                self.check_alias_cycle(&r.ok_type, pkg_ctx, path)?;
                self.check_alias_cycle(&r.err_type, pkg_ctx, path)?;
            }
            TypeNode::GenericType(g) => {
                for a in &g.type_arguments {
                    self.check_alias_cycle(a, pkg_ctx, path)?;
                }
            }
            TypeNode::FnType(f) => {
                for p in &f.parameters {
                    self.check_alias_cycle(p, pkg_ctx, path)?;
                }
                self.check_alias_cycle(&f.return_type, pkg_ctx, path)?;
            }
            TypeNode::TupleType(elems) => {
                for e in elems {
                    self.check_alias_cycle(e, pkg_ctx, path)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// 按名字解析结构体索引（带包上下文；支持 `包名.结构体` / `别名.结构体` 限定名，以及指向结构体的类型别名）：
    /// 0) 若含 `.` 限定前缀，先按限定包/别名精确消歧；
    /// 1) 当前包自己声明的；
    /// 2) 当前包 destructure 导入的来源包声明的；
    /// 3) 全局唯一同名的；
    /// 4) 若未直接命中但同名类型别名指向结构体，则递归解析别名目标结构体。
    ///
    /// 多包同名且无法定位 → None（调用处报编译错误，见 结构体解析错误）——
    /// 宁报错不静默选错。
    pub fn struct_index(&self, name: &str) -> Option<u32> {
        let mut visited = HashSet::new();
        self.struct_index_in_pkg(name, self.current_pkg.as_deref(), &mut visited)
    }

    fn struct_index_direct(&self, name: &str, pkg_ctx: Option<&str>) -> Option<u32> {
        if let Some((qual, bare)) = name.rsplit_once('.') {
            let cands = self.pkg_qualifier_candidates(qual);
            for c in &cands {
                if let Some(idx) = self
                    .struct_key_idx
                    .get(&(Some(c.clone()), bare.to_string()))
                {
                    return Some(*idx);
                }
            }
            for c in &cands {
                let prefix = format!("{}.", c);
                let mut matched: Option<u32> = None;
                let mut ambiguous = false;
                for ((pkg_opt, sname), idx) in &self.struct_key_idx {
                    if sname == bare {
                        if let Some(pkg) = pkg_opt {
                            if pkg.starts_with(&prefix) {
                                if matched.is_some() {
                                    ambiguous = true;
                                    break;
                                }
                                matched = Some(*idx);
                            }
                        }
                    }
                }
                if !ambiguous {
                    if let Some(idx) = matched {
                        return Some(idx);
                    }
                }
            }
            // 模块路径与声明包名不一致但全局唯一时放行（兼容旧代码）
            return match self.struct_same_name.get(bare).map(|v| v.as_slice()) {
                Some([unique]) => Some(*unique),
                _ => None,
            };
        }
        let key = (pkg_ctx.map(|s| s.to_string()), name.to_string());
        if let Some(idx) = self.struct_key_idx.get(&key) {
            return Some(*idx);
        }
        // 模块路径 ≠ 真实包名（见 导入来源候选），全路径/各段逐个试
        if pkg_ctx == self.current_pkg.as_deref() {
            for src in self.import_source_candidates(name) {
                if let Some(idx) = self.struct_key_idx.get(&(Some(src), name.to_string())) {
                    return Some(*idx);
                }
            }
        }
        match self.struct_same_name.get(name).map(|v| v.as_slice()) {
            Some([unique]) => Some(*unique),
            _ => None,
        }
    }

    fn struct_index_in_pkg(
        &self,
        name: &str,
        pkg_ctx: Option<&str>,
        visited: &mut HashSet<(Option<String>, String)>,
    ) -> Option<u32> {
        if let Some(idx) = self.struct_index_direct(name, pkg_ctx) {
            return Some(idx);
        }
        if let Some((alias_pkg, target)) = self.lookup_type_alias_in_pkg(name, pkg_ctx) {
            let bare = name.rsplit('.').next().unwrap_or(name).to_string();
            if !visited.insert((alias_pkg.clone(), bare)) {
                return None;
            }
            match target {
                crate::parser::ast::TypeNode::CustomType(target_name)
                | crate::parser::ast::TypeNode::StructType(crate::parser::ast::StructType {
                    name: target_name,
                    ..
                }) => {
                    return self.struct_index_in_pkg(&target_name, alias_pkg.as_deref(), visited);
                }
                _ => {}
            }
        }
        None
    }

    /// 只查**当前包自己声明**的结构体（字段解析第二趟用：声明必然属于本包）。
    pub fn cur_pkg_struct_index(&self, name: &str) -> Option<u32> {
        self.struct_key_idx
            .get(&(self.current_pkg.clone(), name.to_string()))
            .copied()
    }

    /// 结构体名解析失败时的诊断消息：区分「未定义」与「跨包同名歧义」。
    pub fn struct_resolve_error(&self, name: &str) -> String {
        match self.struct_same_name.get(name) {
            Some(v) if v.len() > 1 => {
                let pkgs: Vec<String> = v
                    .iter()
                    .filter_map(|i| self.struct_def.get(*i as usize))
                    .map(|s| s.pkg.clone().unwrap_or_else(|| "(无包)".to_string()))
                    .collect();
                // 建议里写「模块路径」而不是包名：包声明名（如 账户）不一定能当
                // 导入路径解析（会报「无法找到导入模块」），照包名抄必然踩坑
                format!(
                    "结构体名 {} 歧义：同名结构体定义于多个包（{}）。\
                     请把 `导入 <模块路径>;` 改成 `导入 <模块路径>::{{{}}}` 指明来源\
                     （模块路径 = 导入该依赖时写的路径，如 `导入 Web.账户::{{{}}}`；\
                     直接拿包名当路径可能解析不到）",
                    name,
                    pkgs.join("、"),
                    name,
                    name
                )
            }
            _ => format!("未定义的结构体: {}", name),
        }
    }

    /// 按索引拿结构体信息。
    pub fn struct_info(&self, idx: u32) -> Option<&StructInfo> {
        self.struct_def.get(idx as usize)
    }

    // ───────────────────────── 枚举注册（与结构体同款） ─────────────────────────

    /// 登记一个枚举（按 (包, 名字) 幂等；跨包同名各占独立索引）。返回索引。
    pub fn register_enum(&mut self, info: EnumInfo) -> u32 {
        let key = (info.pkg.clone(), info.name.clone());
        if let Some(idx) = self.enum_key_idx.get(&key) {
            return *idx;
        }
        let idx = self.enum_def.len() as u32;
        self.enum_key_idx.insert(key, idx);
        self.enum_same_name
            .entry(info.name.clone())
            .or_default()
            .push(idx);
        self.enum_def.push(info);
        idx
    }

    /// 按名字解析枚举索引（当前包 → 导入来源 → 全局唯一），与 结构体索引 同款。
    pub fn enum_index(&self, name: &str) -> Option<u32> {
        if let Some((qual, bare)) = name.rsplit_once('.') {
            let cands = self.pkg_qualifier_candidates(qual);
            for c in &cands {
                if let Some(idx) = self.enum_key_idx.get(&(Some(c.clone()), bare.to_string())) {
                    return Some(*idx);
                }
            }
            for c in &cands {
                let prefix = format!("{}.", c);
                let mut matched: Option<u32> = None;
                let mut ambiguous = false;
                for ((pkg_opt, ename), idx) in &self.enum_key_idx {
                    if ename == bare {
                        if let Some(pkg) = pkg_opt {
                            if pkg.starts_with(&prefix) {
                                if matched.is_some() {
                                    ambiguous = true;
                                    break;
                                }
                                matched = Some(*idx);
                            }
                        }
                    }
                }
                if !ambiguous {
                    if let Some(idx) = matched {
                        return Some(idx);
                    }
                }
            }
            return match self.enum_same_name.get(bare).map(|v| v.as_slice()) {
                Some([unique]) => Some(*unique),
                _ => None,
            };
        }
        let key = (self.current_pkg.clone(), name.to_string());
        if let Some(idx) = self.enum_key_idx.get(&key) {
            return Some(*idx);
        }
        // 模块路径 ≠ 真实包名（见 导入来源候选），全路径/各段逐个试
        for src in self.import_source_candidates(name) {
            if let Some(idx) = self.enum_key_idx.get(&(Some(src), name.to_string())) {
                return Some(*idx);
            }
        }
        match self.enum_same_name.get(name).map(|v| v.as_slice()) {
            Some([unique]) => Some(*unique),
            _ => None,
        }
    }

    /// 只查本包自己声明的枚举（变体解析第二趟用）。
    pub fn cur_pkg_enum_index(&self, name: &str) -> Option<u32> {
        self.enum_key_idx
            .get(&(self.current_pkg.clone(), name.to_string()))
            .copied()
    }

    /// 按索引拿枚举信息。
    pub fn enum_info(&self, idx: u32) -> Option<&EnumInfo> {
        self.enum_def.get(idx as usize)
    }

    /// 装箱枚举类型归一化：把结构体字段/枚举载荷里记成 `枚举(i)` 但 i 实际装箱的
    /// 类型升级为 `装箱枚举(i)`。
    /// 背景：`解析结构体字段` 跑在 `解析枚举变体`（回填 装箱 标志）之前，且枚举
    /// 载荷解析期间前向引用的枚举装箱标志也未回填 —— 两处都可能残留裸 `枚举(i)`。
    /// 裸 `枚举` 非 RC 类型：LLVM 槽是 i64、释放函数跳过该字段/载荷 → 装箱枚举
    /// 本体 + 载荷级联泄漏。所有类型登记完成后调用一次（建 LLVM 类型之前）。
    pub fn normalize_boxed_enum(&mut self) {
        let boxed_table: Vec<bool> = self.enum_def.iter().map(|e| e.boxed).collect();
        let upgraded = |t: &mut QiType| {
            if let QiType::Enum(i) = t {
                if boxed_table.get(*i as usize).copied().unwrap_or(false) {
                    *t = QiType::BoxedEnum(*i);
                }
            }
        };
        for s in &mut self.struct_def {
            for t in &mut s.field_types {
                upgraded(t);
            }
        }
        for e in &mut self.enum_def {
            for v in &mut e.variant {
                for t in &mut v.payload {
                    upgraded(t);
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
        Some(if info.boxed {
            QiType::BoxedEnum(idx)
        } else {
            QiType::Enum(idx)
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
            QiType::Int => "整数".to_string(),
            QiType::Float => "浮点数".to_string(),
            QiType::Bool => "布尔".to_string(),
            QiType::String => "字符串".to_string(),
            QiType::Void => "空".to_string(),
            QiType::Pointer => "指针".to_string(),
            QiType::Struct(i) => self
                .struct_def
                .get(i as usize)
                .map(|s| format!("结构体{}_{}", i, s.name))
                .unwrap_or_else(|| format!("结构体{}", i)),
            QiType::Enum(i) | QiType::BoxedEnum(i) => self
                .enum_def
                .get(i as usize)
                .map(|e| e.name.clone())
                .unwrap_or_else(|| format!("枚举{}", i)),
            QiType::FnValue(i) => format!("函数{}", i),
            QiType::Array(_) => "数组".to_string(),
            QiType::Dict(_) => "字典".to_string(),
            QiType::Channel(_) => "通道".to_string(),
            QiType::Future(_) => "未来".to_string(),
            QiType::Unknown => "未知".to_string(),
        }
    }

    /// Like `type_name`, but unique per type: containers spell out their element types.
    /// Instance names must use this. With plain `type_name`, `结果<数组<甲>>` and
    /// `结果<数组<乙>>` shared one instance and the second was read with the first's layout.
    fn unique_type_name(&self, t: QiType) -> String {
        let elem = |e: super::types::ElemType| self.unique_type_name(e.scalar());
        match t {
            QiType::Array(e) => format!("数组<{}>", elem(e)),
            QiType::Channel(e) => format!("通道<{}>", elem(e)),
            QiType::Future(e) => format!("未来<{}>", elem(e)),
            QiType::Dict(_) => match t.dict_key_val() {
                Some((k, v)) => format!("字典<{},{}>", elem(k), elem(v)),
                None => self.type_name(t),
            },
            _ => self.type_name(t),
        }
    }

    /// (模板名, 类型实参) 的稳定实例名：`盒装$字符串`、`对$整数`、`映射$整数$字符串`。
    /// 嵌套实例天然复用内层实例名（`盒装$对$整数`）。
    pub fn generic_instance_name(&self, template: &str, args: &[QiType]) -> String {
        let piece: Vec<String> = args.iter().map(|t| self.unique_type_name(*t)).collect();
        format!("{}${}", template, piece.join("$"))
    }

    /// 递归泛型的深度防护：实例名里 `$` 超过上限即报错（人话）。
    pub fn check_generic_depth(&self, inst_name: &str) -> Result<(), String> {
        if inst_name.matches('$').count() > MAX_GENERIC_DEPTH {
            return Err(format!(
                "泛型嵌套过深（超过 {} 层）：{}。请检查是否存在无限递归的泛型实例化（如 盒<盒<T>> 反复自我包装）",
                MAX_GENERIC_DEPTH,
                super::enum_gen::enum_display_name(inst_name)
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
        template: &str,
        type_args: &[QiType],
    ) -> Result<u32, String> {
        let elem = type_args.first().copied().unwrap_or(QiType::Unknown);
        let inst_name = self.generic_instance_name(template, type_args);
        self.check_generic_depth(&inst_name)?;
        let variant: Vec<EnumVariantInfo> = match template {
            "选项" => vec![
                EnumVariantInfo {
                    name: "有".to_string(),
                    tag: 0,
                    payload: vec![elem],
                },
                EnumVariantInfo {
                    name: "没有".to_string(),
                    tag: 1,
                    payload: vec![],
                },
            ],
            "结果" => vec![
                EnumVariantInfo {
                    name: "成功".to_string(),
                    tag: 0,
                    payload: vec![elem],
                },
                EnumVariantInfo {
                    name: "失败".to_string(),
                    tag: 1,
                    payload: vec![QiType::String],
                },
            ],
            _ => return self.instantiate_user_enum(template, type_args, &inst_name),
        };
        Ok(self.register_enum(EnumInfo {
            name: inst_name,
            pkg: None,
            variant,
            boxed: true,
            max_payload_slots: 1,
        }))
    }

    /// 用户泛型枚举模板 → 具体实例（实例化参数枚举 的用户模板分支）。
    fn instantiate_user_enum(
        &mut self,
        template: &str,
        type_args: &[QiType],
        inst_name: &str,
    ) -> Result<u32, String> {
        let t = self
            .generic_enum_templates
            .get(template)
            .cloned()
            .ok_or_else(|| format!("未知的参数化枚举模板: {}", template))?;
        if type_args.len() != t.type_params.len() {
            return Err(format!(
                "泛型枚举 {} 需要 {} 个类型实参，实际给了 {} 个",
                template,
                t.type_params.len(),
                type_args.len()
            ));
        }
        // 幂等：已实例化过直接复用
        if let Some(idx) = self.enum_key_idx.get(&(None, inst_name.to_string())) {
            return Ok(*idx);
        }
        // 1) 先按占位登记（装箱/最大载荷槽 由模板载荷个数决定，与 T 无关）——
        //    自引用模板（满(盒装<T>)）解析载荷时能查到自己。
        let boxed = t.variant.iter().any(|(_, p)| !p.is_empty());
        let max_payload_slots = t.variant.iter().map(|(_, p)| p.len()).max().unwrap_or(0);
        let placeholder_variant: Vec<EnumVariantInfo> = t
            .variant
            .iter()
            .enumerate()
            .map(|(i, (nm, _))| EnumVariantInfo {
                name: nm.clone(),
                tag: i as i64,
                payload: vec![],
            })
            .collect();
        let idx = self.register_enum(EnumInfo {
            name: inst_name.to_string(),
            pkg: None,
            variant: placeholder_variant,
            boxed,
            max_payload_slots,
        });
        // 2) 压 T→实参 绑定，逐变体解析载荷类型，回填
        let binding: HashMap<String, QiType> = t
            .type_params
            .iter()
            .cloned()
            .zip(type_args.iter().copied())
            .collect();
        self.push_type_params(binding);
        let mut variant: Vec<EnumVariantInfo> = Vec::new();
        for (i, (nm, payload_nodes)) in t.variant.iter().enumerate() {
            let payload: Vec<QiType> = payload_nodes
                .iter()
                .map(|tn| self.resolve_type(tn))
                .collect();
            variant.push(EnumVariantInfo {
                name: nm.clone(),
                tag: i as i64,
                payload,
            });
        }
        self.pop_type_params();
        self.enum_def[idx as usize].variant = variant;
        Ok(idx)
    }

    /// 用户泛型结构体模板 → 具体实例，登记进结构体注册表，返回索引。幂等。
    /// LLVM 具名 struct 类型由 后端::取结构体llvm 惰性补建（见 结构体.rs）。
    pub fn instantiate_param_struct(
        &mut self,
        template: &str,
        type_args: &[QiType],
    ) -> Result<u32, String> {
        let t = self
            .generic_struct_templates
            .get(template)
            .cloned()
            .ok_or_else(|| format!("未知的泛型结构体模板: {}", template))?;
        if type_args.len() != t.type_params.len() {
            return Err(format!(
                "泛型结构体 {} 需要 {} 个类型实参，实际给了 {} 个",
                template,
                t.type_params.len(),
                type_args.len()
            ));
        }
        let inst_name = self.generic_instance_name(template, type_args);
        self.check_generic_depth(&inst_name)?;
        if let Some(idx) = self.struct_key_idx.get(&(None, inst_name.clone())) {
            return Ok(*idx);
        }
        // 先占位登记（自引用可解析），再绑定解析字段类型回填
        let field_name: Vec<String> = t.field.iter().map(|(n, _, _)| n.clone()).collect();
        let placeholder: Vec<QiType> = t.field.iter().map(|_| QiType::Int).collect();
        // 泛型结构体模板不支持默认值（登记时已拒绝），实例字段默认一律 None。
        let default_placeholder: Vec<Option<crate::parser::ast::AstNode>> =
            t.field.iter().map(|_| None).collect();
        let desc_placeholder: Vec<Option<String>> = t.field.iter().map(|_| None).collect();
        let opt_placeholder: Vec<bool> = t.field.iter().map(|_| false).collect();
        let weak_placeholder: Vec<bool> = t.field.iter().map(|(_, _, w)| *w).collect();
        let idx = self.register_struct(StructInfo {
            name: inst_name,
            pkg: None,
            field_name,
            field_types: placeholder,
            field_defaults: default_placeholder,
            field_descs: desc_placeholder,
            field_optional: opt_placeholder,
            field_weak: weak_placeholder,
        });
        let binding: HashMap<String, QiType> = t
            .type_params
            .iter()
            .cloned()
            .zip(type_args.iter().copied())
            .collect();
        self.push_type_params(binding);
        let field_types: Vec<QiType> = t
            .field
            .iter()
            .map(|(_, tn, _)| self.resolve_type(tn))
            .collect();
        self.pop_type_params();
        self.struct_def[idx as usize].field_types = field_types;
        Ok(idx)
    }

    /// Intern an anonymous lightweight tuple struct `(T0, T1, ...)` with fields `"0"`, `"1"`, ...
    pub fn intern_tuple_struct(&mut self, elem_types: &[QiType]) -> u32 {
        let parts: Vec<String> = elem_types
            .iter()
            .map(|t| self.unique_type_name(*t))
            .collect();
        let name = format!("__元组${}", parts.join("$"));
        if let Some(&idx) = self.struct_key_idx.get(&(None, name.clone())) {
            return idx;
        }
        let n = elem_types.len();
        self.register_struct(StructInfo {
            name,
            pkg: None,
            field_name: (0..n).map(|i| i.to_string()).collect(),
            field_types: elem_types.to_vec(),
            field_defaults: vec![None; n],
            field_descs: vec![None; n],
            field_optional: vec![false; n],
            field_weak: vec![false; n],
        })
    }

    /// 通用入口：按模板种类把 (模板名, 类型实参) 单态化成具体 Qi 类型。
    /// 结构体模板 → 结构体(idx)；枚举模板（含内建 选项/结果）→ 枚举/装箱枚举(idx)。
    pub fn instantiate_param_type(
        &mut self,
        template: &str,
        type_args: &[QiType],
    ) -> Result<QiType, String> {
        if self.generic_struct_templates.contains_key(template) {
            return self
                .instantiate_param_struct(template, type_args)
                .map(QiType::Struct);
        }
        if template == "选项"
            || template == "结果"
            || self.generic_enum_templates.contains_key(template)
        {
            let idx = self.instantiate_param_enum(template, type_args)?;
            let boxed = self.enum_info(idx).map(|e| e.boxed).unwrap_or(true);
            return Ok(if boxed {
                QiType::BoxedEnum(idx)
            } else {
                QiType::Enum(idx)
            });
        }
        Err(format!(
            "未定义的泛型类型: {}。可用形式：用户声明的 枚举 {}<T> / 类型 {}<T>，或内建 选项<T> / 结果<T>",
            template, template, template
        ))
    }

    /// 解析类型注解为 Qi 类型，自定义类型依次查类型参数 → 类型别名 → 结构体(idx) → 枚举，
    /// 函数类型解析成 函数值(idx)。需 &mut 因为函数类型与泛型单态化会登记新签名/实例。
    pub fn resolve_type(&mut self, t: &crate::parser::ast::TypeNode) -> QiType {
        let mut visited = HashSet::new();
        self.resolve_type_with_visited(t, &mut visited)
    }

    fn resolve_type_with_visited(
        &mut self,
        t: &crate::parser::ast::TypeNode,
        visited: &mut HashSet<(Option<String>, String)>,
    ) -> QiType {
        use crate::parser::ast::TypeNode;
        match t {
            // 选项<T> / 结果<T>：按需单态实例化 → 装箱枚举(idx)。注解是规则①②③的定型来源。
            TypeNode::OptionType(ot) => {
                let elem = self.resolve_type_with_visited(&ot.inner_type, visited);
                self.instantiate_param_enum("选项", &[elem])
                    .map(QiType::BoxedEnum)
                    .unwrap_or(QiType::Unknown)
            }
            TypeNode::ResultType(rt) => {
                // 错误类型固定字符串（v1），只取成功类型 T
                let ok = self.resolve_type_with_visited(&rt.ok_type, visited);
                self.instantiate_param_enum("结果", &[ok])
                    .map(QiType::BoxedEnum)
                    .unwrap_or(QiType::Unknown)
            }
            TypeNode::CustomType(name)
            | TypeNode::StructType(crate::parser::ast::StructType { name, .. }) => {
                // 泛型体内的 T：先查类型参数绑定（实例体生成/模板实例化期间压栈）
                if let Some(tp) = self.lookup_type_param(name) {
                    return tp;
                }
                // 再查类型别名（防环 + 切到别名声明包上下文递归解析）
                if let Some((alias_pkg, target)) = self.lookup_type_alias(name) {
                    let bare = name.rsplit('.').next().unwrap_or(name).to_string();
                    let key = (alias_pkg.clone(), bare);
                    if visited.insert(key.clone()) {
                        let old_pkg = self.current_pkg.clone();
                        self.current_pkg = alias_pkg;
                        let resolved = self.resolve_type_with_visited(&target, visited);
                        self.current_pkg = old_pkg;
                        visited.remove(&key);
                        return resolved;
                    }
                    return QiType::Unknown;
                }
                self.struct_index(name)
                    .map(QiType::Struct)
                    .or_else(|| self.enum_qi_type(name))
                    .unwrap_or(QiType::Unknown)
            }
            // 用户泛型类型注解：对<整数> / 盒装<字符串> / 嵌套 盒装<对<整数> >
            // 递归解析实参后按模板种类单态实例化。解析失败 → 未知（调用处报错）。
            TypeNode::GenericType(g) => {
                let args: Vec<QiType> = g
                    .type_arguments
                    .iter()
                    .map(|t| self.resolve_type_with_visited(t, visited))
                    .collect();
                self.instantiate_param_type(&g.base_type, &args)
                    .unwrap_or(QiType::Unknown)
            }
            TypeNode::EnumType(crate::parser::ast::EnumType { name, .. }) => {
                self.enum_qi_type(name).unwrap_or(QiType::Unknown)
            }
            TypeNode::FnType(ft) => {
                let params: Vec<QiType> = ft
                    .parameters
                    .iter()
                    .map(|p| self.resolve_type_with_visited(p, visited))
                    .collect();
                let ret = self.resolve_type_with_visited(&ft.return_type, visited);
                let idx = self.register_fn_value_sig(FnSignature { params, ret });
                QiType::FnValue(idx)
            }
            // 数组<T>：元素类型定型 → 数组(元素)
            TypeNode::ArrayType(at) => {
                let elem = super::types::ElemType::from_scalar(
                    self.resolve_type_with_visited(&at.element_type, visited),
                );
                QiType::Array(elem)
            }
            TypeNode::BasicType(crate::parser::ast::BasicType::Array) => {
                QiType::Array(super::types::ElemType::Int)
            }
            // 字典<K, V>：键值元素类型定型 → 字典(id)
            TypeNode::DictType(dt) => {
                let k = super::types::ElemType::from_scalar(
                    self.resolve_type_with_visited(&dt.key_type, visited),
                );
                let v = super::types::ElemType::from_scalar(
                    self.resolve_type_with_visited(&dt.value_type, visited),
                );
                QiType::dict_type(k, v)
            }
            // 通道<T>：句柄指针 + 元素类型（收发两端据元素类型做 i64 位模式装/还原）
            TypeNode::ChannelType(ct) => {
                let elem = super::types::ElemType::from_scalar(
                    self.resolve_type_with_visited(&ct.element_type, visited),
                );
                QiType::Channel(elem)
            }
            // 未来<T>：eager future 句柄，内部类型 T 记进 Qi类型::未来
            TypeNode::FutureType(inner) => QiType::Future(super::types::ElemType::from_scalar(
                self.resolve_type_with_visited(inner, visited),
            )),
            // 轻量元组 `(T1, T2, ...)`：按元素类型列表驻留为匿名结构体（字段名 "0", "1", ...）
            TypeNode::TupleType(elems) => {
                let resolved: Vec<QiType> = elems
                    .iter()
                    .map(|e| self.resolve_type_with_visited(e, visited))
                    .collect();
                let idx = self.intern_tuple_struct(&resolved);
                QiType::Struct(idx)
            }
            _ => QiType::from_annotation(t),
        }
    }

    /// 中文属格单层方法调用解析：`客人的简介()` / `自身的介绍()` / `文本的去空白()` / `列表的添加(1)`。
    /// 仅在精确函数名/变量/标准库函数均未命中时作为兜底调用，避免误伤普通含 `的` 的函数名。
    /// 返回 `(接收者表达式, 方法名, 返回类型)`。
    pub fn resolve_possessive_method(
        &self,
        name: &str,
        arg_count: usize,
        span: crate::lexer::tokens::Span,
    ) -> Option<(AstNode, String, QiType)> {
        if !name.contains('的') {
            return None;
        }
        let de_len = '的'.len_utf8();
        for (pos, ch) in name.char_indices() {
            if ch != '的' || pos == 0 {
                continue;
            }
            let head = &name[..pos];
            let method = &name[pos + de_len..];
            if method.is_empty() {
                continue;
            }
            let Some(root_ty) = self.lookup_var(head) else {
                continue;
            };
            let recv_expr = AstNode::IdentExpr(crate::parser::ast::IdentifierExpression {
                name: head.to_string(),
                span,
            });
            if let Some(idx) = root_ty.struct_index() {
                if let Some(sig) = self.lookup_method(idx, method, arg_count) {
                    return Some((recv_expr, method.to_string(), sig.ret));
                }
                if let Some((_, QiType::FnValue(fi))) =
                    self.struct_info(idx).and_then(|s| s.lookup_field(method))
                {
                    let ret = self
                        .fn_value_sig(fi)
                        .map(|s| s.ret)
                        .unwrap_or(QiType::Unknown);
                    return Some((recv_expr, method.to_string(), ret));
                }
            }
            if root_ty == QiType::String {
                let ret = match method {
                    "包含" | "开头是" | "结尾是" | "为空" => Some(QiType::Bool),
                    "查找" | "字节查找" | "长度" | "字节数" | "字数" => {
                        Some(QiType::Int)
                    }
                    "替换" | "去空白" | "转大写" | "转小写" | "取字" => {
                        Some(QiType::String)
                    }
                    "切分" | "字符数组" => {
                        Some(QiType::Array(super::types::ElemType::Pointer))
                    }
                    _ => None,
                };
                if let Some(ret) = ret {
                    return Some((recv_expr, method.to_string(), ret));
                }
            }
            if let Some(elem) = root_ty.array_elem() {
                let ret = match method {
                    "添加" => Some(QiType::Void),
                    "弹出" => Some(elem.scalar()),
                    "过滤" => Some(QiType::Array(elem)),
                    "映射" | "归约" => Some(QiType::Unknown),
                    _ => None,
                };
                if let Some(ret) = ret {
                    return Some((recv_expr, method.to_string(), ret));
                }
            }
            if let Some((ke, ve)) = root_ty.dict_key_val() {
                let ret = match method {
                    "包含" | "存在" | "删除" => Some(QiType::Bool),
                    "清空" => Some(QiType::Void),
                    "键" => Some(QiType::Array(ke)),
                    "值" => Some(QiType::Array(ve)),
                    "获取" => Some(ve.scalar()),
                    _ => None,
                };
                if let Some(ret) = ret {
                    return Some((recv_expr, method.to_string(), ret));
                }
            }
        }
        None
    }

    /// 尝试把中文属格标识符（如 `自身的姓名`、`客人的年龄`、`订单的客人的姓名`、
    /// `列表的长度`、`姓名的字数`、`颜色的红`）按类型引导拆分为成员访问链。
    /// 仅在精确变量/函数查不到时由调用方触发，避免误伤 `目的`/`标的`/`我的名字` 等普通词。
    pub fn resolve_possessive_chain(
        &self,
        name: &str,
        span: crate::lexer::tokens::Span,
    ) -> Option<(AstNode, QiType)> {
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
            // 1) 变量属格链：`客人的年龄` / `订单的客人的姓名` / `列表的长度` / `姓名的字数`
            if let Some(root_ty) = self.lookup_var(head) {
                let root_expr = AstNode::IdentExpr(crate::parser::ast::IdentifierExpression {
                    name: head.to_string(),
                    span,
                });
                if let Some(res) = self.resolve_possessive_tail(root_expr, root_ty, rest, span) {
                    return Some(res);
                }
            }
            // 2) 枚举变体属格：`颜色的红` → `颜色.红`
            if self.lookup_var(head).is_none() && self.is_enum_name(head) {
                if let Some(eidx) = self.enum_index(head) {
                    if self
                        .enum_info(eidx)
                        .and_then(|e| e.lookup_variant(rest))
                        .is_some()
                    {
                        let expr =
                            AstNode::FieldAccessExpr(crate::parser::ast::FieldAccessExpression {
                                object: Box::new(AstNode::IdentExpr(
                                    crate::parser::ast::IdentifierExpression {
                                        name: head.to_string(),
                                        span,
                                    },
                                )),
                                field: rest.to_string(),
                                span,
                            });
                        let ety = self.enum_qi_type(head).unwrap_or(QiType::Unknown);
                        return Some((expr, ety));
                    }
                }
            }
        }
        None
    }

    fn lookup_possessive_member(&self, base_ty: QiType, member: &str) -> Option<QiType> {
        if let Some(idx) = base_ty.struct_index() {
            if let Some((_, ft)) = self.struct_info(idx).and_then(|s| s.lookup_field(member)) {
                return Some(ft);
            }
        }
        if member == "长度" && (base_ty.array_elem().is_some() || base_ty.dict_key_val().is_some())
        {
            return Some(QiType::Int);
        }
        if base_ty == QiType::String {
            match member {
                "长度" | "字节数" | "字数" => return Some(QiType::Int),
                "为空" => return Some(QiType::Bool),
                _ => {}
            }
        }
        None
    }

    fn resolve_possessive_tail(
        &self,
        base_expr: AstNode,
        base_ty: QiType,
        rest: &str,
        span: crate::lexer::tokens::Span,
    ) -> Option<(AstNode, QiType)> {
        if let Some(ft) = self.lookup_possessive_member(base_ty, rest) {
            let expr = AstNode::FieldAccessExpr(crate::parser::ast::FieldAccessExpression {
                object: Box::new(base_expr),
                field: rest.to_string(),
                span,
            });
            return Some((expr, ft));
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
            if let Some(next_ty) = self.lookup_possessive_member(base_ty, seg) {
                let next_expr =
                    AstNode::FieldAccessExpr(crate::parser::ast::FieldAccessExpression {
                        object: Box::new(base_expr.clone()),
                        field: seg.to_string(),
                        span,
                    });
                if let Some(res) = self.resolve_possessive_tail(next_expr, next_ty, tail, span) {
                    return Some(res);
                }
            }
        }
        None
    }

    /// 带实参个数的返回类型推断。本文件的私有函数可以与包里同名的另一个函数
    /// 返回不同类型，只按名字取会取错。
    pub fn call_ret(&self, callee: &str, arg_count: usize) -> Option<QiType> {
        if let Some(s) = self.own_private_sig(callee, arg_count) {
            return Some(s.ret);
        }
        match self.overload_set(callee).and_then(|v| v.first()) {
            Some(s) => Some(s.ret),
            None => self.lookup_fn_ret(callee),
        }
    }

    /// 从内建/用户函数名推断返回类型（当前包优先）。
    /// 用户函数没有时回退标准库注册表（无限定名，如 `MD5哈希(x)`）——
    /// 否则 `变量 h = MD5哈希(x)` 推断成 未知→整数，字符串返回值被按整数打印（指针地址）。
    pub fn lookup_fn_ret(&self, callee: &str) -> Option<QiType> {
        if let Some(sig) = self.resolve_fn(callee) {
            return Some(sig.ret);
        }
        builtin_ret_type(callee).or_else(|| stdlib_fn_ret(callee.trim_start_matches(':')))
    }
}

/// 供 codegen 侧（数组创建）复用的同一份解析。
pub(super) fn annotation_elem_type_pub(
    t: &crate::parser::ast::TypeNode,
    table: &SymbolTable,
) -> super::types::ElemType {
    annotation_elem_type(t, table)
}

/// 注解 TypeNode → 元素类型（**不可变**解析，供 推断表达式类型 的通道创建臂用）。
/// 基础类型走 从注解；自定义类型查注册表（已登记的结构体/枚举）；
/// 泛型注解（实例可能尚未存在）保守按 指针。
fn annotation_elem_type(
    t: &crate::parser::ast::TypeNode,
    table: &SymbolTable,
) -> super::types::ElemType {
    let mut visited = HashSet::new();
    annotation_elem_type_in_pkg(t, table, table.current_pkg.as_deref(), &mut visited)
}

fn annotation_elem_type_in_pkg(
    t: &crate::parser::ast::TypeNode,
    table: &SymbolTable,
    pkg_ctx: Option<&str>,
    visited: &mut HashSet<(Option<String>, String)>,
) -> super::types::ElemType {
    use super::types::ElemType;
    use crate::parser::ast::TypeNode;
    match t {
        TypeNode::CustomType(name) => {
            if let Some(tp) = table.lookup_type_param(name) {
                return ElemType::from_scalar(tp);
            }
            if let Some((alias_pkg, target)) = table.lookup_type_alias_in_pkg(name, pkg_ctx) {
                let bare = name.rsplit('.').next().unwrap_or(name).to_string();
                let key = (alias_pkg.clone(), bare);
                if visited.insert(key.clone()) {
                    let elem =
                        annotation_elem_type_in_pkg(&target, table, alias_pkg.as_deref(), visited);
                    visited.remove(&key);
                    return elem;
                }
                return ElemType::Int;
            }
            if let Some(i) = table.struct_index_in_pkg(name, pkg_ctx, visited) {
                return ElemType::Struct(i);
            }
            match table.enum_qi_type(name) {
                Some(QiType::BoxedEnum(_)) => ElemType::Pointer,
                Some(QiType::Enum(_)) => ElemType::Int,
                _ => ElemType::Int,
            }
        }
        TypeNode::GenericType(_) => ElemType::Pointer,
        // 嵌套数组 `数组<数组<T>>`：递归解析内层元素
        TypeNode::ArrayType(at) => ElemType::nested(annotation_elem_type_in_pkg(
            &at.element_type,
            table,
            pkg_ctx,
            visited,
        )),
        // 嵌套字典 `数组<字典<K, V>>` / `字典<K, 字典<K2, V2>>`
        TypeNode::DictType(dt) => {
            let k = annotation_elem_type_in_pkg(&dt.key_type, table, pkg_ctx, visited);
            let v = annotation_elem_type_in_pkg(&dt.value_type, table, pkg_ctx, visited);
            ElemType::from_scalar(QiType::dict_type(k, v))
        }
        // 函数值元素 `数组<函数(A): B>` / `字典<K, 函数(A): B>`
        TypeNode::FnType(ft) => {
            let params: Vec<QiType> = ft
                .parameters
                .iter()
                .map(|p| annotation_elem_type_in_pkg(p, table, pkg_ctx, visited).scalar())
                .collect();
            let ret = if matches!(
                ft.return_type.as_ref(),
                TypeNode::BasicType(crate::parser::ast::BasicType::Void)
            ) {
                QiType::Void
            } else {
                annotation_elem_type_in_pkg(&ft.return_type, table, pkg_ctx, visited).scalar()
            };
            table
                .find_fn_value_sig_index(&FnSignature { params, ret })
                .map(ElemType::FnValue)
                .unwrap_or(ElemType::Pointer)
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
            QiType::String
        }
        "字符串转整数" | "string_to_int" => QiType::Int,
        "字符串转浮点数" | "string_to_float" => QiType::Float,
        "整数转浮点数" | "int_to_float" => QiType::Float,
        "浮点数转整数" | "float_to_int" => QiType::Int,
        "__qi_html正文值" | "__qi_html属性值" | "__qi_html条件值" | "__qi_html键值"
        | "JSON编码" | "工具模式" | "工具描述" => QiType::String,
        "工具风险" => QiType::Int,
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
fn user_module_method_ret(
    table: &SymbolTable,
    qual_name: &str,
    method_name: &str,
) -> Option<QiType> {
    if let Some(pkg) = table.resolve_pkg_for_fn(qual_name, method_name) {
        if let Some(ret) = table
            .overload_set_in_pkg(&pkg, method_name)
            .and_then(|v| v.first())
            .map(|s| s.ret)
        {
            return Some(ret);
        }
    }
    table.lookup_fn_ret(method_name)
}

/// 推断作为实参传入的函数值或闭包字面量的返回类型（供 `.映射` / `.归约` 等高阶方法链式类型推断使用）。
fn infer_callable_ret_type(
    arg: &AstNode,
    expected_params: &[QiType],
    table: &SymbolTable,
) -> QiType {
    match arg {
        AstNode::ClosureExpr(cl) => {
            if let Some(ref rt) = cl.return_type {
                return resolve_type_readonly(rt, table);
            }
            let mut locals: HashMap<String, QiType> = HashMap::new();
            for (i, p) in cl.parameters.iter().enumerate() {
                let pt = p
                    .type_annotation
                    .as_ref()
                    .map(|t| resolve_type_readonly(t, table))
                    .or_else(|| {
                        expected_params
                            .get(i)
                            .copied()
                            .filter(|t| *t != QiType::Unknown)
                    })
                    .unwrap_or(QiType::Int);
                locals.insert(p.name.clone(), pt);
            }
            infer_block_return_type(&cl.body, table, &mut locals)
        }
        AstNode::IdentExpr(id) => {
            if let Some(t) = table.lookup_var(&id.name) {
                if let Some(fidx) = t.fn_value_index() {
                    if let Some(sig) = table.fn_value_sig(fidx) {
                        return sig.ret;
                    }
                }
            }
            table.lookup_fn_ret(&id.name).unwrap_or(QiType::Unknown)
        }
        _ => {
            let t = infer_expr_type(arg, table);
            if let Some(fidx) = t.fn_value_index() {
                if let Some(sig) = table.fn_value_sig(fidx) {
                    return sig.ret;
                }
            }
            QiType::Unknown
        }
    }
}

fn resolve_type_readonly(t: &crate::parser::ast::TypeNode, table: &SymbolTable) -> QiType {
    let mut visited = HashSet::new();
    resolve_type_readonly_in_pkg(t, table, table.current_pkg.as_deref(), &mut visited)
}

fn resolve_type_readonly_in_pkg(
    t: &crate::parser::ast::TypeNode,
    table: &SymbolTable,
    pkg_ctx: Option<&str>,
    visited: &mut HashSet<(Option<String>, String)>,
) -> QiType {
    use crate::parser::ast::TypeNode;
    match t {
        TypeNode::CustomType(name)
        | TypeNode::StructType(crate::parser::ast::StructType { name, .. }) => {
            if let Some(tp) = table.lookup_type_param(name) {
                return tp;
            }
            if let Some((alias_pkg, target)) = table.lookup_type_alias_in_pkg(name, pkg_ctx) {
                let bare = name.rsplit('.').next().unwrap_or(name).to_string();
                let key = (alias_pkg.clone(), bare);
                if visited.insert(key.clone()) {
                    let resolved =
                        resolve_type_readonly_in_pkg(&target, table, alias_pkg.as_deref(), visited);
                    visited.remove(&key);
                    return resolved;
                }
                return QiType::Unknown;
            }
            table
                .struct_index_in_pkg(name, pkg_ctx, visited)
                .map(QiType::Struct)
                .or_else(|| table.enum_qi_type(name))
                .unwrap_or(QiType::Unknown)
        }
        TypeNode::EnumType(crate::parser::ast::EnumType { name, .. }) => {
            table.enum_qi_type(name).unwrap_or(QiType::Unknown)
        }
        TypeNode::ArrayType(at) => QiType::Array(super::types::ElemType::from_scalar(
            resolve_type_readonly_in_pkg(&at.element_type, table, pkg_ctx, visited),
        )),
        TypeNode::DictType(dt) => QiType::dict_type(
            super::types::ElemType::from_scalar(resolve_type_readonly_in_pkg(
                &dt.key_type,
                table,
                pkg_ctx,
                visited,
            )),
            super::types::ElemType::from_scalar(resolve_type_readonly_in_pkg(
                &dt.value_type,
                table,
                pkg_ctx,
                visited,
            )),
        ),
        _ => QiType::from_annotation(t),
    }
}

/// Return type of a generic function call, without instantiating it: bind the
/// type parameters from the explicit type arguments or the call arguments, then
/// read the declared return type under that binding. Unknown when undecided.
fn infer_generic_call_type(
    call: &crate::parser::ast::FunctionCallExpression,
    table: &SymbolTable,
) -> QiType {
    use crate::parser::ast::TypeNode;
    let Some(template) = table.generic_fn_templates.get(&call.callee) else {
        return QiType::Unknown;
    };
    let decl = &template.decl;
    let mut binding: HashMap<&str, QiType> = HashMap::new();
    if call.type_arguments.is_empty() {
        for (param, arg) in decl.parameters.iter().zip(&call.arguments) {
            if let Some(TypeNode::CustomType(name)) = &param.type_annotation {
                if decl.type_params.contains(name) && !binding.contains_key(name.as_str()) {
                    let t = infer_expr_type(arg, table);
                    if t != QiType::Unknown {
                        binding.insert(name, t);
                    }
                }
            }
        }
    } else {
        for (name, t) in decl.type_params.iter().zip(&call.type_arguments) {
            binding.insert(name, resolve_type_readonly(t, table));
        }
    }
    match &decl.return_type {
        Some(t) => resolve_bound_type(t, &decl.type_params, &binding, table),
        None => QiType::Void,
    }
}

/// `resolve_type_readonly` with a template's type parameters filled in.
fn resolve_bound_type(
    t: &crate::parser::ast::TypeNode,
    type_params: &[String],
    binding: &HashMap<&str, QiType>,
    table: &SymbolTable,
) -> QiType {
    use super::types::ElemType;
    use crate::parser::ast::TypeNode;
    match t {
        TypeNode::CustomType(name) if type_params.contains(name) => binding
            .get(name.as_str())
            .copied()
            .unwrap_or(QiType::Unknown),
        TypeNode::ArrayType(at) => {
            match resolve_bound_type(&at.element_type, type_params, binding, table) {
                QiType::Unknown => QiType::Unknown,
                elem => QiType::Array(ElemType::from_scalar(elem)),
            }
        }
        TypeNode::DictType(dt) => {
            let key = resolve_bound_type(&dt.key_type, type_params, binding, table);
            let value = resolve_bound_type(&dt.value_type, type_params, binding, table);
            if key == QiType::Unknown || value == QiType::Unknown {
                return QiType::Unknown;
            }
            QiType::dict_type(ElemType::from_scalar(key), ElemType::from_scalar(value))
        }
        _ => resolve_type_readonly(t, table),
    }
}

fn infer_expr_with_locals(
    node: &AstNode,
    table: &SymbolTable,
    locals: &HashMap<String, QiType>,
) -> QiType {
    match node {
        AstNode::IdentExpr(id) => {
            if let Some(&t) = locals.get(&id.name) {
                return t;
            }
            if id.name.contains('的') {
                let de_len = '的'.len_utf8();
                for (pos, ch) in id.name.char_indices() {
                    if ch != '的' || pos == 0 {
                        continue;
                    }
                    let head = &id.name[..pos];
                    let rest = &id.name[pos + de_len..];
                    if rest.is_empty() {
                        continue;
                    }
                    if let Some(&root_ty) = locals.get(head) {
                        let root_expr =
                            AstNode::IdentExpr(crate::parser::ast::IdentifierExpression {
                                name: head.to_string(),
                                span: id.span,
                            });
                        if let Some((_, ft)) =
                            table.resolve_possessive_tail(root_expr, root_ty, rest, id.span)
                        {
                            return ft;
                        }
                    }
                }
            }
            infer_expr_type(node, table)
        }
        AstNode::FormatStringExpr(_) | AstNode::StringConcatExpr(_) => QiType::String,
        AstNode::FieldAccessExpr(fa) => {
            let obj = infer_expr_with_locals(&fa.object, table, locals);
            if fa.field == "长度" && (obj.array_elem().is_some() || obj.dict_key_val().is_some())
            {
                return QiType::Int;
            }
            if obj == QiType::String {
                match fa.field.as_str() {
                    "长度" | "字节数" | "字数" => return QiType::Int,
                    "为空" => return QiType::Bool,
                    _ => {}
                }
            }
            if let Some(idx) = obj.struct_index() {
                if let Some(info) = table.struct_info(idx) {
                    if let Some((_, ft)) = info.lookup_field(&fa.field) {
                        return ft;
                    }
                }
            }
            infer_expr_type(node, table)
        }
        AstNode::MethodCallExpr(mc) => {
            let recv = infer_expr_with_locals(&mc.object, table, locals);
            let m = mc.method_name.trim_start_matches(':');
            if let Some(elem) = recv.array_elem() {
                match m {
                    "弹出" => return elem.scalar(),
                    "添加" => return QiType::Void,
                    "过滤" => return QiType::Array(elem),
                    "映射" => {
                        if let Some(farg) = mc.arguments.first() {
                            let r = infer_callable_ret_type(farg, &[elem.scalar()], table);
                            if r != QiType::Unknown {
                                return QiType::Array(super::types::ElemType::from_scalar(r));
                            }
                        }
                        return QiType::Array(elem);
                    }
                    "归约" => {
                        let init_ty = mc
                            .arguments
                            .first()
                            .map(|init| infer_expr_with_locals(init, table, locals))
                            .unwrap_or(QiType::Unknown);
                        if let Some(farg) = mc.arguments.get(1) {
                            let r = infer_callable_ret_type(farg, &[init_ty, elem.scalar()], table);
                            if r != QiType::Unknown {
                                return r;
                            }
                        }
                        return if init_ty != QiType::Unknown {
                            init_ty
                        } else {
                            elem.scalar()
                        };
                    }
                    _ => {}
                }
            }
            if let Some((ke, ve)) = recv.dict_key_val() {
                match m {
                    "包含" | "存在" | "删除" => return QiType::Bool,
                    "清空" => return QiType::Void,
                    "键" => return QiType::Array(ke),
                    "值" => return QiType::Array(ve),
                    "获取" => return ve.scalar(),
                    _ => {}
                }
            }
            if recv == QiType::String {
                match m {
                    "包含" | "开头是" | "结尾是" | "为空" => return QiType::Bool,
                    "查找" | "字节查找" | "长度" | "字节数" | "字数" => {
                        return QiType::Int
                    }
                    "替换" | "去空白" | "转大写" | "转小写" | "取字" => {
                        return QiType::String
                    }
                    "切分" | "字符数组" => {
                        return QiType::Array(super::types::ElemType::Pointer)
                    }
                    _ => {}
                }
            }
            if let Some(idx) = recv.struct_index() {
                if let Some(sig) = table.lookup_method(idx, m, mc.arguments.len()) {
                    return sig.ret;
                }
                if let Some((_, QiType::FnValue(fi))) =
                    table.struct_info(idx).and_then(|s| s.lookup_field(m))
                {
                    if let Some(sig) = table.fn_value_sig(fi) {
                        return sig.ret;
                    }
                }
            }
            infer_expr_type(node, table)
        }
        AstNode::BinaryExpr(b) => {
            use BinaryOperator::*;
            match b.operator {
                Eq | Ne | Gt | Lt | Ge | Le | And | Or => QiType::Bool,
                BitAnd | BitOr | BitXor | Shl | Shr => QiType::Int,
                Add | Sub | Mul | Div | Mod => {
                    let l = infer_expr_with_locals(&b.left, table, locals);
                    let r = infer_expr_with_locals(&b.right, table, locals);
                    if b.operator == Add && (l == QiType::String || r == QiType::String) {
                        QiType::String
                    } else if l == QiType::Float || r == QiType::Float {
                        QiType::Float
                    } else {
                        QiType::Int
                    }
                }
            }
        }
        AstNode::UnaryExpr(u) => infer_expr_with_locals(&u.operand, table, locals),
        _ => infer_expr_type(node, table),
    }
}

fn infer_block_return_type(
    stmts: &[AstNode],
    table: &SymbolTable,
    locals: &mut HashMap<String, QiType>,
) -> QiType {
    for stmt in stmts {
        match stmt {
            AstNode::VarDecl(v) => {
                let vt = v
                    .type_annotation
                    .as_ref()
                    .map(|t| resolve_type_readonly(t, table))
                    .or_else(|| {
                        v.initializer
                            .as_deref()
                            .map(|e| infer_expr_with_locals(e, table, locals))
                    })
                    .unwrap_or(QiType::Int);
                locals.insert(v.name.clone(), vt);
            }
            AstNode::ReturnStmt(r) => {
                if let Some(ref expr) = r.value {
                    let t = infer_expr_with_locals(expr, table, locals);
                    if t != QiType::Unknown {
                        return t;
                    }
                }
            }
            AstNode::IfStmt(ifs) => {
                let t = infer_block_return_type(&ifs.then_branch, table, locals);
                if t != QiType::Unknown {
                    return t;
                }
                if let Some(ref eb) = ifs.else_branch {
                    let t2 =
                        infer_block_return_type(std::slice::from_ref(eb.as_ref()), table, locals);
                    if t2 != QiType::Unknown {
                        return t2;
                    }
                }
            }
            AstNode::BlockStmt(b) => {
                let t = infer_block_return_type(&b.statements, table, locals);
                if t != QiType::Unknown {
                    return t;
                }
            }
            _ => {}
        }
    }
    QiType::Unknown
}

pub fn infer_expr_type(node: &AstNode, table: &SymbolTable) -> QiType {
    match node {
        AstNode::LiteralExpr(lit) => match &lit.value {
            LiteralValue::Int(_) => QiType::Int,
            LiteralValue::Float(_) => QiType::Float,
            LiteralValue::String(_) => QiType::String,
            LiteralValue::Bool(_) => QiType::Bool,
            LiteralValue::Char(_) => QiType::Int,
        },
        AstNode::IdentExpr(id) => table
            .lookup_var(&id.name)
            .or_else(|| table.fn_as_value(&id.name)) // 变量没有则看是不是顶层函数名（当值用）
            .or_else(|| {
                table
                    .resolve_possessive_chain(&id.name, id.span)
                    .map(|(_, t)| t)
            })
            .unwrap_or(QiType::Unknown),
        AstNode::BinaryExpr(b) => {
            use BinaryOperator::*;
            match b.operator {
                Eq | Ne | Gt | Lt | Ge | Le | And | Or => QiType::Bool,
                // 位运算只对整数合法，结果恒为整数
                BitAnd | BitOr | BitXor | Shl | Shr => QiType::Int,
                Add | Sub | Mul | Div | Mod => {
                    let l = infer_expr_type(&b.left, table);
                    let r = infer_expr_type(&b.right, table);
                    if b.operator == Add && (l == QiType::String || r == QiType::String) {
                        QiType::String
                    } else if l == QiType::Float || r == QiType::Float {
                        QiType::Float
                    } else {
                        QiType::Int
                    }
                }
            }
        }
        AstNode::StringConcatExpr(_) => QiType::String,
        AstNode::FormatStringExpr(_) => QiType::String,
        // `x 作为 T`：结果类型就是 T（语法上目标仅限基础类型关键字）
        AstNode::CastExpr(tc) => QiType::from_annotation(&tc.target_type),
        AstNode::UnaryExpr(u) => infer_expr_type(&u.operand, table),
        AstNode::CallExpr(call) => {
            // 优先：callee 是局部函数值变量 → 用其签名返回类型（间接调用）
            if let Some(t) = table.lookup_var(&call.callee) {
                if let Some(idx) = t.fn_value_index() {
                    if let Some(sig) = table.fn_value_sig(idx) {
                        return sig.ret;
                    }
                }
            }
            // Codegen resolves templates before ordinary functions, so do the same here
            if table.generic_fn_templates.contains_key(&call.callee) {
                return infer_generic_call_type(call, table);
            }
            if let Some(ret) = table.call_ret(&call.callee, call.arguments.len()) {
                return ret;
            }
            if call.module_qualifier.is_none() {
                if let Some((obj, method, ret)) =
                    table.resolve_possessive_method(&call.callee, call.arguments.len(), call.span)
                {
                    if ret != QiType::Unknown {
                        return ret;
                    }
                    let mc = AstNode::MethodCallExpr(crate::parser::ast::MethodCallExpression {
                        object: Box::new(obj),
                        method_name: method,
                        arguments: call.arguments.clone(),
                        span: call.span,
                    });
                    return infer_expr_type(&mc, table);
                }
            }
            QiType::Unknown
        }
        AstNode::IndirectCallExpr(ic) => {
            let ct = infer_expr_type(&ic.callee, table);
            ct.fn_value_index()
                .and_then(|idx| table.fn_value_sig(idx))
                .map(|sig| sig.ret)
                .unwrap_or(QiType::Unknown)
        }
        AstNode::TryPropagateExpr(tp) => {
            let inner = infer_expr_type(&tp.expression, table);
            if let QiType::BoxedEnum(eidx) = inner {
                if let Some(info) = table.enum_info(eidx) {
                    let ok_name = if info.name.starts_with("结果$") {
                        Some("成功")
                    } else if info.name.starts_with("选项$") {
                        Some("有")
                    } else {
                        None
                    };
                    if let Some(vn) = ok_name {
                        if let Some(v) = info.lookup_variant(vn) {
                            if let Some(&payload_ty) = v.payload.first() {
                                return payload_ty;
                            }
                        }
                    }
                }
            }
            QiType::Unknown
        }
        AstNode::NullCoalesceExpr(nc) => {
            let lt = infer_expr_type(&nc.left, table);
            if let QiType::BoxedEnum(eidx) = lt {
                if let Some(info) = table.enum_info(eidx) {
                    if info.name.starts_with("选项$") {
                        if let Some(v) = info.lookup_variant("有") {
                            if let Some(&payload_ty) = v.payload.first() {
                                return payload_ty;
                            }
                        }
                    }
                }
            }
            infer_expr_type(&nc.right, table)
        }
        AstNode::AssignExpr(a) => infer_expr_type(&a.value, table),
        AstNode::StructInitExpr(lit) => table
            .struct_index(&lit.struct_name)
            .map(QiType::Struct)
            .unwrap_or(QiType::Unknown),
        AstNode::FieldAccessExpr(fa) => {
            // 枚举构造 `颜色.红`：接收者是枚举名（非变量）且字段是其变体 → 枚举类型
            if let AstNode::IdentExpr(id) = fa.object.as_ref() {
                if table.lookup_var(&id.name).is_none() && table.is_enum_name(&id.name) {
                    if let Some(idx) = table.enum_index(&id.name) {
                        if table
                            .enum_info(idx)
                            .and_then(|e| e.lookup_variant(&fa.field))
                            .is_some()
                        {
                            return table.enum_qi_type(&id.name).unwrap_or(QiType::Unknown);
                        }
                    }
                }
            }
            let obj = infer_expr_type(&fa.object, table);
            if fa.field == "长度" && (obj.array_elem().is_some() || obj.dict_key_val().is_some())
            {
                return QiType::Int;
            }
            if obj == QiType::String {
                match fa.field.as_str() {
                    "长度" | "字节数" | "字数" => return QiType::Int,
                    "为空" => return QiType::Bool,
                    _ => {}
                }
            }
            if let Some(idx) = obj.struct_index() {
                if let Some(info) = table.struct_info(idx) {
                    if let Some((_, ft)) = info.lookup_field(&fa.field) {
                        return ft;
                    }
                }
            }
            QiType::Unknown
        }
        AstNode::MethodCallExpr(mc) => {
            // 枚举构造 `形状.圆(3.14)`：接收者是枚举名（非变量）且方法是带载荷变体 → 枚举类型
            if let AstNode::IdentExpr(id) = mc.object.as_ref() {
                if table.lookup_var(&id.name).is_none() && table.is_enum_name(&id.name) {
                    if let Some(idx) = table.enum_index(&id.name) {
                        if table
                            .enum_info(idx)
                            .and_then(|e| e.lookup_variant(&mc.method_name))
                            .is_some()
                        {
                            return table.enum_qi_type(&id.name).unwrap_or(QiType::Unknown);
                        }
                    }
                }
            }
            // 接收者是任意表达式（链式关键）：先定其类型，再查方法返回。
            let recv = infer_expr_type(&mc.object, table);
            // 可增长数组的内建方法：`甲.弹出()` → 元素类型；`甲.添加(x)` → 空；
            // 函数式高阶方法：`甲.映射(f)` → `数组<U>`；`甲.过滤(p)` → `数组<T>`；`甲.归约(初, f)` → `Acc`
            if let Some(elem) = recv.array_elem() {
                match mc.method_name.trim_start_matches(':') {
                    "弹出" => return elem.scalar(),
                    "添加" => return QiType::Void,
                    "过滤" => return QiType::Array(elem),
                    "映射" => {
                        if let Some(farg) = mc.arguments.first() {
                            let r = infer_callable_ret_type(farg, &[elem.scalar()], table);
                            if r != QiType::Unknown {
                                return QiType::Array(super::types::ElemType::from_scalar(r));
                            }
                        }
                        return QiType::Array(elem);
                    }
                    "归约" => {
                        let init_ty = mc
                            .arguments
                            .first()
                            .map(|init| infer_expr_type(init, table))
                            .unwrap_or(QiType::Unknown);
                        if let Some(farg) = mc.arguments.get(1) {
                            let r = infer_callable_ret_type(farg, &[init_ty, elem.scalar()], table);
                            if r != QiType::Unknown {
                                return r;
                            }
                        }
                        if init_ty != QiType::Unknown {
                            return init_ty;
                        }
                        return elem.scalar();
                    }
                    _ => {}
                }
            }
            // 泛型字典的内建方法
            if let Some((ke, ve)) = recv.dict_key_val() {
                match mc.method_name.as_str() {
                    "包含" | "存在" | "删除" => return QiType::Bool,
                    "清空" => return QiType::Void,
                    "键" => return QiType::Array(ke),
                    "值" => return QiType::Array(ve),
                    "获取" => return ve.scalar(),
                    _ => {}
                }
            }
            // 原生字符串的内建 SVO 方法
            if recv == QiType::String {
                match mc.method_name.trim_start_matches(':') {
                    "包含" | "开头是" | "结尾是" | "为空" => return QiType::Bool,
                    "查找" | "字节查找" | "长度" | "字节数" | "字数" => {
                        return QiType::Int
                    }
                    "替换" | "去空白" | "转大写" | "转小写" | "取字" => {
                        return QiType::String
                    }
                    "切分" | "字符数组" => {
                        return QiType::Array(super::types::ElemType::Pointer)
                    }
                    _ => {}
                }
            }
            if let Some(idx) = recv.struct_index() {
                if let Some(sig) = table.lookup_method(idx, &mc.method_name, mc.arguments.len()) {
                    return sig.ret;
                }
                // 函数值字段以方法语法调用：`命令值.执行函数(ctx)` → 字段签名的返回类型
                if let Some(info) = table.struct_info(idx) {
                    if let Some((_, QiType::FnValue(fi))) = info.lookup_field(&mc.method_name) {
                        if let Some(sig) = table.fn_value_sig(fi) {
                            return sig.ret;
                        }
                    }
                }
            }
            // 接收者是模块名（非变量的裸标识符）：标准库注册表签名 ——
            // `变量 h = 加密.MD5哈希(x)` 不带注解时也要推出 字符串。
            if let AstNode::IdentExpr(id) = mc.object.as_ref() {
                if table.lookup_var(&id.name).is_none() {
                    let clean_method = mc.method_name.trim_start_matches(':');
                    // 显式导入的用户包（如 `导入 CLI;`）优先于同名标准库裸名回退，
                    // 与 import.rs::try_stdlib_call 的分发顺序保持严格一致。
                    if !table.stdlib_aliases.contains_key(&id.name)
                        && table.pkg_alias.contains_key(&id.name)
                        && table.resolve_pkg_for_fn(&id.name, clean_method).is_some()
                    {
                        if let Some(t) = user_module_method_ret(table, &id.name, clean_method) {
                            return t;
                        }
                    }
                    // 别名先翻成真模块名：`导入 标准库.JSON 作为 J` 之后
                    // `J.获取字符串(…)` 得能推出 字符串（HTML 洞就靠这个判类型）
                    let module = table
                        .stdlib_aliases
                        .get(&id.name)
                        .map(|s| s.as_str())
                        .unwrap_or(id.name.as_str());
                    if let Some(t) = stdlib_module_method_ret(module, &mc.method_name) {
                        return t;
                    }
                    // 接收者是**用户模块**：`导入 助手;` 后的 助手.给个串()，
                    // 或 `导入 Web.查询 作为 查` 后的 查.取一条(q)。
                    if let Some(t) = user_module_method_ret(table, &id.name, clean_method) {
                        return t;
                    }
                    // 模块限定泛型函数调用（如 `测试.断言相等(1, 1, "ok")`）
                    if table.generic_fn_templates.contains_key(clean_method) {
                        let tmp = crate::parser::ast::FunctionCallExpression {
                            module_qualifier: Some(id.name.clone()),
                            callee: clean_method.to_string(),
                            type_arguments: vec![],
                            arguments: mc.arguments.clone(),
                            span: mc.span,
                        };
                        return infer_generic_call_type(&tmp, table);
                    }
                }
            }
            QiType::Unknown
        }
        AstNode::ArrayLiteralExpr(arr) => {
            let elem = arr
                .elements
                .first()
                .map(|e| super::types::ElemType::from_scalar(infer_expr_type(e, table)))
                .unwrap_or(super::types::ElemType::Int);
            QiType::Array(elem)
        }
        AstNode::ArrayNewExpr(cre) => {
            let elem = match &cre.element_type {
                crate::parser::ast::TypeNode::ArrayType(at) => {
                    annotation_elem_type(&at.element_type, table)
                }
                _ => super::types::ElemType::Int,
            };
            QiType::Array(elem)
        }
        AstNode::DictNewExpr(cre) => {
            let k = annotation_elem_type(&cre.key_type, table);
            let v = annotation_elem_type(&cre.value_type, table);
            QiType::dict_type(k, v)
        }
        AstNode::IndexExpr(acc) => {
            let arr = infer_expr_type(&acc.array, table);
            if let Some((_, ve)) = arr.dict_key_val() {
                return ve.scalar();
            }
            arr.array_elem().map(|e| e.scalar()).unwrap_or(QiType::Int)
        }
        AstNode::SliceExpr(sl) => infer_expr_type(&sl.array, table),
        // 通道创建 → 通道(元素类型)；通道接收 → 元素标量类型
        AstNode::ChannelNewExpr(c) => QiType::Channel(annotation_elem_type(&c.element_type, table)),
        AstNode::ChannelRecvExpr(r) => infer_expr_type(&r.channel, table)
            .channel_elem()
            .map(|e| e.scalar())
            .unwrap_or(QiType::Int),
        // 取地址 → 指针（按 字符串/ptr 语义）；解引用 → 整数（指针演示够用）
        AstNode::AddrOfExpr(_) => QiType::String,
        AstNode::DerefExpr(_) => QiType::Int,
        // 等待 fut → fut 的内部类型
        AstNode::AwaitExpr(a) => {
            let ft = infer_expr_type(&a.expression, table);
            ft.future_inner().map(|e| e.scalar()).unwrap_or(QiType::Int)
        }
        // 匹配表达式 → 从分支尾表达式推断结果类型（整数+浮点混用提升为浮点）
        AstNode::MatchExpr(m) => {
            let mut result = QiType::Unknown;
            for arm in &m.arms {
                let t = infer_block_tail_type(&arm.body, table);
                result = merge_inferred_branch_type(result, t);
            }
            result
        }
        // `如果 条件 { ... } 否则 { ... }` 值表达式 → 从两分支尾表达式推断结果类型
        AstNode::IfStmt(if_s) => {
            let then_ty = infer_block_tail_type(&if_s.then_branch, table);
            let else_ty = match if_s.else_branch.as_deref() {
                Some(AstNode::BlockStmt(bs)) => infer_block_tail_type(&bs.statements, table),
                Some(other @ AstNode::IfStmt(_)) => infer_expr_type(other, table),
                _ => QiType::Unknown,
            };
            merge_inferred_branch_type(then_ty, else_ty)
        }
        _ => QiType::Unknown,
    }
}

fn infer_block_tail_type(stmts: &[AstNode], table: &SymbolTable) -> QiType {
    match stmts.last() {
        Some(AstNode::ExprStmt(es)) => infer_expr_type(&es.expression, table),
        Some(node @ (AstNode::MatchExpr(_) | AstNode::IfStmt(_))) => infer_expr_type(node, table),
        _ => QiType::Unknown,
    }
}

fn merge_inferred_branch_type(acc: QiType, next: QiType) -> QiType {
    if next == QiType::Unknown || next == QiType::Void {
        return acc;
    }
    if acc == QiType::Unknown {
        return next;
    }
    if (acc == QiType::Int && next == QiType::Float)
        || (acc == QiType::Float && next == QiType::Int)
    {
        return QiType::Float;
    }
    acc
}
