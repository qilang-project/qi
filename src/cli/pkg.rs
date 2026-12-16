//! `qi 包` 子命令族 —— 注册中心包管理客户端。
//!
//! - `qi 包 安装`               读 [依赖]（或 qi.lock）→ 下载解压到 ./qi_packages/ → 写 qi.lock
//! - `qi 包 添加 <名称> <版本>` 写进 qi.toml [依赖] 并立即安装
//! - `qi 包 发布`               打包当前目录 PUT 上去；token 读 QI_REGISTRY_TOKEN
//! - `qi 包 搜索 <关键词>`      按名称/描述过滤包列表
//!
//! 协议合同见 `docs/包管理设计.md`。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::cli::commands::CliError;
use crate::package::registry::{RegistryClient, TOKEN_ENV};
use crate::package::{archive, install, is_exact_version, read_registry_lock};
use crate::package::{DependencySource, ResolvedPackageManifest};

fn pkg_err(msg: impl Into<String>) -> CliError {
    CliError::Package(msg.into())
}

/// 从当前目录向上找项目 qi.toml。
fn find_project_manifest() -> Result<ResolvedPackageManifest, CliError> {
    let cwd = std::env::current_dir().map_err(CliError::Io)?;
    ResolvedPackageManifest::discover(&cwd)
        .map_err(pkg_err)?
        .ok_or_else(|| {
            pkg_err(
                "当前目录及其上级没有找到 qi.toml。\n请在 Qi 项目目录内运行，或先创建 qi.toml。",
            )
        })
}

// ───────────────────────── 安装 ─────────────────────────

/// `qi 包 安装`
pub fn cmd_install(verbose: bool) -> Result<(), CliError> {
    let item = find_project_manifest()?;
    install_into(&item, verbose)
}

/// 依赖树的最大层数。真实依赖链两三层就到头，超过多半是清单写错或环没断干净，
/// 与其一路装到磁盘满，不如在这里停住报清楚。
const MAX_DEP_DEPTH: usize = 16;

/// 装一层依赖，装完每个包再进它自己的 qi.toml 接着装 —— **传递依赖**。
///
/// 装到哪儿：顶层依赖进 `<项目>/qi_packages/<别名>`，某个包的依赖进
/// `<那个包>/qi_packages/<别名>` —— 与编译期解析器找依赖的位置一致（嵌套，
/// 不是平铺）。平铺过一次不行：解析器只认包自己目录下的 qi_packages。
///
/// qi.lock 只钉顶层（深度 0）。深层包的完整性靠注册中心元数据里的 sha256 逐个校验
/// （安装一个包 内部一定会比对），所以不锁也不会装到被换掉的包体。
#[allow(clippy::too_many_arguments)]
fn install_layer(
    registry: &RegistryClient,
    dep_table: &[(String, String)],
    parent_dir: &Path,
    check_lock: &dyn Fn(&str) -> Option<(String, String)>,
    verbose: bool,
    depth_val: usize,
    seen: &mut HashSet<String>,
    installed_any: &mut usize,
    skipped: &mut usize,
) -> Result<(), CliError> {
    if depth_val > MAX_DEP_DEPTH {
        return Err(pkg_err(format!(
            "依赖层数超过 {}，可能是清单里有环。停在 {}",
            MAX_DEP_DEPTH,
            parent_dir.display()
        )));
    }

    for (alias, version) in dep_table {
        if !is_exact_version(version) {
            return Err(pkg_err(format!(
                "依赖 `{}` 的版本 \"{}\" 不是「主.次.补」三段数字。\n  v1 只支持精确版本（不做 ^1.2 这类范围解析），请写成如 0.1.0",
                alias, version
            )));
        }

        let package_dir: PathBuf = parent_dir.join("qi_packages").join(alias);
        // 同名同版本在树里出现多次（菱形依赖）只装一次，但每个需要它的父包底下
        // 都得有一份 —— 所以「已见」只用来剪掉**递归**，不跳过落地。
        let key = format!("{}@{}", alias, version);
        let seen_before = seen.contains(&key);

        let locked = if depth_val == 0 {
            check_lock(alias)
                .filter(|(v, _)| v == version)
                .map(|(_, s)| s)
        } else {
            None
        };
        let result =
            install::install_one_package(registry, alias, version, &package_dir, locked.as_deref())
                .map_err(|e| pkg_err(format!("安装 {} {} 失败: {}", alias, version, e)))?;

        match result {
            install::InstallResult::AlreadyInstalled(v) => {
                println!("{}{} 已是 {}", indent_str(depth_val), alias, v);
                *skipped += 1;
            }
            install::InstallResult::Installed {
                version: v,
                sha256,
                file_count,
            } => {
                println!(
                    "{}已安装 {} {} ({} 个文件) → {}",
                    indent_str(depth_val),
                    alias,
                    v,
                    file_count,
                    package_dir.display()
                );
                if verbose {
                    println!("{}  sha256 {}", indent_str(depth_val), sha256);
                }
                *installed_any += 1;
            }
        }

        if seen_before {
            continue;
        }
        seen.insert(key);

        // 装好的包自己带 qi.toml —— 里面声明的注册中心依赖接着装进它的 qi_packages
        let sub_deps = match ResolvedPackageManifest::load_dir(&package_dir).map_err(pkg_err)? {
            Some(manifest) => manifest.registry_dependencies(),
            None => Vec::new(),
        };
        if !sub_deps.is_empty() {
            install_layer(
                registry,
                &sub_deps,
                &package_dir,
                check_lock,
                verbose,
                depth_val + 1,
                seen,
                installed_any,
                skipped,
            )?;
        }
    }
    Ok(())
}

