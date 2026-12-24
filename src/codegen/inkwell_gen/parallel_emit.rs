//! 并行机器码生成：优化后的模块按函数切成几份，各自在独立的 LLVMContext 里
//! 做指令选择 + 寄存器分配 + 发射，得到几个目标文件一起链接。
//!
//! ## 为什么
//!
//! 机器码生成（SelectionDAG + 贪心寄存器分配 + …）是整条编译里最大的一块，
//! 而且天然按函数独立 —— 串行跑白白闲着其它核。
//!
//! ## 怎么切（产物仍然确定）
//!
//! 1. 本地符号（internal / private）改成 external + hidden：分到不同分片的函数
//!    还要互相调用、共享全局。hidden 保证不出这个可执行文件 —— 最终链接时
//!    链接器把 hidden 符号转成本地符号，可执行文件的符号表跟串行时一样
//!    （实测 nm 各类符号计数完全相同）。只读、地址无关的局部常量（字符串字面量）
//!    不改，各分片各留一份用到的。
//!    无名全局（`@0`）起个固定的名字，否则各分片会各自编号撞名。
//! 2. 按指令数做贪心装箱（大的先放、放进最轻的分片，平局取编号小的）——
//!    分片数是**固定常数**、不随机器核数变，同一份输入切出来永远一样。
//! 3. 模块写成 bitcode，每个分片在自己的线程、自己的 Context 里读回来，
//!    不归自己的函数只留声明（删函数体 + 清元数据），全局变量只有 0 号分片保留定义，
//!    `llvm.global_ctors` 这类 appending 全局只留在 0 号分片。
//! 4. 0 号分片写到原来那个 `.o`，其余写到源码树**之外**的
//!    `<缓存根>/parts/<.o 绝对路径的摘要>/<名>.qi-part<k>.o`（见 `parts_dir`），一起交给链接器。
//!
//! 为什么不 `ld -r` 合成一个：macOS 的 `ld -r` 不合并 DWARF，只在产物里留一张
//! 指回输入 .o 的 debug map —— 分片文件一删，调试信息就没了（实测）。所以分片
//! 目标文件跟原来那个 .o 一样留在源文件旁边，可执行文件的 debug map 指向它们，
//! lldb 照常按源码断点。分片放在稳定位置（不是临时目录），跨次编译一直在；
//! 往用户项目目录里放是不行的，那是在别人的源码树里乱丢文件。
//!
//! 什么时候不切（直接走原来的串行路径）：模块小（切了反而多花解析 bitcode 的钱）、
//! 不是宿主原生目标、宿主不是 macOS/Linux、模块里有别名/ifunc/comdat 或
//! 我们不认识的链接类型。
//!
//! `QI_CODEGEN_PARTITIONS=N` 强制切成 N 份（测试用），`=1` 关掉。
//!
//! ## 2026.10.08-1 的段错误
//!
//! 那一版自动切分后，macOS arm64 的 Release 编 qipkg 段错误（本机冷编约 15%），
//! 崩在 `DwarfDebug::endModule → DwarfCompileUnit::finishEntityDefinition`
//! （实体没有 DIE）。10.09-1 先把自动切分关了。根因在我们裁函数体的方式，
//! 不在多线程：见 `replace_with_declaration` 的注释。修好之后自动切分恢复。

use inkwell::context::Context;
use inkwell::memory_buffer::MemoryBuffer;
use inkwell::module::{Linkage, Module};
use inkwell::targets::{FileType, Target, TargetMachine, TargetTriple};
use inkwell::values::{AsValueRef, FunctionValue, GlobalValue};
use inkwell::GlobalVisibility;
use std::ffi::c_void;
use std::path::{Path, PathBuf};

/// 自动模式下的分片数。固定常数（不看核数），保证同一输入的产物处处相同。
const AUTO_PARTITIONS: usize = 8;
/// 强制分片数的上限（也是清理旧分片文件时扫的范围）。
const MAX_PARTITIONS: usize = 64;
/// 自动模式下，优化后指令数低于这个就不切（小程序切了只会更慢）。
const AUTO_MIN_INSTRUCTIONS: usize = 6000;

