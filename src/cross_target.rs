//! Which targets this machine can build for and run. Checked before compiling, so an
//! unsupported target gets a plain explanation instead of a linker error.

use crate::config::{CompilationTarget, CompilerConfig};

/// The machine the compiler runs on, named like `std::env::consts::{OS, ARCH}`.
#[derive(Clone, Copy)]
struct Host<'a> {
    os: &'a str,
    arch: &'a str,
}

const THIS_MACHINE: Host<'static> = Host {
    os: std::env::consts::OS,
    arch: std::env::consts::ARCH,
};

/// Fails if this machine cannot build for the configured target.
pub fn ensure_buildable(config: &CompilerConfig) -> Result<(), String> {
    check_build(
        THIS_MACHINE,
        config.target_platform,
        config.target_arch.as_deref(),
        config.library_kind.is_some(),
    )
}

/// Fails if a program built for the configured target cannot run on this machine (allows Wasm for `qi run`).
pub fn ensure_runnable(config: &CompilerConfig) -> Result<(), String> {
    ensure_buildable(config)?;
    let (target, arch) = (config.target_platform, config.target_arch.as_deref());
    if target == CompilationTarget::Wasm || is_host(THIS_MACHINE, target, arch) {
        return Ok(());
    }
    Err(format!(
        "{} 程序不能在本机（{}）上运行。\n  先编译：qi --target linux{} compile 程序.qi -o 程序\n  \
         再把产物拷到目标机器上运行；要在本机运行就去掉 --target 和 --arch。",
        target_label(target, arch, THIS_MACHINE),
        host_label(THIS_MACHINE),
        arch.map(|a| format!(" --arch {a}")).unwrap_or_default(),
    ))
}

/// Fails if the target cannot execute natively on this machine (used by `qi debug`).
pub fn ensure_host_runnable(config: &CompilerConfig) -> Result<(), String> {
    ensure_buildable(config)?;
    let (target, arch) = (config.target_platform, config.target_arch.as_deref());
    if is_host(THIS_MACHINE, target, arch) {
        return Ok(());
    }
    if target == CompilationTarget::Wasm {
        return Err(
            "WebAssembly 目标暂不支持 debug；请使用 `qi --target wasm run` / `qi --target wasm test` 或去掉 --target wasm。"
                .to_string(),
        );
    }
    ensure_runnable(config)
}

fn check_build(
    host: Host,
    target: CompilationTarget,
    arch: Option<&str>,
    library: bool,
) -> Result<(), String> {
    if is_host(host, target, arch) {
        return Ok(());
    }
    let wanted = target_label(target, arch, host);
    if library && target != CompilationTarget::Wasm {
        return Err(format!(
            "--库 只能给本机（{}）或 WebAssembly（--target wasm）构建，还不支持 {wanted}。\n  请在目标系统上构建这个库。",
            host_label(host)
        ));
    }
    let hint = match target {
        CompilationTarget::Wasm => return Ok(()),
        // zig links Linux programs, but only from another operating system
        CompilationTarget::Linux if host.os != "linux" => return Ok(()),
        // `--arch` alone keeps the host's system, which is rarely what was meant
        CompilationTarget::MacOS | CompilationTarget::Windows
            if os_name(target) == host.os && arch.is_some() =>
        {
            "如果想编译 Linux 程序，请同时加上 --target linux。"
        }
        _ => "请在目标系统上安装奇语后编译，或用 GitHub Actions 在对应系统上构建。",
    };
    Err(format!(
        "还不能从本机（{}）编译 {wanted} 程序。\n  {hint}\n  本机能编译：{}。",
        host_label(host),
        if host.os == "linux" {
            "本机程序、WebAssembly（--target wasm）"
        } else {
            "本机程序、Linux（--target linux）、WebAssembly（--target wasm）"
        }
    ))
}

fn is_host(host: Host, target: CompilationTarget, arch: Option<&str>) -> bool {
    os_name(target) == host.os && arch.is_none_or(|a| a == host.arch)
}

fn os_name(target: CompilationTarget) -> &'static str {
    match target {
        CompilationTarget::Linux => "linux",
        CompilationTarget::Windows => "windows",
        CompilationTarget::MacOS => "macos",
        CompilationTarget::Wasm => "wasm",
    }
}

fn os_label(os: &str) -> &str {
    match os {
        "linux" => "Linux",
        "windows" => "Windows",
        "macos" => "macOS",
        "wasm" => "WebAssembly",
        other => other,
    }
}

fn host_label(host: Host) -> String {
    format!("{} {}", os_label(host.os), host.arch)
}

fn target_label(target: CompilationTarget, arch: Option<&str>, host: Host) -> String {
    let os = os_label(os_name(target));
    if target == CompilationTarget::Wasm {
        return os.to_string();
    }
    // Same defaults as code generation: the host's own arch, or x86_64 when crossing.
    let default = if os_name(target) == host.os {
        host.arch
    } else {
        "x86_64"
    };
    format!("{os} {}", arch.unwrap_or(default))
}

#[cfg(test)]
mod tests {
    use super::*;
    use CompilationTarget::{Linux, MacOS, Wasm, Windows};

    const MAC: Host = Host {
        os: "macos",
        arch: "aarch64",
    };
    const LINUX: Host = Host {
        os: "linux",
        arch: "x86_64",
    };
    const WINDOWS: Host = Host {
        os: "windows",
        arch: "x86_64",
    };

    #[test]
    fn allows_native_linux_and_wasm() {
        for (host, target, arch) in [
            (MAC, MacOS, None),
            (MAC, MacOS, Some("aarch64")),
            (MAC, Linux, None),
            (MAC, Linux, Some("loongarch64")),
            (WINDOWS, Windows, None),
            (WINDOWS, Linux, Some("aarch64")),
            (LINUX, Linux, Some("x86_64")),
            (LINUX, Wasm, None),
        ] {
            assert_eq!(check_build(host, target, arch, false), Ok(()));
        }
    }

    #[test]
    fn rejects_targets_that_cannot_be_linked() {
        for (host, target, arch, expected) in [
            (MAC, Windows, None, "Windows x86_64"),
            (MAC, MacOS, Some("x86_64"), "macOS x86_64"),
            (WINDOWS, MacOS, None, "macOS x86_64"),
            (LINUX, Windows, None, "Windows x86_64"),
            (LINUX, Linux, Some("aarch64"), "Linux aarch64"),
        ] {
            let message = check_build(host, target, arch, false).unwrap_err();
            assert!(message.contains(expected), "{message}");
            assert_eq!(message.contains("--target linux）"), host.os != "linux");
        }
    }

    #[test]
    fn arch_alone_suggests_the_linux_target() {
        let message = check_build(MAC, MacOS, Some("loongarch64"), false).unwrap_err();
        assert!(message.contains("请同时加上 --target linux"), "{message}");
    }

    #[test]
    fn libraries_allow_native_and_wasm() {
        assert_eq!(check_build(MAC, MacOS, None, true), Ok(()));
        assert_eq!(check_build(MAC, Wasm, None, true), Ok(()));
        let message = check_build(MAC, Linux, None, true).unwrap_err();
        assert!(message.contains("--库 只能给本机"), "{message}");
    }
}
