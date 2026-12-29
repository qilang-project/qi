//! Build script for Qi compiler —— 只做一件事：跑 LALRPOP 生成语法分析器。
//!
//! 以前这里还编 src/runtime 的 syscalls.c、并把 libqi_gui.a 链进编译器自己。
//! 两件都随 src/runtime 一起废了：运行时符号由 qi-runtime 归档提供给**生成的程序**，
//! 编译器本身不需要任何运行时或 GUI 符号。

fn main() {
    println!("cargo:rerun-if-changed=src/lexer/");
    println!("cargo:rerun-if-changed=src/parser/");
    emit_qi_stdlib_table();
    emit_version();

    // Process LALRPOP grammar
    // Note: This may report shift/reduce conflicts which are benign
    // See grammar.lalrpop for documentation of expected conflicts
    match lalrpop::Configuration::new()
        .use_cargo_dir_conventions()
        .process()
    {
        Ok(_) => eprintln!("✓ LALRPOP grammar processed successfully"),
        Err(e) => {
            eprintln!("✗ LALRPOP processing failed!");
            eprintln!("Error details: {:#?}", e);
            eprintln!("\nNote: Shift/reduce conflicts are expected in this grammar.");
            eprintln!("See comments in grammar.lalrpop for details.");
            panic!("LALRPOP failed to generate parser");
        }
    }

    // Link macOS system frameworks required by reqwest
    #[cfg(target_os = "macos")]
    {
        println!("cargo:rustc-link-lib=framework=Security");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
        println!("cargo:rustc-link-lib=framework=SystemConfiguration");
    }
}

/// `QI_VERSION` = 包版本 + 提交号，如 `2026.12.24-3 (8fab1fc)`。
///
/// 本地构建和正式发布的包版本号常常一样，只看版本号分不出装的到底是哪一个。
/// 编译器源码有没提交的改动时带 `+改动`。不在 git 里（源码包）就只有版本号。
fn emit_version() {
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").args(args).output().ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let mut version = std::env::var("CARGO_PKG_VERSION").unwrap();
    if let Some(commit) = git(&["rev-parse", "--short=7", "HEAD"]) {
        let sources = ["src", "stdlib", "build.rs", "Cargo.toml"];
        for path in sources {
            println!("cargo:rerun-if-changed={path}");
        }
        // 换分支 / 提交时重跑（worktree 里 HEAD 不在 .git/HEAD，问 git 要真实路径）
        for name in ["HEAD", "logs/HEAD"] {
            if let Some(p) = git(&["rev-parse", "--git-path", name]) {
                if std::path::Path::new(&p).exists() {
                    println!("cargo:rerun-if-changed={p}");
                }
            }
        }
        let mut args = vec!["status", "--porcelain", "--untracked-files=no", "--"];
        args.extend(sources);
        let dirty = git(&args).is_some_and(|s| !s.is_empty());
        version = format!("{version} ({commit}{})", if dirty { "+改动" } else { "" });
    }
    println!("cargo:rustc-env=QI_VERSION={version}");
}

/// 把 `stdlib/*.qi` 嵌进二进制。
///
/// 生成一张 `&[(模块名, 源码)]` 表，用 include_str! 引源文件 —— 这样每个 .qi
/// 都进 rerun-if-changed，改了就重编，不会拿着上一次的源码继续跑。
///
/// 为什么不装到磁盘上再运行时读：见 src/标准库qi.rs 的模块文档。
fn emit_qi_stdlib_table() {
    use std::fmt::Write as _;

    let root = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("stdlib");
    println!("cargo:rerun-if-changed={}", root.display());
    // 覆盖目录只在运行时读，但它一变就该重跑（否则 unset 之后还用着旧的内置表）
    println!("cargo:rerun-if-env-changed=QI_STDLIB_QI");

    let mut entries: Vec<(String, std::path::PathBuf)> = Vec::new();
    if root.is_dir() {
        let mut items: Vec<_> = std::fs::read_dir(&root)
            .unwrap_or_else(|e| panic!("读不了 {}: {e}", root.display()))
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("qi"))
            .collect();
        // 排序：生成文件的内容必须只由目录内容决定，不能随 read_dir 的返回序变，
        // 否则同一份源码两次构建产出不同的二进制。
        items.sort();
        for p in items {
            let name = p.file_stem().unwrap().to_str().unwrap().to_string();
            println!("cargo:rerun-if-changed={}", p.display());
            entries.push((name, p));
        }
    }

    let mut code = String::from(
        "// 由 build.rs 生成，勿手改。源在 qi/stdlib/*.qi。\npub static BUILTIN_SOURCES: &[(&str, &str)] = &[\n",
    );
    for (name, p) in &entries {
        writeln!(
            code,
            "    ({:?}, include_str!({:?})),",
            name,
            p.display().to_string()
        )
        .unwrap();
    }
    code.push_str("];\n");

    let out_path =
        std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("qi_stdlib_builtin.rs");
    std::fs::write(&out_path, code)
        .unwrap_or_else(|e| panic!("写不了 {}: {e}", out_path.display()));
    eprintln!("✓ 标准库 qi 实现 {} 个模块已嵌入", entries.len());
}