// inkwell 没包的几个 C API。它们和 inkwell 用到的函数在同一个目标文件
// （LLVM Core.cpp）里，静态链接时一并进来。
extern "C" {
    fn LLVMSetInitializer(global: *mut c_void, value: *mut c_void);
    fn LLVMGlobalClearMetadata(global: *mut c_void);
    fn LLVMDeleteGlobal(global: *mut c_void);
    fn LLVMSetValueName2(value: *mut c_void, name: *const std::ffi::c_char, len: usize);
    fn LLVMGetFirstGlobalAlias(module: *mut c_void) -> *mut c_void;
    fn LLVMGetFirstGlobalIFunc(module: *mut c_void) -> *mut c_void;
}

fn raw(v: impl AsValueRef) -> *mut c_void {
    v.as_value_ref() as *mut c_void
}

/// 这次要切几份；None = 走串行。
fn partition_count(module: &Module<'_>) -> Option<usize> {
    let forced = std::env::var("QI_CODEGEN_PARTITIONS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok());
    match forced {
        Some(n) if n <= 1 => None,
        Some(n) => Some(n.min(MAX_PARTITIONS)),
        None => {
            let total: usize = functions(module)
                .iter()
                .map(|f| instruction_count(*f))
                .sum();
            (total >= AUTO_MIN_INSTRUCTIONS).then_some(AUTO_PARTITIONS)
        }
    }
}

fn functions<'ctx>(module: &Module<'ctx>) -> Vec<FunctionValue<'ctx>> {
    let mut out = Vec::new();
    let mut f = module.get_first_function();
    while let Some(func) = f {
        f = func.get_next_function();
        if func.count_basic_blocks() > 0 {
            out.push(func);
        }
    }
    out
}

fn globals<'ctx>(module: &Module<'ctx>) -> Vec<GlobalValue<'ctx>> {
    let mut out = Vec::new();
    let mut g = module.get_first_global();
    while let Some(gv) = g {
        g = gv.get_next_global();
        out.push(gv);
    }
    out
}

fn instruction_count(func: FunctionValue<'_>) -> usize {
    func.get_basic_blocks()
        .iter()
        .map(|bb| {
            let mut n = 0;
            let mut i = bb.get_first_instruction();
            while let Some(inst) = i {
                n += 1;
                i = inst.get_next_instruction();
            }
            n
        })
        .sum()
}

fn is_local(l: Linkage) -> bool {
    matches!(l, Linkage::Internal | Linkage::Private)
}

/// 局部、只读、地址无关的常量（字符串字面量那一大类）：每个分片各留一份，
/// 不必跨分片共享，也就不必改成外部符号。
fn is_duplicable_constant(g: GlobalValue<'_>) -> bool {
    is_local(g.get_linkage())
        && g.is_constant()
        && g.get_unnamed_address() != inkwell::values::UnnamedAddress::None
        && !g.is_declaration()
}

/// 模块里有没有我们不会切的东西。有就整体走串行。
fn unsupported(module: &Module<'_>) -> Option<String> {
    let m = module.as_mut_ptr() as *mut c_void;
    unsafe {
        if !LLVMGetFirstGlobalAlias(m).is_null() {
            return Some("有全局别名".into());
        }
        if !LLVMGetFirstGlobalIFunc(m).is_null() {
            return Some("有 ifunc".into());
        }
    }
    for f in functions(module) {
        let g = f.as_global_value();
        if g.get_comdat().is_some() {
            return Some("有 comdat".into());
        }
        if !matches!(
            f.get_linkage(),
            Linkage::External | Linkage::Internal | Linkage::Private
        ) {
            return Some(format!("函数链接类型 {:?}", f.get_linkage()));
        }
    }
    for g in globals(module) {
        if g.get_comdat().is_some() {
            return Some("有 comdat".into());
        }
        let l = g.get_linkage();
        let name = g.get_name().to_bytes();
        let ok = matches!(l, Linkage::External | Linkage::Internal | Linkage::Private)
            || (l == Linkage::Appending && name.starts_with(b"llvm."));
        if !ok {
            return Some(format!("全局链接类型 {:?}", l));
        }
    }
    None
}

