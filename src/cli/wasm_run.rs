//! `qi --target wasm run`: link the object file and run it with wasmtime or Node.

use super::commands::{link_wasm, program_failure, CliError};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Runs a WASI module in Node: `node -e <this> -- <module> [args…]`.
const NODE_HOST: &str = r#"
const { readFileSync, existsSync } = require("node:fs");
const { WASI } = require("node:wasi");
const [file, ...args] = process.argv.slice(1);
const preopens = { ".": "." };
if (existsSync("/tmp")) preopens["/tmp"] = "/tmp";
const wasi = new WASI({
  version: "preview1", args: [file, ...args], env: process.env, preopens, returnOnExit: true,
});
const instance = new WebAssembly.Instance(new WebAssembly.Module(readFileSync(file)), {
  wasi_snapshot_preview1: wasi.wasiImport,
});
process.exitCode = wasi.start(instance);
"#;

/// Import module that only a browser worker provides (HTTP and LLM calls).
const BROWSER_HOST_MODULE: &[u8] = b"qi_host";

#[derive(Debug, Clone, Copy, PartialEq)]
enum RunnerKind {
    Wasmtime,
    Node,
}

pub(super) struct WasmRunner {
    kind: RunnerKind,
    program: PathBuf,
}

impl WasmRunner {
    /// Picks `QI_WASM_RUNNER` if set, otherwise wasmtime, otherwise Node.
    pub(super) fn find() -> Result<Self, CliError> {
        if let Some(value) = std::env::var_os("QI_WASM_RUNNER").filter(|v| !v.is_empty()) {
            let program = PathBuf::from(value);
            let kind = runner_kind(&program).ok_or_else(|| {
                failure(format!(
                    "QI_WASM_RUNNER 只认 wasmtime 或 node（可以带路径），现在是 {}",
                    program.display()
                ))
            })?;
            if !starts(&program) {
                return Err(failure(format!(
                    "QI_WASM_RUNNER 指定的 {} 启动不了",
                    program.display()
                )));
            }
            return Ok(Self { kind, program });
        }
        for (kind, name) in [
            (RunnerKind::Wasmtime, "wasmtime"),
            (RunnerKind::Node, "node"),
        ] {
            let program = PathBuf::from(name);
            if starts(&program) {
                return Ok(Self { kind, program });
            }
        }
        Err(failure(
            "运行 WebAssembly 需要 wasmtime 或 Node.js（20 以上），两个都没找到。\n  \
             安装 wasmtime：https://wasmtime.dev\n  \
             只想编译不运行：qi --target wasm compile 程序.qi -o 程序.wasm"
                .to_string(),
        ))
    }

