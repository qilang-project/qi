//! Fetches the Linux runtime archive from the release that matches this compiler, so
//! cross-compiling needs only `zig`. The archive is cached per compiler version.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const RELEASES: &str = "https://github.com/qilang-project/qi/releases/download";
const RUNTIME_IN_PACKAGE: &str = "lib/qi/libqi_runtime.a";

/// The cached archive for `arch`, if it was downloaded before.
pub fn cached(arch: &str) -> Option<PathBuf> {
    cache_path(arch).filter(|p| p.is_file())
}

/// Whether releases ship a Linux runtime for `arch`.
pub fn is_published(arch: &str) -> bool {
    package_arch(arch).is_some()
}

/// Downloads the archive for `arch` into the cache and returns its path.
pub fn download(arch: &str) -> Result<PathBuf, String> {
    let package_arch = package_arch(arch).ok_or_else(|| format!("发布包里没有 {arch} 版"))?;
    if std::env::var_os("QI_NO_DOWNLOAD").is_some_and(|v| !v.is_empty() && v != "0") {
        return Err("QI_NO_DOWNLOAD 关闭了自动下载".to_string());
    }
    let dest = cache_path(arch).ok_or("找不到缓存目录，请设置 QI_CACHE_DIR")?;
    // A mirror serves the same layout: <base>/<version>/<file>
    let base = std::env::var("QI_RELEASE_URL").unwrap_or_else(|_| RELEASES.to_string());
    let url = package_url(&base, package_arch);
    eprintln!("首次编译 Linux {arch} 程序，正在下载运行时（约 110 MB，只需一次）…\n  {url}");
    // The CLI runs inside an async runtime, where a blocking HTTP client would panic.
    std::thread::scope(|scope| {
        scope
            .spawn(|| fetch(&url, &dest))
            .join()
            .unwrap_or_else(|_| Err("下载线程异常退出".to_string()))
    })?;
    Ok(dest)
}

fn package_arch(arch: &str) -> Option<&'static str> {
    match arch {
        "x86_64" => Some("x64"),
        "aarch64" => Some("arm64"),
        _ => None,
    }
}

fn package_url(base: &str, package_arch: &str) -> String {
    let base = base.trim_end_matches('/');
    format!("{base}/{VERSION}/qi-{VERSION}-linux-{package_arch}.tar.gz")
}

fn cache_path(arch: &str) -> Option<PathBuf> {
    let root = crate::build_cache::cache_root()?;
    Some(
        root.join("runtime")
            .join(VERSION)
            .join(format!("linux-{arch}"))
            .join("libqi_runtime.a"),
    )
}

fn fetch(url: &str, dest: &Path) -> Result<(), String> {
    let response = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(30 * 60))
        .user_agent(concat!("qi/", env!("CARGO_PKG_VERSION")))
        .build()
        .and_then(|client| client.get(url).send())
        .map_err(|e| {
            format!("下载失败：{e}\n    检查网络，或用环境变量 QI_RELEASE_URL 指定镜像")
        })?;
    match response.status() {
        s if s.is_success() => extract_runtime(response, dest),
        s if s.as_u16() == 404 => Err(format!("没有找到 {VERSION} 版的发布包（HTTP 404）")),
        s => Err(format!("下载失败（HTTP {}）", s.as_u16())),
    }
}

/// Copies the runtime out of a release package. `dest` only appears once it is complete.
fn extract_runtime(package: impl Read, dest: &Path) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("下载或解包中断：{e}");
    let dir = dest.parent().ok_or("缓存路径无效")?;
    std::fs::create_dir_all(dir).map_err(failed)?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(package));
    for entry in archive.entries().map_err(failed)? {
        let mut entry = entry.map_err(failed)?;
        let path = entry.path().map_err(failed)?;
        if path.strip_prefix(".").unwrap_or(&path) != Path::new(RUNTIME_IN_PACKAGE) {
            continue;
        }
        // Unique name: two compilers may download at the same time.
        let partial = dir.join(format!("download-{}.part", std::process::id()));
        let saved = save(&mut entry, &partial)
            .and_then(|()| std::fs::rename(&partial, dest))
            .map_err(failed);
        if saved.is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        return saved;
    }
    Err(format!("发布包里没有 {RUNTIME_IN_PACKAGE}"))
}

fn save(entry: &mut tar::Entry<impl Read>, path: &Path) -> std::io::Result<()> {
    let expected = entry.size();
    let mut file = std::fs::File::create(path)?;
    let copied = std::io::copy(entry, &mut file)?;
    if copied != expected {
        return Err(std::io::Error::other(format!(
            "应有 {expected} 字节，只收到 {copied}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(files: &[(&str, &[u8])]) -> Vec<u8> {
        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none());
        let mut tar = tar::Builder::new(gz);
        for (name, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            tar.append_data(&mut header, name, *data).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn extracts_only_the_plain_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a/libqi_runtime.a");
        let bytes = package(&[
            ("lib/qi/libqi_runtime_gui.a", b"gui"),
            ("lib/qi/libqi_runtime.a", b"plain"),
        ]);
        extract_runtime(&bytes[..], &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"plain");
    }

    #[test]
    fn a_cut_off_download_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a/libqi_runtime.a");
        let bytes = package(&[("lib/qi/libqi_runtime.a", &[7; 100_000])]);
        assert!(extract_runtime(&bytes[..50_000], &dest).is_err());
        assert_eq!(
            std::fs::read_dir(dest.parent().unwrap()).unwrap().count(),
            0
        );
    }

    #[test]
    fn rejects_a_package_without_the_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = package(&[("bin/qi", b"x")]);
        assert!(extract_runtime(&bytes[..], &dir.path().join("lib.a")).is_err());
    }

    #[test]
    fn package_names_match_the_release_workflow() {
        assert_eq!(
            package_url("https://mirror/", "arm64"),
            format!("https://mirror/{VERSION}/qi-{VERSION}-linux-arm64.tar.gz")
        );
        assert!(!is_published("loongarch64"));
    }
}