/// 贪心装箱：大的先放、放进当前最轻的分片（平局取编号小的）。
/// 返回 函数名 → 分片号。
fn assign(module: &Module<'_>, parts: usize) -> std::collections::HashMap<Vec<u8>, usize> {
    let mut items: Vec<(usize, usize, Vec<u8>)> = functions(module)
        .into_iter()
        .enumerate()
        .map(|(i, f)| (instruction_count(f), i, f.get_name().to_bytes().to_vec()))
        .collect();
    items.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut load = vec![0usize; parts];
    let mut owner = std::collections::HashMap::new();
    for (size, _, name) in items {
        let (k, _) = load
            .iter()
            .enumerate()
            .min_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(&b.0)))
            .unwrap();
        load[k] += size.max(1);
        owner.insert(name, k);
    }
    owner
}

/// 本地符号改 external + hidden，无名全局起名。在切片前对主模块做一次。
fn externalize(module: &Module<'_>) {
    for (i, f) in functions(module).into_iter().enumerate() {
        let g = f.as_global_value();
        if g.get_name().to_bytes().is_empty() {
            g.set_name(&format!("__qi_anon_fn.{}", i));
        }
        if is_local(f.get_linkage()) {
            f.set_linkage(Linkage::External);
            g.set_visibility(GlobalVisibility::Hidden);
        }
    }
    for (i, g) in globals(module).into_iter().enumerate() {
        if is_duplicable_constant(g) {
            continue;
        }
        if g.get_name().to_bytes().is_empty() {
            g.set_name(&format!("__qi_anon_gv.{}", i));
        }
        if is_local(g.get_linkage()) {
            g.set_linkage(Linkage::External);
            g.set_visibility(GlobalVisibility::Hidden);
        }
    }
}

/// 把不归本分片的函数换成同名声明。
///
/// ## 为什么不能「逐条删指令再删块」（2026.10.08-1 的段错误就是它）
///
/// LLVM 21 起调试信息是挂在指令上的 DbgRecord。`Instruction::eraseFromParent`
/// 会**保住**这些记录：挪到下一条指令上；删的是块里最后一条时，挪进这个块的
/// 「尾随记录」—— 而尾随记录存在 `LLVMContextImpl` 里一张以 `BasicBlock*` 为键的
/// 表上。随后删块，`~BasicBlock` 并不清这张表（它只清还挂在指令上的记录），
/// 于是表里留下一个指向已释放块的键。后面的 pass（CodeGenPrepare 拆块之类）
/// 新建的块如果恰好分到同一个地址，就「继承」了别的函数的调试记录：
/// 被裁掉函数里的局部变量出现在保留函数里，作用域没有 DIE，
/// `DwarfCompileUnit::finishEntityDefinition` 解空指针（0xd0）。
///
/// 地址复用看 malloc 的脸色，所以是按进程随机的：同一份 bitcode 落盘再 `llc`
/// 永远不崩（重新读入的模块是干净的），多线程只是让地址更乱、更容易撞上。
/// 链到 LLVM 22 的 qi 撞得更勤（单线程串行跑 8 片也约 40% 进程崩），可以拿来放大复现。
///
/// 换成整函数删除：`Function::eraseFromParent` 先 dropAllReferences 再删块，
/// 指令随块一起析构，记录直接销毁，不会进尾随表。
fn replace_with_declaration<'ctx>(module: &Module<'ctx>, f: FunctionValue<'ctx>) {
    use inkwell::attributes::AttributeLoc;
    let name = f.get_name().to_bytes().to_vec();
    let decl = module.add_function("__qi_part_decl", f.get_type(), Some(Linkage::External));
    decl.set_call_conventions(f.get_call_conventions());
    let mut locs = vec![AttributeLoc::Function, AttributeLoc::Return];
    locs.extend((0..f.count_params()).map(AttributeLoc::Param));
    for loc in locs {
        for a in f.attributes(loc) {
            decl.add_attribute(loc, a);
        }
    }
    let (g, dg) = (f.as_global_value(), decl.as_global_value());
    dg.set_visibility(g.get_visibility());
    g.as_pointer_value()
        .replace_all_uses_with(dg.as_pointer_value());
    unsafe {
        f.delete();
        LLVMSetValueName2(raw(decl), name.as_ptr() as *const _, name.len());
    }
}

