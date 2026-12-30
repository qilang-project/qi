//! DWARF 调试信息生成（行号表 + 函数条目 + 局部变量 + 复合类型）。
//!
//! 本模块管框架：编译单元、文件/行号换算、每函数的 DISubprogram、每语句位置、
//! 局部变量条目、以及进出合成函数时的位置管理。
//! 结构体/数组/枚举展开成能在 lldb 里点开字段的形状在 [`复合类型`] 里。
//!
//! 为什么值得做：没有它，lldb 里既不能按 `文件.qi:行号` 下断点，也不能单步，
//! 崩溃栈全是 `_Z_E587B0…` 这样的 mangled 符号 —— 出了问题只能靠打印猜。
//! 有了行号表，qi 程序就能用所有人已经会用的调试器调，这是「敢不敢在大项目里
//! 用」的分界线。
//!
//! ## 设计取舍
//!
//! - **语言码标 DW_LANG_C99**。DWARF 没给 qi 分配语言码，随便编一个会让 lldb
//!   走「未知语言」的降级路径。标 C99 的效果是调试器按 C 的惯例解释我们的
//!   类型和调用约定 —— 而 qi 的 ABI 本来就是 C ABI，这是最贴近事实的谎。
//!
//! - **名字用中文原名，不写 linkage name**。DW_AT_name 是 UTF-8，lldb 显示中文没
//!   问题；有 DW_AT_linkage_name 时 lldb 会改用它，而我们的 `_Z_<HEX>` 它解不开。
//!
//! - **语句级位置，不做表达式级**。断点和单步只需要语句粒度；表达式级位置的
//!   收益是「一行里多个调用能分开」，代价是每个表达式降级点都要插钩子 ——
//!   现有 codegen 的表达式路径有几十个分支，改动面不成比例。
//!
//! - **默认开**。qi 没有 debug/release 之分，调试信息不影响运行期性能（只进
//!   .o 的 __DWARF 段，不进代码），只影响体积。`--无调试信息` 可关。
//!
//! ## 位置换算
//!
//! AST 的 `Span` 是**原始源码的 UTF-8 字节偏移**（parser 预处理是等字节替换，
//! 偏移不漂移）。这里按文件缓存一份「行首偏移表」，二分查行号、行内数字符查
//! 列号 —— 逐条语句调 `偏移转行列` 是 O(源码长度)，几千条语句的文件会明显变慢。
//!
//! ## 别处必须配合的一件事：进/出函数时的位置管理
//!
//! LLVM verifier 有两条硬规则：
//!   1. 带 !dbg 的指令，其 scope 必须属于**所在函数**的 DISubprogram；
//!   2. 有调试信息的函数里，调用另一个有调试信息的函数**必须**带 !dbg。
//!
//! builder 的「当前调试位置」是粘性的，不清就会漏到下一个函数去。所以：
//!   - 有调试信息的函数（用户函数/方法/main）：一进 entry 就设声明行位置，
//!     此后每条语句覆盖；这样形参 retain、剖析计时这些「语句之前」的指令
//!     也有位置（规则 2）。
//!   - **真正**由编译器凭空造出来的函数（闭包 env dtor、trampoline、
//!     qi.release.* 等）没有 DISubprogram，进去前 [`调试_暂离`]、出来后
//!     [`调试_归位`]（规则 1）。注意闭包**体**和协程**体**不在此列 ——
//!     它们是用户写的代码，各自有真的 DISubprogram（见 闭包.rs / 协程.rs），
//!     走的是和普通函数一样的 调试_进入函数 / 调试_离开函数。
//!     嵌套合成（语句中途建 trampoline）必须 **restore** 而不是只清，否则
//!     外层这条语句剩下的调用就没位置了（又违反规则 2）。

mod composite;

use super::types::QiType;
use super::CodegenBackend;
use crate::lexer::tokens::Span;
use crate::parser::ast::AstNode;
use inkwell::debug_info::{
    AsDIScope, DICompileUnit, DIFile, DIFlagsConstants, DILocation, DISubprogram, DIType,
    DWARFEmissionKind, DWARFSourceLanguage, DebugInfoBuilder,
};
use inkwell::values::{FunctionValue, PointerValue};
use std::cell::Cell;
use std::collections::HashMap;

