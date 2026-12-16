//! 项目根导入：项目子目录（`测试/`、`工具/`…）里的文件 `导入 标记;` 能拿到
//! 项目根（最近一个 qi.toml 所在目录）下的 `标记.qi`。
//!
//! 一半用例是**反例**：它必须有边界。2.0 删掉祖先目录扫描，就是因为祖先路径上
//! 任何一份残留副本都能静默盖掉真依赖。这里钉住三条边界 ——
//! 只认最近的一个 qi.toml、不越过它往上找、不出仓库（.git / qi工作区.toml）。

use std::path::{Path, PathBuf};

use qi_compiler::QiCompiler;
use tempfile::TempDir;

fn write_file_helper(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn write_module_helper(path: &Path, pkg_name: &str) {
    write_file_helper(
        path,
        &format!("包 {pkg_name};\n\n公开 函数 加粗(s: 字符串): 字符串 {{\n    返回 s;\n}}\n"),
    );
}

fn write_entry_helper(path: &Path, import_tok: &str) -> PathBuf {
    let nm = import_tok.rsplit(['/', '.']).next().unwrap();
    write_file_helper(
        path,
        &format!(
            "包 主程序;\n导入 {import_tok};\n\n函数 入口() {{\n    打印行({nm}.加粗(\"x\"));\n}}\n"
        ),
    );
    path.to_path_buf()
}

/// 解析成功时返回被导入模块实际读的文件。
fn resolved_to(entry: &Path, pkg_name: &str) -> Result<PathBuf, String> {
    let programs = QiCompiler::new()
        .collect_programs(&entry.to_path_buf())
        .map_err(|e| e.to_string())?;
    programs
        .iter()
        .find(|p| p.package_name.as_deref() == Some(pkg_name))
        .and_then(|p| p.source_path.clone())
        .map(PathBuf::from)
        .ok_or_else(|| format!("编译单元里没有包 {pkg_name}"))
}

fn same_file(a: &Path, b: &Path) -> bool {
    a.canonicalize().unwrap() == b.canonicalize().unwrap()
}

#[test]
fn test_subdir_imports_project_root_module() {
    let t = TempDir::new().unwrap();
    let root = t.path().join("文字编辑");
    write_file_helper(&root.join("qi.toml"), "[包]\n名称 = \"文字编辑\"\n");
    write_module_helper(&root.join("标记.qi"), "标记");
    let entry = write_entry_helper(&root.join("测试/标记测试.qi"), "标记");

    let read_back = resolved_to(&entry, "标记").expect("项目根下的 标记.qi 应该能直接导入");
    assert!(same_file(&read_back, &root.join("标记.qi")));
}

#[test]
fn test_nested_subdir_imports_project_root_module() {
    let t = TempDir::new().unwrap();
    let root = t.path().join("应用");
    write_file_helper(&root.join("qi.toml"), "[包]\n名称 = \"应用\"\n");
    write_module_helper(&root.join("工具/字符.qi"), "字符");
    let entry = write_entry_helper(&root.join("测试/单元/深/t.qi"), "工具.字符");

    let read_back = resolved_to(&entry, "字符").expect("点分路径也按项目根展开");
    assert!(same_file(&read_back, &root.join("工具/字符.qi")));
}

#[test]
fn test_sibling_module_shadows_project_root() {
    let t = TempDir::new().unwrap();
    let root = t.path().join("应用");
    write_file_helper(&root.join("qi.toml"), "[包]\n名称 = \"应用\"\n");
    write_module_helper(&root.join("标记.qi"), "标记");
    write_module_helper(&root.join("测试/标记.qi"), "标记");
    let entry = write_entry_helper(&root.join("测试/t.qi"), "标记");

    let read_back = resolved_to(&entry, "标记").unwrap();
    assert!(
        same_file(&read_back, &root.join("测试/标记.qi")),
        "离得近的赢，实际读了 {}",
        read_back.display()
    );
}

#[test]
fn test_project_root_src_dir_included() {
    let t = TempDir::new().unwrap();
    let root = t.path().join("应用");
    write_file_helper(
        &root.join("qi.toml"),
        "[包]\n名称 = \"应用\"\n\n[源码]\n目录 = [\"源码\"]\n",
    );
    write_module_helper(&root.join("源码/标记.qi"), "标记");
    let entry = write_entry_helper(&root.join("测试/t.qi"), "标记");

    let read_back = resolved_to(&entry, "标记").expect("[源码] 目录 下的模块也是项目根的模块");
    assert!(same_file(&read_back, &root.join("源码/标记.qi")));
}

// ───────────────────────────── 反例：边界 ─────────────────────────────

#[test]
fn test_does_not_escape_project_root() {
    let t = TempDir::new().unwrap();
    write_module_helper(&t.path().join("外层/外面.qi"), "外面");
    let root = t.path().join("外层/项目");
    write_file_helper(&root.join("qi.toml"), "[包]\n名称 = \"项目\"\n");
    let entry = write_entry_helper(&root.join("测试/越界.qi"), "外面");

    let err = resolved_to(&entry, "外面").expect_err("项目根外面的模块不许被找到");
    assert!(err.contains("无法找到导入模块: 外面"), "{err}");
    // 报错要说清楚为什么没找到、怎么写才对
    assert!(err.contains("项目根查找不会越过"), "{err}");
    assert!(err.contains("导入 ../../外面;"), "{err}");
}

#[test]
fn test_uses_nearest_qi_toml() {
    let t = TempDir::new().unwrap();
    // 外层自己也是个项目，根下有 标记.qi —— 子项目里不该看见它
    write_file_helper(&t.path().join("外层/qi.toml"), "[包]\n名称 = \"外层\"\n");
    write_module_helper(&t.path().join("外层/标记.qi"), "标记");
    let child = t.path().join("外层/子项目");
    write_file_helper(&child.join("qi.toml"), "[包]\n名称 = \"子项目\"\n");
    let entry = write_entry_helper(&child.join("测试/t.qi"), "标记");

    let err = resolved_to(&entry, "标记").expect_err("不能跳过最近的 qi.toml 去找第二个");
    assert!(err.contains("无法找到导入模块: 标记"), "{err}");
}

#[test]
fn test_stops_at_repo_boundary() {
    let t = TempDir::new().unwrap();
    // 仓库外面有 qi.toml + 同名模块；仓库里没有 qi.toml
    write_file_helper(&t.path().join("qi.toml"), "[包]\n名称 = \"外面\"\n");
    write_module_helper(&t.path().join("标记.qi"), "标记");
    let repo = t.path().join("仓库");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let entry = write_entry_helper(&repo.join("测试/t.qi"), "标记");

    let err = resolved_to(&entry, "标记").expect_err("仓库根（.git）以外的 qi.toml 不算项目根");
    assert!(err.contains("无法找到导入模块: 标记"), "{err}");
}

#[test]
fn test_missing_qi_toml_suggests_relative_import() {
    let t = TempDir::new().unwrap();
    write_module_helper(&t.path().join("编辑器/标记.qi"), "标记");
    let entry = write_entry_helper(&t.path().join("编辑器/测试/t.qi"), "标记");

    let err = resolved_to(&entry, "标记").expect_err("没有 qi.toml 就没有项目根");
    assert!(err.contains("导入 ../标记;"), "{err}");
    assert!(err.contains("qi.toml"), "{err}");
}

#[test]
fn test_relative_import_always_works() {
    let t = TempDir::new().unwrap();
    write_module_helper(&t.path().join("编辑器/标记.qi"), "标记");
    let entry = write_entry_helper(&t.path().join("编辑器/测试/t.qi"), "../标记");

    let read_back = resolved_to(&entry, "标记").expect("`导入 ../标记;` 不需要 qi.toml");
    assert!(same_file(&read_back, &t.path().join("编辑器/标记.qi")));
}
