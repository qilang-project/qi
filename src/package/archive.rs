//! 包体打包 / 解包 / sha256 校验。
//!
//! 一个包版本 = 一个 tar.gz：包根的 qi.toml + 全部源码，tar 内路径都是**相对包根**
//! 的（没有 `包名-版本/` 顶层目录），解包时直接铺进 `qi_packages/<名称>/`。

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use sha2::{Digest, Sha256};

/// 打包时排除的目录名（任意层级命中即整棵剪掉）。
///
/// `tests/` 在列表里是**发布减肥**：测试只对开发者有意义，装到别人的
/// qi_packages 里既占体积又会被编译器的模块扫描看见。本地开发完全不受影响
/// —— 只有 `qi 包 发布` 这一条路径走这个排除表。
pub const EXCLUDED_DIRS: &[&str] = &[
    ".git",
    "target",
    "target-wt",
    "qi_packages",
    "tests",
    // 依赖装出来的东西一律不进包。qi-web 带一个 esbuild/vitest 的前端，
    // node_modules 在磁盘上 109 MB，压出来 39 MB —— 整个发布包 99.9% 是它。
    // 它在 .gitignore 里，但打包器不看 .gitignore。
    "node_modules",
    ".venv",
    "__pycache__",
];

/// 打包时排除的文件扩展名。
pub const EXCLUDED_EXTS: &[&str] = &["o"];

/// 其他按名字排除的文件（构建产物 / 编辑器垃圾 / 本地来源标记）。
///
/// `.qi_registry.toml` / `.qi_source.toml` 是**本机安装记录**，不是包内容。
/// 不排掉的话，`qi_packages/<名称>/` 里那份装好的包再打一次得到的字节跟
/// 发布时不一样，sha256 对不上 —— 「重打一次能还原成同一指纹」这条自检就废了，
/// 更糟的是转手再发布会把上一次的来源信息带进新包。
pub const EXCLUDED_FILES: &[&str] = &[
    ".DS_Store",
    ".qi_registry.toml",
    ".qi_source.toml",
    "qi.lock",
];

/// 判断一个**相对包根**的路径是否该被排除。
pub fn should_exclude(rel_path: &Path) -> bool {
    for segment in rel_path.components() {
        let Component::Normal(nm) = segment else {
            // `..` / 绝对路径前缀之类一律不收，防止打出越界的 tar
            return true;
        };
        let nm = nm.to_string_lossy();
        if EXCLUDED_DIRS.contains(&nm.as_ref()) {
            return true;
        }
    }
    if let Some(file_name) = rel_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
    {
        if EXCLUDED_FILES.contains(&file_name.as_str()) {
            return true;
        }
    }
    if let Some(ext) = rel_path
        .extension()
        .map(|s| s.to_string_lossy().to_string())
    {
        if EXCLUDED_EXTS.contains(&ext.as_str()) {
            return true;
        }
    }
    false
}

/// 把 `包根` 目录打成 tar.gz 字节。
///
/// 文件按路径**排序**后写入：同样的目录内容必须打出同样的字节，否则 sha256
/// 每次都变，「版本不可变」这条协议就无从校验（本地重打一次对不上服务端）。
pub fn pack_dir(pkg_root: &Path) -> Result<Vec<u8>, String> {
    let file_list = collect_files(pkg_root)?;
    if file_list.is_empty() {
        return Err(format!(
            "{} 里没有可打包的文件（qi.toml 和 .qi 源码都被排除了？）",
            pkg_root.display()
        ));
    }

    let mut encoder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    for rel in &file_list {
        let abs_path = pkg_root.join(rel);
        let mut file = std::fs::File::open(&abs_path)
            .map_err(|e| format!("打开 {} 失败: {}", abs_path.display(), e))?;
        let metadata = file
            .metadata()
            .map_err(|e| format!("读取 {} 元数据失败: {}", abs_path.display(), e))?;

        // 手搓 header 而不是 append_path_with_name：后者会把本机 mtime/uid/权限
        // 原样带进去，同样的源码在两台机器上打出的 sha256 就不一样了。
        let mut head = tar::Header::new_gnu();
        head.set_size(metadata.len());
        head.set_mode(if is_executable(&metadata) {
            0o755
        } else {
            0o644
        });
        head.set_mtime(0);
        head.set_uid(0);
        head.set_gid(0);
        head.set_entry_type(tar::EntryType::Regular);
        head.set_cksum();

        encoder
            .append_data(&mut head, rel, &mut file)
            .map_err(|e| format!("写入 tar 条目 {} 失败: {}", rel.display(), e))?;
    }

    let gz = encoder
        .into_inner()
        .map_err(|e| format!("收尾 tar 失败: {}", e))?;
    gz.finish().map_err(|e| format!("gzip 压缩失败: {}", e))
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &std::fs::Metadata) -> bool {
    false
}