/// DWARF 基础类型编码（DW_ATE_*）。inkwell 只透传 u32，没给常量。
const DW_ATE_BOOLEAN: u32 = 0x02;
const DW_ATE_FLOAT: u32 = 0x04;
const DW_ATE_SIGNED: u32 = 0x05;
const DW_ATE_SIGNED_CHAR: u32 = 0x06;

/// 一个源文件的调试信息缓存：DIFile + 行首偏移表 + 源码（列号按字符数）。
struct FileDebugInfo<'ctx> {
    file: DIFile<'ctx>,
    source: String,
    /// 每行首字节偏移（行号 = 下标 + 1）。二分查找。
    line_start: Vec<usize>,
}

impl<'ctx> FileDebugInfo<'ctx> {
    fn new(file: DIFile<'ctx>, source: String) -> Self {
        let mut line_start = vec![0usize];
        for (i, b) in source.bytes().enumerate() {
            if b == b'\n' {
                line_start.push(i + 1);
            }
        }
        Self {
            file,
            source,
            line_start,
        }
    }

    /// 字节偏移 → (1-based 行, 1-based 列)。列按字符计（中文占 1 列）。
    fn line_col(&self, offset: usize) -> (u32, u32) {
        let offset = offset.min(self.source.len());
        // 最后一个 <= 偏移 的行首
        let line_idx = match self.line_start.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let line_start_off = self.line_start[line_idx];
        // 偏移可能落在多字节字符中间（合成节点的 span 端点），退到字符边界，
        // 不能直接切 &str（会 panic）。
        let mut end_pos = offset;
        while end_pos > line_start_off && !self.source.is_char_boundary(end_pos) {
            end_pos -= 1;
        }
        let col = self.source[line_start_off..end_pos].chars().count() as u32 + 1;
        (line_idx as u32 + 1, col)
    }
}

/// 整个编译单元的调试信息状态。
pub(super) struct DebugContext<'ctx> {
    gen: DebugInfoBuilder<'ctx>,
    unit: DICompileUnit<'ctx>,
    /// 源文件路径 → 文件信息（懒加载；读不到文件的退回编译单元主文件）。
    file_table: HashMap<String, FileDebugInfo<'ctx>>,
    /// 当前函数的 DISubprogram —— 语句位置挂在它下面。None = 当前在合成函数里。
    curr_scope: Option<DISubprogram<'ctx>>,
    /// 我们自己维护的 builder 当前调试位置，避免嵌套 调试_暂离 时调用
    /// LLVMGetCurrentDebugLocation 把空位置包成 `!{}`。
    curr_pos: Cell<Option<DILocation<'ctx>>>,
    /// 当前函数所属文件（位置换算查 文件表 用）。
    current_file: Option<String>,
    /// Scalar types by Qi name.
    scalar_ty: HashMap<String, DIType<'ctx>>,
    opaque_ptr: Option<DIType<'ctx>>,
    /// Composite types by key; holds a placeholder while a type is being built.
    compound_ty: HashMap<String, DIType<'ctx>>,
    /// 当前函数的中文显示名。闭包合成时拿它拼「外层·闭包N」，让 backtrace
    /// 里的闭包帧看得出是谁的闭包。
    curr_fn_display_name: Option<String>,
}

impl<'ctx> DebugContext<'ctx> {
    /// 取（必要时读盘建立）某个源文件的信息。路径读不到时返回 None ——
    /// 调用方退回不发位置，宁可缺行号也不给 lldb 假行号。
    fn get_file(&mut self, path: &str) -> Option<&FileDebugInfo<'ctx>> {
        if !self.file_table.contains_key(path) {
            let source = std::fs::read_to_string(path).ok()?;
            let p = std::path::Path::new(path);
            let nm = p.file_name()?.to_string_lossy().to_string();
            let dir = p
                .parent()
                .map(|d| d.to_string_lossy().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ".".to_string());
            let f = self.gen.create_file(&nm, &dir);
            self.file_table
                .insert(path.to_string(), FileDebugInfo::new(f, source));
        }
        self.file_table.get(path)
    }
}

