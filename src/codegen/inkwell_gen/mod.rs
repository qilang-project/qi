//! inkwell 后端 v2 —— 类型化 LLVM IR 生成。
//!
//! 目标：用 inkwell 的强类型 builder 取代 13k 行文本 IR 拼接，从结构上消除
//! i64/ptr 猜错、方法链式失败、重名冲突、缺 span 这一整类问题。
//! 复用现有前端（Parser::parse_source），语法完全不变。
//!
//! 阶段7：核心语言 + 真类型检查器。已支持：
//!   变量声明（整数/浮点/布尔/字符串）、整数/浮点算术与比较、字符串拼接、
//!   如果/否则、当（while）、用户函数定义与调用、返回、打印族按类型重载。
//!
//! 阶段8：结构体 + `(自身)` 方法 + 链式调用。
//! 阶段9：多文件导入（合并成单模块编译）、标准库分发（复用 ModuleRegistry）、
//!        函数值（顶层函数名当值传递 + 间接调用）。
//!
//! 模块拆分（每文件 <1000 行）：
//!   类型.rs      —— Qi 类型 ↔ LLVM 类型映射
//!   类型检查.rs  —— 作用域符号表 + 表达式类型推断
//!   表达式.rs    —— 表达式降级
//!   语句.rs      —— 语句 / 控制流降级
//!   声明.rs      —— 函数声明降级
//!   结构体.rs    —— 结构体声明/字面量/字段
//!   方法.rs      —— (自身) 方法 + 方法调用（链式）
//!   导入.rs      —— 标准库分发（模块.方法 → qi_runtime_*）+ 导入别名
//!   闭包.rs      —— 函数值 / 函数指针 / 间接调用

mod array;
mod async_gen;
mod char_display;
mod closure;
mod concurrency;
mod coroutine;
mod debug_info;
mod decl;
mod diag;
mod dict;
mod emit;
mod enum_gen;
mod exception;
mod export;
mod expr;
mod extern_ffi;
mod format_string;
mod generics;
mod globals;
mod import;
mod json_sugar;
mod match_expr;
mod method;
mod ownership;
mod parallel_emit;
mod profiler;
mod reflect;
mod runtime_checks;
mod select;
mod stmt;
mod string_append;
mod struct_gen;
mod trait_gen;
mod type_check;
mod types;

pub use diag::{static_analyze, StaticDiag};

use crate::codegen::module_registry::ModuleRegistry;
use crate::config::CompilationTarget;
use crate::parser::ast::{AstNode, Program};
use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::module::Module;
use inkwell::targets::{
    CodeModel, FileType, InitializationConfig, RelocMode, Target, TargetMachine,
};
use inkwell::types::StructType;
use inkwell::values::{GlobalValue, PointerValue};
use inkwell::AddressSpace;
use inkwell::OptimizationLevel as LlvmOpt;
use std::collections::HashMap;
use std::path::Path;
use type_check::SymbolTable;
use types::QiType;

/// 中文函数名 → 合法 LLVM 符号。规则与 lib.rs / 旧后端一致：
/// ASCII 原样；非 ASCII 逐字节转十六进制并加 `_Z_` 前缀。
pub(crate) fn mangle_function_name(name: &str) -> String {
    if name.is_ascii() {
        return name.to_string();
    }
    let hex: String = name
        .as_bytes()
        .iter()
        .map(|b| format!("{:02X}", b))
        .collect();
    format!("_Z_{}", hex)
}

/// 包内用户函数的唯一 LLVM 符号：把 `包名$函数名#元数` 一起 mangle。
/// - 包名：避免跨包同名冲突（主程序.注册 vs Harness.注册）；
/// - 元数（形参个数）：支持同名不同元数的**重载**得到互异符号（同元数在登记处已报错）。
///
/// `入口` 不修饰（→ main，单独处理）。无包名时退回 `名字#元数`。
/// 路径取文件名（不含扩展名）。符号里带全路径会让同一份代码在不同机器上
/// 产出不同的 LLVM 符号 —— 04_模块限定分发确定性 那条回归就是防这个的。
fn file_short_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string()
}

fn pkg_symbol_name(pkg: Option<&str>, name: &str, arity: usize) -> String {
    match pkg {
        Some(p) => mangle_function_name(&format!("{}${}#{}", p, name, arity)),
        None => mangle_function_name(&format!("{}#{}", name, arity)),
    }
}

/// 单个源文件收集到的导入别名映射（按 `(source_path, package_name)` 隔离）。
#[derive(Clone, Default)]
struct ProgramAliasMap {
    import_alias: HashMap<String, String>,
    pkg_alias: HashMap<String, String>,
}

/// File and span of the statement whose codegen failed. Shared with `compile_to_objects`,
/// which outlives the backend and adds the location to the error text.
type ErrorSite = std::rc::Rc<std::cell::RefCell<Option<(String, crate::lexer::Span)>>>;

type LocalSlot<'ctx> = (PointerValue<'ctx>, QiType);

/// A local hidden by an inner block: its name and what the name meant before, if anything.
type ShadowedLocal<'ctx> = (String, Option<LocalSlot<'ctx>>);

/// Active flag, deferred body, and the locals it captured.
type DeferEntry<'ctx> = (
    PointerValue<'ctx>,
    Vec<AstNode>,
    HashMap<String, LocalSlot<'ctx>>,
);

