//! Built-in MCP (Model Context Protocol) server for AI coding assistants (`qi mcp`).
//!
//! Speaks newline-delimited JSON-RPC 2.0 over stdio and exposes live compiler truth:
//! syntax/type checking, execution (native + WASM), formatting, standard library
//! signature lookup from `ModuleRegistry`, canonical reserved keywords, and verified
//! runnable starter templates.

use crate::cli::commands::CliError;
use crate::codegen::module_registry::ModuleRegistry;
use crate::formatter::Formatter;
use crate::parser::reserved::{CONTEXTUAL_WORDS, RESERVED_WORDS};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const PROTOCOL_VERSION: &str = "2025-03-26";
const SERVER_NAME: &str = "qi-mcp";

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Run the MCP server loop over stdin/stdout until EOF.
pub fn run_stdio() -> Result<(), CliError> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut writer = io::BufWriter::new(stdout.lock());
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line).map_err(CliError::Io)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(req) => handle_request(&req),
            Err(err) => Some(json_rpc_error(
                Value::Null,
                -32700,
                &format!("Parse error: {}", err),
            )),
        };
        if let Some(resp) = response {
            serde_json::to_writer(&mut writer, &resp)
                .map_err(|e| CliError::Package(format!("MCP serialize error: {}", e)))?;
            writer.write_all(b"\n").map_err(CliError::Io)?;
            writer.flush().map_err(CliError::Io)?;
        }
    }

    Ok(())
}

/// Dispatch a single JSON-RPC 2.0 message. Returns `None` for notifications.
pub(crate) fn handle_request(req: &Value) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");

    // Notifications carry no `id` and must not receive a response.
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id = id.unwrap_or(Value::Null);
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(PROTOCOL_VERSION);
            let proto = match client_ver {
                "2024-11-05" | "2025-03-26" | "2025-06-18" => client_ver,
                _ => PROTOCOL_VERSION,
            };
            Some(json_rpc_result(
                id,
                json!({
                    "protocolVersion": proto,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": SERVER_NAME,
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "instructions": "Qi (奇语) compiler MCP server. Use qi_stdlib_search / qi_keywords / qi_examples before guessing Qi APIs, then verify code with qi_check and qi_run."
                }),
            ))
        }
        "ping" => Some(json_rpc_result(id, json!({}))),
        "tools/list" => Some(json_rpc_result(id, json!({ "tools": tool_definitions() }))),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let (text, is_error) = dispatch_tool(name, &args);
            Some(json_rpc_result(
                id,
                json!({
                    "content": [{ "type": "text", "text": text }],
                    "isError": is_error
                }),
            ))
        }
        _ => Some(json_rpc_error(
            id,
            -32601,
            &format!("Method not found: {}", method),
        )),
    }
}

fn json_rpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn json_rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "qi_check",
            "description": "Syntax-check and type-check Qi (.qi) source code or a file using the live qi compiler.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "code": { "type": "string", "description": "Inline Qi source code to check (mutually exclusive with file)." },
                    "file": { "type": "string", "description": "Path to a .qi file to check." },
                    "cwd": { "type": "string", "description": "Optional working directory for resolving qi.toml / relative imports." }
                }
            }
        },
        {
            "name": "qi_run",
            "description": "Compile and run Qi (.qi) source code or a file (native or wasm compile check), returning stdout, stderr, and exit code. Optionally enables ARC leak report, typed per-struct memory profiling, TLS CPU profiling (with self-time & SVG flamegraph), or crash stack traces.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "code": { "type": "string", "description": "Inline Qi source code to run (mutually exclusive with file)." },
                    "file": { "type": "string", "description": "Path to a .qi file to run." },
                    "args": { "type": "array", "items": { "type": "string" }, "description": "Optional CLI arguments passed to the Qi program." },
                    "target": { "type": "string", "enum": ["native", "wasm"], "description": "Target mode: 'native' runs the executable; 'wasm' compiles to a .wasm module and verifies linking." },
                    "rc_report": { "type": "boolean", "description": "Set QI_RC_REPORT=1 to report live ARC objects/strings/closures at exit." },
                    "mem_prof": { "type": "boolean", "description": "Set QI_MEM_PROF=1 & QI_RC_REPORT=1 for per-struct-type live/total bytes and TLS pool hit rate." },
                    "profile": { "type": "boolean", "description": "Set QI_PROF=1 for TLS lock-free wall-inclusive + self-time CPU hotspots." },
                    "flamegraph_svg": { "type": "string", "description": "Optional file path to write an interactive SVG flamegraph (implies profile=true)." },
                    "stack_trace": { "type": "boolean", "description": "Set QI_DEBUG_STACK=1 for demangled Chinese crash backtraces." },
                    "cwd": { "type": "string", "description": "Optional working directory." },
                    "timeout_secs": { "type": "integer", "description": "Execution timeout in seconds (default 30, max 120)." }
                }
            }
        },
        {
            "name": "qi_doctor",
            "description": "Run all-in-one Qi diagnostics (static ARC reference-cycle detection + CPU hotspots with self-time & optional SVG flamegraph + typed RC leak/memory profiling), returning structured JSON.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "code": { "type": "string", "description": "Inline Qi source code to diagnose (mutually exclusive with file)." },
                    "file": { "type": "string", "description": "Path to a .qi file to diagnose." },
                    "args": { "type": "array", "items": { "type": "string" }, "description": "Optional CLI arguments passed to the program." },
                    "cpu": { "type": "boolean", "description": "Enable CPU profiling (QI_PROF=1)." },
                    "leak": { "type": "boolean", "description": "Enable RC leak check (QI_RC_REPORT=1)." },
                    "mem_prof": { "type": "boolean", "description": "Enable per-struct-type memory breakdown (QI_MEM_PROF=1)." },
                    "flamegraph_svg": { "type": "string", "description": "Optional path to emit an interactive SVG flamegraph (auto-enables CPU profiling)." },
                    "folded": { "type": "string", "description": "Optional path to emit Brendan Gregg folded call stacks." },
                    "timeout_secs": { "type": "integer", "description": "Optional graceful sampling timeout in seconds for long-running servers." },
                    "cwd": { "type": "string", "description": "Optional working directory." }
                }
            }
        },
        {
            "name": "qi_trace",
            "description": "Run a Qi program while recording CPU, memory, live objects, coroutines, threads and function calls over time. Returns a JSON summary; trace_file keeps the full timeline (Chrome trace JSON, opens in Perfetto).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "code": { "type": "string", "description": "Inline Qi source code to trace (mutually exclusive with file)." },
                    "file": { "type": "string", "description": "Path to a .qi file to trace." },
                    "args": { "type": "array", "items": { "type": "string" }, "description": "Optional CLI arguments passed to the program." },
                    "trace_file": { "type": "string", "description": "Optional path to keep the timeline at." },
                    "interval_ms": { "type": "integer", "description": "Sampling interval in milliseconds (default 10)." },
                    "timeout_secs": { "type": "integer", "description": "Stop the program after this many seconds (for long-running servers, max 90)." },
                    "cwd": { "type": "string", "description": "Optional working directory." }
                }
            }
        },
        {
            "name": "qi_fmt",
            "description": "Format Qi (.qi) source code or a file using the official whitespace-preserving formatter.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "code": { "type": "string", "description": "Inline Qi source code to format." },
                    "file": { "type": "string", "description": "Path to a .qi file to format." },
                    "inplace": { "type": "boolean", "description": "When file is provided and inplace is true, overwrite the file." }
                }
            }
        },
        {
            "name": "qi_stdlib_list",
            "description": "List all built-in Qi standard library modules and their function counts directly from the compiler's ModuleRegistry.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "qi_stdlib_search",
            "description": "Search Qi standard library modules and functions by Chinese/English keyword or exact module name, returning exact parameter and return types.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Substring query matched against module name, Chinese function name, or runtime symbol." },
                    "module": { "type": "string", "description": "Optional module filter (e.g. '标准库.取消', '取消', 'JSON', '大模型')." },
                    "limit": { "type": "integer", "description": "Max entries to return (default 50, max 200)." }
                }
            }
        },
        {
            "name": "qi_keywords",
            "description": "Return Qi's canonical reserved keywords, contextual keywords, and concise modern syntax rules directly from the compiler.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "qi_examples",
            "description": "Return verified minimal runnable Qi code templates for a topic (hello, elegance, struct, collections, ergonomics, async, json, llm, annotations, cancel, web, webcli, liveview, cli, kv, graph, harness, wasm, diagnostics, business, multipart, english, or list).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "topic": { "type": "string", "description": "Example topic name, or 'list' to see all available topics." }
                }
            }
        }
    ])
}