impl<'ctx> CodegenBackend<'ctx> {
    /// 建立编译单元。`主文件` 是 entry 的源码路径（没有就退化成占位名）。
    ///
    /// 必须同时打 "Debug Info Version" 模块标志，否则 LLVM 在写目标文件时
    /// 会把整份调试元数据当成过期格式直接丢掉 —— 表现是「一切正常但产物里
    /// 什么都没有」，最难查的那种。
    pub(super) fn dbg_init_unit(&mut self, main_file: Option<&str>) {
        if !self.debug_enabled {
            return;
        }
        let three = self.ctx.i32_type().const_int(3, false);
        self.module.add_basic_value_flag(
            "Debug Info Version",
            inkwell::module::FlagBehavior::Warning,
            three,
        );
        // DWARF 版本：macOS 的 ld64/lldb 与 Linux 的 gdb 都稳吃 4；5 在部分
        // 老 dsymutil 上会退化。行号表这一层 4 和 5 没有差别，取稳的。
        let four = self.ctx.i32_type().const_int(4, false);
        self.module.add_basic_value_flag(
            "Dwarf Version",
            inkwell::module::FlagBehavior::Warning,
            four,
        );

        let (nm, dir) = match main_file.map(std::path::Path::new) {
            Some(p) => (
                p.file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "qi_program.qi".to_string()),
                p.parent()
                    .map(|d| d.to_string_lossy().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| ".".to_string()),
            ),
            None => ("qi_program.qi".to_string(), ".".to_string()),
        };
        let producer = format!("qi 编译器 {}", env!("CARGO_PKG_VERSION"));
        let (gen, unit) = self.module.create_debug_info_builder(
            true,
            DWARFSourceLanguage::C99,
            &nm,
            &dir,
            &producer,
            false, // is_optimized：qi 默认 -O1，但标 true 只会让调试器提示「值可能被优化掉」
            "",
            0,
            "",
            DWARFEmissionKind::Full,
            0,
            false,
            false,
            "",
            "",
        );
        self.debug = Some(DebugContext {
            gen,
            unit,
            file_table: HashMap::new(),
            curr_scope: None,
            curr_pos: Cell::new(None),
            current_file: None,
            scalar_ty: HashMap::new(),
            opaque_ptr: None,
            compound_ty: HashMap::new(),
            curr_fn_display_name: None,
        });
    }

    /// Describes scalars and pointers whose layout is private to the runtime. Each one is a
    /// typedef carrying the Qi name, so LLDB prints `(整数) 年龄` rather than `(long) 年龄`.
    fn dbg_scalar_type(&mut self, t: QiType) -> Option<DIType<'ctx>> {
        if t == QiType::Void {
            return None;
        }
        let name = self.dbg_type_name(t);
        if let Some(t) = self.debug.as_ref()?.scalar_ty.get(&name) {
            return Some(*t);
        }
        let public = DIFlagsConstants::PUBLIC;
        let base = match t {
            QiType::Pointer | QiType::FnValue(_) | QiType::Channel(_) | QiType::Future(_) => {
                self.dbg_opaque_ptr()?
            }
            QiType::String => {
                let gen = &self.debug.as_ref()?.gen;
                // LLDB recognises C strings by the element type being named `char`.
                let c = gen
                    .create_basic_type("char", 8, DW_ATE_SIGNED_CHAR, public)
                    .ok()?;
                let space = inkwell::AddressSpace::default();
                gen.create_pointer_type("", c.as_type(), 64, 64, space)
                    .as_type()
            }
            _ => {
                let (name, bits, encoding) = match t {
                    QiType::Float => ("double", 64, DW_ATE_FLOAT),
                    // i1 in LLVM, but a byte is the smallest thing DWARF can address.
                    QiType::Bool => ("bool", 8, DW_ATE_BOOLEAN),
                    _ => ("long", 64, DW_ATE_SIGNED),
                };
                let gen = &self.debug.as_ref()?.gen;
                gen.create_basic_type(name, bits, encoding, public)
                    .ok()?
                    .as_type()
            }
        };
        let d = self.debug.as_mut()?;
        let (file, scope) = (d.unit.get_file(), d.unit.as_debug_info_scope());
        let named = d
            .gen
            .create_typedef(base, &name, file, 0, scope, 0)
            .as_type();
        d.scalar_ty.insert(name, named);
        Some(named)
    }

    /// 给一个正在生成的函数建 DISubprogram 并挂上去，同时把 builder 的当前
    /// 位置设到声明行。
    ///
    /// `显示名` 是中文原名（进 DW_AT_name）。`参数类型` 只用来填 DW_AT_type 的签名，缺了也不
    /// 影响断点。span 落不到有效行时（合成节点）整条跳过 —— 宁可这个函数没有
    /// 调试条目，也不要给 lldb 一个 0 行。
    pub(super) fn dbg_enter_fn(
        &mut self,
        func: FunctionValue<'ctx>,
        display_name: &str,
        span: Span,
        param_types: &[QiType],
        ret_type: QiType,
    ) {
        if self.debug.is_none() {
            return;
        }
        let file_path = match self.current_file.clone() {
            Some(p) => p,
            None => return,
        };
        let (file, line) = {
            let d = match self.debug.as_mut() {
                Some(d) => d,
                None => return,
            };
            match d.get_file(&file_path) {
                Some(fi) => (fi.file, fi.line_col(span.start).0),
                None => return,
            }
        };
        if line == 0 {
            return;
        }

        let ret_di = self.dbg_type(ret_type);
        let param_di: Vec<DIType<'ctx>> = param_types
            .iter()
            .filter_map(|t| self.dbg_type(*t))
            .collect();

        let d = match self.debug.as_mut() {
            Some(d) => d,
            None => return,
        };
        let subroutine_ty =
            d.gen
                .create_subroutine_type(file, ret_di, &param_di, DIFlagsConstants::PUBLIC);
        let sp = d.gen.create_function(
            d.unit.as_debug_info_scope(),
            display_name,
            // LLDB would show a linkage name instead of the Qi name, and cannot demangle ours.
            // Empty rather than None, for which inkwell repeats the display name.
            Some(""),
            file,
            line,
            subroutine_ty,
            false, // is_local_to_unit：qi 的符号跨文件可见，标 false
            true,  // is_definition
            line,  // scope_line
            DIFlagsConstants::PUBLIC,
            false,
        );
        func.set_subprogram(sp);
        d.curr_scope = Some(sp);
        d.current_file = Some(file_path);
        d.curr_fn_display_name = Some(display_name.to_string());

        // 立刻设一个位置：形参落地 / ARC retain / 剖析计时都排在第一条语句
        // 之前，它们里面有 call —— 没位置会被 verifier 拦下（规则 2）。
        let loc = d
            .gen
            .create_debug_location(self.ctx, line, 1, sp.as_debug_info_scope(), None);
        d.curr_pos.set(Some(loc));
        self.builder.set_current_debug_location(loc);
    }

    /// 当前正在生成的函数的中文显示名。闭包登记时拿它拼「外层·闭包N」。
    /// 关调试信息时恒为 None（闭包显示名退回合成符号，不影响生成的代码）。
    pub(super) fn dbg_current_fn_name(&self) -> Option<String> {
        self.debug.as_ref()?.curr_fn_display_name.clone()
    }

    /// 离开一个有调试信息的函数：清作用域 + 清 builder 位置。
    /// 不清的话，下一个**没有** DISubprogram 的合成函数会继承这个位置，
    /// verifier 报「!dbg attachment points at wrong subprogram」。
    pub(super) fn dbg_leave_fn(&mut self) {
        if let Some(d) = self.debug.as_mut() {
            d.curr_scope = None;
            d.curr_pos.set(None);
            d.current_file = None;
            d.curr_fn_display_name = None;
            self.builder.unset_current_debug_location();
        }
    }

    /// 语句级位置。`生成语句` 一进来就调，一条语句内生成的所有指令共用它。
    pub(super) fn dbg_stmt(&mut self, node: &AstNode) {
        let span = match stmt_span(node) {
            Some(s) => s,
            None => return,
        };
        self.dbg_location(span);
    }

    /// 按 span 设当前调试位置。span 落不到有效行就保持原位置不动 ——
    /// 发 0 行会让 lldb 的单步在「未知行」上打转。
    pub(super) fn dbg_location(&mut self, span: Span) {
        let ctx = self.ctx;
        let d = match self.debug.as_mut() {
            Some(d) => d,
            None => return,
        };
        let (scope, file_path) = match (d.curr_scope, d.current_file.clone()) {
            (Some(s), Some(f)) => (s, f),
            _ => return,
        };
        let (line, col) = match d.get_file(&file_path) {
            Some(fi) => fi.line_col(span.start),
            None => return,
        };
        if line == 0 {
            return;
        }
        let loc = d
            .gen
            .create_debug_location(ctx, line, col, scope.as_debug_info_scope(), None);
        d.curr_pos.set(Some(loc));
        self.builder.set_current_debug_location(loc);
    }

    /// 登记一个局部变量 / 形参，让 lldb 的 `frame variable` 认得出名字。
    ///
    /// `形参序号` 为 Some(n)（1-based）时建 DW_TAG_formal_parameter，
    /// None 时建 DW_TAG_variable。`槽` 必须是变量的 alloca。
    pub(super) fn dbg_local_var(
        &mut self,
        nm: &str,
        t: QiType,
        slot: PointerValue<'ctx>,
        span: Span,
        param_seq: Option<u32>,
    ) {
        if self.debug.is_none() {
            return;
        }
        let dt = match self.dbg_type(t) {
            Some(t) => t,
            None => return,
        };
        let ctx = self.ctx;
        let block = match self.builder.get_insert_block() {
            Some(b) => b,
            None => return,
        };
        let d = match self.debug.as_mut() {
            Some(d) => d,
            None => return,
        };
        let (scope, file_path) = match (d.curr_scope, d.current_file.clone()) {
            (Some(s), Some(f)) => (s, f),
            _ => return,
        };
        let (file, line) = match d.get_file(&file_path) {
            Some(fi) => (fi.file, fi.line_col(span.start).0),
            None => return,
        };
        if line == 0 {
            return;
        }
        let var = match param_seq {
            Some(n) => d.gen.create_parameter_variable(
                scope.as_debug_info_scope(),
                nm,
                n,
                file,
                line,
                dt,
                true,
                DIFlagsConstants::ZERO,
            ),
            None => d.gen.create_auto_variable(
                scope.as_debug_info_scope(),
                nm,
                file,
                line,
                dt,
                true,
                DIFlagsConstants::ZERO,
                0,
            ),
        };
        let loc = d
            .gen
            .create_debug_location(ctx, line, 1, scope.as_debug_info_scope(), None);
        // 挂在当前块末尾：调用点刚 alloca+store 完，dbg.declare 紧随其后。
        // LLVM 19+ 中 LLVMDIBuilderInsertDeclareAtEnd 返回的是 DbgRecord 而非 Instruction，
        // inkwell 0.11 的 insert_declare_at_end 会把它强转成 InstructionValue 并触发 debug_assert。
        // 这里直接调用 llvm-sys 并丢弃返回值（我们不需要它），同时避开 debug 构建 panic。
        let expr = d.gen.create_expression(vec![]);
        unsafe {
            inkwell::llvm_sys::debuginfo::LLVMDIBuilderInsertDeclareRecordAtEnd(
                d.gen.as_mut_ptr(),
                inkwell::values::AsValueRef::as_value_ref(&slot),
                var.as_mut_ptr(),
                expr.as_mut_ptr(),
                loc.as_mut_ptr(),
                block.as_mut_ptr(),
            );
        }
    }

    /// 进合成函数（闭包 dtor / trampoline / qi.release.*）前调：摘下当前位置并返回。
    /// 与 [`调试_归位`] 成对使用 —— 见模块头「位置管理」。
    pub(super) fn dbg_suspend_loc(&self) -> Option<DILocation<'ctx>> {
        let d = self.debug.as_ref()?;
        if d.curr_scope.is_none() {
            d.curr_pos.set(None);
            self.builder.unset_current_debug_location();
            return None;
        }
        let old = d.curr_pos.replace(None);
        self.builder.unset_current_debug_location();
        old
    }

    /// 与 [`调试_暂离`] 配对：把位置放回去（None 表示原本就没有）。
    pub(super) fn dbg_restore_loc(&self, old: Option<DILocation<'ctx>>) {
        let Some(d) = self.debug.as_ref() else {
            return;
        };
        d.curr_pos.set(old);
        match old {
            Some(l) => self.builder.set_current_debug_location(l),
            None => self.builder.unset_current_debug_location(),
        }
    }

    /// 收尾：把延迟构造的元数据落实。必须在 module.verify() 和写目标文件之前，
    /// 否则 verifier 看到的是半成品（inkwell 的 Drop 也会调，但那时已经太晚）。
    pub(super) fn dbg_finalize(&self) {
        if let Some(d) = self.debug.as_ref() {
            d.gen.finalize();
        }
    }
}

