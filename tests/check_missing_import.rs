//! `qi check` must fail when an import cannot be resolved, exactly like `qi run`.

use std::process::{Command, Output};

fn check(files: &[(&str, &str)], entry: &str, tier: Option<&str>) -> Output {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in files {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_qi"));
    cmd.arg("check").arg(dir.path().join(entry));
    cmd.current_dir(dir.path());
    cmd.env_remove("QI_PACKAGES_PATH")
        .env_remove("QI_TYPECHECK");
    if let Some(tier) = tier {
        cmd.env("QI_TYPECHECK", tier);
    }
    cmd.output().unwrap()
}

const MISSING: &str = "包 主程序;\n导入 根本没有的模块;\n函数 入口() { 打印行(1); }\n";

#[test]
fn missing_import_fails_at_every_tier() {
    for tier in [None, Some("warn"), Some("off")] {
        let out = check(&[("甲.qi", MISSING)], "甲.qi", tier);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "tier {tier:?} passed: {err}");
        assert!(err.contains("无法找到导入模块: 根本没有的模块"), "{err}");
    }
}

#[test]
fn missing_import_in_an_imported_file_fails() {
    let files = [
        (
            "甲.qi",
            "包 主程序;\n导入 乙;\n函数 入口() { 打印行(1); }\n",
        ),
        (
            "乙.qi",
            "包 乙;\n导入 根本没有的模块;\n公开 函数 二() : 整数 { 返回 2; }\n",
        ),
    ];
    let out = check(&files, "甲.qi", None);
    assert!(!out.status.success());
}

#[test]
fn resolvable_import_still_passes() {
    let files = [
        (
            "甲.qi",
            "包 主程序;\n导入 乙;\n函数 入口() { 打印行(乙.二()); }\n",
        ),
        ("乙.qi", "包 乙;\n公开 函数 二() : 整数 { 返回 2; }\n"),
    ];
    let out = check(&files, "甲.qi", None);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
}
