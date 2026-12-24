//! Static ABI width audit between `ModuleRegistry` and `qi-runtime` `extern "C"` exports.
//!
//! Prevents arm64/x86_64 silent return-value corruption where a Rust `extern "C" fn -> i32`
//! is registered as `"整数"` (`i64`) in `module_registry.rs`, turning `-1` into `4294967295`.

use qi_compiler::codegen::module_registry::ModuleRegistry;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_rs_files(&p, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("rs") {
            out.push(p);
        }
    }
}

/// Extract `pub [unsafe] extern "C[-unwind]" fn <name>(...) [-> <ret>] {` signatures.
fn collect_runtime_extern_returns(runtime_src: &Path) -> HashMap<String, (String, String)> {
    let mut files = Vec::new();
    collect_rs_files(runtime_src, &mut files);
    let mut map = HashMap::new();

    for file in files {
        let Ok(content) = fs::read_to_string(&file) else {
            continue;
        };
        let rel = file
            .strip_prefix(runtime_src)
            .unwrap_or(&file)
            .display()
            .to_string();
        let bytes = content.as_bytes();
        let mut idx = 0;
        while let Some(pos) = content[idx..].find("extern \"C") {
            let abs = idx + pos;
            // Ensure preceded by `pub ` on the same item header
            let mut header_start = abs.saturating_sub(32);
            while header_start < abs && !content.is_char_boundary(header_start) {
                header_start += 1;
            }
            let before = &content[header_start..abs];
            idx = abs + 9;
            if !before.contains("pub ") {
                continue;
            }
            let Some(fn_off) = content[idx..].find("fn ") else {
                continue;
            };
            // Must follow closely after `extern "C"` / `extern "C-unwind"`
            if fn_off > 20 {
                continue;
            }
            let name_start = idx + fn_off + 3;
            let mut name_end = name_start;
            while name_end < bytes.len()
                && (bytes[name_end].is_ascii_alphanumeric() || bytes[name_end] == b'_')
            {
                name_end += 1;
            }
            if name_end == name_start {
                continue;
            }
            let fn_name = content[name_start..name_end].to_string();
            // Find opening `(` and matching `)`
            let Some(lp_off) = content[name_end..].find('(') else {
                continue;
            };
            let lp = name_end + lp_off;
            let mut depth = 0i32;
            let mut rp = lp;
            for (i, ch) in content[lp..].char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            rp = lp + i;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if depth != 0 {
                continue;
            }
            let Some(brace_off) = content[rp + 1..].find('{') else {
                continue;
            };
            let between = content[rp + 1..rp + 1 + brace_off].trim();
            let ret = if let Some(arrow) = between.strip_prefix("->") {
                arrow.split_whitespace().collect::<Vec<_>>().join(" ")
            } else {
                "()".to_string()
            };
            map.insert(fn_name, (ret, rel.clone()));
            idx = rp + 1 + brace_off + 1;
        }
    }
    map
}

fn is_rust_32bit_int(ty: &str) -> bool {
    matches!(
        ty,
        "i32" | "u32" | "c_int" | "std::os::raw::c_int" | "libc::c_int"
    )
}

fn is_rust_64bit_int(ty: &str) -> bool {
    matches!(ty, "i64" | "u64" | "isize" | "usize")
}

#[test]
fn module_registry_return_widths_match_runtime_ffi() {
    let runtime_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("qi-runtime/src");
    assert!(
        runtime_src.is_dir(),
        "expected qi-runtime/src at {}",
        runtime_src.display()
    );
    let rt = collect_runtime_extern_returns(&runtime_src);
    assert!(
        rt.len() > 500,
        "expected >500 runtime extern C functions, parsed {}",
        rt.len()
    );

    let registry = ModuleRegistry::new();
    let mut mismatches = Vec::new();
    let mut checked = 0usize;

    for mod_name in registry.module_paths() {
        let Some(module) = registry.get_module(mod_name) else {
            continue;
        };
        for fn_name in module.function_names() {
            let Some(mf) = module.get_function(fn_name) else {
                continue;
            };
            let Some((rt_ret, rt_file)) = rt.get(&mf.runtime_name) else {
                continue;
            };
            checked += 1;
            let qi_ret = mf.return_type.as_str();
            if is_rust_32bit_int(rt_ret) && matches!(qi_ret, "整数" | "i64" | "u64") {
                mismatches.push(format!(
                    "{}.{} -> {} (Rust {} in {}, registered as {:?})",
                    mod_name, fn_name, mf.runtime_name, rt_ret, rt_file, qi_ret
                ));
            } else if is_rust_64bit_int(rt_ret) && matches!(qi_ret, "i32" | "u32") {
                mismatches.push(format!(
                    "{}.{} -> {} (Rust {} in {}, registered as {:?})",
                    mod_name, fn_name, mf.runtime_name, rt_ret, rt_file, qi_ret
                ));
            }
        }
    }

    assert!(
        checked > 400,
        "expected >400 checked entries, got {}",
        checked
    );
    assert!(
        mismatches.is_empty(),
        "FFI return width mismatches found:\n{}",
        mismatches.join("\n")
    );
}
