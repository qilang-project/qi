//! Finds a working LLDB and starts it for `qi debug --lldb`, `qi debug --附加` and `qi dap`.
//!
//! An installed LLDB is not always usable: Apple's crashes while loading any program when it is
//! older than the system. Every candidate is therefore tried on the program to be debugged.

use super::commands::CliError;
use std::ffi::OsStr;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const FORMATTERS: &str = include_str!("../../qi-vscode/debugger/qi_lldb.py");

fn error(message: impl Into<String>) -> CliError {
    CliError::Compilation(crate::CompilerError::Codegen(message.into()))
}

/// Writes the formatters that belong to this compiler, or uses `QI_LLDB_SCRIPT`. An installed
/// copy may come from another version, whose object layout it would misread.
pub fn formatter_script() -> Result<PathBuf, CliError> {
    if let Some(path) = std::env::var_os("QI_LLDB_SCRIPT").map(PathBuf::from) {
        if path.is_file() {
            return Ok(path);
        }
    }
    let dir = crate::build_cache::cache_root()
        .map(|root| root.join("lldb").join(env!("QI_VERSION")))
        .ok_or_else(|| error("找不到缓存目录"))?;
    // LLDB imports the file as a module, so its name is fixed.
    let path = dir.join("qi_lldb.py");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(FORMATTERS) {
        std::fs::create_dir_all(&dir).map_err(CliError::Io)?;
        let fresh = dir.join(format!("qi_lldb.{}.tmp", std::process::id()));
        std::fs::write(&fresh, FORMATTERS).map_err(CliError::Io)?;
        std::fs::rename(&fresh, &path).map_err(CliError::Io)?;
    }
    Ok(path)
}

/// Installed LLDBs, most preferred first: `QI_LLDB`, `PATH`, then the usual places.
fn candidates() -> Vec<PathBuf> {
    let exe = format!("lldb{}", std::env::consts::EXE_SUFFIX);
    let mut found: Vec<PathBuf> = Vec::new();
    found.extend(std::env::var_os("QI_LLDB").map(PathBuf::from));
    if let Some(path) = std::env::var_os("PATH") {
        found.extend(std::env::split_paths(&path).map(|dir| dir.join(&exe)));
    }
    if cfg!(target_os = "macos") {
        for dir in [
            "/Applications/Xcode.app/Contents/Developer/usr/bin",
            "/Library/Developer/CommandLineTools/usr/bin",
            "/opt/homebrew/opt/lldb/bin",
            "/opt/homebrew/opt/llvm/bin",
            "/usr/local/opt/lldb/bin",
            "/usr/local/opt/llvm/bin",
        ] {
            found.push(Path::new(dir).join(&exe));
        }
    } else if cfg!(target_os = "linux") {
        for version in (15..=30).rev() {
            found.push(format!("/usr/lib/llvm-{version}/bin/lldb").into());
        }
    } else if cfg!(windows) {
        found.push(r"C:\Program Files\LLVM\bin\lldb.exe".into());
    }
    let mut seen = std::collections::HashSet::new();
    found.retain(|p| p.is_file() && seen.insert(p.canonicalize().unwrap_or_else(|_| p.clone())));
    found
}

/// A command for `tool`, with what a non-Apple LLDB needs to control processes on macOS.
fn command(tool: &Path) -> Command {
    let mut cmd = Command::new(tool);
    if cfg!(target_os = "macos") && std::env::var_os("LLDB_DEBUGSERVER_PATH").is_none() {
        const SERVER: &str = "LLDB.framework/Versions/A/Resources/debugserver";
        // Only Apple's debugserver is signed with the right to control other processes.
        if let Some(server) = [
            "/Applications/Xcode.app/Contents/SharedFrameworks",
            "/Library/Developer/CommandLineTools/Library/PrivateFrameworks",
        ]
        .iter()
        .map(|dir| Path::new(dir).join(SERVER))
        .find(|p| p.is_file())
        {
            cmd.env("LLDB_DEBUGSERVER_PATH", server);
        }
    }
    cmd
}

