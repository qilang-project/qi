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
        let n = reader.read_line(&mut line).map_err(|e| CliError::Io(e))?;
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
            "description": "Compile and run Qi (.qi) source code or a file (native or wasm compile check), returning stdout, stderr, and exit code.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "code": { "type": "string", "description": "Inline Qi source code to run (mutually exclusive with file)." },
                    "file": { "type": "string", "description": "Path to a .qi file to run." },
                    "args": { "type": "array", "items": { "type": "string" }, "description": "Optional CLI arguments passed to the Qi program." },
                    "target": { "type": "string", "enum": ["native", "wasm"], "description": "Target mode: 'native' runs the executable; 'wasm' compiles to a .wasm module and verifies linking." },
                    "rc_report": { "type": "boolean", "description": "Set QI_RC_REPORT=1 to report live ARC objects/strings/closures at exit." },
                    "cwd": { "type": "string", "description": "Optional working directory." },
                    "timeout_secs": { "type": "integer", "description": "Execution timeout in seconds (default 30, max 120)." }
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
            "description": "Return verified minimal runnable Qi code templates for a topic (hello, struct, collections, async, json, llm, annotations, cancel, web, harness, wasm, or list).",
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
            .unwrap_or_else(|| std::env::temp_dir());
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
    let mut modules = Vec::with_capacity(canonical.len());
    for (full, short) in canonical {
        let count = registry
            .get_module(&full)
            .map(|m| m.function_names().len())
            .unwrap_or(0);
        modules.push(json!({
            "module": full,
            "short_name": short,
            "function_count": count
        }));
    }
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
    Ok(json!({
        "ok": true,
        "compiler_version": env!("CARGO_PKG_VERSION"),
        "reserved_count": RESERVED_WORDS.len(),
        "reserved_words": RESERVED_WORDS,
        "contextual_words": CONTEXTUAL_WORDS,
        "syntax_highlights": {
            "punctuation": "Default canonical style uses ASCII punctuation (`{ } ( ) ; , : =`). Full-width Chinese punctuation (`【】（）；，。：＝＋－＊／！＜＞＆｜＠？`) is supported as an optional IME convenience.",
            "struct_literal": "Always use `新建 类型名 { 字段: 值 }`. Weak reference fields use `弱 字段: 类型` to break ARC cycles.",
            "collections": "`数组<T>()` / `[a, b]` (with slicing `a[1..4]`, `a[..2]`, `a[3..]`, `a[1 到 3]`), `新建 字典<K, V>()`, and typed function containers (`数组<函数(A): B>`, `字典<K, 函数(A): B>`) with direct calls `列表[0](x)` / `路由[\"k\"](x)` / `工厂()(x)`.",
            "defer": "`延迟 语句;` / `延迟 { ... }` runs LIFO on every function exit (normal return, `?` early return, `抛出` unwind). `延迟` is a contextual keyword.",
            "error_ops": "`expr?` propagates `结果<T, E>` (`成`/`败`) and `选项<T>` (`有`/`无`); `opt ?? fallback` lazily evaluates `fallback` when `opt` is `无`.",
            "tuples_and_loops": "Lightweight tuples `(A, B)`, multi-return functions, `变量 (x, y) = f();`, `.0`/`.1` field access; destructuring `对于 (k, v) 在 字典` and `对于 (i, x) 在 数组`.",
            "match_patterns": "Value or statement `匹配`, supporting integer ranges (`1..5`, `5 到 10`, `-10..-1`), OR-patterns (`1 | 2`, `1..3 | 10 到 12`, enum `红 | 黄`), guards, and exhaustive enum destructuring.",
            "json_sugar": "`JSON编码(值) -> 字符串` and `JSON解码::<T>(文本) -> T` (structs, nested structs, arrays, enums, `选项<T>`, scalars).",
            "tool_annotations": "`@工具(\"描述\")`, `@描述(\"说明\")`, `@可选`, `@只读`, `@需审批`, `@禁止` (also full-width `＠工具（\"...\"）`); inspect at compile time with `工具模式(fn)`, `工具描述(fn)`, `工具风险(fn)`.",
            "cancellation": "`导入 标准库.取消 作为 取消;` — `创建`, `带超时`, `子令牌`, `带超时子令牌`, `触发`, `已取消`, `原因`, `剩余毫秒`, `释放`.",
            "logical_ops": "`且` (`&&`), `或` (`||`), `非` (`!`).",
            "string_interpolation": "`\"你好，${名字}！\"` (arbitrary expression inside `${...}`)."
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
            "Minimal executable Qi program with string interpolation and full-width Chinese block option",
            r#"包 主程序;

函数 入口() {
    变量 名字 = "奇语";
    打印行("你好，${名字}！");
}
"#,
        ),
        (
            "struct",
            "Struct, receiver method, enum, and pattern matching",
            r#"包 主程序;

枚举 状态 {
    运行中,
    已完成(整数),
}

类型 计数器 {
    名称: 字符串,
    值: 整数,
}

函数 (自身 计数器) 增加(步长: 整数) : 整数 {
    自身.值 = 自身.值 + 步长;
    返回 自身.值;
}

函数 入口() {
    变量 计 = 新建 计数器 { 名称: "demo", 值: 0 };
    打印行("${计.名称}=${计.增加(5)}");
    变量 s = 状态.已完成(42);
    匹配 s {
        运行中 => 打印行("running"),
        已完成(n) => 打印行("done=${n}"),
    }
}
"#,
        ),
        (
            "collections",
            "Generic arrays with slicing, dictionaries with destructuring loops, and direct calls on function containers",
            r#"包 主程序;

函数 翻倍(x: 整数) : 整数 { 返回 x * 2; }

函数 入口() {
    变量 偏移 = 10;
    变量 处理器组: 数组<函数(整数): 整数> = [翻倍, 闭包(x: 整数): 整数 { 返回 x + 偏移; }];
    打印行(处理器组[0](5));
    打印行(处理器组[1](5));

    变量 路由 = 新建 字典<字符串, 函数(整数): 整数>();
    路由["双"] = 翻倍;
    打印行(路由["双"](7));

    变量 数 = [10, 20, 30, 40, 50];
    变量 切片 = 数[1..4];
    对于 (i, v) 在 切片 {
        打印行("${i}:${v}");
    }
    对于 (k, _) 在 路由 {
        打印行("路由=${k}");
    }
}
"#,
        ),
        (
            "ergonomics",
            "Defer cleanup (延迟), ? propagation, ?? coalescing, lightweight tuples, weak fields, and match range/OR patterns",
            r#"包 主程序;

类型 部门 { 名称: 字符串, 成员: 数组<员工> }
类型 员工 { 姓名: 字符串, 弱 所属部门: 部门 }

函数 除余(a: 整数, b: 整数) : 结果<(整数, 整数), 字符串> {
    如果 b == 0 { 返回 败("除数为零"); }
    返回 成((a / b, a % b));
}

函数 演示(a: 整数, b: 整数) : 结果<整数, 字符串> {
    延迟 打印行("演示结束");
    变量 (商, 余) = 除余(a, b)?;
    变量 档位 = 匹配 商 {
        0 => "零",
        1..5 => "小",
        5 到 10 | 20 到 30 => "中",
        _ => "大",
    };
    打印行("商=${商} 余=${余} 档=${档位}");
    变量 备注: 选项<字符串> = 无;
    打印行(备注 ?? "默认备注");
    返回 成(商 + 余);
}

函数 入口() {
    匹配 演示(17, 5) {
        成(v) => 打印行("总=${v}"),
        败(e) => 打印行("错=${e}"),
    }
}
"#,
        ),
        (
            "json",
            "Compile-time JSON编码 / JSON解码::<T> roundtrip for nested structs, Option, Enum, Array",
            r#"包 主程序;

类型 任务 {
    标题: 字符串,
    完成: 布尔,
    备注: 选项<字符串>,
    标签: 数组<字符串>,
}

函数 入口() {
    变量 t = 新建 任务 {
        标题: "发布新版本",
        完成: 真,
        备注: 有("已通过全部门禁"),
        标签: ["compiler", "mcp"],
    };
    变量 串 = JSON编码(t);
    打印行(串);
    变量 还原 = JSON解码::<任务>(串);
    打印行(还原.标题);
}
"#,
        ),
        (
            "annotations",
            "Compile-time @工具/@描述/@可选/@需审批 annotations with 工具模式/工具描述/工具风险",
            r#"包 主程序;

@工具("查询订单状态")
@需审批
函数 查订单(@描述("订单编号") 单号: 字符串, @可选 @描述("包含物流") 含物流: 布尔 = 假) : 字符串 {
    返回 单号;
}

函数 入口() {
    打印行(工具描述(查订单));
    打印行(工具风险(查订单));
    打印行(工具模式(查订单));
}
"#,
        ),
        (
            "cancel",
            "Hierarchical cancellation tokens with defer cleanup (works on native and WASM)",
            r#"包 主程序;

导入 标准库.取消 作为 取消;

函数 入口() {
    变量 父 = 取消.创建();
    延迟 取消.释放(父);
    变量 子 = 取消.子令牌(父);
    延迟 取消.释放(子);
    取消.触发(父, "user_abort");
    打印行("已取消=${取消.已取消(子)} 原因=${取消.原因(子)}");
}
"#,
        ),
        (
            "async",
            "True M:N LLVM coroutines (未来<T> + 等待) and channels",
            r#"包 主程序;

异步 函数 算平方(x: 整数) : 未来<整数> {
    返回 x * x;
}

函数 入口() {
    变量 f1 = 算平方(6);
    变量 f2 = 算平方(7);
    变量 和 = 等待 f1 + 等待 f2;
    打印行("和=${和}");
}
"#,
        ),
        (
            "llm",
            "Language-level LLM structured output 询问::<T>, streaming, and tape replay",
            r#"包 主程序;

导入 标准库.大模型 作为 大模型;
导入 标准库.操作系统 作为 系统;

类型 摘要 {
    @描述("一句话结论") 结论: 字符串,
    @描述("置信度 0-100") 置信度: 整数,
}

函数 入口() {
    变量 密钥 = 系统.获取环境变量("OPENAI_API_KEY");
    变量 会话 = 大模型.创建会话("https://api.openai.com/v1", "gpt-4o-mini", 密钥);
    变量 结: 摘要 = 询问::<摘要>(会话, "总结 Qi 语言的核心特点");
    打印行("${结.结论} (${结.置信度}%)");
    大模型.关闭会话(会话);
}
"#,
        ),
        (
            "web",
            "qi-web chained routing API (avoid common ports like 3000/8000/8080)",
            r#"包 主程序;

导入 Web::{创建应用, 上下文, 文本响应};

函数 首页(c: 上下文) : 字符串 {
    返回 文本响应(c, "你好，奇语 Web！");
}

函数 入口() {
    变量 端口 = 43719;
    打印行("监听 http://127.0.0.1:${端口}");
    创建应用()
        .获取("/", 首页)
        .运行(端口);
}
"#,
        ),
        (
            "harness",
            "qi-harness v0.6 agent with split dynamic system prompt, cancellation token, and panic-isolated tools",
            r#"包 主程序;

导入 Harness::{
    大模型, 配置系统提示, 配置时间感知, 开启会话, 关闭会话Harness,
    创建代理, 启用生产护栏, 设置取消令牌, 运行, 关闭代理
};
导入 Harness.运行配置::{创建超时运行取消令牌, 释放运行取消令牌};

函数 入口() {
    变量 配置 = 配置系统提示(大模型("https://api.openai.com/v1", "sk-...", "gpt-4o-mini"), "你是严谨的助手。");
    配置 = 配置时间感知(配置, "UTC+8");
    变量 会话 = 开启会话(配置);
    变量 令牌 = 创建超时运行取消令牌(30000);
    变量 代理值 = 启用生产护栏(创建代理("助手", 会话));
    代理值 = 设置取消令牌(代理值, 令牌);
    打印行(运行(代理值, "今天星期几？"));
    关闭代理(代理值);
    释放运行取消令牌(令牌);
    关闭会话Harness(会话);
}
"#,
        ),
        (
            "wasm",
            "Compile any pure Qi program to standalone WebAssembly (wasm32-wasip1)",
            r#"// Compile with: qi --target wasm compile hello.qi -o hello.wasm
// Run with:     wasmtime hello.wasm
包 主程序;

函数 入口() {
    打印行("来自 WebAssembly 的奇语问候！");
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
        assert_eq!(tools.len(), 7);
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
}