fn indent_str(depth_val: usize) -> String {
    "  ".repeat(depth_val)
}

/// 把项目清单里全部注册中心依赖装齐，并刷新 qi.lock。
fn install_into(item: &ResolvedPackageManifest, verbose: bool) -> Result<(), CliError> {
    let dep_table = item.registry_dependencies();
    if dep_table.is_empty() {
        // 有别的类型的依赖时提示一句，免得用户以为 qi.toml 没被读到
        let other = item.manifest.dependencies.len();
        if other > 0 {
            println!("qi.toml 的 [依赖] 里没有注册中心依赖（{} 条是本地路径或 git 依赖，用 qi get 拉取）", other);
        } else {
            println!("qi.toml 的 [依赖] 是空的，没有要装的包");
        }
        return Ok(());
    }

    let registry = RegistryClient::new().map_err(pkg_err)?;
    // lock 优先：有 lock 就按 lock 里钉死的 sha256 校验，没有才纯按 qi.toml 装
    let lock_map = read_registry_lock(&item.root_dir);
    if verbose && !lock_map.is_empty() {
        println!("按 qi.lock 校验（{} 条锁定记录）", lock_map.len());
    }

    let mut installed_any = 0usize;
    let mut skipped = 0usize;
    let mut seen: HashSet<String> = HashSet::new();
    install_layer(
        &registry,
        &dep_table,
        &item.root_dir,
        &|alias| {
            // lock 里同名同版本才用它的 sha256；版本不一样说明 qi.toml 刚被改过，lock 已过期
            lock_map
                .get(alias)
                .map(|lock_file| (lock_file.version.clone(), lock_file.sha256.clone()))
        },
        verbose,
        0,
        &mut seen,
        &mut installed_any,
        &mut skipped,
    )?;

    // 重新加载清单：装好的包各自带 qi.toml，lock 要把它们的元信息写全
    let refreshed = ResolvedPackageManifest::load_dir(&item.root_dir)
        .map_err(pkg_err)?
        .unwrap_or_else(|| item.clone());
    let lock_path =
        ResolvedPackageManifest::write_lock_file_for_manifest(&refreshed).map_err(pkg_err)?;

    println!(
        "共 {} 个依赖：新装 {}，跳过 {}；已更新 {}",
        dep_table.len(),
        installed_any,
        skipped,
        lock_path.display()
    );
    Ok(())
}

// ───────────────────────── 添加 ─────────────────────────

