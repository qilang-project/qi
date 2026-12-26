//! Fetches the Linux runtime archive from the release that matches this compiler, so
//! cross-compiling needs only `zig`. The package is checked against the release's
//! checksums, and the archive is cached per compiler version.

use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

/// The release tag of this compiler.
static TAG: LazyLock<String> = LazyLock::new(|| release_tag(env!("CARGO_PKG_VERSION")));
const RELEASES: &str = "https://github.com/qilang-project/qi/releases/download";
const CHECKSUMS: &str = "SHA256SUMS.txt";
const RUNTIME_IN_PACKAGE: &str = "lib/qi/libqi_runtime.a";
/// Hard cap on extracted `libqi_runtime.a` size before SHA-256 verification completes (512 MiB).
const MAX_RUNTIME_BYTES: u64 = 512 * 1024 * 1024;
static DOWNLOAD_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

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
    let base = base.trim_end_matches('/');
    if !base.starts_with("https://")
        && std::env::var_os("QI_ALLOW_INSECURE_DOWNLOAD").is_none_or(|v| v.is_empty() || v == "0")
    {
        return Err(format!(
            "为防止篡改，QI_RELEASE_URL 必须使用 https://（当前：{base}）"
        ));
    }
    let package = package_name(package_arch);
    let url = format!("{base}/{}/{package}", *TAG);
    eprintln!("首次编译 Linux {arch} 程序，正在下载运行时（约 110 MB，只需一次）…\n  {url}");
    // The CLI runs inside an async runtime, where a blocking HTTP client would panic.
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let checksum = fetch_checksum(base, &package)?;
                extract_verified(get(&url)?, &checksum, &dest)
            })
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

/// Tags zero-pad the month and day (`2027.01.05-1`), which Cargo does not allow
/// in a version (`2027.1.5-1`).
fn release_tag(version: &str) -> String {
    let (date, release) = version.split_once('-').unwrap_or((version, ""));
    match date.split('.').collect::<Vec<_>>()[..] {
        [year, month, day] if year.len() == 4 => format!("{year}.{month:0>2}.{day:0>2}-{release}"),
        _ => version.to_string(),
    }
}

fn package_name(package_arch: &str) -> String {
    format!("qi-{}-linux-{package_arch}.tar.gz", *TAG)
}

fn cache_path(arch: &str) -> Option<PathBuf> {
    let root = crate::build_cache::cache_root()?;
    Some(
        root.join("runtime")
            .join(TAG.as_str())
            .join(format!("linux-{arch}"))
            .join("libqi_runtime.a"),
    )
}

fn get(url: &str) -> Result<reqwest::blocking::Response, String> {
    let response = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30 * 60))
        .user_agent(concat!("qi/", env!("CARGO_PKG_VERSION")))
        .build()
        .and_then(|client| client.get(url).send())
        .map_err(|e| {
            format!("下载失败：{e}\n    检查网络，或用环境变量 QI_RELEASE_URL 指定镜像")
        })?;
    match response.status() {
        s if s.is_success() => Ok(response),
        s => Err(format!("下载失败（HTTP {}）：{url}", s.as_u16())),
    }
}

/// The published checksum of `package`. GitHub is asked first even when a mirror is set,
/// so that a mirror cannot vouch for its own files while GitHub is reachable.
fn fetch_checksum(base: &str, package: &str) -> Result<String, String> {
    let mut sources = vec![RELEASES];
    if base != RELEASES {
        sources.push(base);
    }
    let mut error = String::new();
    for source in sources {
        let list = get(&format!("{source}/{}/{CHECKSUMS}", *TAG))
            .and_then(|r| r.text().map_err(|e| format!("下载失败：{e}")));
        match list {
            Ok(list) => {
                return find_checksum(&list, package)
                    .ok_or_else(|| format!("{CHECKSUMS} 里没有 {package}，无法校验"))
            }
            Err(e) => error = e,
        }
    }
    Err(format!(
        "拿不到 {} 版的校验和，为安全起见不下载\n    {error}",
        *TAG
    ))
}

/// Looks `package` up in `sha256sum` output: `<hex>  <name>`, or `<hex> *<name>`.
fn find_checksum(list: &str, package: &str) -> Option<String> {
    list.lines().find_map(|line| {
        let (hash, name) = line.split_once(char::is_whitespace)?;
        let name = name.trim().trim_start_matches('*');
        (name == package && hash.len() == 64).then(|| hash.to_ascii_lowercase())
    })
}

/// Hashes everything that is read through it.
struct HashingReader<R> {
    inner: R,
    hasher: Sha256,
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }
}