/// 递归收集包根下所有该打包的文件（相对路径，已排序去重）。
fn collect_files(pkg_root: &Path) -> Result<Vec<PathBuf>, String> {
    if !pkg_root.is_dir() {
        return Err(format!("包目录不存在: {}", pkg_root.display()));
    }
    let mut result = BTreeSet::new();
    for entry in walkdir::WalkDir::new(pkg_root).follow_links(false) {
        let entry = entry.map_err(|e| format!("遍历 {} 失败: {}", pkg_root.display(), e))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(pkg_root)
            .map_err(|e| format!("计算相对路径失败: {}", e))?
            .to_path_buf();
        if rel.as_os_str().is_empty() || should_exclude(&rel) {
            continue;
        }
        result.insert(rel);
    }
    Ok(result.into_iter().collect())
}

/// 十六进制小写 sha256。
pub fn compute_sha256(byte_val: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(byte_val);
    digest
        .finalize()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect()
}

/// 把 tar.gz 字节解到 `目标目录`（目录会被先建出来）。
///
/// tar 里的路径**必须**是相对且不含 `..`：注册中心不是可信输入，
/// 一个 `../../.ssh/authorized_keys` 条目就能写出安装目录之外。
pub fn unpack_tarball(pkg_body: &[u8], target_dir: &Path) -> Result<usize, String> {
    std::fs::create_dir_all(target_dir)
        .map_err(|e| format!("创建 {} 失败: {}", target_dir.display(), e))?;
    let root = target_dir
        .canonicalize()
        .unwrap_or_else(|_| target_dir.to_path_buf());

    let mut archive = tar::Archive::new(GzDecoder::new(pkg_body));
    let mut count = 0usize;
    for entry in archive
        .entries()
        .map_err(|e| format!("读取 tar 条目失败（包体可能损坏）: {}", e))?
    {
        let mut entry = entry.map_err(|e| format!("读取 tar 条目失败: {}", e))?;
        let path = entry
            .path()
            .map_err(|e| format!("tar 条目路径非法: {}", e))?
            .into_owned();

        // 越界判定必须**跨平台一致**：同一个包在 Linux 上装得下、在 Windows 上逃逸，
        // 是最难查的一类。所以不问宿主系统，只看路径长什么样。
        //
        // 只问 is_absolute() 不够：Windows 上 `/tmp/x` 没有盘符，is_absolute() 是
        // **false**，可 `根.join("/tmp/x")` 照样把 `根` 整个丢掉，解到 C:\tmp\x 去。
        // 所以直接看组件 —— RootDir（打头的 /）和 Prefix（C: 或 UNC）都算越界。
        //
        // 反斜杠也拦：tar 规定路径用 `/`，名字里带 `\` 在 Linux 上是一个普通文件名，
        // 到 Windows 就成了目录分隔符 —— 同一个包在两个平台解出不同结构，
        // `..\..\evil` 这种正好绕过按组件做的检查。
        let has_parent_dir = path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        });
        let s_val = path.to_string_lossy();
        let has_backslash = s_val.contains('\\');
        // `C:/x` 在 Unix 上只是个叫 "C:" 的普通目录名（不是 Prefix），到 Windows
        // 才变成盘符。按形状认，两边都拒。
        let has_drive_prefix = s_val.split('/').any(|segment| {
            let b = segment.as_bytes();
            b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic()
        });
        if path.is_absolute() || has_parent_dir || has_backslash || has_drive_prefix {
            return Err(format!(
                "包体含越界路径 {}，拒绝解包（注册中心返回的内容不可信）",
                path.display()
            ));
        }
        if !entry.header().entry_type().is_file() {
            continue;
        }

        let target = root.join(&path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建 {} 失败: {}", parent.display(), e))?;
        }
        let mut content = Vec::new();
        entry
            .read_to_end(&mut content)
            .map_err(|e| format!("读取 {} 内容失败: {}", path.display(), e))?;
        std::fs::write(&target, &content)
            .map_err(|e| format!("写入 {} 失败: {}", target.display(), e))?;
        count += 1;
    }

    if count == 0 {
        return Err("包体里一个文件都没有（不是合法的 qi 包）".to_string());
    }
    Ok(count)
}