/// `qi 包 添加 <名称> [版本]`
///
/// 省略版本 = 取注册中心的最新版（`go get` 不写版本时的行为）。解析出来的
/// **具体版本号**才写进 qi.toml —— 清单里始终是精确版本，重跑安装必然装到同一份，
/// 「最新」只发生在你敲命令的那一刻，不会随时间漂移。
pub fn cmd_add(ident_name: String, version: Option<String>, verbose: bool) -> Result<(), CliError> {
    let version = match version {
        Some(v) => v,
        None => resolve_latest_version(&ident_name)?,
    };
    if !is_exact_version(&version) {
        return Err(pkg_err(format!(
            "版本 \"{}\" 不是「主.次.补」三段数字。\n  v1 只支持精确版本，请写成如 0.1.0",
            version
        )));
    }

    let item = find_project_manifest()?;
    write_dep_entry(&item.manifest_path, &ident_name, &version).map_err(pkg_err)?;
    println!(
        "已写入依赖: {} = \"{}\" → {}",
        ident_name,
        version,
        item.manifest_path.display()
    );

    // 重新读清单（刚被改写过），再走一遍完整安装
    let refreshed = ResolvedPackageManifest::load_dir(&item.root_dir)
        .map_err(pkg_err)?
        .ok_or_else(|| pkg_err("改写 qi.toml 后反而读不出来了，请检查文件内容"))?;
    install_into(&refreshed, verbose)
}

/// 问注册中心要某个包的最新版本号。找不到包时把「搜索」指出来，别只甩一个 404。
fn resolve_latest_version(ident_name: &str) -> Result<String, CliError> {
    let registry = RegistryClient::new().map_err(pkg_err)?;
    let all_items = registry.list_packages().map_err(pkg_err)?;

    let hit = all_items
        .iter()
        .find(|pkg| pkg.name == ident_name)
        .ok_or_else(|| {
            pkg_err(format!(
                "注册中心 {} 上没有名为 \"{}\" 的包。\n  用 qi 包 搜索 {} 看看有没有相近的",
                registry.base_url(),
                ident_name,
                ident_name
            ))
        })?;

    let version = hit.latest.clone().ok_or_else(|| {
        pkg_err(format!(
            "包 \"{}\" 在注册中心存在但还没有任何已发布版本",
            ident_name
        ))
    })?;

    println!("解析 {} 最新版 → {}", ident_name, version);
    Ok(version)
}

/// 保守地把 `名称 = "版本"` 写进 qi.toml 的 [依赖] 表。
///
/// 逐行编辑而不是 toml 反序列化再写回：后者会重排键、丢注释、把中文表头
/// 加上引号 —— 用户手写的 qi.toml 被工具改得面目全非是最招人烦的事。
/// 这份逻辑与 `qi get` 的 `update_manifest_dependency` 同源，行为保持一致。
fn write_dep_entry(manifest_path: &Path, ident_name: &str, version: &str) -> Result<(), String> {
    let content = std::fs::read_to_string(manifest_path)
        .map_err(|e| format!("读取 {} 失败: {}", manifest_path.display(), e))?;
    let mut lines: Vec<String> = content.lines().map(String::from).collect();
    let new_line = format!("{} = \"{}\"", ident_name, version);

    let header_row = lines.iter().position(|line| {
        let t = line.trim();
        t == "[依赖]" || t == "[dependencies]" || t == "[\"依赖\"]"
    });

    match header_row {
        Some(head) => {
            // 表范围：表头之后到下一个表头（或文件尾）
            let table_end = lines[head + 1..]
                .iter()
                .position(|line| line.trim_start().starts_with('['))
                .map(|offset| head + 1 + offset)
                .unwrap_or(lines.len());

            // 已有同名条目 → 原地替换（等价于「改版本」）
            for line in lines.iter_mut().take(table_end).skip(head + 1) {
                let t = line.trim_start();
                if t.starts_with('#') || !t.contains('=') {
                    continue;
                }
                let key = t.split('=').next().unwrap_or("").trim().trim_matches('"');
                if key == ident_name {
                    *line = new_line;
                    return write_back(manifest_path, lines);
                }
            }

            // 追加到表末尾（跳过表尾空行，让新条目紧跟已有的）
            let mut insert_pt = table_end;
            while insert_pt > head + 1 && lines[insert_pt - 1].trim().is_empty() {
                insert_pt -= 1;
            }
            lines.insert(insert_pt, new_line);
        }
        None => {
            if !lines.is_empty() && !lines.last().map(|l| l.trim().is_empty()).unwrap_or(true) {
                lines.push(String::new());
            }
            lines.push("[依赖]".to_string());
            lines.push(new_line);
        }
    }

    write_back(manifest_path, lines)
}

fn write_back(manifest_path: &Path, lines: Vec<String>) -> Result<(), String> {
    let mut output = lines.join("\n");
    output.push('\n');
    std::fs::write(manifest_path, output)
        .map_err(|e| format!("写入 {} 失败: {}", manifest_path.display(), e))
}

// ───────────────────────── 发布 ─────────────────────────