/// Puts the runtime from `package` at `dest`, but only if the whole package matches
/// `checksum`.
fn extract_verified(package: impl Read, checksum: &str, dest: &Path) -> Result<(), String> {
    let interrupted = |e: std::io::Error| format!("下载或解包中断：{e}");
    let dir = dest.parent().ok_or("缓存路径无效")?;
    std::fs::create_dir_all(dir).map_err(interrupted)?;
    // Unique name: two compilers or threads may download at the same time.
    let seq = DOWNLOAD_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let partial = dir.join(format!("download-{}-{seq}.part", std::process::id()));
    let mut package = HashingReader {
        inner: package,
        hasher: Sha256::new(),
    };
    let result = extract_runtime(&mut package, &partial).and_then(|()| {
        // The checksum covers the whole package, not just the part up to the runtime.
        std::io::copy(&mut package, &mut std::io::sink()).map_err(interrupted)?;
        let actual = crate::build_cache::hex(&package.hasher.finalize());
        if actual != checksum {
            return Err(format!(
                "校验和不符，已丢弃下载的文件\n    应为 {checksum}\n    实际 {actual}"
            ));
        }
        match std::fs::rename(&partial, dest) {
            Ok(()) => Ok(()),
            // On Windows, a concurrent process may have already placed the verified cache file.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && dest.is_file() => {
                let _ = std::fs::remove_file(&partial);
                Ok(())
            }
            Err(e) => Err(interrupted(e)),
        }
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result
}

/// Copies the runtime out of a release package.
fn extract_runtime(package: impl Read, dest: &Path) -> Result<(), String> {
    let interrupted = |e: std::io::Error| format!("下载或解包中断：{e}");
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(package));
    for entry in archive.entries().map_err(interrupted)? {
        let mut entry = entry.map_err(interrupted)?;
        let path = entry.path().map_err(interrupted)?;
        if path.strip_prefix(".").unwrap_or(&path) == Path::new(RUNTIME_IN_PACKAGE) {
            if !entry.header().entry_type().is_file() {
                return Err(format!("{RUNTIME_IN_PACKAGE} 不是普通文件"));
            }
            if entry.size() > MAX_RUNTIME_BYTES {
                return Err(format!(
                    "{RUNTIME_IN_PACKAGE} 体积超出上限（{} > {} 字节）",
                    entry.size(),
                    MAX_RUNTIME_BYTES
                ));
            }
            return save(&mut entry, dest).map_err(interrupted);
        }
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

    fn sum(bytes: &[u8]) -> String {
        crate::sha256_hex(bytes)
    }

    #[test]
    fn extracts_only_the_plain_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a/libqi_runtime.a");
        let bytes = package(&[
            ("lib/qi/libqi_runtime_gui.a", b"gui"),
            ("lib/qi/libqi_runtime.a", b"plain"),
            ("lib/qi/after.a", &[1; 50_000]),
        ]);
        extract_verified(&bytes[..], &sum(&bytes), &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"plain");
    }

    #[test]
    fn bad_packages_leave_nothing_behind() {
        let good = package(&[
            ("lib/qi/libqi_runtime.a", &[7; 100_000]),
            ("lib/qi/after.a", &[1; 50_000]),
        ]);
        let missing = package(&[("bin/qi", b"x")]);
        // Damaged after the runtime: only the checksum can notice.
        let mut damaged = good.clone();
        let at = good.len() - 2_000;
        damaged[at] ^= 1;
        for (bytes, checksum, expected) in [
            (&good[..50_000], sum(&good), "中断"),
            (&damaged[..], sum(&good), "校验和不符"),
            (&good[..], "0".repeat(64), "校验和不符"),
            (&missing[..], sum(&missing), "发布包里没有"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let error = extract_verified(bytes, &checksum, &dir.path().join("lib.a")).unwrap_err();
            assert!(error.contains(expected), "{error}");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn finds_the_checksum_of_the_exact_package() {
        let (a, b) = ("a".repeat(64), "B".repeat(64));
        let list = format!("{a}  x-qi.tar.gz\n{b} *qi.tar.gz\nshort  other\n");
        assert_eq!(find_checksum(&list, "qi.tar.gz"), Some("b".repeat(64)));
        assert_eq!(find_checksum(&list, "x-qi.tar.gz"), Some(a));
        assert_eq!(find_checksum(&list, "other"), None);
        assert_eq!(find_checksum(&list, "missing"), None);
    }

    #[test]
    fn package_names_match_the_release_workflow() {
        assert_eq!(
            package_name("arm64"),
            format!("qi-{}-linux-arm64.tar.gz", *TAG)
        );
        assert!(!is_published("loongarch64"));
    }

    #[test]
    fn release_tags_are_zero_padded() {
        assert_eq!(release_tag("2027.1.5-1"), "2027.01.05-1");
        assert_eq!(release_tag("2026.12.26-10"), "2026.12.26-10");
        assert_eq!(release_tag("0.0.0-dev"), "0.0.0-dev");
    }
}