/// 在独立 Context 里读回 bitcode，只保留第 `k` 份，生成目标文件字节。
fn build_partition(
    bitcode: &[u8],
    k: usize,
    owner: &std::collections::HashMap<Vec<u8>, usize>,
    triple: &str,
    cpu: &str,
    features: &str,
    tm_opt: inkwell::OptimizationLevel,
) -> Result<Vec<u8>, String> {
    let ctx = Context::create();
    let buf = MemoryBuffer::create_from_memory_range_copy(bitcode, "qi-partition");
    let module = Module::parse_bitcode_from_buffer(&buf, &ctx).map_err(|e| e.to_string())?;

    for f in functions(&module) {
        let name = f.get_name().to_bytes();
        let mine = owner.get(name).copied().unwrap_or(0) == k;
        if !mine {
            replace_with_declaration(&module, f);
        }
    }
    if k != 0 {
        for g in globals(&module) {
            if g.get_linkage() == Linkage::Appending {
                unsafe { LLVMDeleteGlobal(raw(g)) };
            } else if !g.is_declaration() && !is_duplicable_constant(g) {
                unsafe {
                    LLVMSetInitializer(raw(g), std::ptr::null_mut());
                    LLVMGlobalClearMetadata(raw(g));
                }
            }
        }
    }

    let triple = TargetTriple::create(triple);
    let target = Target::from_triple(&triple).map_err(|e| e.to_string())?;
    let tm = target
        .create_target_machine(
            &triple,
            cpu,
            features,
            tm_opt,
            inkwell::targets::RelocMode::PIC,
            inkwell::targets::CodeModel::Default,
        )
        .ok_or_else(|| "无法创建 target machine".to_string())?;
    // 去掉本分片用不到的局部常量和声明
    module
        .run_passes(
            "globaldce",
            &tm,
            inkwell::passes::PassBuilderOptions::create(),
        )
        .map_err(|e| e.to_string())?;
    let obj = tm
        .write_to_memory_buffer(&module, FileType::Object)
        .map_err(|e| e.to_string())?;
    Ok(obj.as_slice().to_vec())
}

/// 分片目标文件放在源码树之外：`<缓存根>/parts/<out 绝对路径的摘要>/`。
///
/// 不能放 `.o` 旁边 —— 那会往用户的项目目录里塞一堆 `.qi-partN.o`。
/// 也不能放临时目录：macOS 的调试信息留在目标文件里，可执行文件的 debug map
/// 按**绝对路径**指回它们，删了 lldb 就看不到源码。所以要一个稳定、按输出
/// 路径区分的位置，跨次编译一直在。拿不到缓存根（没有 HOME 之类）就返回 None，
/// 调用方退回串行，不切。
pub(crate) fn parts_dir(out: &Path) -> Option<PathBuf> {
    use sha2::Digest;
    let root = crate::build_cache::cache_root()?;
    let abs = if out.is_absolute() {
        out.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(out)
    };
    let digest = sha2::Sha256::digest(abs.to_string_lossy().as_bytes());
    let name: String = digest
        .iter()
        .take(8)
        .map(|b| format!("{:02x}", b))
        .collect();
    Some(root.join("parts").join(name))
}

/// 第 k 个分片的目标文件路径（k ≥ 1；0 号就是 `out` 本身）。
pub(crate) fn part_object_path(out: &Path, k: usize) -> Option<PathBuf> {
    let stem = out
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(parts_dir(out)?.join(format!("{}.qi-part{}.o", stem, k)))
}

