//! `qi doctor` 静态段地基 —— 复用 codegen 的类型登记前几趟 + 环检测收集版，
//! 产出一份「内存拓扑 + 工程概况」的静态诊断，**不**做代码生成、不写任何产物。
//!
//! 只跑到「类型全部登记 + 建 LLVM 结构体类型」为止（这是环检测所需的最小前提），
//! 然后调 `环检测::收集循环引用环` 拿引用环列表。工程概况（结构体/枚举/函数/外部/
//! 导出计数）直接扫 AST，避免再跑函数登记趟（更少的失败面）。

use super::CodegenBackend;
use crate::parser::ast::{AstNode, Program};
use inkwell::context::Context;

/// 静态诊断结果：给 doctor 报告的「静态拓扑」段用。
pub struct StaticDiag {
    /// 检测到的引用环链（如 `"账户 → 交易 → 账户"`）。空 = 无环。
    pub cycles: Vec<String>,
    /// 检测到的闭包自引用强环（如 `"按钮.回调 ↺ 闭包捕获 按钮"`）。空 = 无。
    pub closure_cycles: Vec<String>,
    /// 结构体类型数（含单态化实例）。
    pub struct_count: usize,
    /// 枚举类型数（含选项/结果/单态化实例）。
    pub enum_count: usize,
    /// 顶层函数声明数（不含方法 / 导出）。
    pub fn_count: usize,
    /// 外部 C 函数声明数（`外部 "库" { ... }` 内的签名总数）。
    pub extern_fn_count: usize,
    /// 反向 FFI 导出函数数（`导出 函数 ...`）。
    pub export_fn_count: usize,
}

/// 对合并后的程序集跑静态分析。`programs[0]` 是 entry，其余为被导入的用户模块
/// （与真实编译同一口径 —— 跨模块引用环也能报）。
pub fn static_analyze(programs: &[Program]) -> Result<StaticDiag, String> {
    if programs.is_empty() {
        return Err("没有可分析的模块".to_string());
    }

    // 只跑类型登记的前几趟（够环检测用），不生成函数体。
    let ctx = Context::create();
    let mut backend_val = CodegenBackend::new(&ctx, false); // 静态分析不产物，不用调试信息
    backend_val.declare_runtime_fns();

    for p in programs {
        backend_val.collect_import_aliases(p)?;
        backend_val.collect_symbol_imports(p);
    }
    for p in programs {
        backend_val.set_current_pkg(p.package_name.clone());
        backend_val.register_type_aliases(p)?;
    }
    backend_val.symbol.validate_type_aliases()?;
    for p in programs {
        backend_val.set_current_pkg(p.package_name.clone());
        backend_val.register_struct_names(p)?;
    }
    for p in programs {
        backend_val.set_current_pkg(p.package_name.clone());
        backend_val.register_enum_names(p)?;
    }
    for p in programs {
        backend_val.set_current_pkg(p.package_name.clone());
        backend_val.resolve_struct_fields(p)?;
    }
    for p in programs {
        backend_val.set_current_pkg(p.package_name.clone());
        backend_val.resolve_enum_variants(p)?;
    }
    backend_val.build_struct_llvm_types()?;

    let cycles = super::ownership::cycle::collect_ref_cycles(&backend_val.symbol);
    // 闭包自引用环（赋值点分析，纯 AST，不依赖类型登记）。
    let closure_cycles = super::closure::cycle::collect_closure_strong_cycles(programs);

    let struct_count = backend_val.symbol.struct_def.len();
    let enum_count = backend_val.symbol.enum_def.len();

    // 函数 / 外部 / 导出计数直接扫 AST（顶层语句），无需再跑函数登记趟。
    let mut fn_count = 0usize;
    let mut extern_fn_count = 0usize;
    let mut export_fn_count = 0usize;
    for p in programs {
        for stmt in &p.statements {
            match stmt {
                AstNode::FnDecl(_) => fn_count += 1,
                AstNode::ExternDecl(blk) => extern_fn_count += blk.functions.len(),
                AstNode::ExportFn(_) => export_fn_count += 1,
                _ => {}
            }
        }
    }

    Ok(StaticDiag {
        cycles,
        closure_cycles,
        struct_count,
        enum_count,
        fn_count,
        extern_fn_count,
        export_fn_count,
    })
}