fn dispatch_tool(name: &str, args: &Value) -> (String, bool) {
    let result = match name {
        "qi_check" => tool_check(args),
        "qi_run" => tool_run(args),
        "qi_doctor" => tool_doctor(args),
        "qi_trace" => tool_trace(args),
        "qi_fmt" => tool_fmt(args),
        "qi_stdlib_list" => tool_stdlib_list(),
        "qi_stdlib_search" => tool_stdlib_search(args),
        "qi_keywords" => tool_keywords(),
        "qi_examples" => tool_examples(args),
        other => Err(format!("Unknown tool: {}", other)),
    };
    match result {
        Ok(val) => (
            serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string()),
            false,
        ),
        Err(msg) => (json!({ "ok": false, "error": msg }).to_string(), true),
    }
}

struct TempWorkspace {
    dir: PathBuf,
    file: PathBuf,
}

impl TempWorkspace {
    fn from_code(code: &str) -> Result<Self, String> {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("qi-mcp-{}-{}", std::process::id(), seq));
        std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create temp dir: {}", e))?;
        let file = dir.join("main.qi");
        std::fs::write(&file, code).map_err(|e| format!("Failed to write temp .qi file: {}", e))?;
        Ok(Self { dir, file })
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn resolve_input_file(args: &Value) -> Result<(PathBuf, Option<TempWorkspace>), String> {
    if let Some(file) = args
        .get("file")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let path = PathBuf::from(file);
        if !path.exists() {
            return Err(format!("File not found: {}", file));
        }
        return Ok((path, None));
    }
    if let Some(code) = args.get("code").and_then(Value::as_str) {
        let ws = TempWorkspace::from_code(code)?;
        let path = ws.file.clone();
        return Ok((path, Some(ws)));
    }
    Err("Provide either `code` (inline Qi source) or `file` (path to .qi file).".to_string())
}

fn run_command_with_timeout(
    mut cmd: Command,
    timeout: Duration,
) -> Result<(i32, String, String, bool), String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn qi subprocess: {}", e))?;

    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let output = child
                    .wait_with_output()
                    .map_err(|e| format!("Failed to collect subprocess output: {}", e))?;
                let code = output.status.code().unwrap_or(-1);
                let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
                let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                return Ok((code, stdout, stderr, false));
            }
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let output = child.wait_with_output().ok();
                    let stdout = output
                        .as_ref()
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .unwrap_or_default();
                    let stderr = output
                        .as_ref()
                        .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
                        .unwrap_or_default();
                    return Ok((-1, stdout, stderr, true));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return Err(format!("Failed while waiting for subprocess: {}", e)),
        }
    }
}

fn current_qi_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("Cannot resolve current qi executable: {}", e))
}

fn apply_cwd(cmd: &mut Command, args: &Value, file_path: &Path) {
    if let Some(cwd) = args
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        cmd.current_dir(cwd);
    } else if let Some(parent) = file_path.parent() {
        if !parent.as_os_str().is_empty() && parent.exists() {
            cmd.current_dir(parent);
        }
    }
}

fn tool_check(args: &Value) -> Result<Value, String> {
    let (file_path, _tmp) = resolve_input_file(args)?;
    let exe = current_qi_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg("check").arg(&file_path);
    apply_cwd(&mut cmd, args, &file_path);
    let (exit_code, stdout, stderr, timed_out) =
        run_command_with_timeout(cmd, Duration::from_secs(30))?;

    Ok(json!({
        "ok": exit_code == 0 && !timed_out,
        "exit_code": exit_code,
        "timed_out": timed_out,
        "stdout": stdout,
        "stderr": stderr
    }))
}

fn tool_run(args: &Value) -> Result<Value, String> {
    let (file_path, tmp_guard) = resolve_input_file(args)?;
    let exe = current_qi_exe()?;
    let target = args
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or("native");
    let timeout_secs = args
        .get("timeout_secs")
        .and_then(Value::as_u64)
        .unwrap_or(30)
        .clamp(1, 120);

    if target == "wasm" {
        let out_dir = tmp_guard
            .as_ref()
            .map(|t| t.dir.clone())
            .unwrap_or_else(std::env::temp_dir);
        let wasm_out = out_dir.join(format!(
            "qi-mcp-out-{}-{}.wasm",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut cmd = Command::new(exe);
        cmd.arg("--target")
            .arg("wasm")
            .arg("compile")
            .arg(&file_path)
            .arg("-o")
            .arg(&wasm_out);
        apply_cwd(&mut cmd, args, &file_path);
        let (exit_code, stdout, stderr, timed_out) =
            run_command_with_timeout(cmd, Duration::from_secs(timeout_secs))?;
        let wasm_bytes = std::fs::metadata(&wasm_out).map(|m| m.len()).unwrap_or(0);
        let _ = std::fs::remove_file(&wasm_out);
        return Ok(json!({
            "ok": exit_code == 0 && !timed_out,
            "target": "wasm",
            "exit_code": exit_code,
            "wasm_bytes": wasm_bytes,
            "timed_out": timed_out,
            "stdout": stdout,
            "stderr": stderr
        }));
    }

    let mut cmd = Command::new(exe);
    cmd.arg("run").arg(&file_path);
    if let Some(prog_args) = args.get("args").and_then(Value::as_array) {
        if !prog_args.is_empty() {
            cmd.arg("--");
            for a in prog_args {
                if let Some(s) = a.as_str() {
                    cmd.arg(s);
                }
            }
        }
    }
    if args
        .get("rc_report")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        cmd.env("QI_RC_REPORT", "1");
    }
    if args
        .get("mem_prof")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        cmd.env("QI_MEM_PROF", "1");
        cmd.env("QI_RC_REPORT", "1");
    }
    if args
        .get("profile")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        cmd.env("QI_PROF", "1");
    }
    if let Some(svg) = args
        .get("flamegraph_svg")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        cmd.env("QI_PROF", "1");
        cmd.env("QI_PROF_SVG", svg);
    }
    if args
        .get("stack_trace")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        cmd.env("QI_DEBUG_STACK", "1");
    }
    apply_cwd(&mut cmd, args, &file_path);
    let (exit_code, stdout, stderr, timed_out) =
        run_command_with_timeout(cmd, Duration::from_secs(timeout_secs))?;

    Ok(json!({
        "ok": exit_code == 0 && !timed_out,
        "target": "native",
        "exit_code": exit_code,
        "timed_out": timed_out,
        "stdout": stdout,
        "stderr": stderr
    }))
}