/// `qi 包 发布`
pub fn cmd_publish(pack_only: bool, verbose: bool) -> Result<(), CliError> {
    let item = find_project_manifest()?;

    let ident_name = item.package_name().ok_or_else(|| {
        pkg_err(format!(
            "{} 里没有 [包] 名称，无法发布",
            item.manifest_path.display()
        ))
    })?;
    let version = item
        .manifest
        .package
        .as_ref()
        .and_then(|p| p.version.clone())
        .ok_or_else(|| {
            pkg_err(format!(
                "{} 里没有 [包] 版本，无法发布",
                item.manifest_path.display()
            ))
        })?;

    if !is_exact_version(&version) {
        return Err(pkg_err(format!(
            "[包] 版本 \"{}\" 不是「主.次.补」三段数字，注册中心只收这种形式",
            version
        )));
    }

    let pkg_body = archive::pack_dir(&item.root_dir).map_err(pkg_err)?;
    let sha256 = archive::compute_sha256(&pkg_body);
    println!(
        "已打包 {} {}：{} 字节，sha256 {}",
        ident_name,
        version,
        pkg_body.len(),
        sha256
    );
    if verbose {
        println!("  排除: {}", archive::EXCLUDED_DIRS.join(" "));
    }

    // 自检：包里那份 qi.toml 必须跟发布地址一致，不然服务端会 400，
    // 与其等一个远程往返再报错，不如本地当场说清楚。
    match archive::read_archive_manifest(&pkg_body).map_err(pkg_err)? {
        Some(_) => {}
        None => {
            return Err(pkg_err(
                "打出来的包里没有包根 qi.toml —— 这不该发生，请报 bug",
            ))
        }
    }

    if pack_only {
        println!("（--只打包）没有发布，包体未上传");
        return Ok(());
    }

    let token = std::env::var(TOKEN_ENV).unwrap_or_default();
    if token.trim().is_empty() {
        return Err(pkg_err(format!(
            "没有发布 token：请设置环境变量 {}\n  token 由注册中心管理员签发（v1 不做自助注册）",
            TOKEN_ENV
        )));
    }

    let registry = RegistryClient::new().map_err(pkg_err)?;
    println!("发布到 {} …", registry.base_url());
    registry
        .publish(ident_name, &version, pkg_body, token.trim())
        .map_err(pkg_err)?;

    println!(
        "已发布 {} {} → {}",
        ident_name,
        version,
        registry.base_url()
    );
    Ok(())
}

// ───────────────────────── 搜索 ─────────────────────────

/// `qi 包 搜索 <关键词>`
pub fn cmd_search(keyword: String) -> Result<(), CliError> {
    let registry = RegistryClient::new().map_err(pkg_err)?;
    let all_items = registry.list_packages().map_err(pkg_err)?;

    let word = keyword.to_lowercase();
    let mut hit: Vec<_> = all_items
        .into_iter()
        .filter(|pkg| {
            pkg.name.to_lowercase().contains(&word)
                || pkg
                    .description
                    .as_deref()
                    .map(|d| d.to_lowercase().contains(&word))
                    .unwrap_or(false)
        })
        .collect();
    hit.sort_by(|a, b| a.name.cmp(&b.name));

    if hit.is_empty() {
        println!("在 {} 上没有匹配「{}」的包", registry.base_url(), keyword);
        return Ok(());
    }

    // 列宽按**显示宽度**算：中文包名在终端占两格，按字符数对齐会歪一片
    let name_width = hit
        .iter()
        .map(|pkg| display_width(&pkg.name))
        .chain(std::iter::once(display_width("名称")))
        .max()
        .unwrap_or(4);
    let ver_width = hit
        .iter()
        .map(|pkg| display_width(pkg.latest.as_deref().unwrap_or("-")))
        .chain(std::iter::once(display_width("最新版本")))
        .max()
        .unwrap_or(8);

    println!(
        "{}  {}  说明",
        pad_width("名称", name_width),
        pad_width("最新版本", ver_width)
    );
    for pkg in &hit {
        println!(
            "{}  {}  {}",
            pad_width(&pkg.name, name_width),
            pad_width(pkg.latest.as_deref().unwrap_or("-"), ver_width),
            pkg.description.as_deref().unwrap_or("")
        );
    }
    println!("\n共 {} 个包（来自 {}）", hit.len(), registry.base_url());
    println!("安装: qi 包 添加 <名称> <版本>");
    Ok(())
}