    /// Links `object`, runs the module with inherited stdio, and removes both files.
    pub(super) fn link_and_run(
        &self,
        object: &Path,
        args: &[String],
        verbose: bool,
    ) -> Result<(), CliError> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("qi-wasm-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let name = object.file_stem().unwrap_or_default();
        let module = dir.join(name).with_extension("wasm");
        let result =
            link_wasm(object, &module, verbose).and_then(|()| self.run(&module, args, verbose));
        let _ = std::fs::remove_file(object);
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    /// Links `object`, runs the module capturing stdout/stderr (for `qi --target wasm test`),
    /// and removes temporary artifacts.
    pub(super) fn link_and_run_capture(
        &self,
        object: &Path,
        verbose: bool,
    ) -> Result<std::process::Output, CliError> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("qi-wasm-test-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let name = object.file_stem().unwrap_or_default();
        let module = dir.join(name).with_extension("wasm");
        let result =
            link_wasm(object, &module, verbose).and_then(|()| self.run_capture(&module, verbose));
        let _ = std::fs::remove_file(object);
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    fn build_command(&self, module: &Path, args: &[String]) -> Result<Command, CliError> {
        if imports_module(&std::fs::read(module)?, BROWSER_HOST_MODULE) {
            return Err(failure(
                "这个程序用了 标准库.HTTP 或 标准库.大模型，在 wasm 里要由浏览器 Worker 提供网络，\
                 命令行跑不了。\n  先编译：qi --target wasm compile 程序.qi -o 程序.wasm\n  \
                 再参考 examples/wasm/ 在浏览器里运行；或去掉 --target wasm 直接原生运行。"
                    .to_string(),
            ));
        }
        let mut command = Command::new(&self.program);
        match self.kind {
            RunnerKind::Wasmtime => {
                command.args(["run", "-S", "inherit-env=y", "--dir", "."]);
                if Path::new("/tmp").exists() {
                    command.args(["--dir", "/tmp"]);
                }
            }
            RunnerKind::Node => {
                command.args(["--no-warnings", "-e", NODE_HOST, "--"]);
            }
        }
        command.arg(module).args(args);
        Ok(command)
    }

    fn run(&self, module: &Path, args: &[String], verbose: bool) -> Result<(), CliError> {
        let mut command = self.build_command(module, args)?;
        if verbose {
            eprintln!(
                "  wasm 运行: {} {}",
                self.program.display(),
                module.display()
            );
        }
        let status = command.status()?;
        if status.success() {
            Ok(())
        } else {
            Err(program_failure(status))
        }
    }

    fn run_capture(&self, module: &Path, verbose: bool) -> Result<std::process::Output, CliError> {
        let mut command = self.build_command(module, &[])?;
        if verbose {
            eprintln!(
                "  wasm 测试运行: {} {}",
                self.program.display(),
                module.display()
            );
        }
        command.output().map_err(CliError::Io)
    }
}

fn failure(message: String) -> CliError {
    CliError::ProgramExit { message, code: 1 }
}

fn runner_kind(program: &Path) -> Option<RunnerKind> {
    match program.file_stem()?.to_str()?.to_ascii_lowercase().as_str() {
        "wasmtime" => Some(RunnerKind::Wasmtime),
        "node" | "nodejs" => Some(RunnerKind::Node),
        _ => None,
    }
}

fn starts(program: &Path) -> bool {
    Command::new(program)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Whether the wasm module imports anything from `wanted`. Malformed input counts as no.
fn imports_module(wasm: &[u8], wanted: &[u8]) -> bool {
    const IMPORT_SECTION: u8 = 2;
    let mut rest = wasm.get(8..).unwrap_or_default(); // skip magic and version
    while let Some((&id, after_id)) = rest.split_first() {
        let Some((size, body)) = read_leb128(after_id) else {
            return false;
        };
        let Some(section) = body.get(..size) else {
            return false;
        };
        if id == IMPORT_SECTION {
            // Parse structured import entries: count * (mod_name, field_name, kind, desc)
            let Some((count, mut cur)) = read_leb128(section) else {
                return false;
            };
            for _ in 0..count {
                let Some((mod_len, after_ml)) = read_leb128(cur) else {
                    return false;
                };
                let Some((mod_name, after_mn)) = after_ml.split_at_checked(mod_len) else {
                    return false;
                };
                if mod_name == wanted {
                    return true;
                }
                let Some((field_len, after_fl)) = read_leb128(after_mn) else {
                    return false;
                };
                let Some((_, after_fn)) = after_fl.split_at_checked(field_len) else {
                    return false;
                };
                let Some((&kind, after_kind)) = after_fn.split_first() else {
                    return false;
                };
                cur = match kind {
                    0x00 => read_leb128(after_kind).map(|(_, r)| r),
                    0x01 => {
                        // table: elemtype(1) + limits(flags + min [+ max])
                        after_kind.get(1..).and_then(skip_limits)
                    }
                    0x02 => skip_limits(after_kind),
                    0x03 => after_kind.get(2..), // global: valtype(1) + mutability(1)
                    0x04 => after_kind
                        .get(1..)
                        .and_then(|r| read_leb128(r).map(|(_, r)| r)),
                    _ => return false,
                }
                .unwrap_or_default();
            }
            return false;
        }
        rest = &body[size..];
    }
    false
}

fn skip_limits(bytes: &[u8]) -> Option<&[u8]> {
    let (&flags, rest) = bytes.split_first()?;
    let (_, after_min) = read_leb128(rest)?;
    if flags & 0x01 != 0 {
        let (_, after_max) = read_leb128(after_min)?;
        Some(after_max)
    } else {
        Some(after_min)
    }
}

/// Decodes an unsigned LEB128 number; returns it with the remaining bytes.
fn read_leb128(bytes: &[u8]) -> Option<(usize, &[u8])> {
    let mut value = 0usize;
    for (i, &byte) in bytes.iter().enumerate().take(5) {
        value |= ((byte & 0x7f) as usize) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((value, &bytes[i + 1..]));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(sections: &[(u8, &[u8])]) -> Vec<u8> {
        let mut out = b"\0asm\x01\0\0\0".to_vec();
        for (id, body) in sections {
            out.push(*id);
            out.push(body.len() as u8);
            out.extend_from_slice(body);
        }
        out
    }

    #[test]
    fn finds_imports_only_in_the_import_section() {
        let import = b"\x01\x07qi_host\x01f\x00\x00";
        assert!(imports_module(
            &module(&[(1, b"\x00"), (2, import)]),
            b"qi_host"
        ));
        // The same bytes in a data section are just a string in the program.
        assert!(!imports_module(&module(&[(11, import)]), b"qi_host"));
        assert!(!imports_module(b"", b"qi_host"));
        assert!(!imports_module(b"\0asm\x01\0\0\0\x02\xff", b"qi_host"));
    }

    #[test]
    fn decodes_multi_byte_leb128() {
        assert_eq!(
            read_leb128(&[0xe5, 0x8e, 0x26, 9]),
            Some((624485, &[9u8][..]))
        );
        assert_eq!(read_leb128(&[0x80]), None);
    }

    #[test]
    fn recognises_runner_paths() {
        assert_eq!(
            runner_kind(Path::new("/opt/bin/wasmtime")),
            Some(RunnerKind::Wasmtime)
        );
        assert_eq!(runner_kind(Path::new("node")), Some(RunnerKind::Node));
        assert_eq!(runner_kind(Path::new("python3")), None);
    }
}