fn tool_doctor(args: &Value) -> Result<Value, String> {
    let (file_path, _tmp) = resolve_input_file(args)?;
    let exe = current_qi_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg("doctor").arg(&file_path).arg("--json");

    if args.get("cpu").and_then(Value::as_bool).unwrap_or(false) {
        cmd.arg("--测CPU");
    }
    if args.get("leak").and_then(Value::as_bool).unwrap_or(false) {
        cmd.arg("--查漏");
    }
    if args
        .get("mem_prof")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        cmd.arg("--内存详情");
    }
    if let Some(svg) = args
        .get("flamegraph_svg")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        cmd.arg("--火焰图").arg(svg);
    }
    if let Some(folded) = args
        .get("folded")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        cmd.arg("--folded").arg(folded);
    }
    let sample_timeout = args
        .get("timeout_secs")
        .and_then(Value::as_u64)
        .map(|s| s.clamp(1, 90));
    if let Some(secs) = sample_timeout {
        cmd.arg("--超时").arg(secs.to_string());
    }
    if let Some(prog_args) = args.get("args").and_then(Value::as_array) {
        if !prog_args.is_empty() {
            cmd.arg("--");
            for a in prog_args {
                if let Some(s) = a.as_str() {
                    cmd.arg(s);
                }
            }
        }
    }
    apply_cwd(&mut cmd, args, &file_path);
    let wall_limit = sample_timeout.map(|s| s + 30).unwrap_or(60).min(120);
    let (exit_code, stdout, stderr, timed_out) =
        run_command_with_timeout(cmd, Duration::from_secs(wall_limit))?;

    let report: Option<Value> = serde_json::from_str(stdout.trim()).ok();
    Ok(json!({
        "ok": exit_code == 0 && !timed_out,
        "exit_code": exit_code,
        "timed_out": timed_out,
        "report": report,
        "stdout": if report.is_none() { Value::String(stdout) } else { Value::Null },
        "stderr": stderr,
    }))
}

fn tool_trace(args: &Value) -> Result<Value, String> {
    let (file_path, _tmp) = resolve_input_file(args)?;
    let mut cmd = Command::new(current_qi_exe()?);
    cmd.arg("trace").arg(&file_path).arg("--json");

    let scratch = TempWorkspace::from_code("")?;
    let kept = args
        .get("trace_file")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    match kept {
        Some(path) => cmd.arg("-o").arg(path),
        None => cmd.arg("-o").arg(scratch.dir.join("trace.json")),
    };
    if let Some(ms) = args.get("interval_ms").and_then(Value::as_u64) {
        cmd.arg("--间隔").arg(ms.max(1).to_string());
    }
    let run_limit = args
        .get("timeout_secs")
        .and_then(Value::as_u64)
        .map(|s| s.clamp(1, 90));
    if let Some(secs) = run_limit {
        cmd.arg("--超时").arg(secs.to_string());
    }
    if let Some(program_args) = args.get("args").and_then(Value::as_array) {
        cmd.arg("--")
            .args(program_args.iter().filter_map(Value::as_str));
    }
    apply_cwd(&mut cmd, args, &file_path);
    let wall_limit = run_limit.map_or(60, |s| s + 30);
    let (exit_code, stdout, stderr, timed_out) =
        run_command_with_timeout(cmd, Duration::from_secs(wall_limit))?;

    let mut summary: Option<Value> = serde_json::from_str(stdout.trim()).ok();
    // Reported below, and only if the caller asked to keep it.
    if let Some(summary) = summary.as_mut().and_then(Value::as_object_mut) {
        summary.remove("trace");
    }
    Ok(json!({
        "ok": exit_code == 0 && !timed_out,
        "exit_code": exit_code,
        "timed_out": timed_out,
        "trace_file": kept,
        "summary": summary,
        "stderr": stderr
            .lines()
            .filter(|l| !l.starts_with("[qi-trace]"))
            .collect::<Vec<_>>()
            .join("\n")
    }))
}

fn tool_fmt(args: &Value) -> Result<Value, String> {
    let formatter = Formatter::new();
    if let Some(file) = args
        .get("file")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let src =
            std::fs::read_to_string(file).map_err(|e| format!("Failed to read {}: {}", file, e))?;
        let formatted = formatter.format_file(&src)?;
        let changed = formatted != src;
        if args
            .get("inplace")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && changed
        {
            std::fs::write(file, &formatted)
                .map_err(|e| format!("Failed to write {}: {}", file, e))?;
        }
        return Ok(json!({
            "ok": true,
            "file": file,
            "changed": changed,
            "formatted": formatted
        }));
    }
    if let Some(code) = args.get("code").and_then(Value::as_str) {
        let formatted = formatter.format_file(code)?;
        return Ok(json!({
            "ok": true,
            "changed": formatted != code,
            "formatted": formatted
        }));
    }
    Err("Provide either `code` or `file` to format.".to_string())
}

fn canonical_stdlib_modules(registry: &ModuleRegistry) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for path in registry.module_paths() {
        if let Some(short) = path.strip_prefix("标准库.") {
            map.insert(path.clone(), short.to_string());
        }
    }
    // Include any top-level modules that don't have a `标准库.` mirror.
    for path in registry.module_paths() {
        if !path.starts_with("标准库.") && !map.contains_key(&format!("标准库.{}", path)) {
            map.insert(path.clone(), path.clone());
        }
    }
    map
}

fn tool_stdlib_list() -> Result<Value, String> {
    let registry = ModuleRegistry::new();
    let canonical = canonical_stdlib_modules(&registry);
    let mut modules = Vec::with_capacity(canonical.len() + 2);
    let mut seen_short = std::collections::HashSet::new();
    for (full, short) in canonical {
        let count = registry
            .get_module(&full)
            .map(|m| {
                m.function_names()
                    .into_iter()
                    .filter(|n| !n.starts_with("__内部_"))
                    .count()
            })
            .unwrap_or(0);
        let pure_qi = crate::qi_stdlib::source(&short).is_some();
        seen_short.insert(short.clone());
        modules.push(json!({
            "module": full,
            "short_name": short,
            "function_count": count,
            "pure_qi_impl": pure_qi
        }));
    }
    // Include pure-Qi-only stdlib modules (e.g. 标准库.事件流) that have no FFI registry entry.
    for short in crate::qi_stdlib::modules_with_qi_impl() {
        if seen_short.insert(short.clone()) {
            modules.push(json!({
                "module": format!("标准库.{}", short),
                "short_name": short,
                "function_count": 0,
                "pure_qi_impl": true
            }));
        }
    }
    modules.sort_by(|a, b| {
        a["module"]
            .as_str()
            .unwrap_or("")
            .cmp(b["module"].as_str().unwrap_or(""))
    });
    Ok(json!({
        "ok": true,
        "module_count": modules.len(),
        "modules": modules
    }))
}

fn tool_stdlib_search(args: &Value) -> Result<Value, String> {
    let registry = ModuleRegistry::new();
    let canonical = canonical_stdlib_modules(&registry);
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let module_filter = args
        .get("module")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .clamp(1, 200) as usize;

    let mut matches = Vec::new();
    let mut total_matches = 0usize;

    for (full, short) in canonical {
        if !module_filter.is_empty()
            && full != module_filter
            && short != module_filter
            && !full.contains(module_filter)
        {
            continue;
        }
        let Some(m) = registry.get_module(&full) else {
            continue;
        };
        let mut names: Vec<&String> = m.function_names();
        names.sort();
        for fn_name in names {
            if fn_name.starts_with("__内部_") {
                continue;
            }
            let Some(func) = m.get_function(fn_name) else {
                continue;
            };
            let hit = query.is_empty()
                || full.to_lowercase().contains(&query)
                || fn_name.to_lowercase().contains(&query)
                || func.runtime_name.to_lowercase().contains(&query);
            if hit {
                total_matches += 1;
                if matches.len() < limit {
                    matches.push(json!({
                        "module": full,
                        "name": func.name,
                        "params": func.param_types,
                        "return_type": func.return_type,
                        "runtime_symbol": func.runtime_name
                    }));
                }
            }
        }
    }

    Ok(json!({
        "ok": true,
        "total_matches": total_matches,
        "returned": matches.len(),
        "functions": matches
    }))
}