/// Whether this LLDB can load `program` at all.
fn loads(lldb: &Path, program: &Path) -> bool {
    command(lldb)
        .args(["--no-lldbinit", "--batch"])
        .arg(program)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn working_lldb(program: &Path) -> Result<PathBuf, CliError> {
    let all = candidates();
    if let Some(good) = all.iter().find(|lldb| loads(lldb, program)) {
        return Ok(good.clone());
    }
    let install = if cfg!(target_os = "macos") {
        "brew install lldb"
    } else {
        "https://lldb.llvm.org"
    };
    if all.is_empty() {
        return Err(error(format!("没有安装 LLDB：{install}")));
    }
    let broken: Vec<String> = all.iter().map(|p| p.display().to_string()).collect();
    Err(error(format!(
        "LLDB 无法加载程序（{}）：{install}",
        broken.join("、")
    )))
}

fn quoted(path: &Path) -> String {
    let text = path.display().to_string();
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn import_command() -> Result<String, CliError> {
    Ok(format!(
        "command script import {}",
        quoted(&formatter_script()?)
    ))
}

fn run_interactive(mut cmd: Command) -> Result<(), CliError> {
    let status = cmd.status().map_err(CliError::Io)?;
    if status.success() {
        Ok(())
    } else {
        Err(error(format!("LLDB 退出: {status}")))
    }
}

/// Debugs `program` in the terminal.
pub fn launch(program: &Path, args: &[String]) -> Result<(), CliError> {
    let mut cmd = command(&working_lldb(program)?);
    cmd.arg("-o")
        .arg(import_command()?)
        .arg("--")
        .arg(program)
        .args(args);
    run_interactive(cmd)
}

/// Debugs a running process in the terminal.
pub fn attach(pid: u32) -> Result<(), CliError> {
    let mut cmd = command(&working_lldb(&any_program()?)?);
    cmd.arg("-o").arg(import_command()?);
    cmd.arg("-p").arg(pid.to_string());
    run_interactive(cmd)
}

/// A program to try an LLDB on when the one to be debugged is not known yet.
fn any_program() -> Result<PathBuf, CliError> {
    let sh = PathBuf::from("/bin/sh");
    if sh.is_file() {
        return Ok(sh);
    }
    std::env::current_exe().map_err(CliError::Io)
}

/// `qi dap`: speaks the Debug Adapter Protocol on stdin/stdout, for editors.
pub fn run_dap() -> Result<(), CliError> {
    let program = any_program()?;
    let is_adapter = |p: &PathBuf| p.is_file();
    let adapter = candidates()
        .into_iter()
        .filter_map(|lldb| {
            let suffix = std::env::consts::EXE_SUFFIX;
            let dir = lldb.canonicalize().ok()?.parent()?.to_path_buf();
            let near = |dir: &Path| dir.join(format!("lldb-dap{suffix}"));
            let adapter = [near(&dir), near(lldb.parent()?), apple_adapter(&lldb)]
                .into_iter()
                .find(is_adapter)?;
            Some((lldb, adapter))
        })
        .find(|(lldb, _)| loads(lldb, &program))
        .map(|(_, adapter)| adapter);
    let Some(adapter) = adapter else {
        // Reports the missing or broken LLDB; reaching past it means only the adapter is absent.
        let lldb = working_lldb(&program)?;
        return Err(error(format!("{} 没有 lldb-dap", lldb.display())));
    };
    let mut cmd = command(&adapter);
    // Older adapters do not have this option; there the editor imports the formatters.
    let help = command(&adapter).arg("--help").output();
    if help.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("--pre-init-command")) {
        cmd.arg("--pre-init-command").arg(import_command()?);
    }
    let mut child = cmd.stdin(Stdio::piped()).spawn().map_err(CliError::Io)?;
    let to_adapter = child.stdin.take().expect("stdin is piped");
    // Dropping the pipe when the editor goes away is what ends the adapter.
    std::thread::spawn(move || forward_requests(std::io::stdin().lock(), to_adapter));
    let status = child.wait().map_err(CliError::Io)?;
    if status.success() {
        Ok(())
    } else {
        Err(error(format!("lldb-dap 退出: {status}")))
    }
}

/// Copies DAP messages from the editor to the adapter, adjusting them with [`adapt_request`].
fn forward_requests(mut from: impl BufRead, mut to: impl Write) -> std::io::Result<()> {
    loop {
        let mut length = None;
        loop {
            let mut line = String::new();
            if from.read_line(&mut line)? == 0 {
                return Ok(());
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse::<u64>().ok();
                }
            }
        }
        let length = length.ok_or(std::io::ErrorKind::InvalidData)?;
        let mut body = Vec::new();
        from.by_ref().take(length).read_to_end(&mut body)?;
        let body = adapt_request(&body).unwrap_or(body);
        write!(to, "Content-Length: {}\r\n\r\n", body.len())?;
        to.write_all(&body)?;
        to.flush()?;
    }
}

/// LLDB resolves hovers, and variables typed into the console, with a parser that only takes
/// ASCII names. As a watch the same text goes to the expression evaluator, which takes any.
fn adapt_request(body: &[u8]) -> Option<Vec<u8>> {
    let mut request: serde_json::Value = serde_json::from_slice(body).ok()?;
    if request["command"] != "evaluate" {
        return None;
    }
    let arguments = &mut request["arguments"];
    let expression = arguments["expression"].as_str()?;
    let is_value = !expression.is_ascii() && !expression.trim().contains(char::is_whitespace);
    let context = arguments["context"].as_str()?;
    if !is_value || !matches!(context, "hover" | "repl") {
        return None;
    }
    arguments["context"] = "watch".into();
    serde_json::to_vec(&request).ok()
}

/// `/usr/bin/lldb` is a stub; the adapter is in the developer tools it forwards to.
fn apple_adapter(lldb: &Path) -> PathBuf {
    if lldb.parent().map(Path::as_os_str) == Some(OsStr::new("/usr/bin")) {
        PathBuf::from("/Library/Developer/CommandLineTools/usr/bin/lldb-dap")
    } else {
        PathBuf::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_hovers_become_watches_and_the_rest_passes_unchanged() {
        let evaluate = |expression: &str, context: &str| {
            serde_json::json!({"seq": 1, "command": "evaluate",
                "arguments": {"expression": expression, "context": context}})
            .to_string()
        };
        let sent = [
            evaluate("客人.姓名", "hover"),
            evaluate("p 客人", "repl"),
            evaluate("count", "hover"),
            r#"{"command":"next","arguments":{}}"#.to_string(),
        ];
        let input: String = sent
            .iter()
            .map(|m| format!("Content-Length: {}\r\n\r\n{m}", m.len()))
            .collect();
        let mut output = Vec::new();
        forward_requests(input.as_bytes(), &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        let received: Vec<&str> = output
            .split("Content-Length: ")
            .skip(1)
            .map(|m| m.split_once("\r\n\r\n").unwrap().1)
            .collect();
        let hover: serde_json::Value = serde_json::from_str(received[0]).unwrap();
        assert_eq!(hover["arguments"]["context"], "watch");
        assert_eq!(hover["arguments"]["expression"], "客人.姓名");
        assert_eq!(received[1..], sent[1..]);
    }
}
