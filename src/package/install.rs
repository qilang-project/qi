//! 注册中心包的下载 / 校验 / 落地。
//!
//! 落地布局是**扁平**的：`<项目根>/qi_packages/<别名>/`，跟编译器原有的
//! 第三方包解析路径一致（见 lib.rs 的 `resolve_package_path_from_root`）。
//!
//! 每个装好的包根写一个 [`标记文件名`]，记 名称/版本/sha256/来源。有它才能做到：
//! - **幂等**：再装一次时先比对标记，一致就跳过，不白下一遍
//! - **写 qi.lock**：lock 的 sha256 从这里读，不用重新算包体

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::archive;
use super::registry::RegistryClient;

/// 装好的包根里记录来源的元数据文件名（与远程 git 依赖的 `.qi_source.toml` 平行）。
pub const MARKER_FILE_NAME: &str = ".qi_registry.toml";

/// 安装标记的内容。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallMarker {
    #[serde(rename = "名称")]
    pub ident_name: String,
    #[serde(rename = "版本")]
    pub version: String,
    #[serde(rename = "sha256")]
    pub sha256: String,
    #[serde(rename = "来源")]
    pub source_url: String,
}

/// 读取已装包的标记（不存在 / 读不动 → None）。
///
/// 跟 qi.toml / qi.lock 走同一条中文键归一化：写出来的是带引号的形式，
/// 但这文件躺在包目录里，人看见了顺手改成裸键 `名称 = "…"` 是很自然的事，
/// 那在 TOML 1.0 里非法 —— 不归一化的话表现是「莫名其妙每次都重装」。
pub fn read_marker(package_dir: &Path) -> Option<InstallMarker> {
    let content = std::fs::read_to_string(package_dir.join(MARKER_FILE_NAME)).ok()?;
    toml::from_str(&crate::package::normalize_manifest_text(&content)).ok()
}

fn write_marker(package_dir: &Path, marker: &InstallMarker) -> Result<(), String> {
    let content =
        toml::to_string_pretty(marker).map_err(|e| format!("序列化安装标记失败: {}", e))?;
    std::fs::write(package_dir.join(MARKER_FILE_NAME), content)
        .map_err(|e| format!("写入安装标记失败 {}: {}", package_dir.display(), e))
}

/// 一次安装的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallResult {
    /// 已装好且 sha256 一致 —— 跳过
    AlreadyInstalled(String),
    /// 本次真装了（可能是首装，也可能是内容对不上后重装）
    Installed {
        version: String,
        sha256: String,
        file_count: usize,
    },
}