fn tool_keywords() -> Result<Value, String> {
    let hard_reserved: Vec<&str> = RESERVED_WORDS
        .iter()
        .copied()
        .filter(|w| !CONTEXTUAL_WORDS.contains(w))
        .collect();
    Ok(json!({
        "ok": true,
        "compiler_version": env!("QI_VERSION"),
        "hard_reserved_count": hard_reserved.len(),
        "hard_reserved_words": hard_reserved,
        "reserved_count": RESERVED_WORDS.len(),
        "reserved_words": RESERVED_WORDS,
        "contextual_count": CONTEXTUAL_WORDS.len(),
        "contextual_words": CONTEXTUAL_WORDS,
        "syntax_highlights": {
            "punctuation": "Default canonical style uses ASCII punctuation (`{ } ( ) ; , : =`). Semicolons at line ends are optional (ASI); full-width Chinese punctuation (`【】（）；，。：＋－＊／！＜＞＆｜＠？｜》`) is supported as an optional IME convenience.",
            "chinese_cli": "Both `qi` and `奇` commands are provided (`奇 -> qi`), supporting full Chinese CLI aliases: `奇 运行`, `奇 编译`, `奇 检查`, `奇 测试`, `奇 格式化`, `奇 包 安装`, `奇 诊断`, `奇 监控`.",
            "pure_qi_stdlib": "16 built-in stdlib modules are self-hosted in pure Qi (`stdlib/*.qi`): 大模型, 时间, 事件流, 路径, CSV, JWT, 日志, 定时, 多段表单, 配置, 测试, 文件, 货币, 数据库 (typed layer), MCP服务器, MCP客户端. Use `QI_STDLIB_QI=<dir>` to live-override or `QI_STDLIB_FFI=<mod>` to compare against FFI.",
            "chinese_elegance": "Natural Chinese v3 syntax: `实现 类型 { ... }` and `为 类型 实现 特性 { ... }` (contextual `为`), type aliases `类型 别名 = 原类型`, possessive `的` member access (`自身的姓名`, `客人的年龄 = 20`, `列表的长度`, `颜色的红`; exact vars like `目的` win), struct shorthand `新建 客人 { 姓名, 年龄 }`, pipeline `x |> f |> g(a)` (`｜》`), single-expression `=>` for functions/methods/closures (with closure return-type inference), `如果 条件 { 甲 } 否则 { 乙 }` value expressions, expected-type inference omitting `::<T>` for `询问`/`尝试询问`/`异步询问`/`JSON解码`/`解码为`, native string SVO methods/properties (`.长度`/`.字节数`/`.字数`/`.为空`/`.包含`/`.开头是`/`.结尾是`/`.查找`/`.字节查找`/`.替换`/`.去空白`/`.转大写`/`.转小写`/`.取字`/`.切分` -> `数组<字符串>`/`.字符数组`), and `遍历 文本 取 字` Unicode character iteration.",
            "struct_literal": "Always use `新建 类型名 { 字段: 值 }`. Weak reference fields use `弱 字段: 类型` to break ARC cycles. Type aliases use `类型 别名 = 原类型`.",
            "collections": "`数组<T>()` / `[a, b]` (with slicing `a[1..4]`, `a[..2]`, `a[3..]`, `a[1 到 3]` and higher-order `.映射(fn)` / `.过滤(pred)` / `.归约(init, fn)`), `新建 字典<K, V>()`, and typed function containers (`数组<函数(A): B>`, `字典<K, 函数(A): B>`) with direct calls `列表[0](x)` / `路由[\"k\"](x)` / `工厂()(x)`.",
            "package_namespaces": "Third-party packages and stdlib modules use `.` member access: `导入 Web` / `导入 CLI 作为 命令行` → `Web.创建应用()`, `命令行.应用`, `新建 命令行.参数 { ... }`, `HTTP.GET(...)`, `多段表单.解析(...)`. (`::` is only for `导入 模块::{项}` and turbofish `::<T>`.) Zero-arg `qi run`/`qi build`/`qi check` automatically read `qi.toml`.",
            "modern_file_io": "`导入 标准库.文件;` provides `结果<T, 字符串>` / `选项<整数>` / `布尔` facade (`存在`, `大小`, `读取`, `读行`, `写入`, `追加`, `删除`, `创建目录`).",
            "defer": "`延迟 语句;` / `延迟 { ... }` runs LIFO on every function exit (normal return, `?` early return, `抛出` unwind). `延迟` is a contextual keyword.",
            "error_ops": "`expr?` propagates `结果<T, E>` (`成功`/`失败`) and `选项<T>` (`有`/`没有`); `opt ?? fallback` lazily evaluates `fallback` when `opt` is `没有`.",
            "tuples_and_loops": "Lightweight tuples `(A, B)`, multi-return functions, `变量 (x, y) = f()`, `.0`/`.1` field access; loops `遍历 目标 取 项`, `遍历 字典 取 (k, v)`, `遍历 数组 取 (i, x)`, `只要 条件 { ... }`, `循环 { ... }`; channel `选择 { 变量 值 = <-道 => { ... } 超时(1000) => { ... } 默认 => { ... } }`.",
            "match_patterns": "Value or statement `匹配`, supporting integer ranges (`1..5`, `5 到 10`, `-10..-1`), OR-patterns (`1 | 2`, `1..3 | 10 到 12`, enum `红 | 黄`), guards, and exhaustive enum destructuring.",
            "json_sugar": "`JSON编码(值) -> 字符串` and `JSON解码::<T>(文本) -> T` (structs, nested structs, arrays, enums, `选项<T>`, scalars). `JSON解码` turns a missing or mistyped field into 0/\"\"; for untrusted input use `尝试JSON解码::<T>(文本) -> 结果<T, 字符串>`, which reports it as `失败(\"字段：原因\")`. For 布尔 fields `JSON解码` and `JSON.获取布尔` treat a non-zero number as 真 (SQLite rows give 0/1); `尝试JSON解码` only accepts true/false.",
            "tool_annotations": "`@工具(\"描述\")`, `@描述(\"说明\")`, `@可选`, `@只读`, `@需审批`, `@禁止` (also full-width `＠工具（\"...\"）`); inspect at compile time with `工具模式(fn)`, `工具描述(fn)`, `工具风险(fn)`.",
            "cancellation": "`导入 标准库.取消 作为 取消;` — `创建`, `带超时`, `子令牌`, `带超时子令牌`, `触发`, `已取消`, `原因`, `剩余毫秒`, `释放`.",
            "task_storage": "`导入 标准库.任务存储 作为 任务存储;` — per-task key/value: `设置(键, 值)`, `获取(键)` (empty string if unset), `包含`, `删除`, `清空`. A child task (`启动` or coroutine) starts with a copy of its parent's values and never writes back. Use it instead of a module-level variable for request/run IDs.",
            "money": "`导入 标准库.货币 作为 货币;` — `货币.金额(\"12.50\", \"USD\")`, `从小数`, `零`, `合计`; methods `加`/`减`/`比较`/`占比` throw when currencies differ, `换算(币种, 汇率)` throws when the rate is not positive, plus `乘`, `小数值`, `数字文本`, `文本`.",
            "typed_database": "`数据库.插入(库, SQL, 参数JSON)` -> `结果<整数, 字符串>` (new row id, 0 if nothing inserted), `更新` -> `结果<整数, 字符串>` (rows), `查行` -> `结果<字符串, 字符串>` (JSON rows for `JSON解码`), `写入` -> `写结果`; build params with `数据库.参数().加文本(..).加整数(..).加小数(..).加空().文本()`.",
            "stream_usage_and_errors": "After `关闭流`, `大模型.用量(会话)` holds the stream's token counts (0 if the server did not report them; config `stream_usage`=\"0\" stops asking). When a stream fails to open or is cut off, `大模型.流错误(会话)` returns the reason.",
            "web_startup": "qi-web apps declare port, config file, options, and subcommands once with `Web.命令行` (`创建启动器`); see qi_examples topic `webcli`. `/metrics` needs no code: set `QI_METRICS_TOKEN`, or `QI_METRICS=off` to disable it.",
            "logical_ops": "`且` (`&&`), `或` (`||`), `非` (`!`).",
            "string_interpolation": "`\"你好，${名字}！\"` (arbitrary expression inside `${...}`). 布尔 becomes `真`/`假`; use `${值 作为 整数}` for 1/0."
        }
    }))
}