/// 删掉上一次并行编译为 `out` 留下的分片目标文件（这次可能切得更少或不切）。
pub(crate) fn remove_stale_parts(out: &Path) {
    let Some(dir) = parts_dir(out) else {
        return;
    };
    if !dir.is_dir() {
        return;
    }
    for k in 1..=MAX_PARTITIONS {
        if let Some(p) = part_object_path(out, k) {
            if p.exists() {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

/// 分片目录里记一笔「这是给哪个 .o 的」，人翻缓存目录时看得懂。
const OWNER_NOTE: &str = "for.txt";

/// 一个月没动过的分片目录（对应的项目多半已删或挪走）顺手清掉，免得无限累积。
fn sweep_old_parts_dirs(parts_root: &Path) {
    let Ok(items) = std::fs::read_dir(parts_root) else {
        return;
    };
    let month = std::time::Duration::from_secs(30 * 24 * 3600);
    for item in items.flatten() {
        let old = item
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > month);
        if old {
            let _ = std::fs::remove_dir_all(item.path());
        }
    }
}

/// 并行生成目标文件。返回 Ok(None) = 这个模块不适合切，调用方走串行；
/// Ok(Some(全部目标文件)) = 已写好，0 号是 `out`。
/// 返回 Err = 切到一半出错（主模块已被改成 external+hidden，但串行路径照样能编它）。
pub(super) fn try_emit_parallel(
    module: &Module<'_>,
    tm: &TargetMachine,
    tm_opt: inkwell::OptimizationLevel,
    host_native: bool,
    out: &Path,
) -> Result<Option<Vec<PathBuf>>, String> {
    if !host_native || !(cfg!(target_os = "macos") || cfg!(target_os = "linux")) {
        return Ok(None);
    }
    let Some(parts) = partition_count(module) else {
        return Ok(None);
    };
    let Some(dir) = parts_dir(out) else {
        return Ok(None);
    };
    if let Some(why) = unsupported(module) {
        if std::env::var_os("QI_CODEGEN_PARTITIONS").is_some() {
            eprintln!("[qi 并行codegen] 不切分: {}", why);
        }
        return Ok(None);
    }

    let t = std::time::Instant::now();
    let owner = assign(module, parts);
    externalize(module);
    let bitcode = module.write_bitcode_to_memory().as_slice().to_vec();
    let triple = tm.get_triple().as_str().to_string_lossy().into_owned();
    let cpu = tm.get_cpu().to_string_lossy().into_owned();
    let features = tm.get_feature_string().to_string_lossy().into_owned();
    let t = crate::phase_timer::mark("  切片准备", t);

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(parts);
    let next = std::sync::atomic::AtomicUsize::new(0);
    type PartSlot = std::sync::Mutex<Option<Result<Vec<u8>, String>>>;
    let results: Vec<PartSlot> = (0..parts).map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if k >= parts {
                    break;
                }
                let r = build_partition(&bitcode, k, &owner, &triple, &cpu, &features, tm_opt);
                *results[k].lock().unwrap() = Some(r);
            });
        }
    });
    crate::phase_timer::mark(&format!("  {}片并行", parts), t);

    if let Some(root) = dir.parent() {
        sweep_old_parts_dirs(root);
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("建 {} 失败: {}", dir.display(), e))?;
    let _ = std::fs::write(dir.join(OWNER_NOTE), out.display().to_string());
    let mut paths: Vec<PathBuf> = Vec::new();
    for (k, slot) in results.into_iter().enumerate() {
        let bytes = match slot.into_inner().unwrap() {
            Some(Ok(b)) => b,
            Some(Err(e)) => return Err(format!("分片 {} 失败: {}", k, e)),
            None => return Err(format!("分片 {} 没有结果", k)),
        };
        let p = if k == 0 {
            out.to_path_buf()
        } else {
            dir.join(
                part_object_path(out, k)
                    .and_then(|p| p.file_name().map(|n| n.to_owned()))
                    .ok_or("分片文件名")?,
            )
        };
        std::fs::write(&p, &bytes).map_err(|e| format!("写 {} 失败: {}", p.display(), e))?;
        paths.push(p);
    }
    Ok(Some(paths))
}