/// 安装一个注册中心包到 `包目录`（幂等）。
///
/// `锁定sha256` 来自 qi.lock：给了就以它为准 —— lock 的意义就是把版本内容钉死，
/// 注册中心事后改了同一个版本号的包体（协议禁止但要防），或者 lock 被人改坏，
/// 都必须当场停下来而不是默默装个别的东西。
pub fn install_one_package(
    registry: &RegistryClient,
    ident_name: &str,
    version: &str,
    package_dir: &Path,
    locked_sha256: Option<&str>,
) -> Result<InstallResult, String> {
    // ── 幂等短路：目录在、标记在、版本对、sha256 对上就直接跳过 ──
    if let Some(marker) = read_marker(package_dir) {
        let expected = locked_sha256.unwrap_or(marker.sha256.as_str());
        if marker.version == version
            && marker.sha256 == expected
            && package_dir.join("qi.toml").exists()
        {
            return Ok(InstallResult::AlreadyInstalled(marker.version));
        }
    }

    // ── 先问元数据：拿权威 sha256，顺便把「没这个版本」跟「服务挂了」分开 ──
    let metadata = registry
        .get_version_meta(ident_name, version)?
        .ok_or_else(|| {
            format!(
                "注册中心 {} 上没有 {} 的 {} 版本\n  用 `qi 包 搜索 {}` 看看有哪些包，或确认版本号",
                registry.base_url(),
                ident_name,
                version,
                ident_name
            )
        })?;

    if metadata.sha256.trim().is_empty() {
        return Err(format!(
            "注册中心 {} 返回的 {} {} 版本元数据里没有 sha256，无法校验完整性，拒绝安装",
            registry.base_url(),
            ident_name,
            version
        ));
    }

    // lock 钉死的与注册中心当前给的不一致 —— 不下载就先停
    if let Some(locked) = locked_sha256 {
        if locked != metadata.sha256 {
            return Err(format!(
                "qi.lock 锁定的 {} {} 与注册中心当前的对不上，拒绝安装：\n  qi.lock : {}\n  注册中心: {}\n  版本内容一旦发布就不可变。要么 lock 被改过，要么注册中心换掉了同版本的包体。",
                ident_name, version, locked, metadata.sha256
            ));
        }
    }

    let pkg_body = registry.download(ident_name, version)?;
    let actual = archive::compute_sha256(&pkg_body);
    if actual != metadata.sha256 {
        return Err(format!(
            "{} {} 下载内容校验失败，已丢弃：\n  期望 sha256: {}\n  实际 sha256: {}\n  可能是传输损坏或注册中心数据不一致，重试一次；仍不符请报给注册中心维护者。",
            ident_name, version, metadata.sha256, actual
        ));
    }

    // ── 校验通过才动磁盘。先解到同级临时目录，成功后整体替换 ──
    // 直接往 包目录 里解会有半成品风险：解一半失败就留下个「看起来装好了、
    // 其实缺文件」的目录，下次幂等检查还可能因为标记不在而重装，但编译已经先炸了。
    let parent_dir = package_dir
        .parent()
        .ok_or_else(|| format!("无效的安装目录: {}", package_dir.display()))?;
    std::fs::create_dir_all(parent_dir)
        .map_err(|e| format!("创建 {} 失败: {}", parent_dir.display(), e))?;

    let tmp_dir = parent_dir.join(format!(
        ".{}.tmp{}",
        package_dir
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "pkg".to_string()),
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);

    let landed = (|| -> Result<usize, String> {
        let file_count = archive::unpack_tarball(&pkg_body, &tmp_dir)?;
        if !tmp_dir.join("qi.toml").exists() {
            return Err(format!(
                "{} {} 的包体里没有包根 qi.toml，不是合法的 qi 包",
                ident_name, version
            ));
        }
        write_marker(
            &tmp_dir,
            &InstallMarker {
                ident_name: ident_name.to_string(),
                version: version.to_string(),
                sha256: metadata.sha256.clone(),
                source_url: registry.base_url().to_string(),
            },
        )?;
        Ok(file_count)
    })();

    let file_count = match landed {
        Ok(n) => n,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err(e);
        }
    };

    // 内容对不上就是要**整体换掉**，不能只覆盖同名文件：旧版本多出来的
    // 文件留在那里，编译器的模块扫描照样能看见，会撞出莫名其妙的重复符号。
    let _ = std::fs::remove_dir_all(package_dir);
    std::fs::rename(&tmp_dir, package_dir).map_err(|e| {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        format!(
            "移动安装目录失败 {} -> {}: {}",
            tmp_dir.display(),
            package_dir.display(),
            e
        )
    })?;

    Ok(InstallResult::Installed {
        version: version.to_string(),
        sha256: metadata.sha256,
        file_count,
    })
}

/// 项目的 qi_packages 目录。
pub fn package_dir(project_root: &Path) -> PathBuf {
    project_root.join("qi_packages")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_marker_roundtrip() {
        let tmp = tempfile::TempDir::new().unwrap();
        let marker = InstallMarker {
            ident_name: "试验包".to_string(),
            version: "0.1.0".to_string(),
            sha256: "abc123".to_string(),
            source_url: "http://127.0.0.1:43510".to_string(),
        };
        write_marker(tmp.path(), &marker).unwrap();
        assert_eq!(read_marker(tmp.path()).unwrap(), marker);
    }

    #[test]
    fn test_missing_marker_returns_none() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert!(read_marker(tmp.path()).is_none());
    }
}