fn tool_examples(args: &Value) -> Result<Value, String> {
    let topic = args
        .get("topic")
        .and_then(Value::as_str)
        .unwrap_or("list")
        .trim()
        .to_lowercase();

    let examples: &[(&str, &str, &str)] = &[
        (
            "hello",
            "Minimal executable Qi program with optional semicolons, string interpolation, and pipeline",
            r#"包 主程序

函数 翻倍(值: 整数): 整数 => 值 * 2

函数 入口() {
    变量 名字 = "奇语"
    打印行("你好，${名字}！3 翻倍 = ${3 |> 翻倍}")
}
"#,
        ),
        (
            "elegance",
            "All 2026.12 Chinese elegance features: optional semicolons, possessive 的, 为...实现..., struct shorthand, |>, =>, if-expr, omitted ::<T>, native string SVO & char loop, and contextual keywords",
            r#"包 主程序

特性 可问候 {
    函数 问候(): 字符串
}

结构体 客人 {
    姓名: 字符串,
    年龄: 整数,
}

为 客人 实现 可问候 {
    函数 问候(): 字符串 => "你好，${自身的姓名}"
}

函数 翻倍(值: 整数): 整数 => 值 * 2
函数 加偏移(值: 整数, 偏置: 整数): 整数 => 值 + 偏置

函数 入口() {
    变量 姓名 = "张三"
    变量 年龄 = 17
    变量 客人 = 新建 客人 { 姓名, 年龄 }
    打印行(客人.问候())

    变量 称呼 = 如果 客人的年龄 >= 18 { "成年人" } 否则 { "少年" }
    客人的年龄 = 22
    打印行("${称呼} -> ${客人的年龄}")

    变量 翻三倍 = 闭包(值: 整数) => 值 * 3
    变量 结果 = 3 |> 翻倍 |> 加偏移(1) |> 翻三倍
    打印行("管道=${结果}")

    变量 文本 = JSON编码(客人)
    变量 还原: 客人 = JSON解码(文本)
    打印行("解码=${还原的姓名},${还原的年龄}")

    变量 词表 = "  苹果,香蕉,橙子  ".去空白().切分(",")
    打印行("词数=${词表的长度} 首=${词表[0]}")
    遍历 "奇语" 取 (位, 字) {
        打印行("${位}:${字}")
    }

    // 上下文关键字（类型/超时/公开/选择/尝试/为/延迟/新建/取/循环/默认等）可自由命名
    变量 类型 = "常规"
    变量 超时 = 30
    打印行("${类型}:${超时}")
}
"#,
        ),
        (
            "struct",
            "Type aliases, struct shorthand, impl blocks (`实现 ...` / `为 ... 实现 ...`), possessive `的` access, and pattern matching",
            r#"包 主程序

类型 计数值 = 整数

枚举 状态 {
    运行中,
    已完成(计数值),
}

特性 可介绍 {
    函数 介绍(): 字符串
}

结构体 计数器 {
    名称: 字符串,
    值: 计数值,
}

为 计数器 实现 可介绍 {
    函数 介绍(): 字符串 => "${自身的名称}=${自身的值}"
}

实现 计数器 {
    函数 增加(步长: 计数值): 计数值 {
        自身的值 += 步长
        返回 自身的值
    }
}

函数 入口() {
    变量 名称 = "演示"
    变量 计 = 新建 计数器 { 名称, 值: 0 }
    计.增加(5)
    打印行(计.介绍())
    变量 当前 = 状态.已完成(42)
    匹配 当前 {
        运行中 => 打印行("运行中"),
        已完成(数) => 打印行("完成=${数}"),
    }
}
"#,
        ),
        (
            "collections",
            "Generic arrays with slicing & `.归约`, native string SVO methods & `遍历 ... 取 ...`, dictionaries, and direct calls on function containers",
            r#"包 主程序

函数 翻倍(值: 整数): 整数 => 值 * 2

函数 入口() {
    变量 偏移 = 10
    变量 处理器组: 数组<函数(整数): 整数> = [翻倍, 闭包(值: 整数) => 值 + 偏移]
    打印行(处理器组[0](5))
    打印行(处理器组[1](5))

    变量 路由 = 新建 字典<字符串, 函数(整数): 整数>()
    路由["双"] = 翻倍
    打印行(路由["双"](7))

    变量 数列 = [10, 20, 30, 40, 50]
    变量 切片 = 数列[1..4]
    变量 总和 = 数列
        .过滤(闭包(数: 整数) => 数 >= 20)
        .映射(翻倍)
        .归约(0, 闭包(累计: 整数, 数: 整数) => 累计 + 数)
    打印行("链式总和=${总和}")
    遍历 切片 取 (位, 值) {
        打印行("${位}:${值}")
    }
    变量 词表 = "苹果,香蕉,橙子".切分(",")
    打印行("切分=${词表的长度} 首项=${词表[0]}")
    遍历 "奇语" 取 字 {
        打印("[${字}]")
    }
    打印行("")
}
"#,
        ),
        (
            "ergonomics",
            "Defer cleanup (延迟), ? propagation with 成功/失败/有/没有, ?? coalescing, if-value expr, pipeline, tuples, weak fields, and match ranges",
            r#"包 主程序

结构体 部门 { 名称: 字符串, 成员: 数组<员工> }
结构体 员工 { 姓名: 字符串, 弱 所属部门: 部门 }

函数 除余(甲: 整数, 乙: 整数): 结果<(整数, 整数), 字符串> {
    如果 乙 == 0 { 返回 失败("除数为零") }
    返回 成功((甲 / 乙, 甲 % 乙))
}

函数 演示(甲: 整数, 乙: 整数): 结果<整数, 字符串> {
    延迟 打印行("演示结束")
    变量 (商, 余) = 除余(甲, 乙)?
    变量 档位 = 匹配 商 {
        0 => "零",
        1..5 => "小",
        5 到 10 | 20 到 30 => "中",
        _ => "大",
    }
    变量 提示 = 如果 余 == 0 { "整除" } 否则 { "有余数" }
    打印行("商=${商} 余=${余} 档=${档位} (${提示})")
    变量 备注: 选项<字符串> = 没有
    打印行(备注 ?? "默认备注")
    返回 成功(商 + 余)
}

函数 入口() {
    匹配 演示(17, 5) {
        成功(值) => 打印行("总=${值}"),
        失败(错) => 打印行("错=${错}"),
    }
}
"#,
        ),
        (
            "json",
            "Compile-time JSON编码 / JSON解码 with expected-type inference (omitting ::<T>), and 尝试JSON解码 for untrusted input",
            r#"包 主程序

结构体 任务 {
    标题: 字符串,
    完成: 布尔,
    备注: 选项<字符串>,
    标签: 数组<字符串>,
}

函数 入口() {
    变量 事项 = 新建 任务 {
        标题: "发布新版本",
        完成: 真,
        备注: 有("已通过全部门禁"),
        标签: ["compiler", "mcp"],
    }
    变量 文本 = JSON编码(事项)
    打印行(文本)
    变量 还原: 任务 = JSON解码(文本)
    打印行(还原的标题)

    // 外来数据用 尝试JSON解码：缺字段或类型不对会说明是哪个字段
    变量 结果值: 结果<任务, 字符串> = 尝试JSON解码(`{"标题": 7}`)
    匹配 结果值 {
        成功(值) => 打印行(值.标题),
        失败(原因) => 打印行("数据不对：${原因}"),
    }
}
"#,
        ),
        (
            "annotations",
            "Compile-time @工具/@描述/@可选/@需审批 annotations with 工具模式/工具描述/工具风险",
            r#"包 主程序

@工具("查询订单状态")
@需审批
函数 查订单(@描述("订单编号") 单号: 字符串, @可选 @描述("包含物流") 含物流: 布尔 = 假): 字符串 => 单号

函数 入口() {
    打印行(工具描述(查订单))
    打印行(工具风险(查订单))
    打印行(工具模式(查订单))
}
"#,
        ),
        (
            "cancel",
            "Hierarchical cancellation tokens with defer cleanup (works on native and WASM)",
            r#"包 主程序

导入 标准库.取消 作为 取消

函数 入口() {
    变量 父 = 取消.创建()
    延迟 取消.释放(父)
    变量 子 = 取消.子令牌(父)
    延迟 取消.释放(子)
    取消.触发(父, "user_abort")
    打印行("已取消=${取消.已取消(子)} 原因=${取消.原因(子)}")
}
"#,
        ),
        (
            "async",
            "True M:N LLVM coroutines (未来<T> + 等待), channels, and v3 `选择 { ... => ... }`",
            r#"包 主程序

异步 函数 算平方(值: 整数): 未来<整数> => 值 * 值

函数 入口() {
    变量 f1 = 算平方(6)
    变量 f2 = 算平方(7)
    变量 总和 = 等待 f1 + 等待 f2
    打印行("和=${总和}")

    变量 通道值 = 通道<整数>(1)
    通道值 <- 总和
    选择 {
        变量 收到 = <-通道值 => 打印行("收到=${收到}"),
        超时(100) => 打印行("超时"),
        默认 => 打印行("无数据"),
    }
}
"#,
        ),
        (
            "llm",
            "Language-level LLM structured output 询问 (with expected-type inference), streaming, and tape replay",
            r#"包 主程序

导入 标准库.大模型 作为 大模型
导入 标准库.操作系统 作为 系统

结构体 摘要 {
    @描述("一句话结论") 结论: 字符串,
    @描述("置信度 0-100") 置信度: 整数,
}

函数 入口() {
    变量 密钥 = 系统.获取环境变量("OPENAI_API_KEY")
    变量 会话 = 大模型.创建会话("https://api.openai.com/v1", "gpt-4o-mini", 密钥)
    延迟 大模型.关闭会话(会话)
    变量 结: 摘要 = 询问(会话, "总结 Qi 语言的核心特点")
    打印行("${结的结论} (${结的置信度}%)")
}
"#,
        ),
        (
            "web",
            "qi-web chained routing API returning 响应 (avoid common ports like 3000/8000/8080); /metrics is served automatically behind QI_METRICS_TOKEN",
            r#"包 主程序

导入 Web::{应用, 上下文, 响应, 创建应用, 文本, JSON}

函数 首页(上下文值: 上下文): 响应 => 文本("你好，奇语 Web！")
函数 健康(上下文值: 上下文): 响应 => JSON("{\"ok\":true}")

函数 入口() {
    变量 主机 = "127.0.0.1"
    变量 端口 = 43719
    打印行("监听 http://${主机}:${端口}")
    创建应用()
        .配置(主机, 端口)
        .获取("/", 首页)
        .获取("/health", 健康)
        .运行()
}
"#,
        ),
        (
            "webcli",
            "qi-web startup settings (Web.命令行): each option declared once, read from flags, environment, config file, .env, or default, with --help and subcommands",
            r#"包 主程序

导入 标准库.操作系统 作为 系统
导入 Web::{上下文, 响应, 创建应用, 文本}
导入 Web.命令行::{启动参数, 创建启动器}

函数 首页(上下文值: 上下文): 响应 => 文本("你好")

函数 开服(参: 启动参数): 整数 {
    创建应用()
        .配置(参.取文本("主机"), 参.取整数("端口"))
        .获取("/", 首页)
        .运行()
    返回 0
}

函数 导出(参: 启动参数): 整数 {
    打印行("从 ${参.取文本("库")} 导出到 ${参.位置}")
    返回 0
}

// 优先级：命令行 > 环境变量 > 配置文件 > .env > 默认值
函数 入口() {
    系统.退出程序(创建启动器("我的应用", "一句话说明")
        .默认地址("127.0.0.1", 43723)
        .配置文件("app.toml", "APP_CONFIG")
        .路径选项("库", "db,d", "APP_DB", "storage.db_path", "app.db", "数据库路径")
        .命令("导出", "export", "<文件>", "导出数据", 导出)
        .运行(开服))
}
"#,
        ),
        (
            "cli",
            "qi-cli command tree with chained builders, arguments, and generated help",
            r#"包 主程序

导入 CLI

函数 执行问候(上下文值: CLI.上下文): 整数 {
    变量 名字 = 上下文值.值("名字")
    如果 名字.为空 { 名字 = "世界" }
    打印行("你好，${名字}！")
    返回 0
}

函数 入口() {
    变量 问候命令 = CLI.创建命令("问候")
        .简介("向某人打招呼")
        .添加参数(CLI.创建参数("名字").帮助("要问候的名字"))
        .处理(执行问候)

    CLI.创建应用("工具箱")
        .版本("1.0.0")
        .简介("一个 Qi CLI 示例")
        .添加命令(问候命令)
        .执行()
}
"#,
        ),
        (
            "kv",
            "qi-kv embedded key-value store: open, put, get, close",
            r#"包 主程序

导入 KV::{开库, 键值库}

函数 入口() {
    变量 库 = 开库("数据.kv")
    如果 库.可用() == 0 {
        打印行("打不开")
        返回
    }
    库 = 库.放("名字", "小奇").放("城市", "成都")
    打印行(库.取("名字"))
    库.关()
}
"#,
        ),
        (
            "graph",
            "qi-graph embedded property graph: idempotent nodes and edges, property reads, neighborhood view",
            r#"包 主程序

导入 Graph::{开图, 图库}

函数 入口() {
    变量 库: 图库 = 开图("图.kv")
        .设节点("张三", `["人"]`, `{"年龄":30}`)
        .设节点("李四", `["人"]`, `{"年龄":28}`)
        .设边("认识", "张三", "李四", `{"since":2022}`)
    打印行("张三 ${库.取属性整数("张三", "年龄")} 岁")
    打印(库.格式化邻域("张三", 2))
    库.关()
}
"#,
        ),
        (
            "liveview",
            "qi-web LiveView using HTML{} structured block template, static CSS in <head>, and server timer push",
            r#"包 主程序

导入 标准库.JSON 作为 J
导入 Web::{
    应用, 上下文, HTML块, 创建应用,
    带请求实时块路由, 实时定时, 实时指令, 指令_标题
}

函数 订阅载荷(上下文值: 上下文): 字符串 => "{}"
函数 准入(载荷JSON: 字符串): 字符串 => "guest"

函数 初始状态(身份: 字符串, 载荷JSON: 字符串): 整数 {
    变量 状态 = J.创建对象()
    J.设置整数(状态, "计数", 0)
    返回 状态
}

// 头部函数只发首屏一次：自定义 <title> 与外部样式表（不要把 <style> 拼进 渲染()）
函数 页面头部(状态: 整数): 字符串 => `<title>奇语实时页</title>
<link rel="stylesheet" href="/static/app.css">`

函数 渲染(状态: 整数): HTML块 {
    变量 计数 = J.获取整数(状态, "计数")
    返回 HTML {
        <div class="qi-card">
            <h1>计数：{整数转字符串(计数)}</h1>
            <div class="qi-row">
                <button data-click="加一">+1</button>
                <button class="ghost" data-click="归零" disabled={计数 == 0}>归零</button>
            </div>
        </div>
    }
}

函数 处理事件(状态: 整数, 事件名: 字符串, 载荷JSON: 字符串): 整数 {
    如果 事件名 == "加一" {
        变量 新值 = J.获取整数(状态, "计数") + 1
        J.设置整数(状态, "计数", 新值)
        实时指令(状态, 指令_标题("计数 ${新值}"))
    }
    如果 事件名 == "归零" {
        J.设置整数(状态, "计数", 0)
        实时指令(状态, 指令_标题("奇语实时页"))
    }
    返回 状态
}

函数 处理参数(状态: 整数, 路径: 字符串, 查询JSON: 字符串): 整数 => 状态
函数 处理消息(状态: 整数, 消息名: 字符串, 载荷JSON: 字符串): 整数 => 状态

函数 入口() {
    变量 主机 = "127.0.0.1"
    变量 端口 = 43721
    打印行("实时页 http://${主机}:${端口}/")
    创建应用()
        .配置(主机, 端口)
        .静态目录("/static", "static")
        .带请求实时块路由("/", 订阅载荷, 准入, 初始状态,
            渲染, 处理事件, 处理参数, 处理消息, 页面头部)
        .运行()
}
"#,
        ),
        (
            "harness",
            "qi-harness v0.7+ agent with split dynamic system prompt, cancellation token, and panic-isolated tools",
            r#"包 主程序

导入 Harness::{
    大模型, 配置系统提示, 配置时间感知, 开启会话, 关闭会话Harness,
    创建代理, 启用生产护栏, 设置取消令牌, 运行, 关闭代理
}
导入 Harness.运行配置::{创建超时运行取消令牌, 释放运行取消令牌}

函数 入口() {
    变量 配置 = 大模型("https://api.openai.com/v1", "sk-...", "gpt-4o-mini")
        |> 配置系统提示("你是严谨的助手。")
        |> 配置时间感知("UTC+8")
    变量 会话 = 开启会话(配置)
    延迟 关闭会话Harness(会话)
    变量 令牌 = 创建超时运行取消令牌(30000)
    延迟 释放运行取消令牌(令牌)
    变量 代理值 = 创建代理("助手", 会话)
        |> 启用生产护栏
        |> 设置取消令牌(令牌)
    延迟 关闭代理(代理值)
    打印行(运行(代理值, "今天星期几？"))
}
"#,
        ),
        (
            "wasm",
            "Compile any pure Qi program to standalone WebAssembly (wasm32-wasip1, Wasm 3.0 EH + Reactor --lib dynamic + qi --target wasm test)",
            r#"// Compile and run: qi --target wasm run hello.qi              (needs wasmtime 47+ or Node 22+)
// Compile only:    qi --target wasm compile hello.qi -o hello.wasm
// Reactor library: qi --target wasm compile --lib dynamic lib.qi -o lib.wasm  (also emits lib.d.ts)
// Run Wasm tests:  qi --target wasm test tests/
包 主程序

函数 入口() {
    打印行("来自 WebAssembly 的奇语问候！")
}
"#,
        ),
        (
            "diagnostics",
            "Runtime process stats (CPU%, RSS, heap snapshot/diff, goroutine dump, demangled backtrace, /debug/qi) & qi doctor / qi trace / qi top",
            r#"// CLI 诊断：
//   qi doctor 程序.qi --火焰图 out.svg --内存详情
//   QI_DEBUG_ADDR=127.0.0.1:46060 QI_MEM_PROF=1 qi run 程序.qi
//   qi top --地址 http://127.0.0.1:46060
//   qi trace 程序.qi -o out.json
//   qi debug --lldb 程序.qi / qi debug --附加 PID / qi dap
包 主程序

导入 标准库.进程统计

结构体 订单 {
    编号: 整数,
    名称: 字符串,
}

函数 入口() {
    进程统计.标记堆基线()
    变量 单 = 新建 订单 { 编号: 1, 名称: "示例" }
    打印行("订单=${单的名称} RSS=${进程统计.常驻内存字节()} CPU=${进程统计.CPU占比()}%")
    打印行("堆快照: ${进程统计.堆快照JSON()}")
    打印行("堆增量: ${进程统计.堆增量JSON()}")
    打印行("协程转储: ${进程统计.协程转储JSON()}")
}
"#,
        ),
        (
            "business",
            "Built-in business stdlib modules: CSV, YAML, JWT (HS256/HS384/HS512), structured Logger, 5-field Cron, and multipart/form-data (多段表单)",
            r#"包 主程序

导入 标准库.CSV
导入 标准库.YAML
导入 标准库.JWT
导入 标准库.日志
导入 标准库.定时

函数 入口() {
    日志.设置级别("信息")
    日志.设置格式("JSON")
    日志.带字段("信息", "启动检查", `{"module":"business"}`)

    变量 csv结果 = CSV.解析为对象("姓名,城市\n张三,成都")
    变量 yaml结果 = YAML.解析("名称: 奇语\n端口: 43910\n")
    打印行("CSV: ${csv结果}")
    打印行("YAML: ${yaml结果}")

    变量 令牌 = JWT.签发(`{"uid":1}`, "secret", 3600)
    变量 验签 = JWT.验证(令牌, "secret")
    变量 下次 = 定时.下次触发文本("*/15 * * * *")
    打印行("JWT: ${验签}")
    打印行("Cron 下次: ${下次}")
}
"#,
        ),
        (
            "multipart",
            "Binary-safe multipart/form-data upload parsing with 标准库.多段表单 & 标准库.字节切片",
            r#"包 主程序

导入 标准库.多段表单
导入 标准库.字节切片

函数 入口() {
    变量 边界 = 多段表单.提取边界("multipart/form-data; boundary=QI_BND")
    变量 主体切片 = 字节切片.创建()
    字节切片.追加字符串(主体切片, "--${边界}\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\n奇语上传\r\n--${边界}--\r\n")
    变量 表单句柄 = 多段表单.解析(主体切片, 边界)
    字节切片.释放切片(主体切片)
    变量 正文句柄 = 多段表单.主体(表单句柄, 0)
    打印行("字段=${多段表单.字段名(表单句柄, 0)}，内容=${字节切片.转字符串(正文句柄)}")
    字节切片.释放切片(正文句柄)
    多段表单.释放(表单句柄)
}
"#,
        ),
        (
            "english",
            "Pure English Mode (`package main`) with English keywords, trait impl, pipelines, JSON, and std.* modules",
            r#"package main

import std.math
import std.csv
import std.cron

trait Describable {
    fn describe(): string
}

struct User {
    name: string,
    age: int,
}

impl Describable for User {
    fn describe(): string => "${self.name} (${self.age})"
}

fn double(x: int): int => x * 2

fn main() {
    let u = new User { name: "Alice", age: 25 }
    println(u.describe())
    println("pipe=${3 |> double}, sqrt=${math.sqrt(16.0)}")
    let csv_out = csv.parse_objects("name,city\nBob,Tokyo\n")
    println("csv=${csv_out}, cron_next=${cron.next_text("*/15 * * * *")}")
}
"#,
        ),
    ];

    if topic == "list" || topic == "all" || topic.is_empty() {
        let items: Vec<Value> = examples
            .iter()
            .map(|(k, desc, _)| json!({ "topic": k, "description": desc }))
            .collect();
        return Ok(json!({
            "ok": true,
            "topics": items
        }));
    }

    for (k, desc, code) in examples {
        if *k == topic {
            return Ok(json!({
                "ok": true,
                "topic": k,
                "description": desc,
                "code": code
            }));
        }
    }

    Err(format!(
        "Unknown example topic '{}'. Call qi_examples with topic='list' to see available topics.",
        topic
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialize_and_tools_list_work() {
        let init = handle_request(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-03-26" }
        }))
        .expect("initialize should return response");
        assert_eq!(init["result"]["serverInfo"]["name"], "qi-mcp");
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");

        // Notifications must return None
        assert!(handle_request(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .is_none());

        let list = handle_request(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        }))
        .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 9);
    }

    #[test]
    fn stdlib_keywords_fmt_and_examples_tools_succeed() {
        let stdlib = handle_request(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "qi_stdlib_search", "arguments": { "module": "标准库.取消" } }
        }))
        .unwrap();
        assert_eq!(stdlib["result"]["isError"], false);
        let payload: Value =
            serde_json::from_str(stdlib["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["total_matches"], 9);

        let kw = handle_request(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "qi_keywords", "arguments": {} }
        }))
        .unwrap();
        assert_eq!(kw["result"]["isError"], false);
        let kw_payload: Value =
            serde_json::from_str(kw["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(kw_payload["reserved_count"], RESERVED_WORDS.len());

        let fmt = handle_request(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": { "name": "qi_fmt", "arguments": { "code": "包 主程序;\n函数 入口() {\n打印行(1);\n}\n" } }
        }))
        .unwrap();
        assert_eq!(fmt["result"]["isError"], false);
        let fmt_payload: Value =
            serde_json::from_str(fmt["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(fmt_payload["formatted"]
            .as_str()
            .unwrap()
            .contains("    打印行(1);"));

        let ex = handle_request(&json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": { "name": "qi_examples", "arguments": { "topic": "json" } }
        }))
        .unwrap();
        assert_eq!(ex["result"]["isError"], false);

        let mp = handle_request(&json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": { "name": "qi_stdlib_search", "arguments": { "module": "标准库.多段表单" } }
        }))
        .unwrap();
        assert_eq!(mp["result"]["isError"], false);
        let mp_payload: Value =
            serde_json::from_str(mp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(mp_payload["total_matches"], 8);

        let list_res = handle_request(&json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": { "name": "qi_stdlib_list", "arguments": {} }
        }))
        .unwrap();
        let list_payload: Value =
            serde_json::from_str(list_res["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let mods = list_payload["modules"].as_array().unwrap();
        assert!(mods
            .iter()
            .any(|m| m["module"] == "标准库.事件流" && m["pure_qi_impl"] == true));
        assert!(mods
            .iter()
            .any(|m| m["module"] == "标准库.多段表单" && m["pure_qi_impl"] == true));
        assert!(mods
            .iter()
            .any(|m| m["module"] == "标准库.文件" && m["pure_qi_impl"] == true));
    }

    #[test]
    fn example_topics_are_all_advertised() {
        let listed = tool_examples(&json!({ "topic": "list" })).unwrap();
        let tools = tool_definitions();
        let described = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "qi_examples")
            .and_then(|t| t["description"].as_str())
            .unwrap()
            .to_string();
        for item in listed["topics"].as_array().unwrap() {
            let topic = item["topic"].as_str().unwrap();
            assert!(described.contains(topic), "{topic} is not advertised");
        }
    }

    #[test]
    fn unknown_method_returns_jsonrpc_error() {
        let err = handle_request(&json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "no/such/method"
        }))
        .unwrap();
        assert_eq!(err["error"]["code"], -32601);
    }

    #[test]
    fn stdlib_search_filters_internal_and_exposes_v3_names() {
        let internal = tool_stdlib_search(&json!({ "query": "__内部_" })).unwrap();
        assert_eq!(internal["total_matches"], 0);

        let http = tool_stdlib_search(&json!({ "module": "标准库.HTTP" })).unwrap();
        let http_names: Vec<&str> = http["functions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["name"].as_str())
            .collect();
        for verb in ["GET", "POST", "PUT", "DELETE", "HEAD", "PATCH", "OPTIONS"] {
            assert!(http_names.contains(&verb), "HTTP missing {verb}");
        }
        assert!(!http_names.iter().any(|n| n.starts_with("__内部_")));

        let str_mod = tool_stdlib_search(&json!({ "module": "标准库.字符串" })).unwrap();
        let str_names: Vec<&str> = str_mod["functions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["name"].as_str())
            .collect();
        assert!(str_names.contains(&"从位置查找"));
        assert!(str_names.contains(&"开头是"));
        assert!(str_names.contains(&"结尾是"));
        assert!(!str_names.iter().any(|n| n.starts_with("__内部_")));
    }

    #[test]
    fn all_examples_parse_under_v3_and_have_no_legacy_syntax() {
        let listed = tool_examples(&json!({ "topic": "list" })).unwrap();
        let parser = crate::parser::Parser::new();
        let forbidden = [
            "对于 ",
            "当 ",
            "情况 ",
            ":=",
            "模板\"",
            ".折叠(",
            ".前缀(",
            ".后缀(",
            "HTTP.获取",
            "自己.",
            "多段表单::",
            "字节切片::",
            "实时块路由带请求",
            "加偏(",
        ];
        let has_bare_legacy_ctor = |src: &str, ctor: &str| -> bool {
            let needle = format!("{ctor}(");
            for (idx, _) in src.match_indices(&needle) {
                let prev = src[..idx].chars().next_back();
                let is_ident_prev = prev.is_some_and(|c| c.is_alphanumeric() || c == '_');
                if !is_ident_prev {
                    return true;
                }
            }
            false
        };
        for item in listed["topics"].as_array().unwrap() {
            let topic = item["topic"].as_str().unwrap();
            let ex = tool_examples(&json!({ "topic": topic })).unwrap();
            let code = ex["code"].as_str().unwrap();
            parser
                .parse_source(code)
                .unwrap_or_else(|e| panic!("MCP example `{topic}` failed to parse under v3: {e}"));
            for bad in forbidden {
                assert!(
                    !code.contains(bad),
                    "MCP example `{topic}` contains legacy syntax `{bad}`"
                );
            }
            for old_ctor in ["成", "败"] {
                assert!(
                    !has_bare_legacy_ctor(code, old_ctor),
                    "MCP example `{topic}` contains legacy ctor `{old_ctor}(`"
                );
            }
        }

        let kw = tool_keywords().unwrap();
        let highlights = kw["syntax_highlights"].to_string();
        for bad in ["对于 ", ".折叠", ".前缀", ".后缀", "成`/`败", "模板\""] {
            assert!(
                !highlights.contains(bad),
                "tool_keywords syntax_highlights still contains legacy `{bad}`"
            );
        }
    }
}
