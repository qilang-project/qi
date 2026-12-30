//! Qi Language Compiler
//!
//! A compiler for the Qi programming language with 100% Chinese keywords.
//! Compiles Qi source code to executable binaries for multiple platforms.

#![allow(missing_docs)]
#![allow(dead_code)]
#![allow(unused_variables)]
#![warn(clippy::all)]

pub mod build_cache;
pub mod cli;
pub mod codegen;
pub mod cross_target;
pub mod error;
pub mod formatter;
pub mod lexer;
pub mod package;
pub mod parser;
pub mod phase_timer;
pub mod semantic;
pub mod targets;
pub mod utils;
// rustc 不接受非 ASCII 模块名自动映射文件名（E0754），要显式 #[path]，
// 跟 codegen/inkwell_gen 下那批中文模块一个写法。
pub mod linker;
#[path = "qi_stdlib.rs"]
pub mod qi_stdlib;
pub mod runtime_archive;
pub mod runtime_download;

use std::path::PathBuf;

/// Compiler configuration and settings
pub mod config;

/// Main compiler interface
#[allow(dead_code)]
pub struct QiCompiler {
    config: config::CompilerConfig,
}

/// macOS：把 `SDKROOT` 转成 `-isysroot`。
///
/// Homebrew 的 clang **不认** `SDKROOT` 环境变量（Apple 自带的认），所以想换
/// SDK 只能显式传参。2026-09-11 那次 Command Line Tools 更新把
/// `SDKs/MacOSX.sdk` 指到了 MacOSX27.0.sdk，而它的 tbd 里写着
/// `arm64e.x1` —— Apple clang 21 和 Homebrew clang 22 都解析不了，报
/// 「tapi error: malformed file」，于是**任何** qi 程序都链接不出来，
/// 连两行的 hello world 也不行。`SDKROOT=<旧 SDK>` 是不用 sudo 的绕法。
#[cfg(target_os = "macos")]
fn apply_sdkroot(cmd: &mut std::process::Command) {
    if let Ok(sdk) = std::env::var("SDKROOT") {
        if !sdk.is_empty() {
            cmd.arg("-isysroot").arg(sdk);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn apply_sdkroot(_cmd: &mut std::process::Command) {}

/// `QI_RESOLVE_TRACE=1`：打印每个包导入最终读了哪个文件。
fn resolve_trace() -> bool {
    matches!(
        std::env::var("QI_RESOLVE_TRACE").as_deref(),
        Ok("1") | Ok("true") | Ok("on")
    )
}

/// 只给报错提示用：往上最多三级找 `<路径>.qi`，返回 (往上几级, 文件)。
/// **不参与解析** —— 解析要是这么干，就又回到了被删掉的祖先扫描。
#[allow(non_snake_case)]
fn same_name_module_in_parent_dir(
    parent_dir: &std::path::Path,
    module_path: &[String],
) -> Option<(usize, PathBuf)> {
    if module_path.is_empty() || module_path[0] == "." || module_path[0] == ".." {
        return None;
    }
    let mut dir = parent_dir.to_path_buf();
    for levels in 1..=3 {
        if !dir.pop() || dir.as_os_str().is_empty() {
            return None;
        }
        let mut candidate = dir.clone();
        for part in module_path {
            candidate.push(part);
        }
        candidate.set_extension("qi");
        if candidate.is_file() {
            return Some((levels, candidate));
        }
    }
    None
}

/// 解析收集一次编译单元时的遍历状态（每次 collect 新建，不跨编译复用）。
#[derive(Default)]
struct CollectState {
    /// 已进入过的模块（防循环导入）
    visited: std::collections::HashSet<PathBuf>,
    /// 已做过同包自动发现的 (目录, 包名)
    scanned_package_dirs: std::collections::HashSet<(PathBuf, String)>,
    /// 导入解析结果：(导入方所在目录, 模块路径) → 解析到的文件（None = 解析失败）
    resolved_imports: std::collections::HashMap<(PathBuf, Vec<String>), Option<PathBuf>>,
    /// 每个模块解析时读到的源码文本的 SHA-256（构建缓存的键）
    source_digests: std::collections::HashMap<PathBuf, String>,
    /// 已收进来的已装包文件，见 [`installed_copy_key`]
    installed_files: std::collections::HashSet<InstalledCopyKey>,
}

/// (包名, 版本, 包内相对路径, 源码 SHA-256)
type InstalledCopyKey = (String, String, PathBuf, String);

/// `qi_packages/` 里一个文件的身份。
///
/// 菱形依赖会把同一个版本的包装成几份（`qi_packages/Web` 与
/// `qi_packages/观测/qi_packages/Web`）。按路径去重认不出来，两份都编进去，
/// 报「两个形参个数都是 N 的定义」。四项全同才算同一个模块；版本或内容
/// 不同的照旧各算各的。`qi_packages/` 之外的文件一律返回 None。
fn installed_copy_key(file: &std::path::Path, digest: &str) -> Option<InstalledCopyKey> {
    let root = file
        .ancestors()
        .skip(1)
        .find(|dir| dir.join("qi.toml").is_file())?;
    if !root.components().any(|c| c.as_os_str() == "qi_packages") {
        return None;
    }
    let manifest = crate::package::ResolvedPackageManifest::load_dir(root)
        .ok()
        .flatten()?;
    let package = manifest.manifest.package.as_ref()?;
    Some((
        package.name.clone()?,
        package.version.clone()?,
        file.strip_prefix(root).ok()?.to_path_buf(),
        digest.to_string(),
    ))
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect()
}

impl Default for QiCompiler {
    fn default() -> Self {
        Self::new()
    }
}

impl QiCompiler {
    /// Create a new compiler instance with default configuration
    pub fn new() -> Self {
        Self {
            config: config::CompilerConfig::default(),
        }
    }

    /// Create a new compiler instance with custom configuration
    pub fn with_config(config: config::CompilerConfig) -> Self {
        Self { config }
    }

    /// Compile a Qi source file to an executable
    pub fn compile(&self, source_file: PathBuf) -> Result<CompilationResult, CompilerError> {
        let start_time = std::time::Instant::now();
        let warnings: Vec<String> = Vec::new();

        // Say what cannot work before spending time on compiling.
        cross_target::ensure_buildable(&self.config).map_err(CompilerError::Diagnosed)?;
        if self.is_cross_linux() {
            self.linux_cross_runtime()?;
        }

        // Resolve relative path to absolute path
        let source_file = if source_file.is_relative() {
            std::env::current_dir()
                .map_err(CompilerError::Io)?
                .join(&source_file)
        } else {
            source_file
        };

        // 库模式（反向 FFI）：产出 C 静态/动态库 + .h，供外部语言调用 Qi 函数。
        if self.config.library_kind.is_some() {
            return self.compile_library(source_file, start_time);
        }

        // inkwell 类型化 IR 后端 —— 唯一后端（旧文本后端已淘汰）。
        self.compile_inkwell(source_file, start_time)
    }

    /// 解析 entry + 所有被导入的用户模块，返回合并编译用的 programs 列表
    /// （entry 在最前，其余按路径排序保证确定性）。可执行 / 库模式 / doctor 静态分析共用。
    pub fn collect_programs(
        &self,
        source_file: &PathBuf,
    ) -> Result<Vec<crate::parser::ast::Program>, CompilerError> {
        self.collect_programs_checked(source_file, true)
    }

    /// 同 collect_programs，但可关掉内置的 QI_TYPECHECK 度量/strict 段——
    /// `qi check` 走这里（它自己跑 分析编译单元 并管理 warning/strict 语义，
    /// 避免 strict 下 collect 先 Err 被吞导致漏报）。
    pub fn collect_programs_checked(
        &self,
        source_file: &PathBuf,
        run_type_check: bool,
    ) -> Result<Vec<crate::parser::ast::Program>, CompilerError> {
        self.collect_programs_with_digests(source_file, run_type_check)
            .map(|(programs, _)| programs)
    }

    /// 同 collect_programs_带检查，另外返回每个 program **解析时读到的源码文本**的
    /// SHA-256（与 programs 一一对应）—— 构建缓存的键要的正是它，而不是事后
    /// 重读磁盘（编译途中文件被改就会对不上）。
    fn collect_programs_with_digests(
        &self,
        source_file: &PathBuf,
        run_type_check: bool,
    ) -> Result<(Vec<crate::parser::ast::Program>, Vec<String>), CompilerError> {
        let mut module_registry = crate::semantic::module::ModuleRegistry::new();
        let mut compiled_modules: std::collections::HashMap<PathBuf, crate::parser::ast::AstNode> =
            std::collections::HashMap::new();
        let t = std::time::Instant::now();
        let mut state = CollectState::default();
        self.parse_and_collect_modules_internal(
            source_file,
            &mut module_registry,
            &mut compiled_modules,
            &mut state,
        )?;
        let t = crate::phase_timer::mark("解析", t);
        let mut digests: Vec<String> = Vec::new();

        let entry_key = source_file
            .canonicalize()
            .unwrap_or_else(|_| source_file.clone());
        let mut programs: Vec<crate::parser::ast::Program> = Vec::new();
        if let Some(crate::parser::ast::AstNode::Program(p)) = compiled_modules.remove(&entry_key) {
            programs.push(p);
            digests.push(state.source_digests.remove(&entry_key).unwrap_or_default());
        } else {
            let content = std::fs::read_to_string(source_file).map_err(CompilerError::Io)?;
            let mut p = crate::parser::Parser::new()
                .parse_source(&content)
                .map_err(|e| CompilerError::Codegen(format!("解析失败: {:?}", e)))?;
            p.source_path = Some(source_file.display().to_string());
            programs.push(p);
            digests.push(sha256_hex(content.as_bytes()));
        }
        // 按路径排序保证确定性；entry 已在上面 remove 掉。所有权直接移出，不克隆。
        let mut rest: Vec<(PathBuf, crate::parser::ast::AstNode)> =
            compiled_modules.into_iter().collect();
        rest.sort_by(|a, b| a.0.cmp(&b.0));
        for (path, node) in rest {
            if path == entry_key {
                continue;
            }
            if let crate::parser::ast::AstNode::Program(p) = node {
                programs.push(p);
                digests.push(state.source_digests.remove(&path).unwrap_or_default());
            }
        }

        // 【语义类型检查】对**整个编译单元**跑一遍宽容语义分析（semantic::单元检查：
        // 两遍——先跨文件收集声明，再逐 Program 检查）。设计原则与沉默面见
        // qi/src/semantic/单元检查.rs 模块文档；红码合同见 qi/tests/类型检查红码/。
        //
        // 取值语义：未设/strict = 报错致命（默认）；warn/1 = 只打印不中止；off = 不跑。
        //
        // ── 2026-08-22：默认档位从「不跑」抬到「致命」 ──────────────────
        //
        // 这个开关原先默认关着，理由写在这儿：「仓库里还有一批历史写法过不了，
        // 现在就全上会让所有项目当场编不过」。那批在 07/08 两轮补全里清完了，
        // 抬档前重新量过全语料：
        //
        //   qi/示例          211 个入口 → 报错 0 条
        //   项目/各包 examples 221 个入口 → 报错 4 条，全在 项目/学外语/出一课.qi，
        //                                  且全是**真错**（实参个数不匹配），
        //                                  那文件本来就编不过
        //
        // 关着的代价是实测出来的，不是推测：`变量 歪: 字符串 = "x"` 传给 整数 形参、
        // 或经变量返回错类型，检查器**能抓**（红码 06/07 一直绿着），而默认不跑
        // 就一路放到 codegen —— 跑出来是**退出码 0、打印字符串的堆地址**，
        // 或者直接段错误。检查写好了却关着，等于白写。
        //
        // 【硬错·永远拦】跟档位无关的那一类：**证明是错**的写法。
        // 目前只有「已知结构体喂给标量形参」——`取查询(上下文值, "k")` 这种。
        // 它零误报（只认本单元声明过的结构体名），而放过去的代价是编译通过、
        // 运行时静默返回空值：真事是「保存后『已保存』永远不出现，cookie 却存对了」，
        // 没有任何报错，查了很久。off 档也拦它。
        let t = crate::phase_timer::mark("整理模块", t);
        let tier = std::env::var("QI_TYPECHECK").unwrap_or_else(|_| "strict".to_string());
        if run_type_check && tier != "off" {
            // 一次语义分析同时完成硬错拦截与普通诊断，避免对整个编译单元跑两遍。
            let err_groups = crate::semantic::analyze_unit_grouped(&programs);
            let hard_count: usize = err_groups
                .iter()
                .map(|g| {
                    g.iter()
                        .filter(|e| crate::semantic::unit_check::is_hard_error(e))
                        .count()
                })
                .sum();
            if hard_count > 0 {
                for (group_id, group) in err_groups.iter().enumerate() {
                    let path = programs[group_id]
                        .source_path
                        .clone()
                        .unwrap_or_else(|| source_file.display().to_string());
                    let mut source_cache: Option<String> = None;
                    for e in group {
                        if !crate::semantic::unit_check::is_hard_error(e) {
                            continue;
                        }
                        let source = source_cache.get_or_insert_with(|| {
                            std::fs::read_to_string(&path).unwrap_or_default()
                        });
                        eprintln!(
                            "{}",
                            crate::semantic::diag_render::render_diagnostic_line(
                                "错误",
                                e,
                                Some((path.as_str(), source.as_str()))
                            )
                        );
                    }
                }
                return Err(CompilerError::Diagnosed(format!(
                    "共 {} 条错误（把结构体传给了标量形参，这一类一定是错的，\
                     QI_TYPECHECK 也绕不过；确实要这么传请先改函数签名）",
                    hard_count
                )));
            }

            let total: usize = err_groups.iter().map(|g| g.len()).sum();
            let group_sources: Vec<(String, String)> = if total > 0 {
                programs
                    .iter()
                    .map(|p| {
                        let path = p
                            .source_path
                            .clone()
                            .unwrap_or_else(|| source_file.display().to_string());
                        let text = std::fs::read_to_string(&path).unwrap_or_default();
                        (path, text)
                    })
                    .collect()
            } else {
                Vec::new()
            };
            // strict（含默认）= 致命，标「错误」；warn / 1 / 其它值 = 只打印，标「警告」。
            // 红码/绿码断言与扫描脚本按行首「错误：」「警告：」认诊断行。
            let fatal = tier == "strict";
            let level = if fatal { "错误" } else { "警告" };
            for (group_id, group) in err_groups.iter().enumerate() {
                let pos = group_sources
                    .get(group_id)
                    .map(|(p, s)| (p.as_str(), s.as_str()));
                for e in group {
                    eprintln!(
                        "{}",
                        crate::semantic::diag_render::render_diagnostic_line(level, e, pos)
                    );
                }
            }
            if total > 0 {
                if fatal {
                    return Err(CompilerError::Diagnosed(format!(
                        "共 {} 条错误\n{}",
                        total,
                        crate::semantic::diag_render::FALSE_POSITIVE_HINT
                    )));
                }
                eprintln!("共 {} 条警告（QI_TYPECHECK={}，不中止编译）", total, tier);
            }
        }

        crate::phase_timer::mark("类型检查", t);
        Ok((programs, digests))
    }

    /// 库模式编译：Qi → .o（含 C ABI 导出包装，不生成 @main）→ 打包成自包含的
    /// 静态库(.a) 或动态库(.dylib/.so/.dll) + 生成 C 头文件(.h)。
    fn compile_library(
        &self,
        source_file: PathBuf,
        start_time: std::time::Instant,
    ) -> Result<CompilationResult, CompilerError> {
        let programs = self.collect_programs(&source_file)?;

        let obj = source_file.with_extension("o");
        let exports = crate::codegen::inkwell_gen::compile_to_object_multi(
            &programs,
            &obj,
            self.config.target_platform,
            self.config.target_arch.as_deref(),
            self.config.optimization_level,
            true, // 库模式：无 @main，生成导出包装 + 构造器
            !self.config.no_debug_info,
        )
        .map_err(CompilerError::Codegen)?;

        if exports.is_empty() {
            return Err(CompilerError::Codegen(
                "库模式下未发现任何 `导出 函数` —— 至少导出一个函数才能生成库。".to_string(),
            ));
        }

        let stem = source_file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("qilib")
            .to_string();

        // WebAssembly Reactor 库模式：目标文件交由 CLI 的 link_wasm_reactor 链接为 .wasm，
        // 同时生成 .d.ts TypeScript 类型声明供浏览器 / Node / Edge Worker 调用。
        if self.config.target_platform == config::CompilationTarget::Wasm {
            let wasm_target = self
                .config
                .output_file
                .clone()
                .unwrap_or_else(|| source_file.with_extension("wasm"));
            let dts_out = self
                .config
                .header_output
                .clone()
                .unwrap_or_else(|| wasm_target.with_extension("d.ts"));
            if let Some(parent) = dts_out.parent() {
                if !parent.as_os_str().is_empty() {
                    let _ = std::fs::create_dir_all(parent);
                }
            }
            let dts = Self::render_wasm_dts(&stem, &exports);
            std::fs::write(&dts_out, dts).map_err(CompilerError::Io)?;
            return Ok(CompilationResult {
                executable_path: obj,
                ir_paths: Vec::new(),
                object_paths: Vec::new(),
                duration_ms: start_time.elapsed().as_millis() as u64,
                warnings: Vec::new(),
            });
        }

        let gui = crate::runtime_archive::uses_gui(&programs);

        // 输出库路径：优先 config.output_file，否则按平台约定命名（lib<基名>.<ext>）。
        let kind = self.config.library_kind.unwrap();
        let lib_out = self.config.output_file.clone().unwrap_or_else(|| {
            let ext = match (kind, self.config.target_platform) {
                (config::LibraryKind::Static, _) => "a".to_string(),
                (config::LibraryKind::Dynamic, config::CompilationTarget::MacOS) => {
                    "dylib".to_string()
                }
                (config::LibraryKind::Dynamic, config::CompilationTarget::Windows) => {
                    "dll".to_string()
                }
                (config::LibraryKind::Dynamic, _) => "so".to_string(),
            };
            source_file.with_file_name(format!("lib{}.{}", stem, ext))
        });

        match kind {
            // 静态库是 ar 打包，链接期才解析符号 —— 外部 C 库由**使用者**在最终链接时提供，
            // 这里无处可放，故只有动态库需要把 外部 "..." 的链接目标带上。
            config::LibraryKind::Static => self.build_static_library(&obj, &lib_out, gui)?,
            config::LibraryKind::Dynamic => {
                let fallback_dir = source_file.parent().unwrap_or(std::path::Path::new("."));
                let extern_libs = Self::collect_extern_libs(&programs, fallback_dir)?;
                self.build_dynamic_library(&obj, &lib_out, &extern_libs, gui)?
            }
        }

        // 生成 C 头文件（.h）。
        let header_out = self
            .config
            .header_output
            .clone()
            .unwrap_or_else(|| lib_out.with_extension("h"));
        let header = Self::render_c_header(&stem, &exports);
        std::fs::write(&header_out, header).map_err(CompilerError::Io)?;

        Ok(CompilationResult {
            executable_path: lib_out,
            ir_paths: Vec::new(),
            object_paths: vec![obj],
            duration_ms: start_time.elapsed().as_millis() as u64,
            warnings: Vec::new(),
        })
    }

    /// 静态库：把用户 .o 与 libqi_runtime.a 合并成一个自包含的 .a。
    /// 做法：在临时目录 `ar x` 解包运行时归档，连同用户 .o 一起 `ar rcs` 重新打包。
    /// 这样使用者只需链接这一个 .a，无需再并列运行时。
    fn build_static_library(
        &self,
        obj: &PathBuf,
        lib_out: &PathBuf,
        gui: bool,
    ) -> Result<(), CompilerError> {
        let runtime = self.find_host_runtime_library(gui)?;
        let tmp = std::env::temp_dir().join(format!("qi_ar_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).map_err(CompilerError::Io)?;

        // 解包运行时归档到临时目录
        let out = std::process::Command::new("ar")
            .arg("x")
            .arg(&runtime)
            .current_dir(&tmp)
            .output()
            .map_err(CompilerError::Io)?;
        if !out.status.success() {
            return Err(CompilerError::Codegen(format!(
                "解包运行时归档失败: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }

        // 收集解包出的所有 .o
        let mut members: Vec<PathBuf> = std::fs::read_dir(&tmp)
            .map_err(CompilerError::Io)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("o"))
            .collect();
        members.sort();

        let _ = std::fs::remove_file(lib_out);
        let abs_out = std::fs::canonicalize(lib_out).unwrap_or_else(|_| {
            std::env::current_dir()
                .map(|d| d.join(lib_out))
                .unwrap_or_else(|_| lib_out.clone())
        });
        let abs_obj = std::fs::canonicalize(obj).unwrap_or_else(|_| obj.clone());

        let mut cmd = std::process::Command::new("ar");
        cmd.arg("rcs").arg(&abs_out).arg(&abs_obj);
        for m in &members {
            cmd.arg(m);
        }
        let out = cmd.output().map_err(CompilerError::Io)?;
        let _ = std::fs::remove_dir_all(&tmp);
        if !out.status.success() {
            return Err(CompilerError::Codegen(format!(
                "打包静态库失败: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(())
    }

    /// 动态库：clang -shared/-dynamiclib 用户.o + libqi_runtime.a（+ 平台系统库）→ .dylib/.so/.dll。
    fn build_dynamic_library(
        &self,
        obj: &PathBuf,
        lib_out: &PathBuf,
        extern_libs: &[crate::linker::LinkItem],
        gui: bool,
    ) -> Result<(), CompilerError> {
        let runtime = self.find_host_runtime_library(gui)?;
        let mut cmd = std::process::Command::new("clang");
        // 同 link_objects：debug map 里的 .o 时间戳会破坏产物可复现性。
        cmd.env("ZERO_AR_DATE", "1");
        apply_sdkroot(&mut cmd);
        #[cfg(target_os = "macos")]
        {
            // 装载名用输出文件名，@rpath 让使用者可 -rpath 定位。
            let name = lib_out
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "libqilib.dylib".to_string());
            cmd.arg("-dynamiclib")
                .arg("-install_name")
                .arg(format!("@rpath/{}", name));
        }
        #[cfg(not(target_os = "macos"))]
        {
            cmd.arg("-shared").arg("-fPIC");
        }
        cmd.arg("-o").arg(lib_out).arg(obj);
        // 运行时归档整体拉入（--whole-archive 保证 no_mangle FFI 符号不被丢弃）。
        #[cfg(target_os = "macos")]
        {
            cmd.arg("-Wl,-force_load").arg(&runtime);
        }
        #[cfg(not(target_os = "macos"))]
        {
            cmd.arg("-Wl,--whole-archive")
                .arg(&runtime)
                .arg("-Wl,--no-whole-archive");
        }

        if cfg!(target_os = "macos") {
            for fw in [
                "AudioUnit",
                "AudioToolbox",
                "CoreAudio",
                "Security",
                "CoreFoundation",
                "SystemConfiguration",
                "Cocoa",
                "QuartzCore",
                "Carbon",
                "CoreGraphics",
                "CoreVideo",
                "AppKit",
            ] {
                cmd.arg("-framework").arg(fw);
            }
        } else {
            cmd.arg("-lpthread").arg("-lm");
            #[cfg(target_os = "linux")]
            {
                cmd.arg("-ldl");
            }
        }
        if gui {
            crate::runtime_archive::push_gui_system_libs(&mut cmd);
        }

        // 库自身用到的 外部 "..." 目标（-L 搜索路径 + -l/直链文件/framework）。
        let search_paths = self.lib_search_paths()?;
        crate::linker::append_link_args(
            &mut cmd,
            &search_paths,
            extern_libs,
            self.is_mac_target(),
            self.is_windows_target(),
        )
        .map_err(CompilerError::Codegen)?;

        let out = cmd.output().map_err(CompilerError::Io)?;
        if !out.status.success() {
            return Err(CompilerError::Codegen(format!(
                "构建动态库失败: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(())
    }

    /// 生成 C 头文件内容（include guard + extern "C" + 每个导出函数原型）。
    fn render_c_header(stem: &str, exports: &[crate::codegen::inkwell_gen::CExportInfo]) -> String {
        // include guard：ASCII 字母数字保留，其余转下划线。全中文名（转换后无字母数字）
        // 会塌成一串下划线并互相撞名，故追加 stem 的稳定 hash 保证唯一。
        let ascii: String = stem
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect();
        let has_alnum = stem.chars().any(|c| c.is_ascii_alphanumeric());
        let mut hash: u64 = 5381;
        for b in stem.bytes() {
            hash = hash.wrapping_mul(33).wrapping_add(b as u64);
        }
        let guard = if has_alnum {
            format!("QI_{}_H", ascii)
        } else {
            format!("QI_LIB_{:X}_H", hash)
        };
        let mut s = String::new();
        s.push_str("/* 由 qi 编译器自动生成的 C 头文件（反向 FFI）。\n");
        s.push_str("   运行时在库加载时自动初始化（constructor），C 侧无需手动 init。\n");
        s.push_str("   返回 char* 的函数所有权归调用方：用毕请 free()。 */\n");
        s.push_str(&format!("#ifndef {}\n#define {}\n\n", guard, guard));
        s.push_str("#include <stdint.h>\n\n");
        s.push_str("#ifdef __cplusplus\nextern \"C\" {\n#endif\n\n");
        for e in exports {
            let args = if e.params.is_empty() {
                "void".to_string()
            } else {
                e.params
                    .iter()
                    .map(|(t, n)| format!("{} {}", t, n))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            s.push_str(&format!("/* Qi: {} */\n", e.qi_name));
            s.push_str(&format!("{} {}({});\n\n", e.ret, e.c_name, args));
        }
        s.push_str("#ifdef __cplusplus\n}\n#endif\n\n");
        s.push_str("#endif /* {} */\n");
        s.replace("{}", &guard)
    }

    /// Generates TypeScript `.d.ts` declarations for Wasm Reactor library exports (`导出 函数`).
    fn render_wasm_dts(stem: &str, exports: &[crate::codegen::inkwell_gen::CExportInfo]) -> String {
        fn c_to_ts(c_ty: &str) -> &'static str {
            match c_ty {
                "int64_t" => "bigint",
                "double" => "number",
                "void" => "void",
                // Pointer / C-string addresses in wasm32 linear memory are u32 (`number`).
                _ => "number",
            }
        }
        let mut s = String::new();
        s.push_str(&format!(
            "// Generated by qi compiler for WebAssembly Reactor module `{}`.\n",
            stem
        ));
        s.push_str(
            "// String parameters/returns are NUL-terminated UTF-8 pointers in linear memory.\n",
        );
        s.push_str("// Allocate input buffers with `qi_wasm_alloc` and free returned string pointers with `qi_wasm_free`.\n\n");
        s.push_str("export interface QiWasmExports extends WebAssembly.Exports {\n");
        s.push_str("  memory: WebAssembly.Memory;\n");
        s.push_str("  _initialize(): void;\n");
        s.push_str("  qi_wasm_alloc(size: number): number;\n");
        s.push_str("  qi_wasm_free(ptr: number): void;\n");
        for e in exports {
            let args = e
                .params
                .iter()
                .enumerate()
                .map(|(idx, (t, _))| format!("arg{}: {}", idx, c_to_ts(t)))
                .collect::<Vec<_>>()
                .join(", ");
            let note = if e.ret == "char*" || e.ret == "const char*" {
                " (returns owned C-string ptr; free with qi_wasm_free)"
            } else {
                ""
            };
            s.push_str(&format!("  /** Qi: {}{} */\n", e.qi_name, note));
            s.push_str(&format!(
                "  \"{}\": ({}) => {};\n",
                e.c_name,
                args,
                c_to_ts(&e.ret)
            ));
        }
        s.push_str("}\n");
        s
    }

    /// inkwell 后端入口：解析 → inkwell 类型化 IR → .o → 复用跨平台链接。
    fn compile_inkwell(
        &self,
        source_file: PathBuf,
        start_time: std::time::Instant,
    ) -> Result<CompilationResult, CompilerError> {
        // 多文件：收集 entry + 所有被导入的**用户模块**（标准库导入不解析文件）。
        // 全部合并进同一次 inkwell 编译 → 单个 .o，跨模块函数/结构体/方法用统一 mangle
        // 天然可见、无需跨对象 extern 声明。
        let t = std::time::Instant::now();
        let (programs, digests) = self.collect_programs_with_digests(&source_file, true)?;
        let t = crate::phase_timer::mark("解析+检查", t);

        let obj = source_file.with_extension("o");
        let exe = if cfg!(windows) {
            source_file.with_extension("exe")
        } else {
            source_file.with_extension("")
        };

        // 构建缓存（见 build_cache.rs）：只管原生可执行文件。解析和类型检查
        // 照跑 —— 要靠它们确定参与编译的文件集合，类型检查的报错/警告也照常出。
        let cache = if self.config.target_platform == config::CompilationTarget::Wasm {
            None
        } else {
            crate::build_cache::BuildCache::open().and_then(|c| {
                self.build_cache_key(&source_file, &obj, &exe, &programs, &digests)
                    .map(|k| (c, k))
            })
        };
        if let Some((c, k)) = &cache {
            if let Some(objects) = c.restore(k, &exe, &obj) {
                crate::phase_timer::mark("缓存命中", t);
                return Ok(CompilationResult {
                    executable_path: exe,
                    ir_paths: Vec::new(),
                    object_paths: objects,
                    duration_ms: start_time.elapsed().as_millis() as u64,
                    warnings: Vec::new(),
                });
            }
        }

        let (codegen, codegen_warnings) = crate::build_cache::record_warnings(|| {
            crate::codegen::inkwell_gen::compile_to_objects(
                &programs,
                &obj,
                self.config.target_platform,
                self.config.target_arch.as_deref(),
                self.config.optimization_level,
                false, // 可执行模式：生成 @main
                !self.config.no_debug_info,
            )
        });
        let (_, objects) = codegen.map_err(CompilerError::Codegen)?;
        // WebAssembly：到目标文件为止。往下的 link_objects 会去找宿主的
        // libqi_runtime.a（里头是 aarch64/x86_64 的原生代码），对 wasm32 目标
        // 毫无意义 —— 早返回，把 .o 交给 wasm-ld（见 wasm演示/构建.sh）。
        // 其余目标平台一律不进这个分支，原生路径逐字节不变。
        if self.config.target_platform == config::CompilationTarget::Wasm {
            return Ok(CompilationResult {
                executable_path: obj,
                ir_paths: Vec::new(),
                object_paths: Vec::new(),
                duration_ms: start_time.elapsed().as_millis() as u64,
                warnings: Vec::new(),
            });
        }
        // 收集所有 外部 "库" 块声明的链接目标（-l / 直链文件 / framework）。
        let fallback_dir = source_file.parent().unwrap_or(std::path::Path::new("."));
        let extern_libs = Self::collect_extern_libs(&programs, fallback_dir)?;
        // 复用跨平台链接：mac frameworks / linux / windows / zig 交叉，链 libqi_runtime.a。
        let t = std::time::Instant::now();
        let gui = crate::runtime_archive::uses_gui(&programs);
        let macos_tls = crate::runtime_archive::uses_macos_tls_frameworks(&programs);
        self.link_objects(&objects, &exe, &extern_libs, gui, macos_tls)?;
        let t = crate::phase_timer::mark("链接", t);
        if let Some((c, k)) = &cache {
            c.store(k, &exe, &objects, &codegen_warnings);
            crate::phase_timer::mark("写缓存", t);
        }
        Ok(CompilationResult {
            executable_path: exe,
            ir_paths: Vec::new(),
            object_paths: objects,
            duration_ms: start_time.elapsed().as_millis() as u64,
            warnings: Vec::new(),
        })
    }

    /// 交叉编译到 Linux？—— 宿主非 Linux 但目标是 Linux 时，走 zig cc 交叉路径。
    /// （宿主==目标 的本地构建保持原 clang 路径不变，零风险。）
    fn is_cross_linux(&self) -> bool {
        !cfg!(target_os = "linux")
            && self.config.target_platform == config::CompilationTarget::Linux
    }

    /// 目标架构（x86_64 / aarch64 / loongarch64），默认 x86_64。
    /// 已在 config::from_cli 规范化，此处只兜默认。
    fn target_arch(&self) -> String {
        self.config
            .target_arch
            .clone()
            .unwrap_or_else(|| "x86_64".to_string())
    }

    /// zig 交叉编译用的目标三元组。
    /// glibc 版本按架构选：x86_64/aarch64 用 2.34（覆盖绝大多数发行版）；
    /// loongarch64（龙芯）是较新架构，glibc 支持从 2.36 起 —— 2.34 没有 loong 移植，
    /// 必须用 2.36（信创发行版如统信 UOS/麒麟龙芯版 glibc ≥ 2.36）。
    fn zig_target_triple(&self) -> String {
        let arch = self.target_arch();
        let glibc = if arch == "loongarch64" {
            "2.36"
        } else {
            "2.34"
        };
        format!("{}-linux-gnu.{}", arch, glibc)
    }

    /// 对应的 Rust 目标三元组（cargo zigbuild 用，定位交叉构建的运行时归档）。
    fn rust_target_triple(&self) -> String {
        format!("{}-unknown-linux-gnu", self.target_arch())
    }

    /// 扫所有编译单元的 `外部 "库" { ... }` 块，解析成链接项（`-l名` / 直链文件 /
    /// macOS framework，三种写法见 crate::链接）。去重、去空串（空串 = 不额外链接）；
    /// 库名如已隐式链接（m/c/pthread/dl）重复 `-l` 无害，故不特判，交链接器处理。
    ///
    /// 直链写法的相对路径以**声明该外部块的那个 .qi 文件所在目录**为基准
    /// （Program.source_path），跟导入解析一样跟着源码走，而不是当前工作目录 ——
    /// 否则同一份源码换个目录编译就链不上。source_path 缺失时退回 `兜底目录`（入口文件所在目录）。
    fn collect_extern_libs(
        programs: &[crate::parser::ast::Program],
        fallback_dir: &std::path::Path,
    ) -> Result<Vec<crate::linker::LinkItem>, CompilerError> {
        let mut libs: Vec<crate::linker::LinkItem> = Vec::new();
        for p in programs {
            let src_dir = p
                .source_path
                .as_ref()
                .map(PathBuf::from)
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                .filter(|d| !d.as_os_str().is_empty())
                .unwrap_or_else(|| fallback_dir.to_path_buf());
            for stmt in &p.statements {
                if let crate::parser::ast::AstNode::ExternDecl(blk) = stmt {
                    let elem_item = crate::linker::parse_extern_lib_name(&blk.library, &src_dir)
                        .map_err(CompilerError::Codegen)?;
                    if let Some(elem_item) = elem_item {
                        if !libs.contains(&elem_item) {
                            libs.push(elem_item);
                        }
                    }
                }
            }
        }
        Ok(libs)
    }

    /// 目标平台是 macOS 吗（framework 只在这时可用；mac 宿主交叉到 Linux 也算不是）。
    fn is_mac_target(&self) -> bool {
        self.config.target_platform == config::CompilationTarget::MacOS
    }

    /// 目标平台是 Windows 吗（MSVC 上 `-lc`/`-lm` 得丢掉，见 链接::追加链接参数）。
    fn is_windows_target(&self) -> bool {
        self.config.target_platform == config::CompilationTarget::Windows
    }

    /// `-L` 搜索路径：`--库路径`（CLI）在前，环境变量 `QI_LIBRARY_PATH` 在后。
    fn lib_search_paths(&self) -> Result<Vec<PathBuf>, CompilerError> {
        crate::linker::lib_search_paths(&self.config.library_paths).map_err(CompilerError::Codegen)
    }

    /// Link object files into executable
    fn link_objects(
        &self,
        object_files: &[PathBuf],
        executable_path: &PathBuf,
        extern_libs: &[crate::linker::LinkItem],
        gui: bool,
        macos_tls: bool,
    ) -> Result<(), CompilerError> {
        // -L 搜索路径（CLI --库路径 优先，QI_LIBRARY_PATH 追加），两条链接路径共用。
        let search_paths = self.lib_search_paths()?;
        // 交叉到 Linux：用 zig cc -target 链接，归档用交叉构建的 libqi_runtime.a。
        // rustls + bundled sqlite 已在归档里，无需 -lssl/-lcrypto/-lsqlite3；zig 自带 libc/pthread/m/dl。
        if self.is_cross_linux() {
            let lib_path = self.linux_cross_runtime()?;
            let mut command = std::process::Command::new("zig");
            command
                .arg("cc")
                .arg("-target")
                .arg(self.zig_target_triple());
            command.arg("-o").arg(executable_path);
            for obj in object_files {
                command.arg(obj);
            }
            command.arg(&lib_path);
            // Rust std 引用 _Unwind_* 解卷符号 → zig 自带的 libunwind 提供。
            command
                .arg("-Wl,--gc-sections")
                .arg("-lunwind")
                .arg("-lpthread")
                .arg("-lm")
                .arg("-ldl");
            // 外部块声明的链接目标（-L 搜索路径 + -l/直链文件；framework 在此目标上会报错）
            crate::linker::append_link_args(&mut command, &search_paths, extern_libs, false, false)
                .map_err(CompilerError::Codegen)?;

            let output = command.output().map_err(CompilerError::Io)?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(CompilerError::Codegen(format!(
                    "zig cc 交叉链接失败: {}",
                    stderr
                )));
            }
            return Ok(());
        }

        // 链接无 LLVM 的 qi-runtime 归档（libqi_runtime.a）。
        let lib_path = self.find_host_runtime_library(gui)?;

        let build_link_cmd =
            |with_macos_tls: bool| -> Result<std::process::Command, CompilerError> {
                let mut command = std::process::Command::new("clang");
                // macOS 的调试信息不进可执行文件，只留一张 debug map（N_OSO 条目）指回
                // .o —— 而 ld64 会把 .o 的**修改时间**写进那条记录。同一份源码重编两次，
                // 时间戳不同 → 可执行文件字节不同 → LC_UUID 也跟着变，「编译 5 次产物
                // 一致」的确定性回归当场变红。ZERO_AR_DATE 让链接器把时间戳写 0
                // （lldb 见 0 就跳过 .o 新旧校验，断点照常）。
                command.env("ZERO_AR_DATE", "1");
                apply_sdkroot(&mut command);
                command.arg("-o").arg(executable_path);

                // Add all object files
                for obj in object_files {
                    command.arg(obj);
                }

                // Link runtime library
                command.arg(&lib_path);

                // Add threading libraries (platform-specific)
                if cfg!(windows) {
                    command
                        .arg("-Wl,/nodefaultlib:libcmt")
                        .arg("-Wl,/defaultlib:msvcrt")
                        .arg("-Wl,/defaultlib:ucrt");
                    command.arg("-Wl,/Brepro");
                    command.arg("-Wl,/OPT:REF");
                    command.args([
                        "-lkernel32", // Core Windows API functions
                        "-luser32",   // User interface functions
                        "-ladvapi32", // Advanced Windows API
                        "-lntdll",    // NT native API
                        "-luserenv", // User environment functions (including GetUserProfileDirectoryW)
                        "-lws2_32",  // Windows Sockets API
                        "-lshell32", // Shell functions (SHGetKnownFolderPath)
                        "-lole32",   // COM functions (CoTaskMemFree)
                        "-lsecur32", // Security API (GetUserNameExW used by whoami)
                    ]);
                } else {
                    // On Unix-like systems, use pthread and math library
                    command.arg("-lpthread");
                    command.arg("-lm"); // Link math library (required for pow, sin, cos, etc.)

                    // Linux：libqi_runtime.a 已含 rustls(纯 Rust TLS) + bundled sqlite，
                    // 无需 -lssl/-lcrypto/-lsqlite3（与 zig 交叉路径一致）。
                    #[cfg(target_os = "linux")]
                    {
                        command.arg("-Wl,--gc-sections");
                        command.arg("-ldl");
                    }

                    // macOS：裁剪未引用的运行时符号与未使用的动态库；仅在真正使用
                    // 网络/TLS/GUI 时按需链接对应 framework，避免纯 CLI/计算程序被
                    // AppKit/Security 拖高 30MB 体积与 ~6MB RSS。
                    #[cfg(target_os = "macos")]
                    {
                        command.arg("-Wl,-dead_strip");
                        command.arg("-Wl,-dead_strip_dylibs");
                        if with_macos_tls || gui {
                            crate::runtime_archive::push_macos_tls_frameworks(&mut command);
                        }
                    }
                }
                if gui {
                    crate::runtime_archive::push_gui_system_libs(&mut command);
                }

                // 外部块声明的链接目标。放在系统库之后，确保符号可被解析。
                // -L 搜索路径也在这里发（ld 对 -L 的位置不敏感，但排在 -l 前面更符合直觉）。
                crate::linker::append_link_args(
                    &mut command,
                    &search_paths,
                    extern_libs,
                    self.is_mac_target(),
                    self.is_windows_target(),
                )
                .map_err(CompilerError::Codegen)?;
                Ok(command)
            };

        let mut command = build_link_cmd(macos_tls)?;
        let mut output = command.output().map_err(CompilerError::Io)?;

        // macOS 兜底：若程序经由第三方包或隐式路径触发了 reqwest/rustls 平台校验符号，
        // 首次未带 TLS 框架链接报 Undefined symbols 时自动补挂 3 个框架重试一次。
        if cfg!(target_os = "macos") && !output.status.success() && !macos_tls && !gui {
            let stderr_first = String::from_utf8_lossy(&output.stderr);
            if stderr_first.contains("Undefined symbols")
                && (stderr_first.contains("_CF")
                    || stderr_first.contains("_Sec")
                    || stderr_first.contains("_SC"))
            {
                command = build_link_cmd(true)?;
                output = command.output().map_err(CompilerError::Io)?;
            }
        }

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let cmd_str = command
                .get_args()
                .map(|arg| format!("\"{}\"", arg.to_string_lossy()))
                .collect::<Vec<_>>()
                .join(" ");
            return Err(CompilerError::Codegen(format!(
                "链接失败: {}\nCommand: clang {}\nStdout: {}\nStderr: {}",
                stderr, cmd_str, stdout, stderr
            )));
        }

        // On Unix-like systems, ensure the executable has execute permissions
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = std::fs::metadata(executable_path).map_err(CompilerError::Io)?;
            let mut permissions = metadata.permissions();
            // Set executable permission (0o755 = rwxr-xr-x)
            permissions.set_mode(0o755);
            std::fs::set_permissions(executable_path, permissions).map_err(CompilerError::Io)?;
        }

        Ok(())
    }

    /// 找交叉构建的 Linux 运行时归档 libqi_runtime.a。
    /// 设了 QI_RUNTIME_LIB_LINUX 就用它；否则在 workspace 下
    /// qi-runtime/target/<triple>/{debug,release}/libqi_runtime.a 找，最后看下载缓存。
    fn find_linux_runtime_library(&self) -> Option<PathBuf> {
        if let Some(path) = std::env::var_os("QI_RUNTIME_LIB_LINUX") {
            return Some(PathBuf::from(path)).filter(|p| p.is_file());
        }
        // qilang/target/debug/qi → 上溯到 qilang
        let exe = std::env::current_exe().ok()?;
        let workspace = exe.parent()?.parent()?.parent()?;
        // --release-runtime 时优先 release（更小的部署二进制），否则优先 debug（开发更快）。
        let profiles: [&str; 2] = if self.config.release_runtime {
            ["release", "debug"]
        } else {
            ["debug", "release"]
        };
        profiles
            .iter()
            .map(|profile| {
                workspace
                    .join("qi-runtime/target")
                    .join(self.rust_target_triple())
                    .join(profile)
                    .join("libqi_runtime.a")
            })
            .find(|p| p.is_file())
            .or_else(|| runtime_download::cached(&self.target_arch()))
    }

    /// Everything needed to link a Linux program from another system, or one error that
    /// lists all that is missing. Returns the runtime archive, downloading it if needed.
    fn linux_cross_runtime(&self) -> Result<PathBuf, CompilerError> {
        let arch = self.target_arch();
        let runtime = self.find_linux_runtime_library();
        let has_zig = crate::build_cache::find_on_path("zig").is_some();
        let downloadable = runtime.is_none()
            && std::env::var_os("QI_RUNTIME_LIB_LINUX").is_none()
            && runtime_download::is_published(&arch);
        let mut download_error = None;
        if has_zig {
            if let Some(runtime) = runtime {
                return Ok(runtime);
            }
            if downloadable {
                match runtime_download::download(&arch) {
                    Ok(runtime) => return Ok(runtime),
                    Err(e) => download_error = Some(e),
                }
            }
        }
        let mut message = format!("编译 Linux {arch} 程序还缺：");
        if !has_zig {
            message.push_str("\n  · zig（负责链接）—— 安装：https://ziglang.org/download/");
            if cfg!(target_os = "macos") {
                // The Homebrew package also installs llvm@22, whose settings can break
                // the linking of Homebrew's main clang.
                message.push_str("（推荐），或 brew install zig");
            }
        }
        // Without zig nothing was downloaded yet; that happens by itself next time.
        if runtime.is_none() && (has_zig || !downloadable) {
            match std::env::var("QI_RUNTIME_LIB_LINUX") {
                Ok(path) => message.push_str(&format!(
                    "\n  · Linux 版运行时 —— QI_RUNTIME_LIB_LINUX 指向的文件不存在：{path}"
                )),
                Err(_) => {
                    let triple = self.rust_target_triple();
                    message.push_str("\n  · Linux 版运行时 libqi_runtime.a");
                    let reason = download_error
                        .unwrap_or_else(|| format!("奇语没有发布 {arch} 版，需要自己构建"));
                    message.push_str(&format!(" —— {reason}"));
                    message.push_str(&format!(
                        "\n    在奇语源码的 qi-runtime/ 目录里构建：\n      \
                         cargo install cargo-zigbuild\n      \
                         rustup target add {triple}\n      \
                         cargo zigbuild --release --target {triple}\n    \
                         已经有了就用环境变量 QI_RUNTIME_LIB_LINUX 指向它"
                    ));
                }
            }
        }
        Err(CompilerError::Diagnosed(message))
    }

    /// 要链接的运行时归档比 qi-runtime 源码还旧时提醒一句。
    ///
    /// qi-runtime **不是 workspace 成员**（有自己的 target/），在仓库根跑
    /// `cargo build` 根本编不到它。于是「改了 runtime → 重新构建 → 测试」这条路很容易
    /// 断在中间：链进去的还是上一次的归档，不报错、只是行为对不上，极难查
    /// （踩过一次：WS 客户端的 bug 修完测了半天没反应）。
    ///
    /// 只在看得见源码树时提醒，发布包/普通用户不受影响。QI_NO_STALE_WARN=1 可关。
    fn warn_stale_archive(archive: &std::path::Path) {
        if std::env::var("QI_NO_STALE_WARN").is_ok() {
            return;
        }
        // 一个进程只查一次：构建缓存算键时要找一遍归档，链接时又找一遍，
        // 别把同一条警告打两遍（也省一次递归扫 qi-runtime/src）。
        static CHECKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if CHECKED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        // 从当前目录往上找 qi-runtime/src
        let Ok(mut dir) = std::env::current_dir() else {
            return;
        };
        let source_dir = loop {
            let p = dir.join("qi-runtime/src");
            if p.is_dir() {
                break Some(p);
            }
            if !dir.pop() {
                break None;
            }
        };
        let Some(source_dir) = source_dir else {
            return;
        };
        let get_time = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let Some(t_archive) = get_time(archive) else {
            return;
        };
        // 递归看有没有 .rs 比归档新
        fn has_newer_source_file(dir: &std::path::Path, baseline: std::time::SystemTime) -> bool {
            let Ok(elem_item) = std::fs::read_dir(dir) else {
                return false;
            };
            for entry in elem_item.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    if has_newer_source_file(&p, baseline) {
                        return true;
                    }
                } else if p.extension().is_some_and(|e| e == "rs") {
                    if let Ok(t) = std::fs::metadata(&p).and_then(|m| m.modified()) {
                        if t > baseline {
                            return true;
                        }
                    }
                }
            }
            false
        }

        if has_newer_source_file(&source_dir, t_archive) {
            eprintln!(
                "警告: qi-runtime 源码比要链接的归档新，链进去的是旧运行时。\n\
             \x20 归档: {}\n\
             \x20 qi-runtime 不在 workspace 里，仓库根的 cargo build 编不到它。\n\
             \x20 跑 qi/scripts/同步本地构建.sh（或 cd qi-runtime && cargo build --release）。",
                archive.display()
            );
        }
    }

    /// Internal implementation with visited set to prevent infinite recursion
    fn parse_and_collect_modules_internal(
        &self,
        file_path: &PathBuf,
        module_registry: &mut crate::semantic::module::ModuleRegistry,
        compiled_modules: &mut std::collections::HashMap<PathBuf, crate::parser::ast::AstNode>,
        visited: &mut CollectState,
    ) -> Result<(), CompilerError> {
        // 结果都进 compiled_modules；不再把整棵 AST 克隆一份返回 —— 原先每次
        // 碰到已解析过的模块都深拷贝一遍它的 AST 再丢掉，包越大越亏。
        // 规范化路径：同一个文件可能经由符号链接（如 qi_packages/Web -> qi-web）
        // 以两种不同路径被解析到。若按原始路径做 key，会把同一模块编译两次，
        // 链接时报数百个 duplicate symbol。canonicalize 后两条路径塌缩成同一 key。
        // 虚拟路径（<标准库>/X.qi）不落盘，canonicalize 会把它当相对路径解成
        // cwd 下的实体路径 —— 那样 key 会随**调用编译器时的工作目录**变，同一个
        // 标准库模块在不同目录下编译得到不同 key，去重失效、重复符号。
        let canonical = if crate::qi_stdlib::is_virtual_path(file_path) {
            file_path.clone()
        } else {
            std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.clone())
        };
        let file_path = &canonical;

        // Prevent infinite recursion
        if visited.visited.contains(file_path) {
            return Ok(());
        }

        // Check if already compiled
        if compiled_modules.contains_key(file_path) {
            return Ok(());
        }

        // Mark as visited to prevent cycles
        visited.visited.insert(file_path.clone());

        // Read and parse the file
        // 嵌入式标准库模块没有真实文件，源码从二进制里的内置表取（见 标准库qi.rs）。
        let source_code = match crate::qi_stdlib::virtual_path_source(file_path) {
            Some(src) => src,
            None => std::fs::read_to_string(file_path).map_err(CompilerError::Io)?,
        };
        let digest = sha256_hex(source_code.as_bytes());
        // 摘要先记下：跳过的副本一旦改动，构建缓存也得失效
        visited
            .source_digests
            .insert(file_path.clone(), digest.clone());
        if let Some(key) = installed_copy_key(file_path, &digest) {
            if !visited.installed_files.insert(key) {
                return Ok(());
            }
        }

        // 直接 parse_source。以前这里先跑一遍 src/lexer 产 token、再由
        // parse_with_source 把 token 重组回字符串交给 parse_source ——
        // 一趟恒等变换，见 lexer/mod.rs 的模块文档。
        let parser = crate::parser::Parser::new();
        let mut program = parser.parse_source(&source_code).map_err(|e| {
            CompilerError::Parse(format!("{}\n  （文件：{}）", e, file_path.display()))
        })?;
        // 解析器只见到字符串，文件名在这儿补 —— 私有函数按文件消歧要用它
        program.source_path = Some(file_path.display().to_string());

        // Register current module
        let module_name = file_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();

        let module = crate::semantic::module::Module {
            name: module_name.clone(),
            path: file_path.clone(),
            package_name: program.package_name.clone(),
            exports: module_registry.extract_exports(&program),
            imports: program
                .imports
                .iter()
                .map(|imp| crate::semantic::module::Import {
                    module_path: imp.module_path.clone(),
                    items: imp.items.clone(),
                    alias: imp.alias.clone(),
                })
                .collect(),
        };

        module_registry.register_module(module);

        // FIXED: Auto-discovery with improved conflict handling
        if let Some(package_name) = &program.package_name {
            self.discover_and_parse_same_package_files_fixed(
                file_path,
                package_name,
                module_registry,
                compiled_modules,
                visited,
            )?;
        }

        // Process imports
        for import_stmt in &program.imports {
            // 标准库：先看有没有 qi 实现，有就当普通模块编译进来；没有才是纯 FFI
            // 内建（老行为，不解析任何文件）。见 标准库qi.rs。
            let is_stdlib = import_stmt.module_path.first().map(|s| s.as_str()) == Some("标准库");
            if is_stdlib {
                if let Some(mod_name) = import_stmt.module_path.get(1) {
                    if crate::qi_stdlib::source(mod_name).is_some() {
                        self.parse_and_collect_modules_internal(
                            &crate::qi_stdlib::virtual_path(mod_name),
                            module_registry,
                            compiled_modules,
                            visited,
                        )?;
                    }
                }
                continue;
            }

            let import_path =
                self.resolve_import_path_cached(file_path, &import_stmt.module_path, visited)?;

            // Recursively parse imported module
            self.parse_and_collect_modules_internal(
                &import_path,
                module_registry,
                compiled_modules,
                visited,
            )?;

            // 包子模块导入（`导入 Web.元信息::{...}`，module_path.len() >= 2 且首段是包名）：
            // 额外加载该包的入口模块（Web.qi），让它的 `公开 导入` 把整个包的模块拉齐。
            // 否则只有 discover_and_parse_same_package_files_fixed 能带出同包文件，而它只
            // 收「无 import」的零散文件 —— 引用了其它模块结构体的文件（如 配置.qi 用 应用）
            // 会被带进来、但定义 应用 的 请求.qi（有 import）不会，导致 应用 未注册、
            // codegen 报「不是结构体」。包按整体编译单元加载才一致（与 `导入 Web::{...}` 同）。
            let first = import_stmt.module_path.first().map(|s| s.as_str());
            let is_relative = matches!(first, Some(".") | Some(".."));
            if !is_relative && import_stmt.module_path.len() >= 2 {
                if let Some(pkg) = first {
                    if let Ok(pkg_entry) =
                        self.resolve_import_path_cached(file_path, &[pkg.to_string()], visited)
                    {
                        if pkg_entry != import_path {
                            self.parse_and_collect_modules_internal(
                                &pkg_entry,
                                module_registry,
                                compiled_modules,
                                visited,
                            )?;
                        }
                    }
                }
            }
        }

        // Store the compiled AST
        compiled_modules.insert(
            file_path.clone(),
            crate::parser::ast::AstNode::Program(program),
        );

        Ok(())
    }

    /// resolve_import_path 的单次编译内缓存。
    ///
    /// 解析结果只取决于导入方**所在目录**（往上找 qi.toml / 工作区文件 / qi_packages）
    /// 和模块路径，编译期间文件系统不变。原先每条导入语句都重新往上走一遍目录、
    /// 重读重解析 qi.toml 和工作区 toml —— 包里几十个文件各自 `导入 Web.xxx`，
    /// 家庭待办一次编译光这一项就一百多毫秒，比解析全部源码还慢。
    fn resolve_import_path_cached(
        &self,
        current_file: &std::path::Path,
        module_path: &[String],
        state: &mut CollectState,
    ) -> Result<PathBuf, CompilerError> {
        let dir = current_file
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .to_path_buf();
        let key = (dir, module_path.to_vec());
        if let Some(Some(hit)) = state.resolved_imports.get(&key) {
            return Ok(hit.clone());
        }
        // 失败不走缓存：重新解析一遍拿原样的报错（失败本来就要终止编译）
        let result = self.resolve_import_path(current_file, module_path);
        state
            .resolved_imports
            .insert(key, result.as_ref().ok().cloned());
        result
    }

    /// Resolve import path with support for third-party packages
    pub fn resolve_import_path(
        &self,
        current_file: &std::path::Path,
        module_path: &[String],
    ) -> Result<PathBuf, CompilerError> {
        let parent_dir = current_file
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));

        // Check if this is an explicit relative path (starts with . or ..)
        let is_explicit_relative =
            !module_path.is_empty() && (module_path[0] == "." || module_path[0] == "..");

        // 1. Handle explicit relative paths with . and ..
        if is_explicit_relative {
            let mut import_path = parent_dir.to_path_buf();

            // Process each component, handling . and .. specially
            for (i, component) in module_path.iter().enumerate() {
                match component.as_str() {
                    "." => {
                        // Current directory - do nothing
                        continue;
                    }
                    ".." => {
                        // Parent directory - pop the last component
                        import_path.pop();
                    }
                    _ => {
                        // Regular component
                        // If this is the last component, it's the module name
                        if i == module_path.len() - 1 {
                            // Try module_name.qi first
                            let simple_path = import_path.join(format!("{}.qi", component));
                            if simple_path.exists() {
                                return Ok(simple_path);
                            }
                            // Try module_name/module_name.qi (package structure)
                            let package_path = import_path
                                .join(component)
                                .join(format!("{}.qi", component));
                            if package_path.exists() {
                                return Ok(package_path);
                            }
                            // If neither exists, return error
                            return Err(CompilerError::Io(std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                format!(
                                    "无法找到相对路径导入的模块: {} (尝试了 {}.qi 和 {}/{}.qi)",
                                    module_path.join("/"),
                                    simple_path.display(),
                                    import_path.join(component).display(),
                                    component
                                ),
                            )));
                        } else {
                            // Intermediate directory component
                            import_path.push(component);
                        }
                    }
                }
            }
        }

        // 1.5. Try package-internal submodule paths such as Web.控制器 -> <package_root>/控制器.qi
        if !module_path.is_empty() {
            if let Ok(Some(package_manifest)) =
                crate::package::ResolvedPackageManifest::discover(current_file)
            {
                if let Some(package_name) = package_manifest.package_name() {
                    if module_path.first().map(|s| s.as_str()) == Some(package_name) {
                        if let Some(package_path) =
                            package_manifest.resolve_module_path(package_name, module_path)
                        {
                            return Ok(package_path);
                        }
                    }
                }
            }
        }

        // 1.6. Project qi.toml declared dependencies: import 首段 == 依赖别名。
        // 远程依赖（github/任意 git/详细表 git）从本地缓存解析，编译期绝不联网；
        // 缓存缺失时直接报错提示先运行 qi get。
        if let Some(result) = self.resolve_manifest_declared_dependency(current_file, module_path) {
            return result;
        }

        if module_path.len() > 1 {
            if let Some(package_path) =
                self.resolve_package_internal_module_path(current_file, module_path)
            {
                return Ok(package_path);
            }
        }

        // 2. Try relative path import (current directory first) - for non-explicit paths
        let mut import_path = parent_dir.to_path_buf();
        for component in module_path {
            import_path.push(component);
        }
        import_path.set_extension("qi");
        if import_path.exists() {
            return Ok(import_path);
        }

        // 3. Try pattern: module_name.qi in current directory
        if module_path.len() == 1 {
            let simple_path = parent_dir.join(format!("{}.qi", module_path[0]));
            if simple_path.exists() {
                return Ok(simple_path);
            }
        }

        // 4. Try package directory structure: module_name/module_name.qi
        if module_path.len() == 1 {
            let package_dir_path = parent_dir.join(&module_path[0]);
            let package_entry_path = package_dir_path.join(format!("{}.qi", module_path[0]));
            if package_entry_path.exists() {
                return Ok(package_entry_path);
            }
        }

        // 4.5 项目根：最近的 qi.toml 所在目录（含其 [源码] 目录）。让 `测试/`、
        //     `工具/` 这类子目录里的文件也能 `导入 标记;` 拿到项目根的 标记.qi。
        //     排在同目录（2-4）之后 —— 离得近的赢；排在工作区覆盖 / 第三方包
        //     之前 —— 跟同目录查找同一个理由：自己项目里的模块不该被外面同名包
        //     劫持。边界见 package::project_root（只认最近的一个 qi.toml，不出仓库）。
        if !module_path.is_empty() {
            if let Some(manifest) = crate::package::project_root(current_file) {
                if let Some(path) = manifest.resolve_module_path("", module_path) {
                    if resolve_trace() {
                        eprintln!(
                            "[包解析] `{}` ← 项目根 {}",
                            module_path.join("."),
                            path.display()
                        );
                    }
                    return Ok(path);
                }
            }
        }

        // 5. Try third-party package paths (QI_PACKAGES_PATH environment variable)
        if !module_path.is_empty() {
            // 5.0 工作区覆盖（仓库根的 qi工作区.toml 的 [覆盖]）：别名 → 本地目录。
            // 它就是来顶掉下面那套祖先目录扫描的 —— 一样能让 monorepo 里的包互相
            // 引用，但命中谁写在文件里，不是编译器翻遍每一级的每个子目录猜的。
            //
            // **位置很要紧**：必须排在包内子模块（1.5）和相对路径（2-4）**之后**。
            // 放前面会闯同一个祸：`Pkg.qi` 里的 `公开 导入 注册中心` 指的是它自己
            // 包内的 注册中心.qi，一旦覆盖表里也有个叫「注册中心」的包（qi-registry
            // 就是），包内模块就被劫持，编译器读到另一个包，报一堆「未定义的函数」。
            // 我第一版就是放在 1.55 才发现的。覆盖是**包**查找，不是模块查找。
            if let Some(alias) = module_path.first() {
                if let Some(root) = crate::package::workspace_override(current_file, alias) {
                    if let Ok(Some(manifest)) =
                        crate::package::ResolvedPackageManifest::discover(&root)
                    {
                        if let Some(path) = manifest.resolve_module_path(alias, module_path) {
                            if resolve_trace() {
                                eprintln!("[包解析] `{}` ← 工作区覆盖 {}", alias, path.display());
                            }
                            return Ok(path);
                        }
                    }
                }
            }

            // 祖先目录扫描（从当前文件往上每一级、把每一级所有子目录都翻一遍
            // 找同名包）在 2026.09.12-2 里默认关闭、留了 QI_LEGACY_RESOLVE 过渡，
            // 现在整个删掉。它排在 QI_PACKAGES_PATH 之前又完全静默，是「改了库
            // 却没生效」那一整类问题的根。要在 monorepo 里让包互相引用，用仓库根
            // 的 qi工作区.toml 的 [覆盖]。

            // QI_PACKAGES_PATH 支持 PATH 式多路径（Unix `:`、Windows `;`），按序
            // 先到先得。以前整串被当**一个目录名**：拼了 "a:b" 的调用方所有包
            // 全 miss，报「无法找到导入模块」——本地被祖先扫描兜住看不出来，
            // 独立 checkout 的 CI 才炸（qi-harness service persistence 踩的）。
            // split_paths 对不含分隔符的单路径原样返回，旧用法行为不变。
            if let Ok(package_root) = std::env::var("QI_PACKAGES_PATH") {
                for packages_root in std::env::split_paths(&package_root) {
                    if packages_root.as_os_str().is_empty() {
                        continue;
                    }
                    if let Some(package_path) =
                        self.resolve_package_path_from_root(&packages_root, module_path)
                    {
                        return Ok(package_path);
                    }
                }
            }

            // 6. Try default third-party package locations
            let mut default_package_paths = vec![
                // Current directory packages
                std::env::current_dir().unwrap().join("qi_packages"),
                // Home directory packages
                dirs::home_dir().unwrap().join(".qi").join("packages"),
                // System-wide packages
                std::path::Path::new("/usr/local/lib/qi/packages").to_path_buf(),
            ];

            // Also search ancestor directories of the source file for qi_packages
            // This allows third-party packages in a project root to be found from any subdirectory
            let mut ancestor = parent_dir.to_path_buf();
            loop {
                let candidate = ancestor.join("qi_packages");
                if candidate.is_dir() {
                    default_package_paths.push(candidate);
                }
                if !ancestor.pop() {
                    break;
                }
            }

            for packages_root in default_package_paths {
                if let Some(package_path) =
                    self.resolve_package_path_from_root(&packages_root, module_path)
                {
                    return Ok(package_path);
                }
            }
        }

        // 2.0 起祖先目录扫描没了，「找不到包」会比以前常见，所以这条报错必须
        // 直接说出下一步该做什么，而不是「尝试了相对路径、包目录结构和第三方包路径」。
        let alias = module_path.first().cloned().unwrap_or_default();
        let mut hint = format!("无法找到导入模块: {}", module_path.join("."));
        hint.push_str("\n找过这些地方：");
        hint.push_str(&format!("\n  · 相对 {}", parent_dir.display()));
        match crate::package::project_root(current_file) {
            Some(m) => hint.push_str(&format!(
                "\n  · 项目根 {}（最近的 qi.toml 所在目录）",
                m.root_dir.display()
            )),
            None => hint.push_str(
                "\n  · 项目根（没查：从这里往上到仓库根都没有 qi.toml，或文件本身就在项目根）",
            ),
        }
        hint.push_str(&format!(
            "\n  · 本项目 qi.toml 的 [依赖] / [开发依赖] 里名为 `{}` 的条目",
            alias
        ));
        match crate::package::nearest_workspace_file(current_file) {
            Some(ws) => hint.push_str(&format!(
                "\n  · 工作区 {} 的 [覆盖]（里面没有 `{}`）",
                ws.display(),
                alias
            )),
            None => {
                hint.push_str("\n  · 工作区 qi工作区.toml 的 [覆盖]（往上每一级都没有这个文件）")
            }
        }
        hint.push_str("\n  · QI_PACKAGES_PATH、./qi_packages、~/.qi/packages");
        // 文件其实就在上面几级目录里（典型：测试/xx.qi 想导入项目根的模块，但项目
        // 没有 qi.toml）—— 直接告诉用户两种写法，而不是让他去配工作区。
        if let Some((levels, found_path)) = same_name_module_in_parent_dir(parent_dir, module_path)
        {
            let prefix = "../".repeat(levels);
            let rel_notation = format!("导入 {}{};", prefix, module_path.join("/"));
            match crate::package::project_root(current_file) {
                // 有项目根还没找到 = 那个文件在项目根外面：项目根查找不越界，只能显式写
                Some(m) => hint.push_str(&format!(
                    "\n\n在项目根 {} 之外找到了 {}。项目根查找不会越过 qi.toml 所在目录，\n要用它请写相对导入 `{}`",
                    m.root_dir.display(),
                    found_path.display(),
                    rel_notation
                )),
                None => hint.push_str(&format!(
                    "\n\n在上级目录找到了 {}：\n  · 写成相对导入 `{}`\n  · 或者在项目根放一个 qi.toml（`[包]` 下写 `名称 = \"…\"`），子目录里就能直接 `导入 {};`",
                    found_path.display(),
                    rel_notation,
                    module_path.join(".")
                )),
            }
        }
        hint.push_str(&format!(
            "\n\n怎么办：本地源码就在同一个仓库里 → 在仓库根的 qi工作区.toml 写 `[覆盖]` 下 `{} = \"./目录\"`；",
            alias
        ));
        hint.push_str(&format!(
            "\n         来自注册中心 → qi.toml 里 `[依赖] {} = \"版本\"` 再 `qi 包 安装`。",
            alias
        ));
        hint.push_str("\n         （QI_RESOLVE_TRACE=1 可以看到每个导入实际读了哪个文件）");
        Err(CompilerError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            hint,
        )))
    }

    /// 解析项目 qi.toml 中声明的远程依赖（import 首段 == 依赖别名）。
    ///
    /// 返回 `None` 表示与本步骤无关（无清单 / 别名不匹配），继续走后续解析链；
    /// 返回 `Some(Err(..))` 表示确定是声明过的依赖但无法解析（远程缓存缺失 →
    /// 提示先运行 qi get；本地路径写歪 → 指出是路径不存在还是包对不上）。
    fn resolve_manifest_declared_dependency(
        &self,
        current_file: &std::path::Path,
        module_path: &[String],
    ) -> Option<Result<PathBuf, CompilerError>> {
        let alias = module_path.first()?;

        // 工作区覆盖压过声明的依赖 —— 「覆盖」的语义就是「别用声明的那个版本，
        // 用我指的这份本地源码」（同 Cargo 的 [patch] / Go 的 replace）。这里
        // 让路，交给后面的 5.0 去解析。
        //
        // 覆盖**不能**直接提到这里做：它得排在包内子模块与相对路径之后，否则
        // 会劫持包自己的模块（`Pkg.qi` 里的 `公开 导入 注册中心` 撞上覆盖表里
        // 的 qi-registry）。所以是「这里让路 + 那边解析」两步。
        //
        // 不这么做的话：qi-pkg 声明了 `[开发依赖] CLI = "版本"`，即便工作区
        // 覆盖指着隔壁的 qi-cli 源码，也会先撞上「注册中心依赖尚未安装」——
        // 2026.09.12-1 的发布流程就是这么红的。
        if crate::package::workspace_override(current_file, alias).is_some() {
            return None;
        }

        let manifest = crate::package::ResolvedPackageManifest::discover(current_file)
            .ok()
            .flatten()?;
        let dependency = manifest.dependency_entry(alias)?;

        let spec = match dependency.source() {
            Ok(crate::package::DependencySource::Remote(spec)) => spec,
            // 本地路径依赖按声明的路径解析。声明失败时不立即判死：老工程里
            // 「包恰好躺在某级祖先目录下」曾是唯一能跑通的路子（那时这条声明
            // 根本没参与解析），留一层祖先扫描兜底免得升级即炸；兜底也不中，
            // 才报路径级别的具体原因，而不是笼统的「哪儿都没找到」。
            Ok(crate::package::DependencySource::LocalPath(declared)) => {
                return Some(
                    // 路径写歪了就直接报原因。以前这里会**偷偷回退到祖先目录扫描**，
                    // 于是一个指错地方的 [依赖] 路径照样能编过 —— 你以为在用声明的
                    // 那份，其实读的是祖先路径上某个同名副本。
                    manifest
                        .resolve_local_dependency_module(alias, &declared, module_path)
                        .map_err(|reason| {
                            CompilerError::Io(std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                reason.message(alias, &manifest.manifest_path, module_path),
                            ))
                        }),
                );
            }
            // 注册中心依赖装在 <项目根>/qi_packages/<别名>/（扁平安装）。
            // 这里必须显式处理：默认解析链第 5 步扫的是 QI_PACKAGES_PATH 与祖先
            // 目录里的**直接子目录**，qi_packages/<别名> 是孙子层，扫不到。
            Ok(crate::package::DependencySource::Registry { version }) => {
                let package_root = manifest.registry_package_dir(alias);
                if !package_root.is_dir() {
                    return Some(Err(CompilerError::Io(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!(
                            "注册中心依赖 `{}` = \"{}\" 尚未安装。\n  预期位置: {}\n  请先在项目目录运行: qi 包 安装",
                            alias,
                            version,
                            package_root.display()
                        ),
                    ))));
                }

                let dep_manifest = crate::package::ResolvedPackageManifest::load_dir(&package_root)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| crate::package::ResolvedPackageManifest {
                        manifest_path: package_root.join("qi.toml"),
                        root_dir: package_root.clone(),
                        manifest: Default::default(),
                    });

                // 装好的版本跟 qi.toml 写的对不上，说明改了 qi.toml 还没重装。
                // 不拦下来的话，编译用的是旧代码，报错会指向完全不相干的地方。
                if let Some(marker) = crate::package::install::read_marker(&package_root) {
                    if marker.version != version {
                        return Some(Err(CompilerError::Io(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            format!(
                                "注册中心依赖 `{}` 已装的是 {}，qi.toml 要的是 {}。\n  请运行: qi 包 安装",
                                alias, marker.version, version
                            ),
                        ))));
                    }
                }

                return Some(
                    dep_manifest
                        .resolve_module_path(alias, module_path)
                        .ok_or_else(|| {
                            CompilerError::Io(std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                format!(
                                    "注册中心依赖 `{}` 已装于 {}，但找不到模块 {}（检查包内文件名或其 qi.toml 的 [源码] 配置）",
                                    alias,
                                    package_root.display(),
                                    module_path.join(".")
                                ),
                            ))
                        }),
                );
            }
            Err(message) => {
                return Some(Err(CompilerError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "qi.toml 中依赖 `{}` 配置有误: {} ({})",
                        alias,
                        message,
                        manifest.manifest_path.display()
                    ),
                ))));
            }
        };

        let package_root = spec.package_root();
        if !package_root.is_dir() {
            return Some(Err(CompilerError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "远程依赖 `{}`（{}）尚未拉取到本地缓存。\n  预期缓存位置: {}\n  请先在项目目录运行: qi get",
                    alias,
                    spec.coordinate(),
                    package_root.display()
                ),
            ))));
        }

        // 优先用包自己的 qi.toml（只认缓存目录本身，不向上查找）；
        // 没有清单时退化为默认布局（<别名>.qi / <仓库名>.qi / 子模块 .qi）。
        let dep_manifest = crate::package::ResolvedPackageManifest::load_dir(&package_root)
            .ok()
            .flatten()
            .unwrap_or_else(|| crate::package::ResolvedPackageManifest {
                manifest_path: package_root.join("qi.toml"),
                root_dir: package_root.clone(),
                manifest: Default::default(),
            });

        let resolved = dep_manifest
            .resolve_module_path(alias, module_path)
            .or_else(|| {
                if module_path.len() == 1 {
                    let candidate = package_root.join(format!("{}.qi", spec.repo));
                    candidate.exists().then_some(candidate)
                } else {
                    None
                }
            });

        match resolved {
            Some(path) => Some(Ok(path)),
            None => Some(Err(CompilerError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "远程依赖 `{}` 已缓存于 {}，但找不到模块 {}（检查包内文件名或 qi.toml 的 [源码] 配置）",
                    alias,
                    package_root.display(),
                    module_path.join(".")
                ),
            )))),
        }
    }

    fn resolve_package_internal_module_path(
        &self,
        current_file: &std::path::Path,
        module_path: &[String],
    ) -> Option<PathBuf> {
        let package_name = module_path.first()?;
        let mut ancestor = current_file.parent()?.to_path_buf();

        loop {
            let entry_file = ancestor.join(format!("{}.qi", package_name));
            let matches_package_root = ancestor
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name == package_name)
                .unwrap_or(false);

            if matches_package_root && entry_file.exists() {
                let package_dir = ancestor;
                let submodule_path =
                    self.resolve_submodule_path_in_package(&package_dir, &module_path[1..]);
                if let Some(path) = submodule_path {
                    return Some(path);
                }
                break;
            }

            if !ancestor.pop() {
                break;
            }
        }

        None
    }

    fn resolve_package_path_from_root(
        &self,
        packages_root: &std::path::Path,
        module_path: &[String],
    ) -> Option<PathBuf> {
        let package_name = module_path.first()?;
        let package_dir = packages_root.join(package_name);
        if !package_dir.is_dir() {
            return None;
        }

        if module_path.len() == 1 {
            let package_entry = package_dir.join(format!("{}.qi", package_name));
            if package_entry.exists() {
                return Some(package_entry);
            }
            return None;
        }

        self.resolve_submodule_path_in_package(&package_dir, &module_path[1..])
    }

    fn resolve_submodule_path_in_package(
        &self,
        package_dir: &std::path::Path,
        submodule_parts: &[String],
    ) -> Option<PathBuf> {
        if submodule_parts.is_empty() {
            return None;
        }

        let mut flat_path = package_dir.to_path_buf();
        for part in submodule_parts {
            flat_path.push(part);
        }
        flat_path.set_extension("qi");
        if flat_path.exists() {
            return Some(flat_path);
        }

        if submodule_parts.len() == 1 {
            let nested_name = &submodule_parts[0];
            let nested_entry = package_dir
                .join(nested_name)
                .join(format!("{}.qi", nested_name));
            if nested_entry.exists() {
                return Some(nested_entry);
            }
        }

        None
    }

    /// FIXED VERSION: Discover and parse same-package files without causing external function conflicts
    fn discover_and_parse_same_package_files_fixed(
        &self,
        entry_file: &PathBuf,
        package_name: &str,
        module_registry: &mut crate::semantic::module::ModuleRegistry,
        compiled_modules: &mut std::collections::HashMap<PathBuf, crate::parser::ast::AstNode>,
        visited: &mut CollectState,
    ) -> Result<(), CompilerError> {
        // 嵌入式标准库模块没有真实目录，同包自动发现无从谈起（也不需要 ——
        // 一个标准库模块就是一个文件）。不早退的话这里会去 read_dir 一个
        // 叫 `<标准库>` 的目录，报 os error 2，而错误信息里连文件名都没有。
        if crate::qi_stdlib::is_virtual_path(entry_file) {
            return Ok(());
        }

        // Only auto-discover files that don't have imports to avoid conflicts
        // This is a conservative approach to prevent external function declaration issues
        let dir = entry_file
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));

        // 同一目录、同一包名只扫一遍。原先包里**每个**带包声明的文件都把整个
        // 目录的 .qi 读一遍 —— 一个几十个文件的包就是 N² 次读文件（家庭待办
        // 编译时光这一项就占前端时间的四成）。第二次扫描必然是空操作：第一次
        // 扫到的合格文件都已进了 visited（出错则整个编译已经失败返回）。
        if !visited
            .scanned_package_dirs
            .insert((dir.to_path_buf(), package_name.to_string()))
        {
            return Ok(());
        }

        let entries = std::fs::read_dir(dir).map_err(CompilerError::Io)?;

        for entry in entries {
            let entry = entry.map_err(CompilerError::Io)?;
            let path = entry.path();

            // Skip directories and non-.qi files
            if path.is_dir() || path.extension().and_then(|s| s.to_str()) != Some("qi") {
                continue;
            }

            // Skip the entry file itself
            if path == *entry_file {
                continue;
            }

            // Only auto-include files that:
            // 1. Belong to the same package
            // 2. Have no main function (to avoid duplicate main symbols)
            // 3. Have no imports (to avoid external function conflicts)
            if let Ok(source_code) = std::fs::read_to_string(&path) {
                if let Ok(Some(file_package_name)) = self.extract_package_info(&source_code) {
                    if file_package_name == package_name {
                        let has_main_function = source_code.contains("函数 入口");
                        let has_imports = source_code.contains("导入 ");

                        // Only auto-include pure utility files with no imports and no main function
                        if !has_main_function
                            && !has_imports
                            && !compiled_modules.contains_key(&path)
                        {
                            self.parse_and_collect_modules_internal(
                                &path,
                                module_registry,
                                compiled_modules,
                                visited,
                            )?;
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// Extract package name from source code without full parsing
    fn extract_package_info(&self, source_code: &str) -> Result<Option<String>, CompilerError> {
        // Simple extraction: look for "包 <name>;" pattern
        for line in source_code.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("包") {
                // Find the package declaration
                let rest = trimmed.strip_prefix("包").unwrap_or("").trim();
                if let Some((name_part, _)) = rest.split_once(';') {
                    let name = name_part.trim().to_string();
                    return Ok(Some(name));
                }
                // Try Chinese semicolon
                if let Some((name_part, _)) = rest.split_once('；') {
                    let name = name_part.trim().to_string();
                    return Ok(Some(name));
                }
            }
        }
        Ok(None) // No package declaration found
    }
}

/// Result of a compilation operation
#[derive(Debug, Clone)]
pub struct CompilationResult {
    /// Path to the generated executable
    pub executable_path: PathBuf,
    /// Paths to generated LLVM IR files (.ll)
    pub ir_paths: Vec<PathBuf>,
    /// Paths to generated object files (.o)
    pub object_paths: Vec<PathBuf>,
    /// Compilation duration in milliseconds
    pub duration_ms: u64,
    /// Warnings generated during compilation
    pub warnings: Vec<String>,
}

/// Compilation error types
#[derive(Debug, thiserror::Error)]
pub enum CompilerError {
    /// Lexical analysis error
    #[error("词法错误: {0}")]
    Lexical(String),
    /// Parsing error
    #[error("解析错误: {0}")]
    Parse(String),
    /// Semantic analysis error
    #[error("语义错误: {0}")]
    Semantic(String),
    /// Code generation error
    #[error("代码生成错误: {0}")]
    Codegen(String),
    /// 用户代码里的普通错误（类型检查 / 语法检查没过）：诊断行已经逐条打印过，
    /// 这里只是收尾的汇总句 —— 不加「代码生成错误」前缀，那会让人以为编译器坏了。
    #[error("{0}")]
    Diagnosed(String),
    /// I/O error
    #[error("输入/输出错误: {0}")]
    Io(#[from] std::io::Error),
}