/// Removes the linkage names that CoroSplit gives to the parts of a coroutine, which LLDB
/// would show instead of the Qi name. Call after the optimisation passes.
pub(super) fn clear_linkage_names(module: &inkwell::module::Module) {
    use inkwell::llvm_sys::{core, debuginfo::LLVMGetSubprogram};
    use inkwell::values::AsValueRef;
    /// Position of `linkageName` among the operands of a DISubprogram.
    const LINKAGE_NAME: u32 = 3;
    let context = module.get_context().raw();
    for func in module.get_functions() {
        // SAFETY: a function's subprogram is a live DISubprogram node of this context, and its
        // linkage name may be null.
        unsafe {
            let subprogram = LLVMGetSubprogram(func.as_value_ref());
            if !subprogram.is_null() {
                let node = core::LLVMMetadataAsValue(context, subprogram);
                core::LLVMReplaceMDNodeOperandWith(node, LINKAGE_NAME, std::ptr::null_mut());
            }
        }
    }
}

/// 语句节点的 span。只覆盖会出现在函数体里的那些 —— 表达式落到 `表达式语句`
/// 这一层就够（表达式级位置见模块头的取舍说明）。
///
/// 拿不到 span 的返回 None：调用方保持上一条语句的位置，不发假行号。
pub(super) fn stmt_span(node: &AstNode) -> Option<Span> {
    use AstNode::*;
    let s = match node {
        VarDecl(x) => x.span,
        IfStmt(x) => x.span,
        LoopStmt(x) => x.span,
        WhileStmt(x) => x.span,
        ForStmt(x) => x.span,
        ReturnStmt(x) => x.span,
        BreakStmt(x) => x.span,
        ContinueStmt(x) => x.span,
        ExprStmt(x) => x.span,
        BlockStmt(x) => x.span,
        TryStmt(x) => x.span,
        ThrowStmt(x) => x.span,
        FnDecl(x) => x.span,
        StructDecl(x) => x.span,
        MethodDecl(x) => x.span,
        EnumDecl(x) => x.span,
        _ => return None,
    };
    // span(0,0) 是个别合成节点的默认值 —— 换算出来是第 1 行第 1 列，
    // 而那里通常是 `包 xxx;`，单步会莫名其妙跳回文件头。跳过。
    if s.start == 0 && s.end == 0 {
        None
    } else {
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::FileDebugInfo;
    use inkwell::context::Context;

    /// 行首表 + 二分：跟 位置.rs 的线性换算必须给出同样的行号，
    /// 否则调试器的行号和编译错误的行号会对不上。
    #[test]
    fn line_col_matches_location_module() {
        let ctx = Context::create();
        let m = ctx.create_module("t");
        let (di, _cu) = m.create_debug_info_builder(
            true,
            inkwell::debug_info::DWARFSourceLanguage::C99,
            "t.qi",
            ".",
            "test",
            false,
            "",
            0,
            "",
            inkwell::debug_info::DWARFEmissionKind::Full,
            0,
            false,
            false,
            "",
            "",
        );
        let f = di.create_file("t.qi", ".");
        let src = "包 主程序;\n\n函数 入口() {\n    变量 甲: 整数 = 1;\n    打印(甲);\n}\n";
        let fi = FileDebugInfo::new(f, src.to_string());
        for offset in 0..src.len() {
            let (line1, col1) = fi.line_col(offset);
            let (line2, col2) = crate::parser::span::offset_to_line_col(src, offset);
            assert_eq!(
                (line1, col1),
                (line2 as u32, col2 as u32),
                "偏移 {} 换算不一致",
                offset
            );
        }
    }

    #[test]
    fn offset_past_end_no_panic() {
        let ctx = Context::create();
        let m = ctx.create_module("t");
        let (di, _cu) = m.create_debug_info_builder(
            true,
            inkwell::debug_info::DWARFSourceLanguage::C99,
            "t.qi",
            ".",
            "test",
            false,
            "",
            0,
            "",
            inkwell::debug_info::DWARFEmissionKind::Full,
            0,
            false,
            false,
            "",
            "",
        );
        let f = di.create_file("t.qi", ".");
        let fi = FileDebugInfo::new(f, "变量 甲 = 1;\n".to_string());
        let _ = fi.line_col(9999);
        // 偏移落在多字节字符中间也不能切坏 UTF-8
        let _ = fi.line_col(1);
        let _ = fi.line_col(2);
    }
}