/// 从 tar.gz 字节里只把包根 `qi.toml` 抠出来（发布前自检 名称/版本 用）。
pub fn read_archive_manifest(pkg_body: &[u8]) -> Result<Option<String>, String> {
    let mut archive = tar::Archive::new(GzDecoder::new(pkg_body));
    for entry in archive
        .entries()
        .map_err(|e| format!("读取 tar 条目失败: {}", e))?
    {
        let mut entry = entry.map_err(|e| format!("读取 tar 条目失败: {}", e))?;
        let path = entry
            .path()
            .map_err(|e| format!("tar 条目路径非法: {}", e))?
            .into_owned();
        if path == Path::new("qi.toml") {
            let mut text = String::new();
            entry
                .read_to_string(&mut text)
                .map_err(|e| format!("读取包内 qi.toml 失败: {}", e))?;
            return Ok(Some(text));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_pkg(root: &Path) {
        std::fs::create_dir_all(root.join("子目录")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join("qi.toml"), "[包]\n名称 = \"试验包\"\n").unwrap();
        std::fs::write(root.join("试验包.qi"), "包 试验包;\n").unwrap();
        std::fs::write(root.join("子目录/工具.qi"), "包 试验包.工具;\n").unwrap();
        std::fs::write(root.join("垃圾.o"), "obj").unwrap();
        std::fs::write(root.join("target/产物"), "bin").unwrap();
        std::fs::write(root.join("tests/测.qi"), "测试").unwrap();
        std::fs::write(root.join(".git/HEAD"), "ref").unwrap();
    }

    #[test]
    fn test_pack_exclude_rules() {
        assert!(should_exclude(Path::new(".git/HEAD")));
        assert!(should_exclude(Path::new("target/debug/x")));
        assert!(should_exclude(Path::new("target-wt/x")));
        assert!(should_exclude(Path::new("qi_packages/别的包/a.qi")));
        assert!(should_exclude(Path::new("tests/断言.sh")));
        assert!(should_exclude(Path::new("深/一层/tests/x.qi")));
        assert!(should_exclude(Path::new("a.o")));
        assert!(should_exclude(Path::new(".DS_Store")));
        assert!(!should_exclude(Path::new("qi.toml")));
        assert!(!should_exclude(Path::new("子目录/工具.qi")));
        // 名字里含 tests 但不是整段的不该误伤
        assert!(!should_exclude(Path::new("mytests/x.qi")));
    }

    #[test]
    fn test_pack_unpack_roundtrip_excludes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = tmp.path().join("源");
        make_test_pkg(&src);

        let pkg_body = pack_dir(&src).unwrap();
        let target = tmp.path().join("装到这");
        let qty = unpack_tarball(&pkg_body, &target).unwrap();

        assert_eq!(qty, 3, "应只有 qi.toml / 试验包.qi / 子目录/工具.qi");
        assert!(target.join("qi.toml").exists());
        assert!(target.join("试验包.qi").exists());
        assert!(target.join("子目录/工具.qi").exists());
        assert!(!target.join("target").exists());
        assert!(!target.join("tests").exists());
        assert!(!target.join(".git").exists());
        assert!(!target.join("垃圾.o").exists());
    }

    #[test]
    fn test_pack_is_deterministic() {
        // 同样内容打两次必须字节一致，否则 sha256 校验根本没法用
        let tmp = tempfile::TempDir::new().unwrap();
        let first_val = tmp.path().join("甲");
        let second_val = tmp.path().join("乙");
        make_test_pkg(&first_val);
        std::thread::sleep(std::time::Duration::from_millis(1100)); // 让 mtime 不同
        make_test_pkg(&second_val);
        assert_eq!(
            compute_sha256(&pack_dir(&first_val).unwrap()),
            compute_sha256(&pack_dir(&second_val).unwrap())
        );
    }

    #[test]
    fn test_read_archive_manifest() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = tmp.path().join("源");
        make_test_pkg(&src);
        let pkg_body = pack_dir(&src).unwrap();
        let manifest = read_archive_manifest(&pkg_body).unwrap().unwrap();
        assert!(manifest.contains("试验包"));
    }

    /// 手搓一个 tar 条目，路径**绕过** tar crate 的写入侧检查。
    ///
    /// `tar::Builder` 自己就拒绝写 `..` 路径，所以没法用它造这个恶意样本。
    /// 但注册中心返回的字节不归我们生成 —— 别的语言写的服务端、或者被入侵的
    /// 服务端，完全可以吐出这种包。这里直接按 ustar 格式排字节：
    /// 0..100 路径、100..108 mode、124..136 size、148..156 校验和、156 类型。
    fn build_raw_tar(path: &str, content: &[u8]) -> Vec<u8> {
        let mut head = [0u8; 512];
        head[..path.len()].copy_from_slice(path.as_bytes());
        head[100..107].copy_from_slice(b"0000644");
        head[108..115].copy_from_slice(b"0000000"); // uid
        head[116..123].copy_from_slice(b"0000000"); // gid
        let size = format!("{:011o}", content.len());
        head[124..135].copy_from_slice(size.as_bytes());
        head[136..147].copy_from_slice(b"00000000000"); // mtime
        head[156] = b'0'; // 普通文件
        head[257..262].copy_from_slice(b"ustar");
        head[263..265].copy_from_slice(b"00");
        // 校验和：把 148..156 当成空格算总和，再写回八进制
        head[148..156].copy_from_slice(b"        ");
        let sum_bytes: u32 = head.iter().map(|b| *b as u32).sum();
        let sum_text = format!("{:06o}\0 ", sum_bytes);
        head[148..156].copy_from_slice(sum_text.as_bytes());

        let mut archive = head.to_vec();
        archive.extend_from_slice(content);
        archive.resize(archive.len().div_ceil(512) * 512, 0); // 补齐块
        archive.extend_from_slice(&[0u8; 1024]); // 结尾两个空块

        let mut compressed = GzEncoder::new(Vec::new(), Compression::default());
        use std::io::Write;
        compressed.write_all(&archive).unwrap();
        compressed.finish().unwrap()
    }

    #[test]
    fn test_reject_path_traversal() {
        let tmp = tempfile::TempDir::new().unwrap();

        // 相对越界：../ 想写到安装目录之外
        let pkg_body = build_raw_tar("../越界.txt", "坏东西".as_bytes());
        let err_val = unpack_tarball(&pkg_body, &tmp.path().join("目标甲")).unwrap_err();
        assert!(err_val.contains("越界"), "实际: {}", err_val);
        assert!(!tmp.path().join("越界.txt").exists(), "不能真写出去");

        // 深一层的 ../ 同样要拦
        let pkg_body = build_raw_tar("子目录/../../越界.txt", "坏东西".as_bytes());
        assert!(unpack_tarball(&pkg_body, &tmp.path().join("目标乙")).is_err());

        // 绝对路径也不收。注意这条在 Windows 上曾漏网：`/tmp/…` 没盘符，
        // is_absolute() 是 false，可 join 进去照样把安装目录整个丢掉。
        let pkg_body = build_raw_tar("/tmp/越界.txt", "坏东西".as_bytes());
        assert!(unpack_tarball(&pkg_body, &tmp.path().join("目标丙")).is_err());

        // 带盘符的绝对路径（Windows 形态）
        let pkg_body = build_raw_tar("C:/越界.txt", "坏东西".as_bytes());
        assert!(unpack_tarball(&pkg_body, &tmp.path().join("目标丁")).is_err());

        // 反斜杠：Linux 上是一个普通文件名，Windows 上是目录分隔符 —— 两边都拒
        let pkg_body = build_raw_tar("..\\越界.txt", "坏东西".as_bytes());
        assert!(unpack_tarball(&pkg_body, &tmp.path().join("目标戊")).is_err());
    }

    #[test]
    fn test_raw_tar_is_valid() {
        // 上面那条断言要有意义，前提是这个手搓样本除了路径以外都合法 ——
        // 否则「解包失败」可能只是因为 tar 头写坏了，跟越界检查无关。
        let pkg_body = build_raw_tar("正常.txt", "内容".as_bytes());
        let tmp = tempfile::TempDir::new().unwrap();
        let target = tmp.path().join("目标");
        assert_eq!(unpack_tarball(&pkg_body, &target).unwrap(), 1);
        assert_eq!(
            std::fs::read_to_string(target.join("正常.txt")).unwrap(),
            "内容"
        );
    }

    #[test]
    fn test_sha256() {
        assert_eq!(
            compute_sha256(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
