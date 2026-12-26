//! A diamond dependency installs the same package twice; identical copies are one module.

use std::path::Path;
use std::process::{Command, Output};

fn put(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn put_lib(root: &Path, dir: &str, value: u32) {
    put(
        root,
        &format!("{dir}/qi.toml"),
        "[包]\n名称 = \"库\"\n版本 = \"1.0.0\"\n入口 = \"库.qi\"\n",
    );
    put(
        root,
        &format!("{dir}/库.qi"),
        &format!("包 库;\n公开 函数 数值() : 整数 {{ 返回 {value}; }}\n"),
    );
}

/// The app and `中间` each import their own installed copy of `库`.
fn build(nested_value: u32) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    put(
        root,
        "qi.toml",
        "[包]\n名称 = \"应用\"\n版本 = \"0.1.0\"\n\n[依赖]\n库 = \"1.0.0\"\n中间 = \"1.0.0\"\n",
    );
    put(root, "主.qi", "包 主程序;\n导入 库::{数值};\n导入 中间::{转发};\n函数 入口() { 打印行(数值() + 转发()); }\n");
    put_lib(root, "qi_packages/库", 1);
    put(
        root,
        "qi_packages/中间/qi.toml",
        "[包]\n名称 = \"中间\"\n版本 = \"1.0.0\"\n入口 = \"中间.qi\"\n\n[依赖]\n库 = \"1.0.0\"\n",
    );
    put(
        root,
        "qi_packages/中间/中间.qi",
        "包 中间;\n导入 库::{数值};\n公开 函数 转发() : 整数 { 返回 数值(); }\n",
    );
    put_lib(root, "qi_packages/中间/qi_packages/库", nested_value);

    Command::new(env!("CARGO_BIN_EXE_qi"))
        .arg("compile")
        .arg(root.join("主.qi"))
        .arg("-o")
        .arg(root.join("out.ll"))
        .current_dir(root)
        .env_remove("QI_PACKAGES_PATH")
        .output()
        .unwrap()
}

#[test]
fn identical_copies_compile_once() {
    let out = build(1);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn differing_copies_are_still_reported() {
    let out = build(2);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(err.contains("「数值」在包「库」里有两个"), "{err}");
}