/// 终端显示宽度：CJK / 全角标点算 2 格，其余算 1 格。
fn display_width(text: &str) -> usize {
    text.chars()
        .map(|c| if is_wide_char(c) { 2 } else { 1 })
        .sum()
}

fn is_wide_char(c: char) -> bool {
    let n = c as u32;
    (0x1100..=0x115F).contains(&n)      // 韩文字母
        || (0x2E80..=0xA4CF).contains(&n)   // CJK 部首 / 汉字 / 假名
        || (0xAC00..=0xD7A3).contains(&n)   // 韩文音节
        || (0xF900..=0xFAFF).contains(&n)   // CJK 兼容汉字
        || (0xFE30..=0xFE6F).contains(&n)   // CJK 兼容标点
        || (0xFF00..=0xFF60).contains(&n)   // 全角 ASCII
        || (0xFFE0..=0xFFE6).contains(&n)
}

fn pad_width(text: &str, width_val: usize) -> String {
    let curr = display_width(text);
    if curr >= width_val {
        text.to_string()
    } else {
        format!("{}{}", text, " ".repeat(width_val - curr))
    }
}

// ───────────────────────── 列出（本地已装）─────────────────────────

/// `qi 包 列出` —— 看本项目 qi_packages 里都装了什么。
pub fn cmd_list() -> Result<(), CliError> {
    let item = find_project_manifest()?;
    let dep_table = item.registry_dependencies();
    if dep_table.is_empty() {
        println!("qi.toml 里没有注册中心依赖");
        return Ok(());
    }
    for (alias, version) in &dep_table {
        let dir = item.registry_package_dir(alias);
        match install::read_marker(&dir) {
            Some(marker) if &marker.version == version => {
                println!("{} {}  已装  {}", alias, version, marker.source_url)
            }
            Some(marker) => println!(
                "{} {}  版本不符（已装 {}），跑 qi 包 安装",
                alias, version, marker.version
            ),
            None => println!("{} {}  未安装，跑 qi 包 安装", alias, version),
        }
    }
    Ok(())
}

/// 项目里非注册中心依赖的条数（给 `安装` 的提示用，也便于测试）。
#[allow(dead_code)]
pub(crate) fn non_registry_dep_count(item: &ResolvedPackageManifest) -> usize {
    item.manifest
        .dependencies
        .values()
        .filter(|dep| !matches!(dep.source(), Ok(DependencySource::Registry { .. })))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_edit(content: &str, ident_name: &str, version: &str) -> String {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("qi.toml");
        std::fs::write(&path, content).unwrap();
        write_dep_entry(&path, ident_name, version).unwrap();
        std::fs::read_to_string(&path).unwrap()
    }

    #[test]
    fn test_write_dep_new_table() {
        let after = apply_edit("[包]\n名称 = \"主程序\"\n", "海龟", "0.1.0");
        assert!(
            after.contains("[依赖]\n海龟 = \"0.1.0\"\n"),
            "实际:\n{}",
            after
        );
    }

    #[test]
    fn test_write_dep_preserves_comments() {
        let before = "# 我的项目\n[包]\n名称 = \"主程序\" # 别动\n\n[依赖]\n本地 = \"../本地\"\n\n[源码]\n目录 = [\".\"]\n";
        let after = apply_edit(before, "海龟", "0.2.0");
        assert!(after.contains("# 我的项目"));
        assert!(after.contains("名称 = \"主程序\" # 别动"));
        assert!(after.contains("本地 = \"../本地\"\n海龟 = \"0.2.0\""));
        assert!(after.contains("[源码]"));
    }

    #[test]
    fn test_write_dep_replaces_existing() {
        let after = apply_edit("[依赖]\n海龟 = \"0.1.0\"\n", "海龟", "0.3.0");
        assert!(after.contains("海龟 = \"0.3.0\""));
        assert!(!after.contains("0.1.0"));
    }

    #[test]
    fn test_display_width_and_pad() {
        assert_eq!(display_width("海龟"), 4);
        assert_eq!(display_width("qi-web"), 6);
        assert_eq!(display_width("试验包"), 6);
        // 补齐到同一显示宽度
        assert_eq!(display_width(&pad_width("海龟", 8)), 8);
        assert_eq!(display_width(&pad_width("qi-web", 8)), 8);
        // 超宽不截断
        assert_eq!(pad_width("海龟", 2), "海龟");
    }
}