struct CodegenBackend<'ctx> {
    ctx: &'ctx Context,
    error_site: ErrorSite,
    /// DWARF 调试信息状态（None = 本次编译不生成调试信息）。
    ///
    /// **必须声明在 module 之前**：结构体字段按声明顺序析构，而
    /// DebugInfoBuilder 的 Drop 会 finalize（往 module 里回写延迟构造的元数据）。
    /// module 先析构掉的话那是对已释放内存的写入。
    debug: Option<debug_info::DebugContext<'ctx>>,
    /// 本次编译是否生成调试信息（`--无调试信息` 关）。默认开：qi 没有
    /// debug/release 之分，调试信息不进代码段、不影响运行性能，只增大产物体积。
    debug_enabled: bool,
    module: Module<'ctx>,
    builder: Builder<'ctx>,
    /// 目标机的数据布局。调试信息算结构体字段偏移/类型位宽要它；
    /// 在 compile_to_object_multi 的最开头填好（None 只出现在单测里）。
    target_data: Option<inkwell::targets::TargetData>,
    /// 符号表：函数签名 + 作用域变量类型。
    symbol: SymbolTable,
    /// 当前函数内的局部变量：名字 → (alloca 指针, Qi 类型)。
    var_table: HashMap<String, (PointerValue<'ctx>, QiType)>,
    /// 当前正在生成的函数的返回类型（用于返回值隐式提升）。
    current_ret_type: QiType,
    /// 结构体索引 → LLVM 具名 struct 类型（与 符号.结构体 一一对应）。
    struct_llvm: Vec<StructType<'ctx>>,
    /// 标准库模块注册表（中文模块.方法 → FFI 名 + 签名）。
    registry_map: ModuleRegistry,
    /// 当前文件的导入别名 → 标准库模块名。如 `导入 标准库.输入输出 作为 IO` → IO→输入输出。
    import_alias: HashMap<String, String>,
    /// 当前文件的用户包别名 → 包名。如 `导入 Web.持久会话 作为 会话存储` → 会话存储→"Web.持久会话"。
    /// `别名.函数()` 靠它定位到正确的包，不受同名模块干扰。
    pkg_alias: HashMap<String, String>,
    /// 编译单元级回退别名表（供同包无导入自动并入文件及合成助手使用）。
    global_import_alias: HashMap<String, String>,
    global_pkg_alias: HashMap<String, String>,
    /// 按 `(source_path, package_name)` 隔离的每文件导入别名表，避免跨文件同名别名互相覆盖。
    program_aliases: HashMap<(Option<String>, Option<String>), ProgramAliasMap>,
    /// 模块顶层全局变量 / 常量：名字 → (LLVM global, Qi 类型)。跨文件合并编译，同名幂等。
    global_vars: HashMap<String, (GlobalValue<'ctx>, QiType)>,
    /// 已在 main 序言初始化过的全局名（防重复 store）。
    initialized_globals: std::collections::HashSet<String>,
    /// 待合成的闭包函数（表达式位置先建 fat obj，函数体在所有普通函数后统一生成，
    /// 避免污染当前 builder 插入点）。
    pending_closures: Vec<closure::PendingClosure>,
    /// 闭包合成计数器（生成唯一符号 __closure_N）。
    closure_count: u32,
    /// 待合成的泛型函数实例（调用点登记签名+原型，体末尾统一生成，同闭包模式）。
    pending_generics: Vec<generics::PendingGenericInstance>,
    /// 待合成的 `尝试询问::<T>` 包装函数（调用点声明原型 + 改写成普通调用，体统一生成）。
    /// (函数声明 AST, 声明包)。已合成集合防重复（键 = 合成函数名）。
    pending_asks: Vec<(crate::parser::ast::FunctionDeclaration, Option<String>)>,
    synthesized_asks: std::collections::HashSet<String>,
    /// 已实例化的泛型函数实例名（幂等去重）。
    instantiated_generic_fns: std::collections::HashSet<String>,
    /// 是否正在生成 入口→main（main 返回 i32，bare `返回` 要 emit ret i32 0）。
    in_entry: bool,
    /// 当前正在处理的模块包名（跨包同名函数消歧用；与 符号.当前包 同步）。
    current_pkg: Option<String>,
    /// 正在处理哪个文件（登记签名 / 生成函数体 / 生成调用点 三趟都要）。
    /// 私有函数按文件消歧要它 —— 见 包内符号名 和 声明.rs 的登记逻辑。
    current_file: Option<String>,
    /// (包, 名, 元数) → 已经被某个文件占了的私有函数。第二个文件再定义同名
    /// 同元数的私有函数时，据此判定「该按文件分符号」而不是报错。
    private_placeholder: std::collections::HashMap<(String, String, usize), String>,
    /// (包, 函数名) → 头一个定义它的文件。
    fn_first_file: std::collections::HashMap<(String, String), String>,
    /// 调用点写了限定名（界面.家庭布局 / 别名.函数）时，指明去哪个包解析。
    ///
    /// 一次性：生成函数调用 一进来就 take() 掉。**不能**改 当前包 来代替 ——
    /// 实参也是在那次调用里生成的，包上下文会顺着漏进去，把实参里的裸调用
    /// 解析到错的包（踩过：查.选取(…, 查询参数(上下文,"q")) 里的 查询参数
    /// 被解析成 查询 包的三参版本）。
    qual_pkg: Option<String>,
    /// 字符串字面量 → 带 immortal header 的全局常量 data 指针（按内容去重，模块级缓存）。
    str_lit_cache: HashMap<String, PointerValue<'ctx>>,
    /// QI_ARC=1 时为 true：插入保守字符串 ARC（retain/release）。默认关，
    /// 关时生成的 IR 与无此功能时完全一致。见 所有权.rs。
    arc_val: bool,
    /// 当前 `尝试` 嵌套深度（Round E4）：进 try 体 +1，出体/进 catch -1。
    /// `返回` 语句在 ret 前按当前深度补 qi_exc_pop × N，防 longjmp 到已失效帧。
    /// 每个函数体/方法体/闭包体/入口独立清零（帧栈按函数平衡）。
    try_depth: u32,
    /// 当前正在生成的函数体是否含 `尝试`：有则在函数体生成后把局部 alloca 访问标 volatile，
    /// 避免 LLVM mem2reg 跨 setjmp 提升局部导致 catch 块读回旧值。
    fn_used_try: bool,
    /// `询问<T>` 脱糖时给临时变量起唯一名字的计数器（防同函数内多次调用/循环里名字打架）。
    ask_count: u32,
    /// 循环栈：(继续目标块, 跳出目标块)。当/对于 进循环体前压栈、出体后弹栈；
    /// `跳出;`/`继续;` 向栈顶目标生成 br。函数体/方法体/闭包体各自独立生成且
    /// 压弹严格配对，跨函数不会串（闭包体在所有函数之后统一合成，彼时栈已空）。
    loop_stack: Vec<(
        inkwell::basic_block::BasicBlock<'ctx>,
        inkwell::basic_block::BasicBlock<'ctx>,
    )>,
    /// QI_PROF=1 时为 true：在每个用户函数入口/出口注入 qi_prof_enter/exit 计时。
    /// 默认关，关时不声明任何 qi_prof_ 原型、不注入任何调用，IR 逐字节不变。见 剖析.rs。
    profiler: bool,
    /// QI_MEM_PROF=1 / QI_DEBUG_MEMORY=1 时为 true：结构体/数组/枚举分配走 qi_obj_alloc_typed
    /// 登记中文类型名与字节数；默认关，生产构建零额外参数与零开销。
    mem_prof: bool,
    /// 当前正在生成的函数的显示名（immortal 全局常量指针），供各出口 exit 复用。
    prof_name: Option<PointerValue<'ctx>>,
    /// 当前函数 entry 块里存进入时刻（i64 纳秒）的 alloca 槽。
    prof_slot: Option<PointerValue<'ctx>>,
    /// 反向 FFI：本次编译登记的所有 `导出 函数`（C ABI 包装 + 头文件生成用）。
    export_table: Vec<export::ExportRecord>,
    /// 当前闭包体内的「弱捕获局部名」集合（`闭包 [弱 x]`）。这些局部走 unowned
    /// 语义：合成时不 retain、出口 弧释放局部 跳过。合成每个闭包体前后 take/restore。
    weak_locals: std::collections::HashSet<String>,
    /// 块作用域遮蔽栈：每进一个块（生成块 / 对于 循环变量）压一帧；帧内记录
    /// 本块 变量声明 覆盖掉的 变量表 旧项（None = 此前无同名变量）。退块时逆序
    /// 恢复 —— 内层同名变量不再泄漏到外层（修「嵌套块遮蔽覆盖外层值」bug）。
    scope_shadow_stack: Vec<Vec<ShadowedLocal<'ctx>>>,
    /// 被作用域恢复移出 变量表 的内层 RC 槽（名字, 槽, 类型）。这些槽仍是
    /// entry 块 alloca + null 初始化，函数出口（弧释放局部）/ 协程 cleanup
    /// 必须继续释放它们 —— 否则内层遮蔽的字符串/结构体/数组泄漏。
    arc_hidden_rc_slots: Vec<(String, PointerValue<'ctx>, QiType)>,
    /// 默认 true：把「返回 未来<T> 且含 等待」的用户函数编译成 LLVM
    /// coroutine（llvm.coro.* stackless 状态机）。QI_CORO=0 退回 eager future（逐字节不变）。
    /// 见 协程.rs。
    coro: bool,
    /// 协程函数的 mangled 符号名集合（QI_CORO 下调用点据此把返回的 handle 包成
    /// coro future）。声明阶段扫描全部函数体填充；QI_CORO 关时恒空。
    coro_fns: std::collections::HashSet<String>,
    /// 当前正在生成的 coroutine 上下文（frame handle / promise / 公共块）。
    /// 仅在协程体生成期间为 Some：`等待 让出/睡眠` 与 `返回` 据此发挂起点 / 存返回值。
    coro_curr: Option<coroutine::CoroContext<'ctx>>,
    /// 存着字符值的局部槽（字符在类型格里就是 整数，只有显示时要区分，见 char_display.rs）。
    char_slots: std::collections::HashSet<PointerValue<'ctx>>,
    /// 声明返回 字符 的函数名 / 返回别的类型的函数名（同名两边都有 → 不当字符）。
    char_returning_fns: std::collections::HashSet<String>,
    non_char_returning_fns: std::collections::HashSet<String>,
    /// 数组长度槽与元素槽的 TBAA 节点（惰性构造）：让 LLVM 证明元素读写不会改写
    /// 长度头槽 0，从而把热循环里的长度加载外提，同时对 `添加/弹出` 写长度头保持安全。
    tbaa_arr_len: Option<(u32, inkwell::values::MetadataValue<'ctx>)>,
    tbaa_arr_elem: Option<(u32, inkwell::values::MetadataValue<'ctx>)>,
    /// Per-function defer stack: (entry-block i1 active flag, body AST, captured local var table).
    defer_stack: Vec<DeferEntry<'ctx>>,
    /// True while emitting deferred cleanup bodies (disallows return/break/continue inside defer).
    in_defer: bool,
}

impl<'ctx> CodegenBackend<'ctx> {
    fn new(ctx: &'ctx Context, debug_enabled: bool) -> Self {
        let module = ctx.create_module("qi_program");
        let builder = ctx.create_builder();
        Self {
            ctx,
            error_site: ErrorSite::default(),
            debug: None,
            debug_enabled,
            module,
            builder,
            target_data: None,
            symbol: SymbolTable::new(),
            var_table: HashMap::new(),
            current_ret_type: QiType::Void,
            struct_llvm: Vec::new(),
            registry_map: ModuleRegistry::new(),
            import_alias: HashMap::new(),
            pkg_alias: HashMap::new(),
            global_import_alias: HashMap::new(),
            global_pkg_alias: HashMap::new(),
            program_aliases: HashMap::new(),
            global_vars: HashMap::new(),
            initialized_globals: std::collections::HashSet::new(),
            pending_closures: Vec::new(),
            closure_count: 0,
            pending_generics: Vec::new(),
            pending_asks: Vec::new(),
            synthesized_asks: std::collections::HashSet::new(),
            instantiated_generic_fns: std::collections::HashSet::new(),
            in_entry: false,
            current_pkg: None,
            current_file: None,
            private_placeholder: std::collections::HashMap::new(),
            fn_first_file: std::collections::HashMap::new(),
            qual_pkg: None,
            str_lit_cache: HashMap::new(),
            // ARC 默认开(字符串+结构体+数组+闭包 RC 回收);QI_ARC=0 退回纯泄漏模式(调试用)
            arc_val: std::env::var("QI_ARC")
                .map(|v| !(v == "0" || v.eq_ignore_ascii_case("false")))
                .unwrap_or(true),
            try_depth: 0,
            fn_used_try: false,
            ask_count: 0,
            loop_stack: Vec::new(),
            // 剖析默认关（QI_PROF 未设或为 0/false）：零注入、IR 与无此功能一致。
            profiler: std::env::var("QI_PROF")
                .map(|v| !(v == "0" || v.eq_ignore_ascii_case("false")))
                .unwrap_or(false),
            mem_prof: std::env::var("QI_MEM_PROF")
                .or_else(|_| std::env::var("QI_DEBUG_MEMORY"))
                .map(|v| !(v == "0" || v.eq_ignore_ascii_case("false")))
                .unwrap_or(false),
            prof_name: None,
            prof_slot: None,
            export_table: Vec::new(),
            weak_locals: std::collections::HashSet::new(),
            scope_shadow_stack: Vec::new(),
            arc_hidden_rc_slots: Vec::new(),
            // 协程默认开(R1-R6 绿:llvm.coro 状态机/多核 M:N/直接交接/park-wake/ARC 跨挂起/
            // 死锁检测)。门控是函数级:仅「返回 未来<T> 且含 等待」的函数变协程状态机,普通程序
            // 零影响。QI_CORO=0 退回 eager future(调试用)。
            coro: std::env::var("QI_CORO")
                .map(|v| !(v == "0" || v.eq_ignore_ascii_case("false")))
                .unwrap_or(true),
            coro_fns: std::collections::HashSet::new(),
            coro_curr: None,
            char_slots: std::collections::HashSet::new(),
            char_returning_fns: std::collections::HashSet::new(),
            non_char_returning_fns: std::collections::HashSet::new(),
            tbaa_arr_len: None,
            tbaa_arr_elem: None,
            defer_stack: Vec::new(),
            in_defer: false,
        }
    }

    /// 惰性构造数组长度/元素 TBAA 标签对：两节点同挂在 `"Qi TBAA"` 根下互为兄弟，
    /// 彼此不别名；其它未打标签的指令保守与一切别名（包括 `qi_array_prepare_mut`）。
    fn ensure_array_tbaa(&mut self) {
        if self.tbaa_arr_len.is_some() {
            return;
        }
        let kind = self.ctx.get_kind_id("tbaa");
        let i64_zero = self.ctx.i64_type().const_zero();
        let root = self
            .ctx
            .metadata_node(&[self.ctx.metadata_string("Qi TBAA").into()]);
        let len_ty = self.ctx.metadata_node(&[
            self.ctx.metadata_string("qi.arr.len").into(),
            root.into(),
            i64_zero.into(),
        ]);
        let elem_ty = self.ctx.metadata_node(&[
            self.ctx.metadata_string("qi.arr.elem").into(),
            root.into(),
            i64_zero.into(),
        ]);
        let len_tag = self
            .ctx
            .metadata_node(&[len_ty.into(), len_ty.into(), i64_zero.into()]);
        let elem_tag = self
            .ctx
            .metadata_node(&[elem_ty.into(), elem_ty.into(), i64_zero.into()]);
        self.tbaa_arr_len = Some((kind, len_tag));
        self.tbaa_arr_elem = Some((kind, elem_tag));
    }

    pub(super) fn tag_array_len_tbaa(&mut self, inst: inkwell::values::InstructionValue<'ctx>) {
        self.ensure_array_tbaa();
        if let Some((kind, tag)) = self.tbaa_arr_len {
            let _ = inst.set_metadata(tag, kind);
        }
    }

    pub(super) fn tag_array_elem_tbaa(&mut self, inst: inkwell::values::InstructionValue<'ctx>) {
        self.ensure_array_tbaa();
        if let Some((kind, tag)) = self.tbaa_arr_elem {
            let _ = inst.set_metadata(tag, kind);
        }
    }

    /// QI_CORO 门控：是否启用真协程变换。
    pub(super) fn coro_enabled(&self) -> bool {
        self.coro
    }

    /// 设置当前包（同步到符号表，供签名解析）。
    pub(super) fn set_current_pkg(&mut self, pkg: Option<String>) {
        self.symbol.current_pkg = pkg.clone();
        self.current_pkg = pkg;
    }

    /// 设置当前文件。私有函数按文件消歧要它。
    fn set_current_file(&mut self, file: Option<String>) {
        self.symbol.current_file = file.clone();
        self.current_file = file;
    }

    /// 切换包与文件上下文，并同步激活该文件作用域的导入别名表。
    ///
    /// 以编译单元级回退表为底、再用本文件显式声明的别名覆盖：
    /// - 不同文件对同名模块/别名（如 A 写 `导入 标准库.进程统计 作为 进程`、
    ///   B 写 `导入 标准库.进程`）互不覆盖；
    /// - 同包无导入自动并入文件及合成助手仍能回退解析公共别名。
    pub(super) fn activate_program_context(&mut self, pkg: Option<String>, file: Option<String>) {
        self.set_current_pkg(pkg.clone());
        self.set_current_file(file.clone());

        let mut active_import = self.global_import_alias.clone();
        let mut active_pkg = self.global_pkg_alias.clone();

        if let Some(local) = self.program_aliases.get(&(file, pkg)) {
            for (k, v) in &local.import_alias {
                active_import.insert(k.clone(), v.clone());
                if !local.pkg_alias.contains_key(k) {
                    active_pkg.remove(k);
                }
            }
            for (k, v) in &local.pkg_alias {
                active_pkg.insert(k.clone(), v.clone());
                if !local.import_alias.contains_key(k) {
                    active_import.remove(k);
                }
            }
        }

        self.symbol.stdlib_aliases = active_import.clone();
        self.symbol.pkg_alias = active_pkg.clone();
        self.import_alias = active_import;
        self.pkg_alias = active_pkg;
    }

    /// **每一趟 per-program 遍历都用这个**，不要单独调 设当前包。
    ///
    /// 包、文件与该文件的导入别名表必须一起设：有十几趟遍历，逐个记得设必然漏一趟，
    /// 而漏了不报错 —— 只是那一趟里私有符号名或导入别名算错。
    pub(super) fn set_current_program(&mut self, p: &crate::parser::ast::Program) {
        self.activate_program_context(p.package_name.clone(), p.source_path.clone());
    }

    /// 文件作用域的私有符号名。
    ///
    /// 一个包铺在十几个文件里时，两个文件各写一个 `函数 一参(x)` 是完全正常的 ——
    /// 它们是各自的局部助手，谁也没打算给别人用。但 包内符号名 只含
    /// 包+名+元数，两个文件就撞在同一个 LLVM 符号上，编译报
    /// 「无法按元数区分」，而错误信息还不说另一个在哪个文件。
    ///
    /// 这里给**第二个及以后**占用同一 (包,名,元数) 的私有函数加文件前缀。
    /// 第一个保持原样 —— 这样同包别的文件对它的调用（Qi 允许私有跨文件调用）
    /// 一个字都不用改，纯增量。
    pub(super) fn private_symbol_name(&self, nm: &str, arity: usize) -> String {
        let file = self.current_file.as_deref().unwrap_or("");
        pkg_symbol_name(
            self.current_pkg.as_deref(),
            &format!("{}@{}", file_short_name(file), nm),
            arity,
        )
    }

    /// 在**当前函数的 entry 块**建局部 alloca（LLVM 标准做法）。
    ///
    /// 循环体内的 alloca 每次迭代都吃栈（~50 万次迭代后栈溢出段错误），且
    /// mem2reg 只提升 entry 块的 alloca。故所有函数级局部槽统一插到 entry：
    /// 暂存当前插入点 → 定位到 entry（有终结指令则插在它前）→ alloca → 回位。
    /// 初始化 store 留在调用处原位，同名变量循环内重入声明仍每迭代重新赋值，
    /// 语义不变。当前函数从 builder 插入块反查，调用处无需传 FunctionValue。
    pub(super) fn entry_block_alloca(
        &mut self,
        llvmt: inkwell::types::BasicTypeEnum<'ctx>,
        name: &str,
    ) -> Result<PointerValue<'ctx>, String> {
        let curr = self
            .builder
            .get_insert_block()
            .ok_or_else(|| "builder 无插入点".to_string())?;
        let entry = curr
            .get_parent()
            .and_then(|f| f.get_first_basic_block())
            .ok_or_else(|| "函数缺 entry 块".to_string())?;
        if entry == curr {
            // 已在 entry（函数序言 / 无控制流的直线代码）：就地 alloca
            return self
                .builder
                .build_alloca(llvmt, name)
                .map_err(|e| e.to_string());
        }
        match entry.get_terminator() {
            Some(term) => self.builder.position_before(&term),
            None => self.builder.position_at_end(entry),
        }
        let p = self
            .builder
            .build_alloca(llvmt, name)
            .map_err(|e| e.to_string())?;
        self.builder.position_at_end(curr);
        Ok(p)
    }

    /// 为分配类运行时 FFI 添加 `noalias`/`nonnull` 返回属性与 `nounwind`/`willreturn`，
    /// 让 LLVM 能证明不同分配互不别名（解锁循环自动向量化与冗余加载消除）。
    fn mark_alloc_fn_attrs(&self, func: inkwell::values::FunctionValue<'ctx>) {
        use inkwell::attributes::{Attribute, AttributeLoc};
        for name in ["noalias", "nonnull"] {
            let kind = Attribute::get_named_enum_kind_id(name);
            if kind != 0 {
                func.add_attribute(
                    AttributeLoc::Return,
                    self.ctx.create_enum_attribute(kind, 0),
                );
            }
        }
        self.mark_nounwind_willreturn(func);
    }

    /// 为不会展开异常且保证返回的运行时 FFI 添加 `nounwind`/`willreturn`。
    fn mark_nounwind_willreturn(&self, func: inkwell::values::FunctionValue<'ctx>) {
        use inkwell::attributes::{Attribute, AttributeLoc};
        for name in ["nounwind", "willreturn"] {
            let kind = Attribute::get_named_enum_kind_id(name);
            if kind != 0 {
                func.add_attribute(
                    AttributeLoc::Function,
                    self.ctx.create_enum_attribute(kind, 0),
                );
            }
        }
    }

    /// 声明阶段7 用到的运行时函数原型。
    fn declare_runtime_fns(&self) {
        let i32t = self.ctx.i32_type();
        let i64t = self.ctx.i64_type();
        let f64t = self.ctx.f64_type();
        let ptrt = self.ctx.ptr_type(AddressSpace::default());

        // 打印族
        let recv_ptr = i32t.fn_type(&[ptrt.into()], false);
        self.module
            .add_function("qi_runtime_println", recv_ptr, None);
        self.module.add_function("qi_runtime_print", recv_ptr, None);

        let recv_i64 = i32t.fn_type(&[i64t.into()], false);
        self.module
            .add_function("qi_runtime_println_int", recv_i64, None);
        self.module
            .add_function("qi_runtime_print_int", recv_i64, None);

        let recv_f64 = i32t.fn_type(&[f64t.into()], false);
        self.module
            .add_function("qi_runtime_println_float", recv_f64, None);
        self.module
            .add_function("qi_runtime_print_float", recv_f64, None);

        let recv_i32 = i32t.fn_type(&[i32t.into()], false);
        self.module
            .add_function("qi_runtime_println_bool", recv_i32, None);
        self.module
            .add_function("qi_runtime_print_bool", recv_i32, None);

        // 字符串
        let joined = ptrt.fn_type(&[ptrt.into(), ptrt.into()], false);
        let f_concat = self
            .module
            .add_function("qi_runtime_string_concat", joined, None);
        self.mark_nounwind_willreturn(f_concat);
        // Consumes the first argument's reference (string_append.rs)
        let f_append = self.module.add_function("qi_string_append", joined, None);
        self.mark_nounwind_willreturn(f_append);
        // 字符串插值：段数组（[N x {kind, value}]）+ 段数 → 一次分配拼完（format_string.rs）
        let f_fmt = self.module.add_function(
            "qi_string_format_parts",
            ptrt.fn_type(&[ptrt.into(), i64t.into()], false),
            None,
        );
        self.mark_nounwind_willreturn(f_fmt);
        // 字符串比较（== / != / </ > 等；返回 <0/0/>0）
        let cmp = i32t.fn_type(&[ptrt.into(), ptrt.into()], false);
        let f_cmp = self
            .module
            .add_function("qi_runtime_string_compare", cmp, None);
        self.mark_nounwind_willreturn(f_cmp);
        // 释放临时字符串（拼接链中间结果 / int_to_string 临时值）。
        // 仅对 codegen 结构上确定「新建且不逃逸」的临时值发，绝不对字面量/变量发。
        let free_str = self.ctx.void_type().fn_type(&[ptrt.into()], false);
        let f_sfree = self.module.add_function("qi_string_free", free_str, None);
        self.mark_nounwind_willreturn(f_sfree);
        let f_sfree_u = self
            .module
            .add_function("qi_string_free_unique", free_str, None);
        self.mark_nounwind_willreturn(f_sfree_u);
        // 增引用（QI_ARC 插桩用；null/immortal/非 RC 指针皆 no-op）
        let keep_str = self.ctx.void_type().fn_type(&[ptrt.into()], false);
        let f_sret = self.module.add_function("qi_string_retain", keep_str, None);
        self.mark_nounwind_willreturn(f_sret);
        // C FFI char* 返回：把裸 C 字符串拷贝进 Qi 拥有的堆串（rc=1，带 magic header）。
        // 原 C 内存不碰 —— getenv 静态串安全，C malloc 串所有权仍归 C（用户按 指针 free）。
        self.module.add_function(
            "qi_string_from_cstr",
            ptrt.fn_type(&[ptrt.into()], false),
            None,
        );

        // 类型转换
        self.module.add_function(
            "qi_runtime_int_to_string",
            ptrt.fn_type(&[i64t.into()], false),
            None,
        );
        self.module.add_function(
            "qi_runtime_float_to_string",
            ptrt.fn_type(&[f64t.into()], false),
            None,
        );
        self.module.add_function(
            "qi_runtime_string_to_int",
            i64t.fn_type(&[ptrt.into()], false),
            None,
        );
        self.module.add_function(
            "qi_runtime_string_to_float",
            f64t.fn_type(&[ptrt.into()], false),
            None,
        );
        self.module.add_function(
            "qi_runtime_int_to_float",
            f64t.fn_type(&[i64t.into()], false),
            None,
        );
        self.module.add_function(
            "qi_runtime_float_to_int",
            i64t.fn_type(&[f64t.into()], false),
            None,
        );

        // 内存分配（结构体堆分配用）：qi_runtime_alloc(size: usize) -> *mut u8
        let rt_alloc = self.module.add_function(
            "qi_runtime_alloc",
            ptrt.fn_type(&[i64t.into()], false),
            None,
        );
        self.mark_alloc_fn_attrs(rt_alloc);

        // RC 对象分配器（QI_ARC=1 时结构体/数组本体走这里；ptr-24 藏 header，
        // 零初始化，绕开 memory_manager 的全局 RwLock）。ARC 关时无人调用。
        let obj_alloc =
            self.module
                .add_function("qi_obj_alloc", ptrt.fn_type(&[i64t.into()], false), None);
        self.mark_alloc_fn_attrs(obj_alloc);
        if self.mem_prof {
            let obj_alloc_typed = self.module.add_function(
                "qi_obj_alloc_typed",
                ptrt.fn_type(&[i64t.into(), ptrt.into()], false),
                None,
            );
            self.mark_alloc_fn_attrs(obj_alloc_typed);
        }
        if !self.is_wasm_target() {
            self.module.add_function(
                "qi_diag_init",
                self.ctx.void_type().fn_type(&[], false),
                None,
            );
        }
        let recv_ptr_void = self.ctx.void_type().fn_type(&[ptrt.into()], false);
        let f_oret = self
            .module
            .add_function("qi_obj_retain", recv_ptr_void, None);
        self.mark_nounwind_willreturn(f_oret);
        let f_odec =
            self.module
                .add_function("qi_obj_dec", i64t.fn_type(&[ptrt.into()], false), None);
        self.mark_nounwind_willreturn(f_odec);
        let f_ofree = self.module.add_function("qi_obj_free", recv_ptr_void, None);
        self.mark_nounwind_willreturn(f_ofree);
        // 动态派发释放（数组<指针> 元素等编译期类型未知的保守路径）
        let f_rany = self
            .module
            .add_function("qi_rc_release_any", recv_ptr_void, None);
        self.mark_nounwind_willreturn(f_rany);

        // 通道（阶段10 退化并发）
        self.module.add_function(
            "qi_runtime_create_channel",
            ptrt.fn_type(&[i64t.into()], false),
            None,
        );
        self.module.add_function(
            "qi_runtime_channel_send",
            i32t.fn_type(&[ptrt.into(), i64t.into()], false),
            None,
        );
        self.module.add_function(
            "qi_runtime_channel_receive",
            i32t.fn_type(&[ptrt.into(), ptrt.into()], false),
            None,
        );

        // 协程真并发 spawn（qi-runtime async_runtime/ffi）：
        //   qi_runtime_spawn_goroutine(fn())            —— fire-and-forget 裸函数
        //   qi_runtime_spawn_goroutine_with_args(fn(*const i64), *const i64, i64)
        //     —— runtime 拷贝 args 数组后在线程池调 wrapper(args_ptr)
        self.module.add_function(
            "qi_runtime_spawn_goroutine",
            self.ctx.void_type().fn_type(&[ptrt.into()], false),
            None,
        );
        self.module.add_function(
            "qi_runtime_spawn_goroutine_with_args",
            self.ctx
                .void_type()
                .fn_type(&[ptrt.into(), ptrt.into(), i64t.into()], false),
            None,
        );

        // 闭包 / 函数值 fat 对象 ABI（closure_ffi.rs）
        self.module.add_function(
            "qi_closure_create",
            ptrt.fn_type(&[ptrt.into(), i64t.into()], false),
            None,
        );
        // 无捕获顶层函数取址为值：不朽单例缓存（免每次引用泄漏一个闭包）
        self.module.add_function(
            "qi_closure_intern",
            ptrt.fn_type(&[ptrt.into()], false),
            None,
        );
        self.module.add_function(
            "qi_closure_get_fn",
            ptrt.fn_type(&[ptrt.into()], false),
            None,
        );
        self.module.add_function(
            "qi_closure_get_int",
            i64t.fn_type(&[ptrt.into(), i64t.into()], false),
            None,
        );
        self.module.add_function(
            "qi_closure_get_ptr",
            ptrt.fn_type(&[ptrt.into(), i64t.into()], false),
            None,
        );
        self.module.add_function(
            "qi_closure_set_int",
            self.ctx
                .void_type()
                .fn_type(&[ptrt.into(), i64t.into(), i64t.into()], false),
            None,
        );
        self.module.add_function(
            "qi_closure_set_ptr",
            self.ctx
                .void_type()
                .fn_type(&[ptrt.into(), i64t.into(), ptrt.into()], false),
            None,
        );
        // 闭包 RC（Round E1）：retain/release 按 magic 动态派发；set_dtor 把
        // codegen 合成的 env 析构函数挂进 fat obj 末槽（归零时级联释放捕获）
        self.module.add_function(
            "qi_closure_retain",
            self.ctx.void_type().fn_type(&[ptrt.into()], false),
            None,
        );
        self.module.add_function(
            "qi_closure_release",
            self.ctx.void_type().fn_type(&[ptrt.into()], false),
            None,
        );
        self.module.add_function(
            "qi_closure_set_dtor",
            self.ctx
                .void_type()
                .fn_type(&[ptrt.into(), ptrt.into()], false),
            None,
        );

        // 语言级泛型 字典<K, V> 运行时（RC 对象，QI_DICT_MAGIC）
        let dict_new = self.module.add_function(
            "qi_dict_new",
            ptrt.fn_type(&[i64t.into(), i64t.into(), ptrt.into()], false),
            None,
        );
        self.mark_alloc_fn_attrs(dict_new);
        self.module.add_function(
            "qi_dict_retain",
            self.ctx.void_type().fn_type(&[ptrt.into()], false),
            None,
        );
        self.module.add_function(
            "qi_dict_release",
            self.ctx.void_type().fn_type(&[ptrt.into()], false),
            None,
        );
        self.module.add_function(
            "qi_dict_set",
            self.ctx
                .void_type()
                .fn_type(&[ptrt.into(), i64t.into(), i64t.into()], false),
            None,
        );
        self.module.add_function(
            "qi_dict_set_rc_str",
            self.ctx
                .void_type()
                .fn_type(&[ptrt.into(), i64t.into(), i64t.into()], false),
            None,
        );
        self.module.add_function(
            "qi_dict_get",
            i64t.fn_type(&[ptrt.into(), i64t.into(), i64t.into()], false),
            None,
        );
        self.module.add_function(
            "qi_dict_get_rc_str",
            i64t.fn_type(&[ptrt.into(), i64t.into(), i64t.into()], false),
            None,
        );
        self.module.add_function(
            "qi_dict_get_str",
            ptrt.fn_type(&[ptrt.into(), i64t.into()], false),
            None,
        );
        self.module.add_function(
            "qi_dict_get_str_rc_str",
            ptrt.fn_type(&[ptrt.into(), i64t.into()], false),
            None,
        );
        self.module.add_function(
            "qi_dict_has",
            i64t.fn_type(&[ptrt.into(), i64t.into()], false),
            None,
        );
        self.module.add_function(
            "qi_dict_remove",
            i64t.fn_type(&[ptrt.into(), i64t.into()], false),
            None,
        );
        self.module
            .add_function("qi_dict_len", i64t.fn_type(&[ptrt.into()], false), None);
        self.module.add_function(
            "qi_dict_clear",
            self.ctx.void_type().fn_type(&[ptrt.into()], false),
            None,
        );
        self.module
            .add_function("qi_dict_keys", ptrt.fn_type(&[ptrt.into()], false), None);
        self.module
            .add_function("qi_dict_values", ptrt.fn_type(&[ptrt.into()], false), None);

        // 剖析器（QI_PROF=1 专用）：仅在开启时声明原型 —— 关时无这三行 declare，
        // 保证未开启时整个模块 IR 与无此功能逐字节一致（真·零开销）。
        if self.profiler {
            self.module
                .add_function("qi_prof_enter", i64t.fn_type(&[ptrt.into()], false), None);
            self.module.add_function(
                "qi_prof_exit",
                self.ctx
                    .void_type()
                    .fn_type(&[ptrt.into(), i64t.into()], false),
                None,
            );
            self.module.add_function(
                "qi_prof_unwind",
                self.ctx
                    .void_type()
                    .fn_type(&[ptrt.into(), i64t.into()], false),
                None,
            );
            self.module.add_function(
                "qi_prof_report",
                self.ctx.void_type().fn_type(&[], false),
                None,
            );
        }

        // future / async（eager future 模型）
        self.declare_future_runtime();

        // 反射注册运行时原型（qi_reflect_register_*）——供 main 序言登记元数据。
        self.declare_reflect_runtime();
    }

    /// 当前模块的目标三元组是不是 wasm32（决定入口符号名等）
    fn is_wasm_target(&self) -> bool {
        self.module
            .get_triple()
            .as_str()
            .to_string_lossy()
            .starts_with("wasm")
    }

    /// 生成 入口() → LLVM main。
    fn emit_entry(&mut self, programs: &[Program]) -> Result<(), String> {
        let entry_fn = programs[0]
            .statements
            .iter()
            .find_map(|s| match s {
                AstNode::FnDecl(f) if f.name == "入口" => Some(f.clone()),
                _ => None,
            })
            .ok_or_else(|| "未找到 入口() 函数".to_string())?;

        let i32t = self.ctx.i32_type();
        // wasm32-wasi：新版 wasi-libc 的 `__main_void` 只**弱引用** `__main_argc_argv`，
        // 不再回退到 `main`（rustup 自带的 sysroot 2026-08 后换到了这个版本）。
        // 弱引用解析不到时 wasm-ld 会插一个 unreachable 桩，程序一启动就 trap。
        // 所以 wasm 目标下入口直接叫 `__main_argc_argv(i32, ptr) -> i32`，跟 clang
        // 给 C 的 `int main(int, char**)` 做的一样；参数不用，照旧 ret 0。
        let main_fn = if self.is_wasm_target() {
            let ptr = self.ctx.ptr_type(inkwell::AddressSpace::default());
            self.module.add_function(
                "__main_argc_argv",
                i32t.fn_type(&[i32t.into(), ptr.into()], false),
                None,
            )
        } else {
            self.module
                .add_function("main", i32t.fn_type(&[], false), None)
        };
        let bb = self.ctx.append_basic_block(main_fn, "entry");
        self.builder.position_at_end(bb);

        self.set_current_program(&programs[0]);
        // 调试信息：main 的 DISubprogram 用 入口 的中文名 + 声明行，backtrace
        // 里显示成「入口」而不是「main」，跟源码对得上。设当前程序 之后调 ——
        // 它要靠 当前文件 定位源码。
        self.dbg_enter_fn(main_fn, "入口", entry_fn.span, &[], QiType::Void);
        self.var_table.clear();
        self.scope_shadow_stack.clear();
        self.arc_hidden_rc_slots.clear();
        self.defer_stack.clear();
        self.in_defer = false;
        self.symbol.enter_scope();
        self.current_ret_type = QiType::Void;
        self.try_depth = 0; // E4
        self.fn_used_try = false;
        self.in_entry = true; // main 返回 i32：bare `返回` 要 ret i32 0

        // 运行时诊断初始化（非 WASM）：仅当环境变量设了 QI_DEBUG_ADDR / QI_DEBUG_STACK /
        // QI_MEM_PROF / QI_RC_REPORT 时才生效，常态 <2µs 直接返回。
        if !self.is_wasm_target() {
            if let Some(diag_init) = self.module.get_function("qi_diag_init") {
                self.builder
                    .build_call(diag_init, &[], "")
                    .map_err(|e| e.to_string())?;
            }
        }

        // 剖析：main（入口）序言计时。atexit 报告在进程退出、main 返回之后打印。
        self.prof_enter("入口")?;

        // 反射：把用户函数 / 结构体 / 枚举 元数据登记进运行时注册表
        //（早于任何用户代码，含全局初始化）。仅程序实际用到 `反射` 时才生成。
        self.emit_reflect_registration(programs)?;

        // QI_CORO：有协程函数时，main 序言注册 coro intrinsic 包装（executor 回调用）。
        // 早于任何 启动协程 / 等待 —— resume/done/destroy/promise 就位。关时不触发。
        if self.coro_enabled() && !self.coro_fns.is_empty() {
            self.register_coro_ops()?;
        }

        // 全局变量初始化（所有模块的带初值全局，在 body 之前 store）
        self.emit_global_inits(programs)?;

        for stmt in &entry_fn.body {
            self.emit_stmt(stmt, main_fn)?;
            if self.cur_block_terminated() {
                break;
            }
        }

        self.in_entry = false;
        self.symbol.exit_scope();

        if !self.cur_block_terminated() {
            self.emit_defers(main_fn)?;
            self.prof_exit()?; // 剖析：main 落底出口计时
                               // ARC：main 顺利落底时释放入口的字符串局部 + 全局 RC
            self.arc_release_locals()?;
            self.arc_release_globals()?;
            self.builder
                .build_return(Some(&i32t.const_int(0, false)))
                .map_err(|e| e.to_string())?;
        }
        if self.fn_used_try {
            self.protect_setjmp_locals(main_fn);
        }
        // 位置是粘性的：不清会漏进后面合成的闭包体 / 释放函数（它们没有
        // DISubprogram），verifier 报 wrong subprogram。
        self.dbg_leave_fn();
        Ok(())
    }
}

/// 一个 C 导出函数的头文件信息（供 lib.rs 生成 .h）。C 类型已是最终字面量。
#[derive(Debug, Clone)]
pub struct CExportInfo {
    /// 对外 C 符号名。
    pub c_name: String,
    /// 函数中文原名（头文件注释用）。
    pub qi_name: String,
    /// 参数列表：(C 类型, 参数名)。
    pub params: Vec<(String, String)>,
    /// 返回类型的 C 字面量（如 "int64_t" / "char*" / "void"）。
    pub ret: String,
}

/// Qi 类型 → C 头文件类型字面量。`是返回` 区分字符串的 const 限定（入参只读 / 返回值 C 拥有）。
fn qi_type_to_c(t: QiType, is_return: bool) -> &'static str {
    match t {
        QiType::Int | QiType::Bool => "int64_t",
        QiType::Float => "double",
        QiType::String => {
            if is_return {
                "char*"
            } else {
                "const char*"
            }
        }
        QiType::Pointer => "void*",
        QiType::Void => "void",
        _ => "int64_t",
    }
}

/// 把单个 Program 编译成目标文件（.o）。保留给单文件调用点。
pub fn compile_to_object(
    program: &Program,
    out: &Path,
    target: CompilationTarget,
) -> Result<(), String> {
    compile_to_object_multi(
        std::slice::from_ref(program),
        out,
        target,
        None,
        crate::config::OptimizationLevel::Basic,
        false,
        true,
    )
    .map(|_| ())
}

/// 把多个 Program（entry + 所有用户模块）合并进同一个 LLVM 模块，编成一个 .o。
/// programs[0] 是 entry（含 入口()）。跨模块符号共享同一 mangle，天然可见。
/// `arch`：交叉编译目标架构（x86_64 / aarch64 / loongarch64），None 时默认 x86_64。
/// `opt`：优化级别（None/Basic/Standard/Maximum → O0/O1/O2/O3 管线 + 同级目标机 opt）。
///
/// Enables LLVM WebAssembly native exception handling (`try_table` / `exnref`) for
/// lowering `setjmp` / `longjmp` without needing C `libsetjmp` in `wasi-libc`.
fn ensure_wasm_llvm_eh_options() {
    extern "C" {
        fn LLVMParseCommandLineOptions(
            argc: std::ffi::c_int,
            argv: *const *const std::ffi::c_char,
            overview: *const std::ffi::c_char,
        );
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let args = [
            std::ffi::CString::new("qi").unwrap(),
            std::ffi::CString::new("-wasm-enable-sjlj").unwrap(),
            std::ffi::CString::new("-wasm-use-legacy-eh=false").unwrap(),
        ];
        let ptrs: Vec<*const std::ffi::c_char> = args.iter().map(|s| s.as_ptr()).collect();
        let overview = std::ffi::CString::new("qi wasm exception handling").unwrap();
        unsafe {
            LLVMParseCommandLineOptions(
                ptrs.len() as std::ffi::c_int,
                ptrs.as_ptr(),
                overview.as_ptr(),
            );
        }
    });
}

/// Default WebAssembly 3.0 target features (supported by Wasmtime, Node 22+, Chrome, Firefox, Safari).
const WASM_DEFAULT_FEATURES: &str = "+bulk-memory,+mutable-globals,+nontrapping-fptoint,+sign-ext,+multivalue,+reference-types,+simd128,+exception-handling";

/// Module-level Wasm assembly defining the `__c_longjmp` EH tag and `__wasm_longjmp`.
/// Emitted in module inline assembly (not LLVM IR) so LLVM's SjLj lowering pass emits
/// direct calls to `__wasm_longjmp` without renaming collisions, while `qi-runtime-wasm`
/// compiles on 100% stable Rust without unstable target features.
const WASM_SJLJ_MODULE_ASM: &str = "\
.section .bss.__qi_wasm_lj_buf,\"\",@
.p2align 2
__qi_wasm_lj_buf:
.skip 8
.size __qi_wasm_lj_buf, 8
.globl __c_longjmp
.tagtype __c_longjmp i32
__c_longjmp:
.section .text.__wasm_longjmp,\"\",@
.globl __wasm_longjmp
.type __wasm_longjmp,@function
__wasm_longjmp:
.functype __wasm_longjmp (i32, i32) -> ()
  i32.const __qi_wasm_lj_buf
  local.get 0
  i32.store 0
  i32.const __qi_wasm_lj_buf
  local.get 1
  local.get 1
  i32.eqz
  i32.add
  i32.store 4
  i32.const __qi_wasm_lj_buf
  throw __c_longjmp
  unreachable
  end_function
";

/// `库模式`：true 时不生成 @main（不要求 入口()），改为生成所有 `导出 函数` 的 C ABI
/// 包装 + 库加载构造器；返回导出函数的头文件信息（供 .h 生成）。
///
/// `带调试`：生成 DWARF 行号表 + 函数条目（lldb/gdb 可按 .qi 源码断点/单步）。
/// 默认开，`--无调试信息` 关。
/// 目标三元组 + 目标机。宿主==目标 时走默认三元组（本地路径零风险）；
/// 交叉时按 平台+架构 显式构造（cutover 到 inkwell 时曾丢失，产物错成宿主 Mach-O）。
fn create_target_machine(
    target: CompilationTarget,
    arch: Option<&str>,
    opt: crate::config::OptimizationLevel,
) -> Result<(inkwell::targets::TargetTriple, TargetMachine), String> {
    if target == CompilationTarget::Wasm {
        ensure_wasm_llvm_eh_options();
    }
    let host_is_target = is_host_target(target, arch);
    let triple = if host_is_target {
        Target::initialize_native(&InitializationConfig::default())
            .map_err(|e| format!("初始化目标失败: {}", e))?;
        TargetMachine::get_default_triple()
    } else {
        Target::initialize_all(&InitializationConfig::default());
        let a = arch.unwrap_or("x86_64");
        let t = match target {
            CompilationTarget::Linux => format!("{}-unknown-linux-gnu", a),
            CompilationTarget::Windows => format!("{}-pc-windows-msvc", a),
            CompilationTarget::MacOS => format!("{}-apple-darwin", a),
            CompilationTarget::Wasm => "wasm32-unknown-unknown".to_string(),
        };
        inkwell::targets::TargetTriple::create(&t)
    };
    let tm_opt = llvm_opt_level(opt);
    let t = Target::from_triple(&triple).map_err(|e| e.to_string())?;
    // 原生编译默认启用宿主 CPU 与指令集特性（FMA/NEON/AVX2 等）；Wasm 默认启用
    // SIMD128 / bulk-memory / native exception-handling；交叉编译或 QI_CPU_GENERIC=1 回退 generic。
    let (cpu, features) = if let Ok(explicit) = std::env::var("QI_CPU") {
        let feat = std::env::var("QI_CPU_FEATURES").unwrap_or_default();
        (explicit, feat)
    } else if target == CompilationTarget::Wasm {
        let feat =
            std::env::var("QI_CPU_FEATURES").unwrap_or_else(|_| WASM_DEFAULT_FEATURES.to_string());
        ("generic".to_string(), feat)
    } else if host_is_target && std::env::var_os("QI_CPU_GENERIC").is_none() {
        (
            TargetMachine::get_host_cpu_name()
                .to_string_lossy()
                .into_owned(),
            TargetMachine::get_host_cpu_features()
                .to_string_lossy()
                .into_owned(),
        )
    } else {
        ("generic".to_string(), String::new())
    };
    let tm = t
        .create_target_machine(
            &triple,
            &cpu,
            &features,
            tm_opt,
            RelocMode::PIC,
            CodeModel::Default,
        )
        .ok_or_else(|| "无法创建 target machine".to_string())?;
    Ok((triple, tm))
}

/// 并行 codegen 给 `obj` 放分片目标文件的目录（在源码树外，见 parallel_emit.rs）。
pub fn part_objects_dir(obj: &Path) -> Option<std::path::PathBuf> {
    parallel_emit::parts_dir(obj)
}

/// 删掉并行 codegen 为 `obj` 留下的分片目标文件（构建缓存还原产物前用）。
pub fn remove_stale_part_objects(obj: &Path) {
    parallel_emit::remove_stale_parts(obj);
}

/// 目标就是宿主本身（原生编译，不是交叉）？
fn is_host_target(target: CompilationTarget, arch: Option<&str>) -> bool {
    let os_matches = match target {
        CompilationTarget::Linux => cfg!(target_os = "linux"),
        CompilationTarget::MacOS => cfg!(target_os = "macos"),
        CompilationTarget::Windows => cfg!(target_os = "windows"),
        CompilationTarget::Wasm => false,
    };
    os_matches && arch.is_none_or(|a| a == std::env::consts::ARCH)
}

/// qi 优化档位 → 目标机（机器码生成）档位。
fn llvm_opt_level(opt: crate::config::OptimizationLevel) -> LlvmOpt {
    match opt {
        crate::config::OptimizationLevel::None => LlvmOpt::None,
        crate::config::OptimizationLevel::Basic => LlvmOpt::Less,
        crate::config::OptimizationLevel::Standard => LlvmOpt::Default,
        crate::config::OptimizationLevel::Maximum => LlvmOpt::Aggressive,
    }
}

pub fn compile_to_object_multi(
    programs: &[Program],
    out: &Path,
    target: CompilationTarget,
    arch: Option<&str>,
    opt: crate::config::OptimizationLevel,
    lib_mode: bool,
    with_debug: bool,
) -> Result<Vec<CExportInfo>, String> {
    compile_to_objects(programs, out, target, arch, opt, lib_mode, with_debug).map(|(e, _)| e)
}

/// 同 compile_to_object_multi，另外返回写出的**全部**目标文件：串行时就是 `out`
/// 一个；大模块并行生成机器码时是 `out` + 旁边的分片文件（见 parallel_emit.rs），
/// 链接时要全部带上，调试时也都要在。
pub fn compile_to_objects(
    programs: &[Program],
    out: &Path,
    target: CompilationTarget,
    arch: Option<&str>,
    opt: crate::config::OptimizationLevel,
    lib_mode: bool,
    with_debug: bool,
) -> Result<(Vec<CExportInfo>, Vec<std::path::PathBuf>), String> {
    let error_site = ErrorSite::default();
    compile_to_objects_inner(
        programs,
        out,
        target,
        arch,
        opt,
        lib_mode,
        with_debug,
        error_site.clone(),
    )
    .map_err(|message| match error_site.take() {
        Some((file, span)) => locate_error(&message, &file, span),
        None => message,
    })
}

/// Prefixes a codegen error with `file:line:column`.
fn locate_error(message: &str, file: &str, span: crate::lexer::Span) -> String {
    let shown = crate::semantic::diag_render::display_path(file);
    match std::fs::read_to_string(file) {
        Ok(source) => {
            let (line, column) = crate::semantic::diag_render::span_line_col(&source, span);
            format!("{shown}:{line}:{column} {message}")
        }
        Err(_) => format!("{shown} {message}"),
    }
}

#[allow(clippy::too_many_arguments)]
fn compile_to_objects_inner(
    programs: &[Program],
    out: &Path,
    target: CompilationTarget,
    arch: Option<&str>,
    opt: crate::config::OptimizationLevel,
    lib_mode: bool,
    with_debug: bool,
    error_site: ErrorSite,
) -> Result<(Vec<CExportInfo>, Vec<std::path::PathBuf>), String> {
    if programs.is_empty() {
        return Err("没有可编译的模块".to_string());
    }
    let t = std::time::Instant::now();
    let ctx = Context::create();
    let mut backend_val = CodegenBackend::new(&ctx, with_debug);
    backend_val.error_site = error_site;

    // 目标机/数据布局要在**任何 codegen 之前**定好。原先它排在最后，够用是因为
    // 之前没人在生成期问过「这个结构体的第 k 个字段在第几字节」；复合类型的
    // DWARF 条目要填 DW_AT_data_member_location，非问不可 —— 而字段偏移只有
    // TargetData 知道（`{i1, i64}` 的第二个字段在 8 不在 1）。顺带把
    // set_data_layout 提前也更正确：优化前就按目标布局折叠常量。
    let (triple, tm) = create_target_machine(target, arch, opt)?;
    backend_val.module.set_triple(&triple);
    backend_val
        .module
        .set_data_layout(&tm.get_target_data().get_data_layout());
    backend_val.target_data = Some(tm.get_target_data());
    if target == CompilationTarget::Wasm {
        backend_val.module.set_inline_assembly(WASM_SJLJ_MODULE_ASM);
        backend_val.emit_wasm_try_call_helper()?;
    }

    // 编译单元要最先建：模块标志（Debug Info Version）得在任何元数据之前落位。
    backend_val.dbg_init_unit(programs[0].source_path.as_deref());
    backend_val.declare_runtime_fns();

    // 收集所有模块的导入别名（标准库导入）+ destructure 导入映射（跨包同名结构体消歧）
    for p in programs {
        backend_val.collect_import_aliases(p)?;
        backend_val.collect_symbol_imports(p);
    }

    // Pass 0：类型别名登记 + 循环检测（在结构体/枚举登记之前完成）
    for p in programs {
        backend_val.set_current_program(p);
        backend_val.register_type_aliases(p)?;
    }
    backend_val.symbol.validate_type_aliases()?;

    // 第一趟：结构体三步（名字→字段类型→LLVM 类型）。名字必须先全部登记，
    // 跨模块 / 前向引用的字段类型（如 代理.工具表: 注册表）才能解析成 结构体(idx)。
    // 两步都必须带包上下文 —— 结构体按 (包, 名字) 登记，跨包同名各占独立索引。
    for p in programs {
        backend_val.set_current_program(p);
        backend_val.register_struct_names(p)?;
    }
    // 枚举名字紧随结构体名字登记：结构体字段 / 枚举载荷 里跨引用彼此都能解析成型。
    for p in programs {
        backend_val.set_current_program(p);
        backend_val.register_enum_names(p)?;
    }
    // 特性两趟：先收全部声明（特性可跨模块引用），再登记实现关系 + 完整性校验。
    // 在函数登记之前 —— 泛型约束 `<T: 特性>` / 特性作参数类型 都要查特性注册表。
    for p in programs {
        backend_val.set_current_program(p);
        backend_val.register_traits(p)?;
    }
    for p in programs {
        backend_val.set_current_program(p);
        backend_val.register_trait_impls(p)?;
    }
    for p in programs {
        backend_val.set_current_program(p);
        backend_val.resolve_struct_fields(p)?;
    }
    for p in programs {
        backend_val.set_current_program(p);
        backend_val.resolve_enum_variants(p)?;
    }
    // 装箱标志回填后归一化：结构体字段/枚举载荷里残留的裸 枚举(i)（i 装箱）
    // → 装箱枚举(i)。否则该字段是 i64 槽 + 非 RC → 释放函数跳过 → 泄漏。
    backend_val.symbol.normalize_boxed_enum();
    backend_val.build_struct_llvm_types()?;

    // ARC 循环引用静态检测（类型全部登记后、codegen 主体前跑一趟）。
    // 纯引用计数无环收集器：强引用环 = 永久内存泄漏。默认打警告不阻断；
    // QI_LINT=0 关闭；QI_LINT=strict 升为编译错误（供 CI 卡关）。
    ownership::cycle::detect_ref_cycles(&backend_val.symbol)?;

    // 闭包自引用环（`OBJ.字段 = 闭包 { …OBJ… }`）—— 精确赋值点分析。未用 `弱`
    // 打破的强环是确定性内存泄漏且修复方式唯一，直接**编译错误**焊死（不受
    // QI_LINT 门控）；已写 `闭包 [弱 OBJ] {…}` 的环已断，放行。
    {
        let strong_cycles = closure::cycle::collect_closure_cycles(programs);
        let strong_cycles: Vec<_> = strong_cycles
            .into_iter()
            .filter(|f| !f.already_weak)
            .collect();
        if let Some(f) = strong_cycles.first() {
            let mut report = String::from(
                "[闭包环] 错误: 检测到闭包自引用环（引用环 → 内存泄漏，纯 ARC 无环收集器）:\n",
            );
            for f in &strong_cycles {
                report.push_str(&format!(
                    "  在 {} 中: {}.{} = 闭包 {{ …引用 {}… }} —— 字段强持有闭包，闭包又强捕获 {}，双方计数永不归零。\n",
                    f.pos, f.obj, f.field, f.obj, f.obj
                ));
            }
            report.push_str(&format!(
                "  修复: 用弱捕获打破环 —— 把闭包写成 `闭包 [弱 {}] (…) {{ … }}`。\n         弱捕获不增引用计数（unowned 语义）：持有者释放时闭包随之释放，环断开。",
                f.obj
            ));
            return Err(report);
        }
    }

    // QI_ARC=1：为所有结构体类型 + 两类数组 emit 释放函数（先声明后定义，
    // 递归类型可用；函数体生成前就位，插桩点直接引用）。关闭时不产生任何 IR。
    backend_val.arc_emit_release_fns()?;
    // 装箱枚举的按-tag 级联释放函数（qi.release.e<idx>）
    backend_val.arc_emit_enum_release_fns()?;

    // 第一趟半：登记所有模块顶层全局变量 / 常量（函数体会引用，须在函数体前）。
    // 带包上下文：全局的结构体类型注解按声明包解析。
    for p in programs {
        backend_val.set_current_program(p);
        backend_val.register_globals(p)?;
    }

    // 第二趟：登记所有模块的函数 / 方法签名 + LLVM 原型（按包消歧）
    for p in programs {
        backend_val.set_current_program(p);
        backend_val.register_fns(p, true)?;
        backend_val.register_methods(p)?;
    }
    // 私有函数后登记：与包里别的文件的公开函数放不进同一个重载集时，让路的总是私有的那个
    for p in programs {
        backend_val.set_current_program(p);
        backend_val.register_fns(p, false)?;
    }

    // 函数名遮蔽校验：本地函数不得与 destructure 导入的同名函数冲突（Qi 不按签名解析）。
    // 在 登记函数 之后 —— 依赖 函数按包 判定导入项是否为函数。
    for p in programs {
        backend_val.check_import_shadowing(p)?;
        // 导入的名字必须真实存在（拼错 / 依赖是旧版还没这个 API → 编译期拦下，
        // 而不是编过之后运行时静默失灵）
        backend_val.check_imports_exist(p)?;
    }

    // QI_CORO：收集协程函数（返回 未来<T> 且含 等待）的 mangled 名 —— 在生成任何
    // 函数体 / 调用点之前就位（调用点据此把返回 handle 包成 coro future）。关时恒空。
    backend_val.collect_coro_fns(programs);

    // 外部 C 函数声明（`外部 "库" { ... }`）：建 C 名原型 + 存签名。
    // 在用户函数登记之后 —— 撞名（外部与用户函数同名）在此报错。
    for p in programs {
        backend_val.set_current_program(p);
        backend_val.register_externs(p)?;
    }

    // 反向 FFI：登记所有 `导出 函数`（建内部 Qi 原型 + 记录导出元数据）。
    // 在用户函数登记之后 —— 内部原型与普通用户函数共用同一命名空间。
    for p in programs {
        backend_val.set_current_program(p);
        backend_val.register_exports(p)?;
    }

    // 按需 IR 生成：可执行模式下，对导入的外部包（programs[1..]）先按 AST 名字可达性
    // 筛选从入口/全局/导出可达的函数与方法，跳过大包（如 qi-web/qi-harness）里八成不可达
    // 函数的 IR 构造与 LLVM verify 开销；入口文件（programs[0]）始终全量生成。
    let reachable_names: Option<std::collections::HashSet<String>> =
        if !lib_mode && programs.len() > 1 {
            Some(collect_reachable_ast_names(programs))
        } else {
            None
        };

    // 第三趟：生成所有模块的用户函数体（跳过重复的 入口，只 entry 的算数；
    // 泛型函数模板不直接生成 —— 按调用点单态实例化，体在末尾统一合成）
    for (pi, p) in programs.iter().enumerate() {
        backend_val.set_current_program(p);
        for stmt in &p.statements {
            match stmt {
                AstNode::FnDecl(f) => {
                    if f.name == "入口"
                        || !f.type_params.is_empty()
                        // 特性作参数类型 → 登记时已隐式泛型化（AST 上 type_params 仍空）
                        || backend_val.symbol.generic_fn_templates.contains_key(&f.name)
                    {
                        continue; // 入口只在最后为 entry 生成 main
                    }
                    if pi > 0
                        && !f.name.starts_with("__qi_")
                        && reachable_names
                            .as_ref()
                            .is_some_and(|r| !r.contains(&f.name))
                    {
                        continue;
                    }
                    backend_val.emit_fn_body(f)?;
                }
                // 导出函数的内部 Qi 函数体（包装稍后统一转发到它）
                AstNode::ExportFn(ef) => {
                    if let AstNode::FnDecl(f) = ef.decl.as_ref() {
                        backend_val.emit_fn_body(f)?;
                    }
                }
                _ => {}
            }
        }
    }

    // 第四趟：生成所有模块的方法体
    for (pi, p) in programs.iter().enumerate() {
        backend_val.set_current_program(p);
        let filter = if pi > 0 {
            reachable_names.as_ref()
        } else {
            None
        };
        backend_val.emit_all_method_bodies_filtered(p, filter)?;
    }

    // 入口 → main（entry=programs[0]；全局初始化用所有 programs）。
    // 库模式无 main、不要求 入口()；改由导出包装 + global_ctors 承接。
    if !lib_mode {
        backend_val.emit_entry(programs)?;
    }

    // 合成所有待处理闭包函数（函数体/方法体/入口里遇到的匿名闭包）+
    // 泛型函数实例体。两者互相可能再产生对方（闭包里调泛型函数 / 泛型体里有
    // 闭包），交替循环到双双清空。
    loop {
        backend_val.synth_pending_closures()?;
        backend_val.synth_pending_generics()?;
        backend_val.synth_pending_asks()?;
        if backend_val.pending_closures.is_empty()
            && backend_val.pending_generics.is_empty()
            && backend_val.pending_asks.is_empty()
        {
            break;
        }
    }

    // 参数化枚举（选项/结果/用户泛型枚举）是在函数体/签名解析时按需单态实例化的，
    // 晚于第一次枚举释放函数生成。此处再跑一次（幂等）为所有新实例定义
    // qi.release.e<idx>，否则实例的释放函数只有原型、无函数体 → 链接期未定义符号。
    backend_val.arc_emit_enum_release_fns()?;
    // 泛型结构体实例同理：补 qi.release.s<idx> / qi.release.arr.s<idx> 的定义
    //（幂等；内部先 确保结构体llvm齐全）。
    backend_val.arc_emit_release_fns()?;

    // 反向 FFI：库模式下为所有导出函数生成 C ABI 包装 + 运行时构造器。
    // 放在所有 Qi 函数体 / 闭包 / 泛型实例之后 —— 转发目标全部就位。
    if lib_mode {
        backend_val.emit_export_wrappers()?;
    }

    // LLVM's WebAssembly SjLj/EH pass checks the per-function `"target-features"` attribute
    // (not just TargetMachine's feature string). Attach Wasm 3.0 features to every defined
    // function before verify/opt/emit so `+exception-handling` & `+simd128` apply uniformly.
    if target == CompilationTarget::Wasm {
        let feat =
            std::env::var("QI_CPU_FEATURES").unwrap_or_else(|_| WASM_DEFAULT_FEATURES.to_string());
        let attr = ctx.create_string_attribute("target-features", &feat);
        for f in backend_val.module.get_functions() {
            if f.get_first_basic_block().is_some() {
                f.add_attribute(inkwell::attributes::AttributeLoc::Function, attr);
            }
        }
    }

    // 调试元数据落实必须在 verify 之前：verifier 看半成品会报「invalid
    // debug info」，而那时元数据还只是占位节点，报错信息完全指不到真问题。
    backend_val.dbg_finalize();

    // 调试：QI_EMIT_LL=路径 时把类型化 IR 落盘（人工检查字面量 header / ARC 插入等）。
    //
    // **落盘要在 verify 之前**：校验失败时最想看的就是那份 IR，可原来是先 verify
    // 再落盘，一失败就直接 return 了，QI_EMIT_LL 一个字都不写 —— 于是「校验失败」
    // 这类问题偏偏是唯一拿不到现场的。verify 通过时行为不变。
    if let Ok(p) = std::env::var("QI_EMIT_LL") {
        let _ = backend_val.module.print_to_file(Path::new(&p));
    }

    let t = crate::phase_timer::mark("生成IR", t);
    backend_val
        .module
        .verify()
        .map_err(|e| format!("LLVM 模块校验失败: {}", e.to_string()))?;
    let t = crate::phase_timer::mark("校验IR", t);

    // 可执行模式：只留从入口（原生 main / Wasm __main_argc_argv + qi_wasm_try_call）可达的函数，
    // 删掉外部包里未被用到的原生限定辅助函数（如测试框架的网络端口工具），同时显著缩小 .wasm 体积。
    if !lib_mode {
        emit::prune_unreachable(&backend_val.module, &tm)?;
    }
    let t = crate::phase_timer::mark("裁剪死代码", t);

    // 优化管线串（目标机档位已在建目标机时定好）。
    let pass_pipeline: Option<String> = match opt {
        crate::config::OptimizationLevel::None => None,
        crate::config::OptimizationLevel::Basic => Some("default<O1>".into()),
        crate::config::OptimizationLevel::Standard => Some("default<O2>".into()),
        crate::config::OptimizationLevel::Maximum => Some("default<O3>".into()),
    };
    // QI_CORO：确保 coroutine 变换的 CoroEarly/CoroSplit/CoroCleanup 一定运行。
    // - default<O1/O2/O3> 已含 coro pass（对无协程模块 no-op）→ 保持不变。
    // - -O0（pass_pipeline=None）下须显式补 coro-only 管线，否则 llvm.coro.* 不 lower。
    // QI_CORO 关时此块不触发 → 默认路径逐字节不变。
    let pass_pipeline = if backend_val.coro_enabled() && pass_pipeline.is_none() {
        Some("coro-early,cgscc(coro-split),coro-cleanup".to_string())
    } else {
        pass_pipeline
    };
    // 模块级优化管线（新 PassManager）。setjmp 已带 returns_twice、
    // retain/release 是不透明外部调用，O3 下语义安全。
    if let Some(pipeline) = &pass_pipeline {
        backend_val
            .module
            .run_passes(pipeline, &tm, inkwell::passes::PassBuilderOptions::create())
            .map_err(|e| format!("优化管线失败({}): {}", pipeline, e))?;
    }
    debug_info::clear_linkage_names(&backend_val.module);
    let t = crate::phase_timer::mark("优化", t);
    if let Ok(p) = std::env::var("QI_EMIT_LL_POST") {
        let _ = backend_val.module.print_to_file(Path::new(&p));
    }
    // 大模块按函数切片、多线程生成机器码（见 parallel_emit.rs）；不适合切就串行。
    // 上一次并行编译可能在 .o 旁边留下分片文件，先清掉，免得跟这次的混在一起。
    parallel_emit::remove_stale_parts(out);
    let parallel = if lib_mode || target == CompilationTarget::Wasm {
        Ok(None)
    } else {
        parallel_emit::try_emit_parallel(
            &backend_val.module,
            &tm,
            llvm_opt_level(opt),
            is_host_target(target, arch),
            out,
        )
    };
    let obj_file = match parallel {
        Ok(Some(paths)) => paths,
        Ok(None) => Vec::new(),
        Err(e) => {
            // 切片途中出了意外：主模块此时只是把本地符号改成了 hidden 外部符号，
            // 串行照样能编。打一行出来 —— 这是该报的 bug，不该静默吞掉。
            eprintln!("[qi 并行codegen] 退回串行: {}", e);
            parallel_emit::remove_stale_parts(out);
            Vec::new()
        }
    };
    let obj_file = if obj_file.is_empty() {
        tm.write_to_file(&backend_val.module, FileType::Object, out)
            .map_err(|e| e.to_string())?;
        vec![out.to_path_buf()]
    } else {
        obj_file
    };
    crate::phase_timer::mark("机器码", t);

    // 导出头文件信息（供 lib.rs 生成 .h）。
    let exports: Vec<CExportInfo> = backend_val
        .export_table
        .iter()
        .map(|r| CExportInfo {
            c_name: r.c_sym.clone(),
            qi_name: r.orig_name.clone(),
            params: r
                .params
                .iter()
                .zip(r.param_name.iter())
                .map(|(t, n)| (qi_type_to_c(*t, false).to_string(), n.clone()))
                .collect(),
            ret: qi_type_to_c(r.ret, true).to_string(),
        })
        .collect();
    Ok((exports, obj_file))
}

/// 链接进来的 LLVM 主版本 >= 22 时，`llvm.coro.end` 返回 void 而不是 i1。
///
/// 只在 LLVMLookupIntrinsicID 查不到 ID 的兜底路径上用（正常路径直接问 LLVM 要原型）。
/// 注意这里问的是**运行时真正链接进来的**那个 LLVM，不是 Cargo.toml 里写的
/// inkwell feature —— 这俩会不一致：llvm-sys 在没设 LLVM_SYS_211_STRICT_VERSIONING 时
/// 会接受 PATH 上更新的 llvm-config，于是编出来的编译器声称 21 实则链的 22。
pub(super) fn coro_end_returns_void() -> bool {
    llvm_version().0 >= 22
}

/// 运行时真正链接进来的 LLVM 版本 (major, minor, patch)。
///
/// `qi 信息` 会打它。**跟 Cargo.toml 里的 inkwell feature 不是一回事** ——
/// llvm-sys 没设 LLVM_SYS_211_STRICT_VERSIONING 时会接受 PATH 上更新的
/// llvm-config，两者能不一致，而且平时毫无症状。
pub fn llvm_version() -> (u32, u32, u32) {
    let mut major: std::ffi::c_uint = 0;
    let mut minor: std::ffi::c_uint = 0;
    let mut patch: std::ffi::c_uint = 0;
    unsafe {
        inkwell::llvm_sys::core::LLVMGetVersion(&mut major, &mut minor, &mut patch);
    }
    (major as u32, minor as u32, patch as u32)
}

/// 按 AST 名字做保守可达性分析（从入口模块 + 全局初始化 + 导出函数 + 编译器内部 `__qi_*` 钩子出发），
/// 返回所有可能被调用到的函数名 / 方法名集合，用于跳过导入大包中不可达函数体的 IR 生成。
fn collect_reachable_ast_names(programs: &[Program]) -> std::collections::HashSet<String> {
    use std::collections::{HashMap, HashSet, VecDeque};

    // 按非限定名建「名字 → 关联 AST 节点列表」索引（保守合并跨包/重载同名项，绝不漏发）。
    let mut defs: HashMap<String, Vec<&AstNode>> = HashMap::new();
    let mut trait_defaults: HashMap<String, Vec<&[AstNode]>> = HashMap::new();
    let mut pkg_fns: HashMap<String, Vec<String>> = HashMap::new();
    let mut seeds: Vec<&AstNode> = Vec::new();
    let mut reachable: HashSet<String> = HashSet::new();

    for (pi, p) in programs.iter().enumerate() {
        let pkg_name = p.package_name.as_deref().unwrap_or("");
        for stmt in &p.statements {
            if pi == 0 {
                seeds.push(stmt);
            }
            match stmt {
                AstNode::FnDecl(f) => {
                    defs.entry(f.name.clone()).or_default().push(stmt);
                    if !pkg_name.is_empty() {
                        pkg_fns
                            .entry(pkg_name.to_string())
                            .or_default()
                            .push(f.name.clone());
                    }
                    // 编译器合成脱糖（如 HTML{}）会直接调用 `__qi_*` 钩子，将其作为根种子
                    if f.name.starts_with("__qi_") {
                        seeds.push(stmt);
                    }
                }
                AstNode::MethodDecl(m) => {
                    defs.entry(m.method_name.clone()).or_default().push(stmt);
                }
                AstNode::ImplBlock(ib) => {
                    for m in &ib.methods {
                        trait_defaults
                            .entry(m.method_name.clone())
                            .or_default()
                            .push(&m.body);
                    }
                }
                AstNode::StructDecl(sd) => {
                    // 字段默认值表达式在任何构造处都可能求值，保守作种子
                    for field in &sd.fields {
                        if let Some(d) = &field.default {
                            seeds.push(d);
                        }
                    }
                    for m in &sd.methods {
                        trait_defaults
                            .entry(m.method_name.clone())
                            .or_default()
                            .push(&m.body);
                    }
                }
                AstNode::TraitDecl(td) => {
                    for m in &td.methods {
                        if let Some(body) = &m.default_body {
                            trait_defaults.entry(m.name.clone()).or_default().push(body);
                        }
                    }
                }
                AstNode::ExportFn(ef) => {
                    seeds.push(stmt);
                    if let AstNode::FnDecl(f) = ef.decl.as_ref() {
                        reachable.insert(f.name.clone());
                        defs.entry(f.name.clone())
                            .or_default()
                            .push(ef.decl.as_ref());
                    }
                }
                // 所有模块的顶层全局变量初始化都会在 main 序言执行，必须作为根种子
                AstNode::VarDecl(_) => {
                    seeds.push(stmt);
                }
                _ => {}
            }
        }
    }

    let mut queue: VecDeque<String> = VecDeque::new();
    let enqueue = |raw: &str, r: &mut HashSet<String>, q: &mut VecDeque<String>| {
        if r.insert(raw.to_string()) {
            q.push_back(raw.to_string());
        }
        // 同时入队去掉 `模块::` / `模块.` 前缀的裸名，避免限定调用漏过非限定索引
        let bare = raw
            .rsplit("::")
            .next()
            .unwrap_or(raw)
            .rsplit('.')
            .next()
            .unwrap_or(raw);
        if bare != raw && r.insert(bare.to_string()) {
            q.push_back(bare.to_string());
        }
    };

    for root in seeds {
        collect_ast_refs(root, &mut |nm| enqueue(nm, &mut reachable, &mut queue));
    }

    while let Some(name) = queue.pop_front() {
        // 编译器语法糖（询问/尝试询问/异步询问/流式/嵌入/JSON编码/JSON解码）在 codegen 阶段
        // 会隐式降级调用嵌入标准库 `大模型` / `JSON` 的函数，AST 里没有显式调用点，必须整体保活。
        let base_name = name.split("::").next().unwrap_or(name.as_str());
        if matches!(
            base_name,
            "询问" | "尝试询问" | "异步询问" | "流式" | "嵌入"
        ) {
            for pkg in ["大模型", "JSON"] {
                if let Some(fns) = pkg_fns.get(pkg) {
                    for fn_nm in fns {
                        enqueue(fn_nm, &mut reachable, &mut queue);
                    }
                }
            }
        } else if matches!(base_name, "JSON编码" | "JSON解码" | "尝试JSON解码") {
            if let Some(fns) = pkg_fns.get("JSON") {
                for fn_nm in fns {
                    enqueue(fn_nm, &mut reachable, &mut queue);
                }
            }
        }
        if let Some(nodes) = defs.get(&name) {
            for node in nodes {
                collect_ast_refs(node, &mut |nm| enqueue(nm, &mut reachable, &mut queue));
            }
        }
        if let Some(bodies) = trait_defaults.get(&name) {
            for body in bodies {
                for stmt in *body {
                    collect_ast_refs(stmt, &mut |nm| enqueue(nm, &mut reachable, &mut queue));
                }
            }
        }
    }

    reachable
}

fn collect_select_case_refs(case: &crate::parser::ast::SelectCase, visit: &mut impl FnMut(&str)) {
    use crate::parser::ast::SelectCaseKind;
    match &case.kind {
        SelectCaseKind::ChannelRecv { channel, .. } => collect_ast_refs(channel, visit),
        SelectCaseKind::ChannelSend { channel, value } => {
            collect_ast_refs(channel, visit);
            collect_ast_refs(value, visit);
        }
        SelectCaseKind::Timeout { ms } => collect_ast_refs(ms, visit),
        SelectCaseKind::Default => {}
    }
    for s in &case.body {
        collect_ast_refs(s, visit);
    }
}

fn collect_ast_refs(node: &AstNode, visit: &mut impl FnMut(&str)) {
    match node {
        AstNode::Program(p) => {
            for s in &p.statements {
                collect_ast_refs(s, visit);
            }
        }
        AstNode::IdentExpr(id) => visit(&id.name),
        AstNode::CallExpr(c) => {
            visit(&c.callee);
            if c.module_qualifier.is_none() && c.callee.contains('的') {
                let de_len = '的'.len_utf8();
                for (pos, ch) in c.callee.char_indices() {
                    if ch == '的' && pos > 0 {
                        let suffix = &c.callee[pos + de_len..];
                        if !suffix.is_empty() {
                            visit(suffix);
                        }
                    }
                }
            }
            for a in &c.arguments {
                collect_ast_refs(a, visit);
            }
        }
        AstNode::MethodCallExpr(mc) => {
            visit(mc.method_name.trim_start_matches(':'));
            collect_ast_refs(&mc.object, visit);
            for a in &mc.arguments {
                collect_ast_refs(a, visit);
            }
        }
        AstNode::IndirectCallExpr(ic) => {
            collect_ast_refs(&ic.callee, visit);
            for a in &ic.arguments {
                collect_ast_refs(a, visit);
            }
        }
        AstNode::FieldAccessExpr(fa) => {
            visit(&fa.field);
            collect_ast_refs(&fa.object, visit);
        }
        AstNode::FnDecl(f) => {
            for p in &f.parameters {
                if let Some(dv) = &p.default_value {
                    collect_ast_refs(dv, visit);
                }
            }
            for s in &f.body {
                collect_ast_refs(s, visit);
            }
        }
        AstNode::MethodDecl(m) => {
            for p in &m.parameters {
                if let Some(dv) = &p.default_value {
                    collect_ast_refs(dv, visit);
                }
            }
            for s in &m.body {
                collect_ast_refs(s, visit);
            }
        }
        AstNode::ImplBlock(ib) => {
            for m in &ib.methods {
                for p in &m.parameters {
                    if let Some(dv) = &p.default_value {
                        collect_ast_refs(dv, visit);
                    }
                }
                for s in &m.body {
                    collect_ast_refs(s, visit);
                }
            }
        }
        AstNode::StructDecl(sd) => {
            for field in &sd.fields {
                if let Some(d) = &field.default {
                    collect_ast_refs(d, visit);
                }
            }
            for m in &sd.methods {
                for p in &m.parameters {
                    if let Some(dv) = &p.default_value {
                        collect_ast_refs(dv, visit);
                    }
                }
                for s in &m.body {
                    collect_ast_refs(s, visit);
                }
            }
        }
        AstNode::TraitDecl(td) => {
            for m in &td.methods {
                for p in &m.parameters {
                    if let Some(dv) = &p.default_value {
                        collect_ast_refs(dv, visit);
                    }
                }
                if let Some(body) = &m.default_body {
                    for s in body {
                        collect_ast_refs(s, visit);
                    }
                }
            }
        }
        AstNode::ExportFn(ef) => collect_ast_refs(&ef.decl, visit),
        AstNode::VarDecl(v) => {
            if let Some(init) = &v.initializer {
                collect_ast_refs(init, visit);
            }
        }
        AstNode::TupleDestructureDecl(td) => collect_ast_refs(&td.initializer, visit),
        AstNode::AssignExpr(a) => {
            collect_ast_refs(&a.target, visit);
            collect_ast_refs(&a.value, visit);
        }
        AstNode::BinaryExpr(b) => {
            collect_ast_refs(&b.left, visit);
            collect_ast_refs(&b.right, visit);
        }
        AstNode::UnaryExpr(u) => collect_ast_refs(&u.operand, visit),
        AstNode::StringConcatExpr(sc) => {
            collect_ast_refs(&sc.left, visit);
            collect_ast_refs(&sc.right, visit);
        }
        AstNode::CastExpr(c) => collect_ast_refs(&c.expression, visit),
        AstNode::AddrOfExpr(a) => collect_ast_refs(&a.expression, visit),
        AstNode::DerefExpr(d) => collect_ast_refs(&d.expression, visit),
        AstNode::ExprStmt(e) => collect_ast_refs(&e.expression, visit),
        AstNode::ReturnStmt(r) => {
            if let Some(v) = &r.value {
                collect_ast_refs(v, visit);
            }
        }
        AstNode::ThrowStmt(t) => collect_ast_refs(&t.expression, visit),
        AstNode::BlockStmt(b) => {
            for s in &b.statements {
                collect_ast_refs(s, visit);
            }
        }
        AstNode::IfStmt(i) => {
            collect_ast_refs(&i.condition, visit);
            for s in &i.then_branch {
                collect_ast_refs(s, visit);
            }
            if let Some(eb) = &i.else_branch {
                collect_ast_refs(eb, visit);
            }
        }
        AstNode::LoopStmt(l) => {
            for s in &l.body {
                collect_ast_refs(s, visit);
            }
        }
        AstNode::WhileStmt(w) => {
            collect_ast_refs(&w.condition, visit);
            for s in &w.body {
                collect_ast_refs(s, visit);
            }
        }
        AstNode::ForStmt(f) => {
            collect_ast_refs(&f.range, visit);
            for s in &f.body {
                collect_ast_refs(s, visit);
            }
        }
        AstNode::TryStmt(t) => {
            for s in &t.try_body {
                collect_ast_refs(s, visit);
            }
            for c in &t.catch_clauses {
                for s in &c.body {
                    collect_ast_refs(s, visit);
                }
            }
            if let Some(fb) = &t.finally_body {
                for s in fb {
                    collect_ast_refs(s, visit);
                }
            }
        }
        AstNode::DeferStmt(d) => {
            for s in &d.body {
                collect_ast_refs(s, visit);
            }
        }
        AstNode::MatchExpr(m) => {
            collect_ast_refs(&m.value, visit);
            for arm in &m.arms {
                if let Some(g) = &arm.guard {
                    collect_ast_refs(g, visit);
                }
                for s in &arm.body {
                    collect_ast_refs(s, visit);
                }
            }
        }
        AstNode::ClosureExpr(c) => {
            for s in &c.body {
                collect_ast_refs(s, visit);
            }
        }
        AstNode::AsyncBlockExpr(ab) => {
            for s in &ab.body {
                collect_ast_refs(s, visit);
            }
        }
        AstNode::SelectExpr(sel) => {
            for c in &sel.cases {
                collect_select_case_refs(c, visit);
            }
            if let Some(c) = &sel.default_case {
                collect_select_case_refs(c, visit);
            }
            if let Some(c) = &sel.timeout_case {
                collect_select_case_refs(c, visit);
            }
        }
        AstNode::FormatStringExpr(fs) => {
            for p in &fs.parts {
                if let crate::parser::ast::FormatStringPart::Expr { expr, .. } = p {
                    collect_ast_refs(expr, visit);
                }
            }
        }
        AstNode::ArrayLiteralExpr(a) => {
            for e in &a.elements {
                collect_ast_refs(e, visit);
            }
        }
        AstNode::ArrayNewExpr(a) => collect_ast_refs(&a.length, visit),
        AstNode::TupleLiteralExpr(t) => {
            for e in &t.elements {
                collect_ast_refs(e, visit);
            }
        }
        AstNode::RangeExpr(r) => {
            collect_ast_refs(&r.start, visit);
            collect_ast_refs(&r.end, visit);
        }
        AstNode::StructInitExpr(s) => {
            if let Some(base) = &s.spread_base {
                collect_ast_refs(base, visit);
            }
            for f in &s.fields {
                collect_ast_refs(&f.value, visit);
            }
        }
        AstNode::DictNewExpr(d) => {
            for (k, v) in &d.entries {
                collect_ast_refs(k, visit);
                collect_ast_refs(v, visit);
            }
        }
        AstNode::IndexExpr(ix) => {
            collect_ast_refs(&ix.array, visit);
            collect_ast_refs(&ix.index, visit);
        }
        AstNode::SliceExpr(sl) => {
            collect_ast_refs(&sl.array, visit);
            if let Some(s) = &sl.start {
                collect_ast_refs(s, visit);
            }
            if let Some(e) = &sl.end {
                collect_ast_refs(e, visit);
            }
        }
        AstNode::AwaitExpr(a) => collect_ast_refs(&a.expression, visit),
        AstNode::SpawnExpr(s) => collect_ast_refs(&s.expression, visit),
        AstNode::ChannelNewExpr(c) => {
            if let Some(cap) = &c.capacity {
                collect_ast_refs(cap, visit);
            }
        }
        AstNode::ChannelSendExpr(s) => {
            collect_ast_refs(&s.channel, visit);
            collect_ast_refs(&s.value, visit);
        }
        AstNode::ChannelRecvExpr(r) => collect_ast_refs(&r.channel, visit),
        AstNode::TryPropagateExpr(t) => collect_ast_refs(&t.expression, visit),
        AstNode::NullCoalesceExpr(n) => {
            collect_ast_refs(&n.left, visit);
            collect_ast_refs(&n.right, visit);
        }
        AstNode::EnumDecl(_)
        | AstNode::TypeAliasDecl(_)
        | AstNode::UnionDecl(_)
        | AstNode::ExternDecl(_)
        | AstNode::BreakStmt(_)
        | AstNode::ContinueStmt(_)
        | AstNode::LiteralExpr(_) => {}
    }
}
